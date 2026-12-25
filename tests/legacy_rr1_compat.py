#!/usr/bin/env python3
"""Legacy RR1 compatibility gate for the combined wave-two binary.

Run only in a scrubbed, loopback-only namespace with a verified previous
wave binary bound read-only. A synthetic local mock receives exactly three
POSTs: old settled, old ambiguous, and new round-robin settled. No live
configuration, credential, journal, provider, deployment or source writes.
"""
import json
import os
import pathlib
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

KEY = "legacy-fixture-client-" + "l" * 40
POSTS = []


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        POSTS.append(data["model"])
        if data["messages"][0]["content"] == "ambiguous-fixture":
            self.send_response(503)
            self.end_headers()
            self.wfile.write(b"synthetic ambiguous result")
            return
        body = json.dumps({"model": data["model"], "choices": [
            {"message": {"role": "assistant", "content": "fixture"}, "finish_reason": "stop"}
        ], "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def main():
    assert len(sys.argv) == 3, "pass candidate and verified wave-one rr"
    assert sorted(name for _, name in socket.if_nameindex()) == ["lo"], "loopback-only namespace required"
    new, old = [str(pathlib.Path(a).resolve(strict=True)) for a in sys.argv[1:]]
    assert new != old
    with tempfile.TemporaryDirectory(prefix="rr-legacy-gate-") as d:
        root = pathlib.Path(d)
        state = root / "state"
        legacy = root / "legacy.json"
        rotate = root / "rotate.json"
        patch = root / "patch.json"
        env = {"PATH": "/usr/bin", "HOME": d, "RR_CLIENT_KEY": KEY}
        mock = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
        thread = threading.Thread(target=mock.serve_forever, daemon=True)
        thread.start()
        proc = None
        try:
            with socket.socket() as s:
                s.bind(("127.0.0.1", 0))
                port = s.getsockname()[1]
            url = f"http://127.0.0.1:{mock.server_address[1]}/v1"
            base = f"http://127.0.0.1:{port}"
            manifest = {"port": port, "state": str(state), "accounts": [
                {"id": a, "api": "local", "base_url": url, "daily": 4, "rpm": 4} for a in ("a", "b", "c")
            ], "routes": [{"id": "alias", "access": "local", "strategy": "balanced", "targets": [
                {"account": "a", "model": "m-a", "max_tokens": 512},
                {"account": "b", "model": "m-b", "max_tokens": 512},
                {"account": "c", "model": "m-c", "max_tokens": 512}
            ]}]}

            def save(path, value):
                path.write_text(json.dumps(value))
                path.chmod(0o600)

            def run(binary, *args, success=True, timeout=8):
                p = subprocess.run([binary, *args], env=env, capture_output=True, timeout=timeout)
                assert (p.returncode == 0) is success, p
                assert KEY.encode() not in p.stdout + p.stderr
                return p

            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

            def api(path, data=None, method=None):
                req = urllib.request.Request(base + path, data=None if data is None else json.dumps(data).encode(),
                    headers={"Authorization": "Bearer " + KEY, "Content-Type": "application/json"}, method=method)
                with opener.open(req, timeout=3) as response:
                    return json.load(response)

            def start(binary, file):
                nonlocal proc
                proc = subprocess.Popen([binary, "routes", "serve", str(file)], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
                for _ in range(80):
                    try:
                        return api("/v1/routes")
                    except OSError:
                        time.sleep(.05)
                raise AssertionError("fixture listener unavailable")

            def stop():
                nonlocal proc
                proc.terminate()
                proc.wait(timeout=4)
                proc = None

            def ask(prompt):
                return api("/v1/chat/completions", {"model": "alias", "max_tokens": 12, "messages": [{"role": "user", "content": prompt}]})

            def candidates(view):
                return {c["account"]: c for c in view["routes"][0]["candidates"]}

            # A real verified old binary creates and then consumes legacy RR1.
            save(legacy, manifest)
            source = legacy.read_bytes()
            run(old, "routes", "init", str(legacy))
            pristine = state.read_bytes()
            assert json.loads(pristine[69:]) == {"sequence": 0, "updated": 0, "accounts": {}}
            for binary in (old, new):
                assert json.loads(run(binary, "routes", "status", str(legacy)).stdout)["sequence"] == 0
                assert state.read_bytes() == pristine
            assert not POSTS
            start(old, legacy)
            assert ask("settled-fixture")["rr"]["account"] == "a"
            try:
                ask("ambiguous-fixture")
                raise AssertionError("legacy ambiguous fixture should be refused pending")
            except urllib.error.HTTPError as e:
                assert e.code == 502 and e.headers["x-rr-stage"] == "pending"
            old_live = api("/v1/routes")
            assert old_live["sequence"] == 2
            c = candidates(old_live)
            assert c["a"]["daily_left"] == 3 and c["a"]["completed"] == 1
            assert c["b"]["daily_left"] == 3 and c["b"]["pending"] == 2
            assert c["b"]["pending_state"] == "review"
            assert POSTS == ["m-a", "m-b"]
            stop()
            nonempty = state.read_bytes()
            assert "round_robin" not in json.loads(nonempty[69:])

            # Both readers retain nonempty settled/pending legacy RR1 and
            # counters. Stage a create-only candidate from the exact old file.
            for binary in (old, new):
                v = json.loads(run(binary, "routes", "status", str(legacy)).stdout)
                assert v["sequence"] == 2 and candidates(v)["b"]["pending_state"] == "pending_unknown"
                assert candidates(v)["a"]["daily_left"] == 3 and candidates(v)["b"]["daily_left"] == 3
                assert state.read_bytes() == nonempty
            projection = json.loads(run(new, "routes", "config", str(legacy)).stdout)
            save(patch, {"revision": projection["revision"], "route": {
                "id": "alias", "strategy": "round-robin", "targets": projection["routes"][0]["targets"]}})
            staged = json.loads(run(new, "routes", "stage", str(legacy), str(patch), str(rotate)).stdout)
            assert staged["staged"] and not staged["applied"]
            assert legacy.read_bytes() == source and state.read_bytes() == nonempty
            candidate_bytes = rotate.read_bytes()
            view = start(new, rotate)
            assert view["sequence"] == 2 and view["routes"][0]["round_robin"] == {}
            assert candidates(view)["b"]["pending_state"] == "review"
            assert candidates(view)["a"]["daily_left"] == 3 and candidates(view)["b"]["daily_left"] == 3
            live_config = api("/v1/routes/config")
            live_preview = api("/v1/routes/config/preview", {"revision": live_config["revision"], "route": {
                "id": "alias", "strategy": "round-robin", "targets": live_config["routes"][0]["targets"]}}, method="PATCH")
            assert live_preview["valid"] and not live_preview["applied"] and not live_preview["changed"]
            assert live_preview["selection"]["selected"]["account"] == "a"
            assert any(x["account"] == "b" and x["blocked"] == "review" for x in live_preview["selection"]["candidates"])
            assert legacy.read_bytes() == source and rotate.read_bytes() == candidate_bytes and state.read_bytes() == nonempty
            assert POSTS == ["m-a", "m-b"]

            # First new durable cursor consumes only the new debit; the old
            # pending account is skipped in next rotation and remains blocked.
            assert ask("first-new-rotation")["rr"]["account"] == "a"
            assert POSTS == ["m-a", "m-b", "m-a"]
            view = api("/v1/routes")
            assert view["sequence"] == 3
            assert view["routes"][0]["round_robin"]["0"] == {"account": "a", "model": "m-a", "attempt": 3}
            assert view["routes"][0]["selected"]["account"] == "c"
            assert candidates(view)["a"]["daily_left"] == 2 and candidates(view)["a"]["completed"] == 2
            assert candidates(view)["b"]["daily_left"] == 3 and candidates(view)["b"]["pending"] == 2
            post_rotation = state.read_bytes()
            stop()

            # Old reader receives a supported balanced manifest, so rejection
            # proves the cursor field itself fails closed, not new strategy.
            run(old, "routes", "status", str(legacy), success=False)
            run(old, "routes", "serve", str(legacy), success=False, timeout=4)
            assert POSTS == ["m-a", "m-b", "m-a"]
            assert state.read_bytes() == post_rotation
            resumed = json.loads(run(new, "routes", "status", str(rotate)).stdout)
            assert resumed["sequence"] == 3
            assert resumed["routes"][0]["selected"]["account"] == "c"
            assert resumed["routes"][0]["round_robin"]["0"]["attempt"] == 3
            assert candidates(resumed)["b"]["pending"] == 2 and candidates(resumed)["b"]["pending_state"] == "pending_unknown"
            assert state.read_bytes() == post_rotation
            assert legacy.read_bytes() == source and rotate.read_bytes() == candidate_bytes
            print("PASS: actual old settled+pending RR1 survives source CAS/stage/preview and upgrade, new cursor advances one debit, old reader/listener fail closed, unresolved debt and all bytes preserved")
        finally:
            if proc:
                proc.terminate()
                try:
                    proc.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
            mock.shutdown()
            mock.server_close()


if __name__ == "__main__":
    main()
