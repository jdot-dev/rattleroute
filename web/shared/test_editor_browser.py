#!/usr/bin/env python3
"""Wave2 editor acceptance against a combined real rr, never a live router.

Run only when the stream/game operator permits Chromium. Use isolated loopback
network, nice +15, existing binary and installed Chromium; no GPU.
"""
import argparse
import hashlib
import json
import os
import pathlib
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
from http.server import ThreadingHTTPServer
from urllib.parse import urlparse

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / "dashboard"))
from test_browser import Fixture, POSTS, port, wait_listener, get_status, KEY
from playwright.sync_api import sync_playwright

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def exercise(page, base, mobile, traffic):
    page.set_viewport_size({"width":360 if mobile else 1280,"height":780 if mobile else 850})
    page.goto(base + ("/app/" if mobile else "/dashboard"))
    page.locator("#key" if mobile else "#client-key").fill(KEY)
    page.get_by_role("button",name="Connect",exact=True).click()
    if mobile:
        page.get_by_text("Connected",exact=True).wait_for()
        page.get_by_role("button",name="Routes",exact=True).click()
    else:
        page.get_by_text("Connected · read only",exact=True).wait_for()
        page.get_by_role("button",name="Combos & routing").click()
    editor=page.locator(".rr-editor").first
    if not mobile:
        # Old listeners have no editor API: explicit refusal, not a fake draft.
        path=base+"/v1/routes/config"
        def unavailable(route):
            route.fulfill(status=404,content_type="application/json",body="{}")
        page.route(path,unavailable)
        editor.get_by_role("button",name="Edit route draft").click()
        editor.get_by_text("Route-draft API unavailable on this listener.",exact=True).wait_for()
        assert editor.locator(".rr-editor-body").is_hidden()
        page.unroute(path,unavailable)
    editor.get_by_role("button",name="Edit route draft").click()
    editor.get_by_text("Configuration loaded.",exact=False).wait_for()
    strategies=editor.get_by_label("Routing strategy")
    offered=strategies.locator("option").all_text_contents()
    assert "round-robin" in offered and "priority" in offered
    strategies.select_option("round-robin")
    editor.get_by_role("button",name="Move up beta / model-b").click()
    priority=editor.get_by_label("Priority for beta / model-b")
    before=len([x for x in traffic if x[0]=="PATCH"])
    priority.fill("65536")
    assert editor.get_by_role("button",name="Validate & preview").is_disabled()
    assert len([x for x in traffic if x[0]=="PATCH"])==before
    priority.fill("0")
    editor.get_by_role("button",name="Validate & preview").click()
    editor.get_by_text("Server validated this exact draft. Not applied.",exact=True).wait_for()
    editor.get_by_text("Draft diff · server-validated",exact=True).wait_for()
    editor.get_by_text("Would select beta / model-b",exact=True).wait_for()
    assert "Strategy: balanced → round-robin" in editor.inner_text()
    assert editor.get_by_role("button",name="Save",exact=True).count()==0
    assert editor.get_by_role("button",name="Apply",exact=True).count()==0
    # Force a stale revision in a disposable browser request against the real
    # preview endpoint, not the operator manifest or running config.
    path=base+"/v1/routes/config/preview"
    def stale(route):
        body=json.loads(route.request.post_data)
        body["revision"]="f"*64 if body["revision"]!="f"*64 else "e"*64
        route.continue_(post_data=json.dumps(body))
    page.route(path,stale)
    editor.get_by_role("button",name="Validate & preview").click()
    editor.get_by_text("Stale revision.",exact=False).wait_for()
    assert editor.get_by_role("button",name="Validate & preview").is_disabled()
    page.unroute(path,stale)
    editor.get_by_role("button",name="Reload config · discard draft").click()
    editor.get_by_text("Configuration loaded.",exact=False).wait_for()
    assert editor.get_by_label("Routing strategy").input_value()=="balanced"
    assert editor.get_by_label("Priority for beta / model-b").input_value()=="5"
    assert page.evaluate("document.documentElement.scrollWidth<=innerWidth+1")
    assert KEY not in page.content()
    assert page.evaluate("Object.keys(localStorage).length+Object.keys(sessionStorage).length")==0
    page.get_by_role("button",name="Lock",exact=True).click()
    assert page.locator(".rr-editor").count()==0
    assert page.locator("#key" if mobile else "#client-key").input_value()==""
    # A page reload starts locked and cannot resurrect the draft.
    page.reload()
    assert page.locator(".rr-editor").count()==0
    assert page.locator("#login" if mobile else "#auth-panel").is_visible()

