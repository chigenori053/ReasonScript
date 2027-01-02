#![forbid(unsafe_code)]
mod classifier;
mod doctor;
use reasonscript_compiler_core as compiler;
use reasonscript_computation_runtime_cli as host;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

type Error = (u8, Value);
type Result<T> = std::result::Result<T, Error>;
fn error(status: u8, code: &str, message: impl ToString) -> Error {
    (
        status,
        json!({"ok":false,"diagnostics":[{"code":code,"message":message.to_string(),"severity":"error"}]}),
    )
}
fn diagnostic(d: compiler::Diagnostic) -> Error {
    (2, json!({"ok":false,"diagnostics":[d]}))
}
fn usage(message: impl ToString) -> Error {
    error(2, "CLI-0001", message)
}
fn io_error(e: io::Error) -> Error {
    error(4, "IO-0001", e)
}
fn read(file: &Path) -> Result<String> {
    fs::read_to_string(file).map_err(io_error)
}
fn document(file: &Path) -> Result<Value> {
    serde_json::from_str(&read(file)?).map_err(|e| error(2, "CLI-JSON", e))
}
fn version() -> Value {
    json!({"cli":"reason-native","version":include_str!("../../../../VERSION").trim(),
    "language":"0.7","ir":host::IR_SCHEMA,"runtime_abi":host::RUNTIME_ABI,
    "request":host::REQUEST_SCHEMA,"result":host::RESULT_SCHEMA,"input":"reasonscript-input/1.0"})
}

fn capabilities() -> Value {
    let commands: Vec<_> = COMMANDS.iter().map(|x| x.0).collect();
    json!({"versions":version(),"backend":"cpu","python_required":false,
        "external_runtime_required":false,"gpu":false,"vision":false,"network":false,
        "features":["scalar","tensor","autograd","optimizer.sgd","graph.summarize","relation.sort_by","reasoning","classifier"],
        "commands":commands})
}

const COMMANDS: &[(&str, &str)] = &[
    (
        "run",
        "SOURCE [--entry NAME] [--inputs FILE] [--model-dir NAME] [permissions]",
    ),
    ("check", "SOURCE"),
    ("compile", "SOURCE"),
    (
        "request",
        "SOURCE [--entry NAME] [--inputs FILE] [permissions]",
    ),
    ("execute", "REQUEST [permissions]"),
    ("doctor", ""),
    ("capabilities", ""),
    ("version", ""),
    ("help", "[COMMAND]"),
];

#[derive(Default)]
struct Options {
    command: String,
    file: Option<PathBuf>,
    entry: Option<String>,
    inputs: Option<PathBuf>,
    read: bool,
    write: bool,
    model_dir: Option<String>,
    root: Option<String>,
    limits: Option<PathBuf>,
    out: Option<PathBuf>,
    json: bool,
    help: bool,
    metrics: bool,
}
impl Options {
    fn parse() -> Result<Self> {
        let mut opts = Self::default();
        let mut args = env::args_os().skip(1);
        let cmd = args.next().unwrap_or_else(|| "help".into());
        let name = match cmd.to_str() {
            Some("--version") => "version",
            Some("-h" | "--help") => "help",
            Some(c) => c,
            None => return Err(usage("expected a command")),
        };
        opts.command = name.into();
        opts.help = name == "help";
        let bind = matches!(name, "run" | "request");
        let context = bind || name == "execute";
        while let Some(arg) = args.next() {
            let mut take = || {
                args.next()
                    .ok_or_else(|| usage(format!("missing value after {}", arg.to_string_lossy())))
            };
            let string =
                |s: std::ffi::OsString| s.into_string().map_err(|_| usage("expected UTF-8"));
            match arg.to_str() {
                Some("--model-dir") if name == "run" && opts.model_dir.is_none() => {
                    opts.model_dir = Some(string(take()?)?)
                }
                Some("--entry") if bind && opts.entry.is_none() => {
                    opts.entry = Some(string(take()?)?)
                }
                Some("--inputs") if bind && opts.inputs.is_none() => {
                    opts.inputs = Some(take()?.into())
                }
                Some("--out") if opts.out.is_none() => opts.out = Some(take()?.into()),
                Some("--resource-root") if context && opts.root.is_none() => {
                    opts.root = Some(string(take()?)?)
                }
                Some("--limits") if context && opts.limits.is_none() => {
                    opts.limits = Some(take()?.into())
                }
                Some("--allow-read") if context => opts.read = true,
                Some("--allow-write") if context => opts.write = true,
                Some("--metrics") if context => opts.metrics = true,
                Some("--json") => opts.json = true,
                Some("--help" | "-h") => opts.help = true,
                Some(s) if s.starts_with('-') => return Err(usage(format!("invalid option {s}"))),
                _ if name == "help" && opts.command == "help" => opts.command = string(arg)?,
                _ if (context || matches!(name, "compile" | "check")) && opts.file.is_none() => {
                    opts.file = Some(arg.into())
                }
                _ => return Err(usage("unexpected argument")),
            }
        }
        if !COMMANDS.iter().any(|(c, _)| *c == opts.command) {
            return Err(usage("unknown command, use reason-native help"));
        }
        Ok(opts)
    }

