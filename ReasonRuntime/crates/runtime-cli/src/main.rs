#![forbid(unsafe_code)]
//! `reason-runtime-host` -- versioned ReasonScript execution host.
//!
//! Reads a `reasonscript-runtime-request/1.0` envelope (file path argument,
//! or `-` for stdin), executes its computation IR, and returns a
//! `reasonscript-runtime-result/1.0` envelope. Raw
//! `reason-computation-ir/0.1` remains accepted during migration.
//!
//! ```json
//! {"ok": true, "calculation_results": {"Answer": 3.5}}
//! {"ok": false, "error_code": "RT-ARITH-001", "error_message": "..."}
//! ```
//!
//! This shape is deliberately simple JSON (not the full
//! `reasonscript-integrated-runtime/0.1` envelope the Python side emits)
//! so `frontend.computation_ir`'s differential tests can decode it with
//! plain `json.loads` and compare `calculation_results` against the
//! Python IR interpreter's output for the same program.

use reasonscript_computation_ir::{decode, to_json, CancellationToken, NumericMode, Vm};
use reasonscript_computation_runtime_cli::{
    self as runtime, configure_gpu, HOST_PROFILE, REQUEST_SCHEMA, RESULT_SCHEMA,
};
use std::{
    env, fs,
    io::{self, Read, Write},
    process::ExitCode,
};

fn run_request(request: &serde_json::Value, token: Option<CancellationToken>) -> ExitCode {
    let payload = runtime::run_request(request, token);
    emit(&payload);
    if payload.ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn main() -> ExitCode {
    // JSON decoding and some nested value operations still use the host stack.
    // ReasonScript function depth is handled by the VM's heap stack.
    const STACK_SIZE: usize = 64 * 1024 * 1024;
    std::thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(run_main)
        .expect("failed to spawn runtime-host worker thread")
        .join()
        .expect("runtime-host worker thread panicked")
}

fn run_main() -> ExitCode {
    let path = env::args().nth(1);
    if path.as_deref() == Some("--serve") {
        use std::io::BufRead;

        // Release training state and the device before thread-local teardown,
        // including EOF, input errors and unwinding.
        #[cfg(feature = "gpu")]
        struct WorkerGuard;
        #[cfg(feature = "gpu")]
        impl Drop for WorkerGuard {
            fn drop(&mut self) {
                reasonscript_computation_ir::optimizer_dispatch::release_worker();
            }
        }
        #[cfg(feature = "gpu")]
        let _worker = WorkerGuard;

        // Keep the VM and GPU on their existing thread. A rendezvous
        // channel preserves request order and bounds read-ahead. Only the
        // private input reader signals cancellation; it never writes stdout.
        let (send, receive) = std::sync::mpsc::sync_channel(0);
        let reader = std::thread::Builder::new()
            .name("request-reader".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || -> io::Result<()> {
                let mut active: Option<(String, CancellationToken)> = None;
                for line in io::stdin().lock().lines() {
                    let request =
                        serde_json::from_str::<serde_json::Value>(&line?).unwrap_or_default();
                    let pause = request["schema"] == "reasonscript-runtime-pause/1.0";
                    if pause || request["schema"] == "reasonscript-runtime-cancel/1.0" {
                        if let Some((id, token)) = &active {
                            if request["request_id"].as_str() == Some(id.as_str())
                                && !id.is_empty()
                                && request.as_object().is_some_and(|o| o.len() == 2)
                            {
                                if pause {
                                    token.request_pause()
                                } else {
                                    token.cancel();
                                }
                            }
                        }
                        // One-way control messages never add an extra reply.
                        continue;
                    }
                    let token = CancellationToken::default();
                    active = request["request_id"]
                        .as_str()
                        .map(|id| (id.to_owned(), token.clone()));
                    if send.send((request, token)).is_err() {
                        break;
                    }
                }
                Ok(())
            })
            .expect("failed to spawn request reader");
        for (request, token) in receive {
            if request["schema"] == REQUEST_SCHEMA {
                let status = run_request(&request, Some(token));
                #[cfg(feature = "gpu")]
                reasonscript_computation_ir::optimizer_dispatch::finish_request(
                    status == ExitCode::SUCCESS,
                );
                #[cfg(not(feature = "gpu"))]
                let _ = status;
            } else {
                emit(&runtime::fail_request(
                    "",
                    "RTH-PROTO-001",
                    "expected one runtime request per line",
                ));
            }
        }
        return match reader.join() {
            Ok(Ok(())) => ExitCode::SUCCESS,
            _ => ExitCode::FAILURE,
        };
    }
    if path.as_deref() == Some("verify-native") {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "profile": HOST_PROFILE,
                "request_schema": REQUEST_SCHEMA,
                "result_schema": RESULT_SCHEMA,
                "runtime_abi": reasonscript_computation_ir::ir::RUNTIME_ABI,
                "input_abi": "reasonscript-input/1.0",
                // Enforced by forbid(unsafe_code) in both crate roots.
                "unsafe_blocks": 0,
                "unsafe_scope": ["runtime-cli", "computation-ir"],
                "gpu_enabled": cfg!(feature = "gpu"),
                "gpu_unsafe_sites": gpu_unsafe_sites(),
            })
        );
        return ExitCode::SUCCESS;
    }
    let source = match read_source(path.as_deref()) {
        Ok(source) => source,
        Err(message) => return fail_io(&message),
    };

    let document: serde_json::Value = match serde_json::from_str(&source) {
        Ok(value) => value,
        Err(error) => return fail("IR-DECODE-001", &error.to_string()),
    };
    if document.get("schema").and_then(serde_json::Value::as_str) == Some(REQUEST_SCHEMA) {
        return run_request(&document, None);
    }

    run_legacy(&source)
}

