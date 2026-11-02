from __future__ import annotations

import fcntl
import hashlib
import json
import os
import pathlib
import select
import selectors
import subprocess
import time
from contextlib import closing

import psutil

ROOT = pathlib.Path(__file__).resolve().parent
SCRATCH = pathlib.Path.home() / ".hermes/cache/scratch"
_ACTIVE_HELPER = None


def install_native_helper(helper):
    global _ACTIVE_HELPER
    _ACTIVE_HELPER = helper


def native_helper():
    return _ACTIVE_HELPER


def start_owned_child(parent_pid, command_fragment, start, timeout=8):
    parent = psutil.Process(parent_pid)
    existing = {child.pid for child in parent.children()}
    deadline = time.monotonic() + timeout
    with closing(select.kqueue()) as queue:
        queue.control(
            [
                select.kevent(
                    parent_pid,
                    filter=select.KQ_FILTER_PROC,
                    flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                    fflags=select.KQ_NOTE_FORK | select.KQ_NOTE_EXIT,
                )
            ],
            0,
            0,
        )
        result = start()
        while True:
            matches = []
            for child in parent.children():
                try:
                    if child.pid not in existing and any(
                        command_fragment in argument for argument in child.cmdline()
                    ):
                        matches.append(child)
                except psutil.NoSuchProcess:
                    continue
            if len(matches) == 1:
                return matches[0], result
            if len(matches) > 1:
                raise RuntimeError(
                    "The action launched multiple matching child processes"
                )
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not queue.control(None, 1, remaining):
                raise TimeoutError(
                    "The action did not launch its expected child process"
                )


def terminate_owned_child(process, timeout=3):
    with closing(select.kqueue()) as queue:
        try:
            queue.control(
                [
                    select.kevent(
                        process.pid,
                        filter=select.KQ_FILTER_PROC,
                        flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                        fflags=select.KQ_NOTE_EXIT,
                    )
                ],
                0,
                0,
            )
            process.terminate()
        except (ProcessLookupError, psutil.NoSuchProcess):
            return
        if not queue.control(None, 1, timeout):
            process.kill()
            if not queue.control(None, 1, timeout):
                raise TimeoutError(
                    "The verifier-owned child did not exit after termination"
                )


class NativeHelperBlocked(RuntimeError):
    def __init__(self, result):
        self.result = result
        messages = "; ".join(item["message"] for item in result.get("blockers", []))
        super().__init__(messages or "Native UI helper preflight is blocked")