    fn write(&self, value: &impl serde::Serialize) -> Result<()> {
        let mut out: Box<dyn Write> = match &self.out {
            Some(file) => Box::new(fs::File::create(file).map_err(io_error)?),
            None => Box::new(io::stdout().lock()),
        };
        let mut buf = io::BufWriter::with_capacity(65536, &mut out);
        serde_json::to_writer(&mut buf, value).map_err(|e| error(4, "IO-0001", e))?;
        buf.write_all(b"\n")
            .and_then(|_| buf.flush())
            .map_err(io_error)
    }

    fn execute(&self) -> Result<u8> {
        if self.help {
            let mut text = String::new();
            for (cmd, args) in COMMANDS {
                if self.command == "help" || self.command == *cmd {
                    text.push_str(&format!("reason-native {cmd} {args}\n"));
                }
            }
            text.push_str("Options: --json --out FILE --help\nPermissions: --allow-read --allow-write --resource-root DIR --limits FILE --metrics\n");
            if self.json {
                self.write(&json!({"help":text}))?;
            } else if let Some(file) = &self.out {
                fs::write(file, text).map_err(io_error)?;
            } else {
                io::stdout().write_all(text.as_bytes()).map_err(io_error)?;
            }
            return Ok(0);
        }
        let command = self.command.as_str();
        match command {
            "version" => self.write(&version())?,
            "capabilities" => self.write(&capabilities())?,
            "doctor" => self.write(&doctor::check()?)?,
            _ => {
                let file = self
                    .file
                    .as_deref()
                    .ok_or_else(|| usage("missing input file"))?;
                let mut request = if command == "execute" {
                    document(file)?
                } else {
                    let source = read(file)?;
                    let program = compiler::compile(&source, true).map_err(diagnostic)?;
                    if let Some(dir) = &self.model_dir {
                        let result = classifier::run(self, dir, &source, program)?;
                        self.write(&result)?;
                        return Ok(0);
                    }
                    if command == "check" {
                        self.write(&json!({"ok":true,"diagnostics":[]}))?;
                        return Ok(0);
                    }
                    if command == "compile" {
                        self.write(&program)?;
                        return Ok(0);
                    }
                    let inputs = self.inputs.as_deref().map(read).transpose()?;
                    if self.entry.is_none()
                        && program["calculations"].as_array().is_none_or(Vec::is_empty)
                    {
                        return Err(usage("specify a public --entry"));
                    }
                    compiler::execution_request(
                        program,
                        self.entry.as_deref(),
                        inputs.as_deref().unwrap_or("{}"),
                        self.read,
                        self.write,
                    )
                    .map_err(diagnostic)?
                };
                self.authorize(&mut request)?;
                if command == "request" {
                    self.write(&request)?;
                } else {
                    let result = host::run_request(&request, None);
                    self.write(&result)?;
                    if !result.ok() {
                        return Ok(3);
                    }
                }
            }
        }
        Ok(0)
    }

    fn authorize(&self, request: &mut Value) -> Result<()> {
        if request["schema"] != host::REQUEST_SCHEMA {
            return Err(usage("invalid runtime request schema"));
        }
        let ctx = request
            .get_mut("context")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| usage("missing context"))?;
        let caps = ctx
            .get_mut("capabilities")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| usage("missing capabilities"))?;
        for (key, grant) in [
            ("filesystem_read", self.read),
            ("filesystem_write", self.write),
            ("network", false),
        ] {
            let requested = caps
                .entry(key)
                .or_insert(Value::Bool(false))
                .as_bool()
                .ok_or_else(|| usage(format!("invalid {key}")))?;
            if requested && !grant {
                return Err(error(
                    2,
                    "CLI-PERM",
                    format!("permission not granted: {key}"),
                ));
            }
        }
        // Paths in an imported request never select the caller's sandbox.
        let root = self.root.as_deref().unwrap_or(".");
        if !Path::new(root).is_dir() {
            return Err(error(4, "IO-0001", "resource root must be a directory"));
        }
        ctx.insert("resource_root".into(), json!(root));
        if self.metrics {
            ctx.insert("benchmark_metrics".into(), json!(true));
        }
        let limits = ctx
            .get_mut("limits")
            .ok_or_else(|| usage("missing limits"))?;
        let supplied = host::resolve_limits(limits).map_err(usage)?;
        let policy = self
            .limits
            .as_deref()
            .map(document)
            .transpose()?
            .unwrap_or_else(|| json!({}));
        let ceilings = host::resolve_limits(&policy).map_err(usage)?;
        for (k, v) in ceilings.as_object().unwrap() {
            if let Some(max) = v.as_u64() {
                if supplied[k].as_u64().is_none_or(|n| n > max)
                    || (limits.get(k).is_none() && policy.get(k).is_some())
                {
                    limits[k] = json!(max);
                }
            }
        }
        Ok(())
    }
}
fn run() -> Result<u8> {
    Options::parse()?.execute()
}
fn main() -> ExitCode {
    let result = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(run)
        .map_err(io_error)
        .and_then(|t| {
            t.join()
                .unwrap_or_else(|_| Err(error(3, "ICE-0001", "internal error")))
        });
    match result {
        Ok(status) => status.into(),
        Err((status, diagnostic)) => {
            let _ = Options::default().write(&diagnostic);
            status.into()
        }
    }
}
