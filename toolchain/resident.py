"""One trusted CLI file per private host pipe. Never replay a failed request."""
from __future__ import annotations

import json
import os
import subprocess
import sys
from queue import Queue
from threading import Event, Lock, Thread
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


class Worker:
    def __init__(self):
        self.process = None
        self.io = ThreadPoolExecutor(max_workers=1)
        self._write = Lock()
        self._active = None
        self._sequence = 0
        self.run_signal = None

    def pause(self):
        """Request a checkpoint from the active checkpoint-enabled execution."""
        with self._write:
            if self._active is None:
                return False
            process, request_id, _ = self._active
            try:
                self._send_control(process, request_id, "pause")
            except (OSError, ValueError):
                return False
            return True

    def cancel(self, signal=None):
        """Signal the current exchange once. Its normal reply reports the outcome."""
        with self._write:
            if self._active is None:
                return False
            process, request_id, current = self._active
            if signal is not None and current is not signal:
                return False
            self._active = None
            try:
                self._send_control(process, request_id, "cancel")
            except (OSError, ValueError):
                # The exchange reports transport failure if the host exited.
                return False
            return True

    @staticmethod
    def _send_control(process, request_id, action):
        message = {"schema": f"reasonscript-runtime-{action}/1.0", "request_id": request_id}
        process.stdin.write(json.dumps(message).encode() + b"\n")
        process.stdin.flush()

    def exchange(self, binary, request, root, timeout):
        if self.process is None:
            self.process = subprocess.Popen([str(binary.resolve()), "--serve"], cwd=root,
                                            stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        process = self.process

        signal = self.run_signal

        def call():
            self._sequence += 1
            # Same width as python-bridge for the response byte budget.
            request_id = f"rs-{self._sequence:010d}"
            data = json.dumps(dict(request, request_id=request_id)).encode() + b"\n"
            with self._write:
                process.stdin.write(data)
                process.stdin.flush()
                if signal is not None and signal.is_set():
                    self._send_control(process, request_id, "cancel")
                else:
                    self._active = (process, request_id, signal)
            try:
                reply = process.stdout.readline()
                if not reply:
                    raise OSError("resident host exited")
                payload = json.loads(reply)
                if payload.get("request_id") != request_id:
                    raise OSError("resident reply request_id mismatch")
                payload["request_id"] = request["request_id"]
                return payload
            finally:
                with self._write:
                    self._active = None

        try:
            return self.io.submit(call).result(timeout=timeout)
        except TimeoutError as exc:
            process.kill()
            process.wait()
            self.process = None
            raise subprocess.TimeoutExpired(str(binary), timeout) from exc
        except (OSError, ValueError):
            if process.poll() is None:
                process.kill()
            process.wait()
            self.process = None
            raise

    def close(self):
        if self.process:
            self.process.stdin.close()
            self.process.wait()
            self.process.stdout.close()
        self.io.shutdown()


def serve(args, *, limit_overrides=None):
    from .calculation_cache import compile_calculation
    from .runtime_limits import file_limits
    from .runtime_dispatch import execute_rust_ir, RustDispatchError

    path = Path(args.file).resolve()
    if args.out or args.result_output or args.trace or getattr(args, "trace_output", None):
        print("resident mode uses JSON lines without trace or output files", file=sys.stderr)
        return 2
    worker = Worker()
    previous = None
    commands = Queue(maxsize=1)

    def read_commands():
        signal = None
        try:
            for line in sys.stdin:
                command = line.strip()
                if command == "quit":
                    break
                if command == "cancel":
                    if signal is not None:
                        signal.set()
                        worker.cancel(signal)
                    continue
                signal = Event() if command == "run" else None
                commands.put((line, signal))
        finally:
            commands.put(None)

    reader = Thread(target=read_commands, daemon=True)
    reader.start()
    try:
        for line, signal in iter(commands.get, None):
            if line.strip() == "reset":
                worker.close()
                worker = Worker()
                previous = None
                print(json.dumps({"ok": True, "reset": True}), flush=True)
                continue
            try:
                if line.strip() != "run":
                    raise ValueError("expected run, cancel, reset or quit")
                source = path.read_text(encoding="utf-8")
                if previous and previous[0] != source:
                    worker.close()
                    worker = Worker()
                    previous = None
                ir, hit = compile_calculation(source, args.compiler_mode, previous)
                previous = source, args.compiler_mode, ir
                worker.run_signal = signal
                result = execute_rust_ir(
                    ir, path.parent, args.allow_read, args.allow_write, worker=worker,
                    **file_limits(path, limit_overrides),
                    **({"report_limits": True} if getattr(args, "show_limits", False) else {}),
                )
                response = dict(ok=True, runtime_result=result, ir_cache=hit)
            except RustDispatchError as error:
                response = dict(ok=False, diagnostics=[error.to_diagnostic()])
            except (ValueError, OSError, SyntaxError) as error:
                response = dict(ok=False, diagnostics=[dict(message=str(error))])
            print(json.dumps(response, separators=(",", ":")), flush=True)
    finally:
        worker.close()
    return 0
