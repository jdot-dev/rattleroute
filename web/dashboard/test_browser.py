#!/usr/bin/env python3
"""Optional real-browser regression against a disposable named-route listener.

Requires a built rr, Python Playwright and installed Chromium. No live state,
real credentials, model service or public network is used.
"""
import argparse
import json
import os
import pathlib
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse

from playwright.sync_api import sync_playwright

KEY = "fixture-browser-" + "b" * 40
POSTS = []

class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        POSTS.append(json.loads(self.rfile.read(length)))
        # An explicit mock upstream 503 is ambiguous and leaves a reservation pending.
        self.send_response(503)
        self.end_headers()
        self.wfile.write(b"fictional private diagnostic")

def port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]

def wait_listener(base):
    for _ in range(100):
        try:
            with urllib.request.urlopen(base + "/dashboard", timeout=.2) as r:
                assert r.status == 200
                return
        except OSError:
            time.sleep(.05)
    raise AssertionError("fixture listener failed to start")

def get_status(base):
    request = urllib.request.Request(base + "/v1/routes", headers={"Authorization": "Bearer " + KEY})
    with urllib.request.urlopen(request, timeout=2) as response:
        return json.load(response)

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("rr", type=pathlib.Path)
    parser.add_argument("--require-explain", action="store_true")
    parser.add_argument("--screenshot-dir", type=pathlib.Path, help="optional output directory for synthetic fixture screenshots")
    args = parser.parse_args()
    if args.screenshot_dir:
        args.screenshot_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    rr = str(args.rr.resolve(strict=True))
    chrome = shutil.which("chromium")
    if chrome is None:
        raise SystemExit("installed Chromium required")
    with tempfile.TemporaryDirectory(prefix="rr-web-browser-") as td:
        home = pathlib.Path(td)
        home.chmod(0o700)
        fixture = ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
        worker = threading.Thread(target=fixture.serve_forever, daemon=True)
        worker.start()
        gateway_port = port()
        base = f"http://127.0.0.1:{gateway_port}"
        url = f"http://127.0.0.1:{fixture.server_address[1]}/v1"
        manifest = {
            "port": gateway_port, "state": str(home / "state"),
            "accounts": [
                {"id":"workstation","api":"local","base_url":url,"daily":6,"rpm":6},
                {"id":"fallback","api":"local","base_url":f"http://127.0.0.1:{port()}/v1","daily":3,"rpm":3,"key_env":"RR_KEY_FIXTURE_UNSET"}
            ],
            "routes": [
                {"id":"private","access":"local","targets":[{"account":"workstation","model":"fixture-model","max_tokens":96,"stream":True,"tools":True}]},
                {"id":"shared","access":"local","targets":[{"account":"workstation","model":"other-model","max_tokens":32}]},
                {"id":"unavailable","access":"local","targets":[{"account":"fallback","model":"offline-model","max_tokens":96}]}
            ]
        }
        path = home / "routes.json"
        path.write_text(json.dumps(manifest));path.chmod(0o600)
        env = {"PATH":os.environ.get("PATH","/usr/bin"),"HOME":td,"RR_CLIENT_KEY":KEY}
        subprocess.run([rr,"routes","init",str(path)],env=env,check=True,capture_output=True,timeout=8)
        proc=subprocess.Popen([rr,"routes","serve",str(path)],env=env,stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            wait_listener(base)
            with sync_playwright() as playwright:
                browser=playwright.chromium.launch(executable_path=chrome,headless=True,args=["--disable-background-networking","--disable-component-update","--no-sandbox"])
                context=browser.new_context(viewport={"width":1280,"height":850},service_workers="block")
                requests=[];foreign=[];errors=[]
                def route(req):
                    parsed=urlparse(req.request.url)
                    if parsed.scheme!="http" or parsed.netloc!=f"127.0.0.1:{gateway_port}":
                        foreign.append(req.request.url);req.abort()
                    else:
                        requests.append((req.request.method,parsed.path));req.continue_()
                context.route("**/*",route)
                page=context.new_page()
                page.on("pageerror",lambda e: errors.append(str(e)))
                page.goto(base+"/dashboard")
                assert page.locator("#auth-panel").is_visible() and page.locator("#data-panel").is_hidden()
                assert not any(path.startswith("/v1/") for _,path in requests)
                page.locator("#client-key").fill("invalid-fixture-key")
                page.get_by_role("button",name="Connect",exact=True).click()
                page.locator("#auth-error").get_by_text("The listener refused this key.",exact=False).wait_for()
                page.locator("#client-key").fill(KEY)
                page.get_by_role("button",name="Connect",exact=True).click()
                page.get_by_text("Connected · read only",exact=True).wait_for()
                assert page.locator(".metric .value").all_text_contents()==["3","2","2","0"]
                assert page.locator("#client-key").input_value()==""
                assert KEY not in page.content()
                assert page.evaluate("Object.keys(localStorage).length+Object.keys(sessionStorage).length")==0
                assert not context.cookies()
                if args.screenshot_dir:
                    page.screenshot(path=str(args.screenshot_dir/"web-overview-1280.png"), full_page=True)
                page.get_by_role("button",name="Providers & accounts").click()
                assert page.locator("#content tbody tr").count()==2
                page.locator("#search").fill("fallback")
                assert page.locator("#content tbody tr").count()==1
                page.get_by_role("button",name="Models",exact=True).click()
                assert page.get_by_text("fixture-model",exact=True).is_visible()
                page.get_by_role("button",name="Combos & routing").click()
                page.locator(".route-card").filter(has_text="private").click()
                assert page.get_by_text("private · target order",exact=True).is_visible()
                page.get_by_role("button",name="Preview eligibility").click()
                if args.require_explain:
                    page.get_by_text("No eligible target for these requirements.",exact=True).wait_for()
                    page.locator('input[type="number"]').first.fill("64")
                    page.get_by_role("button",name="Preview eligibility").click()
                    page.get_by_text("Would select workstation · fixture-model",exact=True).wait_for()
                    if args.screenshot_dir:
                        page.screenshot(path=str(args.screenshot_dir/"web-route-preview-1280.png"), full_page=True)
                else:
                    page.get_by_text("metadata-only explain endpoint is not installed",exact=False).wait_for()
                # All dashboard operations so far are metadata reads, including the optional explain.
                assert not POSTS and get_status(base)["sequence"]==0
                request=urllib.request.Request(base+"/v1/chat/completions",
                    data=json.dumps({"model":"private","messages":[{"role":"user","content":"synthetic fixture"}],"max_tokens":12}).encode(),
                    headers={"Authorization":"Bearer "+KEY,"Content-Type":"application/json"})
                try:
                    urllib.request.urlopen(request,timeout=4)
                    raise AssertionError("expected ambiguous mock failure")
                except urllib.error.HTTPError as e:
                    assert e.code==502
                assert len(POSTS)==1 and get_status(base)["sequence"]==1
                page.get_by_role("button",name="Refresh",exact=True).click()
                page.get_by_text("Connected · read only",exact=True).wait_for()
                page.get_by_role("button",name="Usage & review").click()
                assert page.get_by_text("Review required",exact=True).is_visible()
                assert page.locator(".metric .value").all_text_contents()[0]=="1"
                assert "fictional private diagnostic" not in page.content()
                page.set_viewport_size({"width":360,"height":780})
                assert page.evaluate("document.documentElement.scrollWidth<=innerWidth+1")
                if args.screenshot_dir:
                    page.screenshot(path=str(args.screenshot_dir/"web-review-360.png"), full_page=True)
                page.get_by_role("button",name="Lock",exact=True).click()
                assert page.locator("#data-panel").is_hidden() and page.locator("#client-key").input_value()==""
                assert page.locator("#content").inner_text()==""
                assert not foreign and not errors, (foreign,errors)
                assert all(method=="GET" or path=="/v1/routes/explain" for method,path in requests)
                assert len(POSTS)==1
                context.close();browser.close()
            print("PASS: real Chromium, locked/authorized flows, shared-account counts, filters, routes, planner, pending review, mobile layout, zero UI dispatch/debit, no credential storage or foreign requests")
        finally:
            proc.terminate()
            try: proc.wait(timeout=5)
            except subprocess.TimeoutExpired: proc.kill();proc.wait()
            fixture.shutdown();fixture.server_close()

if __name__ == "__main__":
    main()