// First-party GPU exceptions are audited against rustc diagnostics in CI.
fn gpu_unsafe_sites() -> &'static [&'static str] {
    &[
        #[cfg(feature = "gpu")]
        "tensor-gpu/src/lib.rs",
        #[cfg(feature = "gpu")]
        "tensor-gpu/src/simd.rs",
        #[cfg(all(feature = "gpu", unix))]
        "tensor-gpu/src/timing.rs",
    ]
}

fn run_legacy(source: &str) -> ExitCode {
    let program = match decode(source) {
        Ok(program) => program,
        Err(error) => return fail("IR-DECODE-001", &error.to_string()),
    };

    let mut vm = Vm::with_numeric_mode(&program, numeric_mode_from_env());
    if let Err(message) = configure_gpu(&mut vm) {
        return fail("RT-GPU-001", &message);
    }
    match vm.run_calculations(&program) {
        Ok(calculations) => {
            let mut results = serde_json::Map::new();
            for (name, value) in calculations {
                results.insert(name, to_json(&value));
            }
            let payload = serde_json::json!({
                "ok": true,
                "calculation_results": results,
                "console_output": vm.console_events(),
            });
            emit(&payload);
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.code, &error.message),
    }
}

/// Writes one JSON envelope line to stdout. Serializing straight into a
/// buffered stdout avoids `Display`'s per-fragment formatter writes, which
/// dominate the cost of large trace payloads; the bytes are identical.
fn emit(payload: &impl serde::Serialize) {
    let mut out = io::BufWriter::with_capacity(1 << 16, io::stdout().lock());
    serde_json::to_writer(&mut out, payload).expect("runtime envelope is serializable");
    out.write_all(b"\n")
        .and_then(|()| out.flush())
        .expect("failed to write runtime envelope to stdout");
}

/// Phase 9: `REASONSCRIPT_NUMERIC_MODE=native-fast` opts into real `f32`
/// rounding and the parallel/rayon op paths (see `NumericMode`'s doc
/// comment). Any other value (including unset) keeps the default,
/// unchanged `CompatReference` behavior.
fn numeric_mode_from_env() -> NumericMode {
    match env::var("REASONSCRIPT_NUMERIC_MODE").as_deref() {
        Ok("native-fast") => NumericMode::NativeFast,
        _ => NumericMode::CompatReference,
    }
}

fn read_source(path: Option<&str>) -> Result<String, String> {
    match path {
        None | Some("-") => {
            let mut buffer = String::new();
            io::stdin()
                .read_to_string(&mut buffer)
                .map_err(|error| error.to_string())?;
            Ok(buffer)
        }
        Some(path) => fs::read_to_string(path).map_err(|error| format!("{path}: {error}")),
    }
}

fn fail(code: &str, message: &str) -> ExitCode {
    let payload = serde_json::json!({
        "ok": false,
        "error_code": code,
        "error_message": message,
    });
    emit(&payload);
    ExitCode::FAILURE
}

fn fail_io(message: &str) -> ExitCode {
    fail("IR-IO-001", message)
}