def main():
    assert sorted(name for _, name in socket.if_nameindex()) == ["lo"], "require loopback-only namespace"
    parser=argparse.ArgumentParser()
    parser.add_argument("rr",type=pathlib.Path);args=parser.parse_args()
    rr=str(args.rr.resolve(strict=True));chrome=shutil.which("chromium")
    if not chrome:raise SystemExit("installed Chromium required")
    with tempfile.TemporaryDirectory(prefix="rr-editors-browser-") as tmp:
        home=pathlib.Path(tmp);home.chmod(0o700)
        mock=ThreadingHTTPServer(("127.0.0.1",0),Fixture)
        threading.Thread(target=mock.serve_forever,daemon=True).start()
        gateway_port=port();base=f"http://127.0.0.1:{gateway_port}"
        url=f"http://127.0.0.1:{mock.server_address[1]}/v1"
        state=home/"state";manifest=home/"routes.json"
        manifest.write_text(json.dumps({"port":gateway_port,"state":str(state),"accounts":[
            {"id":"alpha","api":"local","base_url":url,"daily":5,"rpm":5},
            {"id":"beta","api":"local","base_url":f"http://127.0.0.1:{port()}/v1","daily":5,"rpm":5}],
            "routes":[{"id":"demo","access":"local","strategy":"balanced","max_attempts":2,
             "targets":[{"account":"alpha","model":"model-a","priority":2,"max_tokens":512},{"account":"beta","model":"model-b","priority":5,"max_tokens":512}]}]}))
        manifest.chmod(0o600)
        env={"PATH":os.environ.get("PATH","/usr/bin"),"HOME":tmp,"RR_CLIENT_KEY":KEY}
        subprocess.run([rr,"routes","init",str(manifest)],env=env,check=True,capture_output=True,timeout=8)
        proc=subprocess.Popen([rr,"routes","serve",str(manifest)],env=env,stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            wait_listener(base)
            immutable=(sha(manifest),sha(state))
            with sync_playwright() as playwright:
                browser=playwright.chromium.launch(executable_path=chrome,headless=True,args=["--disable-gpu","--disable-background-networking","--disable-component-update","--no-sandbox"])
                context=browser.new_context(service_workers="block")
                traffic=[];foreign=[];errors=[]
                def intercept(route):
                    parsed=urlparse(route.request.url)
                    if parsed.scheme!="http" or parsed.netloc!=f"127.0.0.1:{gateway_port}":
                        foreign.append(route.request.url);route.abort()
                    else:
                        traffic.append((route.request.method,parsed.path));route.continue_()
                context.route("**/*",intercept)
                page=context.new_page();page.on("pageerror",lambda e:errors.append(str(e)))
                for mobile in [False,True]:
                    exercise(page,base,mobile,traffic)
                    assert (sha(manifest),sha(state))==immutable
                    assert not POSTS and get_status(base)["sequence"]==0
                assert not foreign and not errors,(foreign,errors)
                assert not context.cookies()
                assert all(method=="GET" or (method=="PATCH" and path=="/v1/routes/config/preview") for method,path in traffic)
                context.close();browser.close()
            print("PASS: desktop + 360px PWA route draft, actual preview and stale revision, unchanged manifest/state, zero provider POST/debit, no saved credentials")
        finally:
            proc.terminate()
            try:proc.wait(timeout=5)
            except subprocess.TimeoutExpired:proc.kill();proc.wait()
            mock.shutdown();mock.server_close()

if __name__=="__main__":
    main()
