#!/usr/bin/env python3
"""Actual combined route-config listener/CLI and TUI draft PTY smoke.

Run after merging the config/admin and terminal lanes. Accepts a built rr path.
Requires a loopback-only namespace; uses only synthetic private state and keys.
"""
import hashlib
import json
import os
import pathlib
import pty
import select
import socket
import subprocess
import sys
import tempfile
import termios
import time
import urllib.error
import urllib.request

KEY = "fixture-terminal-preview-" + "a" * 40


def main():
    assert len(sys.argv) == 2
    assert sorted(name for _, name in socket.if_nameindex()) == ["lo"], "require loopback-only namespace"
    rr = str(pathlib.Path(sys.argv[1]).resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="rr-draft-smoke-") as td, socket.socket() as upstream:
        root = pathlib.Path(td)
        env = {"HOME": td, "PATH": "/usr/bin", "RR_CLIENT_KEY": KEY, "TERM": "xterm", "COLUMNS": "100", "LINES": "22"}
        upstream.bind(("127.0.0.1", 0))
        upstream.listen()
        with socket.socket() as port_socket:
            port_socket.bind(("127.0.0.1", 0))
            port = port_socket.getsockname()[1]
        file = root / "routes.json"
        patch = root / "patch.json"
        state = root / "ledger"
        manifest = {
            "port": port, "state": str(state),
            "accounts": [
                {"id": a, "api": "local", "base_url": f"http://127.0.0.1:{upstream.getsockname()[1]}/v1", "daily": 9, "rpm": 9}
                for a in ("a", "b")
            ],
            "routes": [{"id": "fixture", "access": "local", "strategy": "balanced", "targets": [
                {"account": "a", "model": "m1", "priority": 0, "max_tokens": 512},
                {"account": "b", "model": "m2", "priority": 0, "max_tokens": 512}
            ]}]
        }

        def private_json(path, value):
            path.write_text(json.dumps(value))
            path.chmod(0o600)

        def run(*args, key=KEY, success=True):
            result = subprocess.run([rr, *args], env={**env, "RR_CLIENT_KEY": key}, capture_output=True, timeout=8)
            assert (result.returncode == 0) is success, result
            assert KEY.encode() not in result.stdout + result.stderr
            assert b"\x1b" not in result.stdout + result.stderr
            if not success:
                assert not result.stdout
            return result

        private_json(file, manifest)
        run("routes", "init", str(file))
        bytes_before, ledger_before = file.read_bytes(), state.read_bytes()
        gateway = subprocess.Popen([rr, "routes", "serve", str(file)], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        base = f"http://127.0.0.1:{port}"
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

        def api(path, value=None, key=KEY):
            headers = {"Authorization": "Bearer " + key, "Content-Type": "application/json"}
            req = urllib.request.Request(base + path, headers=headers, data=None if value is None else json.dumps(value).encode(), method="GET" if value is None else "PATCH")
            with opener.open(req, timeout=2) as response:
                return json.load(response)

        master = slave = None
        proc = None
        try:
            for _ in range(80):
                try:
                    config = api("/v1/routes/config")
                    break
                except OSError:
                    time.sleep(0.05)
            else:
                raise AssertionError("combined route config listener unavailable")
            assert config["revision"] == hashlib.sha256(bytes_before).hexdigest()
            assert "priority" in config["strategies"] and "round-robin" in config["strategies"]
            value = {"revision": config["revision"], "route": {
                "id": "fixture", "strategy": "round-robin", "targets": [
                    {"account": "b", "model": "m2", "priority": 0},
                    {"account": "a", "model": "m1", "priority": 9}
                ]}}
            private_json(patch, value)
            output = run("routes", "draft", str(file), str(patch), "--live", "--json")
            result = json.loads(output.stdout)
            assert result["valid"] and not result["applied"] and result["changed"]
            assert result["before"]["strategy"] == "balanced" and result["after"]["strategy"] == "round-robin"
            assert result["selection"]["selected"] == {"account": "b", "model": "m2"}
            assert b"selected: b -> m2" in run("routes", "draft", str(file), str(patch), "--live").stdout
            wrong = "wrong-fixture-client-" + "z" * 40
            run("routes", "draft", str(file), str(patch), "--live", key=wrong, success=False)
            stale = {**value, "revision": "0" * 64}
            private_json(root / "stale.json", stale)
            assert b"stale_revision" in run("routes", "draft", str(file), str(root / "stale.json"), "--live", success=False).stderr
            try:
                api("/v1/routes/config/preview", stale)
                raise AssertionError("stale preview should be refused by actual server")
            except urllib.error.HTTPError as e:
                assert e.code == 409
            invalid = json.loads(json.dumps(value))
            invalid["route"]["targets"][0]["password"] = "synthetic-prohibited-field"
            private_json(root / "bad.json", invalid)
            run("routes", "draft", str(file), str(root / "bad.json"), "--live", success=False)
            assert file.read_bytes() == bytes_before and state.read_bytes() == ledger_before

            master, slave = pty.openpty()
            initial_mode = termios.tcgetattr(slave)
            proc = subprocess.Popen([rr, "routes", "tui", str(file), "--live"], env=env, stdin=slave, stdout=slave, stderr=slave)

            def wait_prompt(prompt):
                end = time.monotonic() + 6
                b = b""
                while time.monotonic() < end:
                    if select.select([master], [], [], 0.1)[0]:
                        b += os.read(master, 65536)
                        if b.endswith(prompt):
                            assert KEY.encode() not in b
                            return b
                raise AssertionError(repr(b[-1200:]))

            def send(command, prompt=b"draft> "):
                os.write(master, command.encode() + b"\n")
                return wait_prompt(prompt)

            assert b"LIVE listener" in wait_prompt(b"> ")
            editor = send("d fixture")
            assert b"Live route draft" in editor and b"DRAFT (balanced)" in editor
            assert b"DRAFT (round-robin)" in send("s round-robin")
            assert b"priority 9" in send("p 1 9")
            assert b"1. b -> m2" in send("m 2 1")
            assert b"Draft unchanged" in send("p 2 65536")
            preview = send("v")
            assert b"VALID | applied=false | changed=true" in preview and b"selected: b -> m2" in preview
            assert b"Patch JSON" in send("j")
            assert b"Live route" not in send("q", b"> ")
            os.write(master, b"q\n")
            assert proc.wait(timeout=6) == 0
            assert termios.tcgetattr(slave) == initial_mode
            assert file.read_bytes() == bytes_before and state.read_bytes() == ledger_before
            assert api("/v1/routes/config")["revision"] == config["revision"]
            upstream.settimeout(.1)
            try:
                upstream.accept()
                raise AssertionError("terminal draft contacted a provider")
            except TimeoutError:
                pass
            print("PASS: real integrated CLI/PTY route draft strategy+order+priority, backend CAS/auth, invalid fields, no manifest/ledger writes or upstream contacts")
        finally:
            if proc and proc.poll() is None:
                proc.kill()
                proc.wait()
            if master is not None:
                os.close(master)
            if slave is not None:
                os.close(slave)
            gateway.terminate()
            try:
                gateway.wait(timeout=4)
            except subprocess.TimeoutExpired:
                gateway.kill()
                gateway.wait()


if __name__ == "__main__":
    main()
