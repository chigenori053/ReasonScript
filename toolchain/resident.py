"""One trusted CLI file per private host pipe. Never replay a failed request."""
from __future__ import annotations

import json
import os
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


class Worker:
    def __init__(self):
        self.process = None
        self.io = ThreadPoolExecutor(max_workers=1)

    def exchange(self, binary, request, root, timeout):
        if self.process is None:
            self.process = subprocess.Popen([str(binary.resolve()), "--serve"], cwd=root,
                                            stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        process = self.process

        def call():
            process.stdin.write(json.dumps(request).encode() + b"\n")
            process.stdin.flush()
            reply = process.stdout.readline()
            if not reply:
                raise OSError("resident host exited")
            return json.loads(reply)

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


def serve(args):
    from .calculation_cache import compile_calculation
    from .runtime_dispatch import execute_rust_ir, RustDispatchError

    path = Path(args.file).resolve()
    if args.out or args.result_output or args.trace:
        print("resident mode uses JSON lines without trace or output files", file=sys.stderr)
        return 2
    worker = Worker()
    previous = None
    try:
        for line in sys.stdin:
            if line.strip() == "quit":
                break
            if line.strip() == "reset":
                worker.close()
                worker = Worker()
                previous = None
                print(json.dumps({"ok": True, "reset": True}), flush=True)
                continue
            try:
                if line.strip() != "run":
                    raise ValueError("expected run, reset or quit")
                source = path.read_text(encoding="utf-8")
                if previous and previous[0] != source:
                    worker.close()
                    worker = Worker()
                    previous = None
                ir, hit = compile_calculation(source, args.compiler_mode, previous)
                previous = source, args.compiler_mode, ir
                result = execute_rust_ir(ir, path.parent, args.allow_read, args.allow_write, worker=worker)
                response = dict(ok=True, runtime_result=result, ir_cache=hit)
            except RustDispatchError as error:
                response = dict(ok=False, diagnostics=[error.to_diagnostic()])
            except (ValueError, OSError, SyntaxError) as error:
                response = dict(ok=False, diagnostics=[dict(message=str(error))])
            print(json.dumps(response, separators=(",", ":")), flush=True)
    finally:
        worker.close()
    return 0