class NativeUIHelper:
    def __init__(self, evidence_root, home, timeout=15):
        self.evidence_root = pathlib.Path(evidence_root)
        self.home = pathlib.Path(home)
        self.timeout = timeout
        self.process = None
        self.selector = selectors.DefaultSelector()
        self.output = bytearray()
        self.request_id = 0
        self.transport_failed = False
        self.closed = False
        self.timings = {
            "native_helper_startup_seconds": 0.0,
            "native_helper_process_count": 0,
            "compile_seconds": 0.0,
            "compile_cache_hit": False,
            "toolchain_discovery_seconds": 0.0,
            "actions": {},
            "action_seconds": {},
        }
        self.binary, identity, details = self._resolve_binary()
        self.sdk_path = details["sdk"]
        self.timings["helper_identity"] = identity
        self.timings["toolchain"] = details

    @staticmethod
    def _is_nix_sdk_developer_directory(environment, sdk=None):
        developer_directory = environment.get("DEVELOPER_DIR")
        if not developer_directory:
            return False
        store_directory = pathlib.Path("/nix/store").resolve()
        developer_path = pathlib.Path(developer_directory).resolve()
        if not developer_path.is_relative_to(store_directory):
            return False
        if "-apple-sdk-" not in developer_path.name:
            return False
        return sdk is None or pathlib.Path(sdk).resolve().is_relative_to(
            store_directory
        )

    def _system_toolchain_after_nix_sdk(self, environment):
        compiler_environment = dict(environment)
        compiler_environment.pop("DEVELOPER_DIR", None)
        compiler_environment.pop("SDKROOT", None)
        try:
            selected_developer_directory = self._capture(
                ["/usr/bin/xcode-select", "-p"], compiler_environment
            )
            compiler_environment["DEVELOPER_DIR"] = selected_developer_directory
            sdk = self._capture(
                ["/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-path"],
                compiler_environment,
            )
            compiler = self._capture(
                ["/usr/bin/xcrun", "--find", "swiftc"], compiler_environment
            )
        except RuntimeError as system_discovery_error:
            raise RuntimeError(
                "System-selected Swift compiler and SDK discovery failed after "
                "ignoring the inherited Nix SDK-only developer directory:\n"
                f"{system_discovery_error}"
            ) from system_discovery_error
        return compiler_environment, selected_developer_directory, sdk, compiler

    def _resolve_binary(self):
        started = time.perf_counter()
        environment = dict(os.environ)
        selected_developer_directory = environment.get("DEVELOPER_DIR")
        developer_directory_source = (
            "environment" if selected_developer_directory else "system_selection"
        )
        if self._is_nix_sdk_developer_directory(environment):
            (
                environment,
                selected_developer_directory,
                sdk,
                compiler,
            ) = self._system_toolchain_after_nix_sdk(environment)
            developer_directory_source = "system_selection_after_nix_sdk"
        else:
            if not selected_developer_directory:
                selected_developer_directory = self._capture(
                    ["/usr/bin/xcode-select", "-p"], environment
                )
                environment["DEVELOPER_DIR"] = selected_developer_directory
            sdk = self._capture(
                ["/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-path"], environment
            )
            compiler = self._capture(
                ["/usr/bin/xcrun", "--find", "swiftc"], environment
            )
        environment["SDKROOT"] = sdk
        compiler_invocation = pathlib.Path(compiler)
        compiler_version = self._capture(
            [str(compiler_invocation), "--version"], environment
        )
        sdk_path = pathlib.Path(sdk).resolve(strict=True)
        compiler_executable = compiler_invocation.resolve(strict=True)
        compiler_sha256 = hashlib.sha256(compiler_executable.read_bytes()).hexdigest()
        discovery_seconds = time.perf_counter() - started
        self.timings["toolchain_discovery_seconds"] = discovery_seconds
        source = ROOT / "verify_ui.swift"
        source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
        identity_data = {
            "source_sha256": source_hash,
            "compiler_invocation": str(compiler_invocation),
            "compiler_executable": str(compiler_executable),
            "compiler_sha256": compiler_sha256,
            "compiler_version": compiler_version,
            "developer_dir": selected_developer_directory,
            "developer_directory_source": developer_directory_source,
            "sdk": str(sdk_path),
            "language_mode": "swift-6-strict-concurrency",
            "flags": [
                "-parse-as-library",
                "-O",
                "-swift-version",
                "6",
                "-strict-concurrency=complete",
            ],
            "architecture": os.uname().machine,
        }
        identity = hashlib.sha256(
            json.dumps(identity_data, sort_keys=True).encode()
        ).hexdigest()
        cache = SCRATCH / "pcap-n51.25.1/native-helper" / identity
        cache.mkdir(parents=True, exist_ok=True)
        binary = cache / "verify-ui-helper"
        lock_path = cache / "compile.lock"
        log_path = self.evidence_root / "native-helper-compile.log"
        self.evidence_root.mkdir(parents=True, exist_ok=True)
        compile_seconds = 0.0
        cache_hit = False
        with lock_path.open("a+b") as lock:
            fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
            if binary.is_file() and os.access(binary, os.X_OK):
                cache_hit = True
            else:
                temporary = cache / f"verify-ui-helper.{os.getpid()}.tmp"
                command = [
                    str(compiler_invocation),
                    "-parse-as-library",
                    "-O",
                    "-swift-version",
                    "6",
                    "-strict-concurrency=complete",
                    "-sdk",
                    str(sdk_path),
                    str(source),
                    "-o",
                    str(temporary),
                ]
                compile_started = time.perf_counter()
                result = subprocess.run(
                    command,
                    cwd=ROOT,
                    env=environment,
                    capture_output=True,
                    text=True,
                    timeout=240,
                    check=False,
                )
                compile_seconds = time.perf_counter() - compile_started
                log_path.write_text(
                    json.dumps(
                        {
                            "command": command,
                            "exit_code": result.returncode,
                            "stdout": result.stdout,
                            "stderr": result.stderr,
                            "compile_seconds": compile_seconds,
                        },
                        indent=2,
                        sort_keys=True,
                    )
                    + "\n"
                )
                if result.returncode:
                    temporary.unlink(missing_ok=True)
                    raise RuntimeError(
                        f"Swift 6 native helper compile failed ({result.returncode}); see {log_path}\n"
                        f"{result.stdout.strip()}\n{result.stderr.strip()}"
                    )
                os.replace(temporary, binary)
                binary.chmod(0o700)
        self.timings["compile_seconds"] = compile_seconds
        self.timings["compile_cache_hit"] = cache_hit
        self.timings["toolchain_discovery_seconds"] = discovery_seconds
        details = {
            **identity_data,
            "identity": identity,
            "binary": str(binary),
            "compile_log": str(log_path),
            "cache_hit": cache_hit,
            "compile_seconds": compile_seconds,
            "toolchain_discovery_seconds": discovery_seconds,
        }
        return binary, identity, details

    @staticmethod
    def _capture(command, environment):
        result = subprocess.run(
            command,
            cwd=ROOT,
            env=environment,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        if result.returncode:
            raise RuntimeError(
                f"Native toolchain discovery failed ({result.returncode}): {command!r}\n"
                f"{result.stdout.strip()}\n{result.stderr.strip()}"
            )
        return result.stdout.strip()

    def start(self):
        if self.process is not None:
            return
        started = time.perf_counter()
        environment = {
            "HOME": str(self.home),
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
            "TMPDIR": str(self.evidence_root),
            "LANG": "en_US.UTF-8",
            "SDKROOT": self.sdk_path,
        }
        self.helper_log = (self.evidence_root / "native-helper.log").open("ab")
        self.process = subprocess.Popen(
            [str(self.binary)],
            cwd=self.evidence_root,
            env=environment,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.helper_log,
            bufsize=0,
        )
        if self.process.stdout is None or self.process.stdin is None:
            raise RuntimeError("Native helper pipes were not created")
        os.set_blocking(self.process.stdout.fileno(), False)
        self.selector.register(self.process.stdout, selectors.EVENT_READ)
        self.timings["native_helper_pid"] = self.process.pid
        self.timings["native_helper_process_count"] += 1
        self.timings["native_helper_startup_seconds"] = time.perf_counter() - started

    def request(self, action, **arguments):
        if (
            self.process is None
            or self.closed
            or self.transport_failed
            or self.process.stdin is None
        ):
            raise RuntimeError("Persistent native UI helper is not running")
        self.request_id += 1
        identifier = str(self.request_id)
        request = (
            json.dumps(
                {"id": identifier, "action": action, "arguments": arguments},
                sort_keys=True,
                separators=(",", ":"),
            ).encode()
            + b"\n"
        )
        started = time.perf_counter()
        self.process.stdin.write(request)
        self.process.stdin.flush()
        try:
            response = self._read_response(identifier)
        except Exception:
            self.transport_failed = True
            raise
        elapsed = time.perf_counter() - started
        self.timings["actions"][action] = self.timings["actions"].get(action, 0) + 1
        self.timings["action_seconds"][action] = (
            self.timings["action_seconds"].get(action, 0.0) + elapsed
        )
        if not response.get("ok"):
            detail = response.get("error", {})
            raise RuntimeError(
                f"Native helper {action} failed [{detail.get('code', 'unknown')}]: "
                f"{detail.get('message', 'no detail')}"
            )
        return response["result"]

    def _read_response(self, identifier):
        deadline = time.monotonic() + self.timeout
        while True:
            newline = self.output.find(b"\n")
            if newline >= 0:
                line = bytes(self.output[:newline])
                del self.output[: newline + 1]
                response = json.loads(line)
                if response.get("id") != identifier:
                    raise RuntimeError(
                        f"Native helper reply ID mismatch: expected {identifier}, got {response.get('id')}"
                    )
                return response
            if self.process is not None and self.process.poll() is not None:
                raise RuntimeError(
                    f"Native helper exited {self.process.returncode}; see {self.evidence_root / 'native-helper.log'}"
                )
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise self._response_timeout(identifier)
            ready = self.selector.select(remaining)
            if not ready:
                raise self._response_timeout(identifier)
            for key, _mask in ready:
                chunk = os.read(key.fileobj.fileno(), 65_536)
                if not chunk:
                    raise RuntimeError(
                        "Persistent native helper closed its response stream"
                    )
                if len(self.output) + len(chunk) > 16 * 1024 * 1024:
                    raise RuntimeError(
                        "Native helper response exceeded the 16 MiB bound"
                    )
                self.output.extend(chunk)

    def _response_timeout(self, identifier):
        sample = self.evidence_root / f"native-helper-request-{identifier}.sample.txt"
        if self.process is not None and self.process.poll() is None:
            try:
                subprocess.run(
                    [
                        "/usr/bin/sample",
                        str(self.process.pid),
                        "1",
                        "-file",
                        str(sample),
                    ],
                    capture_output=True,
                    text=True,
                    timeout=5,
                    check=False,
                )
            except (OSError, subprocess.TimeoutExpired):
                pass
        detail = f"; thread sample: {sample}" if sample.is_file() else ""
        return TimeoutError(
            f"Native helper response timed out for request {identifier}{detail}"
        )

    def preflight(self):
        result = self.request("preflight")
        if result.get("status") != "ready":
            raise NativeHelperBlocked(result)
        return result

    def windows(self, pid=None):
        arguments = {} if pid is None else {"pid": int(pid)}
        return self.request("windows", **arguments).get("windows", [])

    def await_window(self, pid, title=None, excluding=(), timeout=8):
        arguments = {
            "pid": int(pid),
            "excluding": [int(identifier) for identifier in excluding],
            "timeout": timeout,
        }
        if title is not None:
            arguments["title"] = title
        return self.request("await_window", **arguments)["window"]

    def close(self):
        if self.closed:
            return
        if self.process is not None and self.process.poll() is None:
            if not self.transport_failed:
                try:
                    self.request("shutdown")
                except (OSError, RuntimeError, TimeoutError):
                    pass
            if self.process.stdin is not None:
                self.process.stdin.close()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.terminate()
                try:
                    self.process.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    self.process.kill()
                    self.process.wait(timeout=2)
        self.closed = True
        self.selector.close()
        if self.process is not None and self.process.stdout is not None:
            self.process.stdout.close()
        if hasattr(self, "helper_log"):
            self.helper_log.close()

    def __enter__(self):
        self.start()
        return self

    def __exit__(self, exception_type, _exception, _traceback):
        self.close()
