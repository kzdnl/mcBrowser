"""Loopback-only acceptance fixture driven by native_browser::network::tests.

Two real browser processes connect through two mcbrowser-proxy workers, each
with its own bundled Xray. Both see the same synthetic HTTP origin. All Xray
outbounds are either a redirect to this test's listener or a black hole.
"""
import base64
import collections
import hashlib
import http.server
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid

LOOPBACK = "127.0.0.1"
ORIGIN = "mc-route.test"
V6 = "2001:db8::1"
PROXY = Path("target/debug/mcbrowser-proxy").resolve()
XRAY = PROXY.with_name("xray")


def wait_for(predicate, message):
    deadline = time.monotonic() + 300
    while not predicate():
        if time.monotonic() > deadline:
            raise TimeoutError(message())
        time.sleep(0.1)


def port():
    with socket.socket() as test:
        test.bind((LOOPBACK, 0))
        return test.getsockname()[1]


class Site(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        origin = self.headers.get("Host", "")
        self.server.requests[origin, self.path] += 1
        if self.server.requests[origin, self.path] == 1:
            print(f"request: {origin} {self.path}", flush=True)
        if self.path == "/ws":
            key = self.headers["Sec-WebSocket-Key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
            self.protocol_version = "HTTP/1.1"
            self.send_response(101)
            self.send_header("Upgrade", "websocket")
            self.send_header("Connection", "Upgrade")
            self.send_header("Sec-WebSocket-Accept", base64.b64encode(hashlib.sha1(key.encode()).digest()).decode())
            self.end_headers()
            self.wfile.write(b"\x81\x02ok")
            # Finish with a normal close frame. Closing the TCP stream as soon
            # as the message is written can make Firefox discard the frame.
            self.wfile.write(b"\x88\x02\x03\xe8")
            self.connection.settimeout(15)
            try:
                self.connection.recv(64)
            except OSError:
                pass
            return
        body = b"ok"
        if self.path in ["/firefox", "/chromium"]:
            body = f"""<script>
            const ping = path => fetch(path, {{cache:'no-store'}}).catch(() => {{}});
            setInterval(() => fetch('/tick', {{cache:'no-store'}}).catch(() => parent.postMessage('blocked', '*')), 500);
            fetch('/download').then(r=>r.text()).then(t=>{{if(t==='ok') ping('/downloaded')}});
            const ws = new WebSocket('ws://' + location.host + '/ws');
            ws.onmessage = event => {{if (event.data==='ok') ping('/ws-ok')}};
            fetch('http://[{V6}]:{self.server.test_port}/ipv6', {{mode:'no-cors'}});
            </script>""".encode()
        elif self.path == "/loopback":
            body = f"""<script>
            window.addEventListener('message', e => {{if (e.data === 'blocked') fetch('/blocked')}});
            if ('RTCPeerConnection' in window) {{
              const rtc = new RTCPeerConnection({{iceServers: [{{urls:'stun:127.0.0.1:{self.server.stun}'}}]}});
              rtc.createDataChannel('probe');
              rtc.createOffer().then(o=>rtc.setLocalDescription(o)).then(()=>fetch('/rtc'));
            }} else fetch('/no-rtc');
            </script><iframe src="http://{ORIGIN}:{self.server.test_port}/{self.server.browser}"></iframe>""".encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        if self.path == "/download":
            self.send_header("Content-Disposition", "attachment; filename=test.txt")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def start_server(stack, test_port, stun):
    site = http.server.ThreadingHTTPServer((LOOPBACK, 0), Site)
    site.requests = collections.Counter()
    site.test_port = test_port
    site.stun = stun
    threading.Thread(target=site.serve_forever, daemon=True).start()
    stack.callback(site.server_close)
    stack.callback(site.shutdown)
    return site


def terminate(child):
    if child.poll() is None:
        child.terminate()
        try:
            child.wait(10)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(10)


def run(stack, root):
    test_port = port()
    env = dict(os.environ, MCBROWSER_DATA_ROOT=str(root), HOME=str(root), TMPDIR=str(root))
    env.pop("MCBROWSER_DATA_DIR", None)
    worker = [str(PROXY), "proxy"]
    profiles = []
    for browser in ["firefox", "chromium"]:
        path = root / browser
        path.mkdir()
        udp = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
        udp.bind((LOOPBACK, 0))
        udp.settimeout(0.2)
        site = start_server(stack, test_port, udp.getsockname()[1])
        local = start_server(stack, test_port, udp.getsockname()[1])
        local.browser = browser
        upstream = port()
        config = {
            "inbounds": [{"listen": LOOPBACK, "port": upstream, "protocol": "socks", "settings": {"auth": "noauth"}}],
            "outbounds": [
                {"tag": "reject", "protocol": "blackhole"},
                {"tag": "test", "protocol": "freedom", "settings": {"redirect": f"127.0.0.1:{site.server_port}"}},
            ],
            "routing": {"rules": [{"type": "field", "network": "tcp", "port": str(test_port), "outboundTag": "test"}]},
        }
        cfg = root / f"{browser}.json"
        cfg.write_text(json.dumps(config))
        xray = subprocess.Popen([XRAY, "run", "-c", cfg], env=env, stdout=subprocess.DEVNULL)
        stack.callback(terminate, xray)
        out = subprocess.check_output(worker + ["start", "--local-protocol", "socks5", "--host", LOOPBACK,
            "--proxy-port", str(upstream), "--type", "socks5", "--profile-id", str(uuid.uuid4())], env=env)
        info = json.loads(out)
        stack.callback(subprocess.run, worker + ["stop", "--id", info["id"]], env=env, stdout=subprocess.DEVNULL)
        proxy = str(info["localPort"])
        args = [os.environ["MCBROWSER_TEST_" + browser.upper()], "--headless"]
        url = f"http://127.0.0.1:{local.server_port}/loopback"
        if browser == "firefox":
            (path / "user.js").write_text(Path(sys.argv[1]).read_text().replace("12345", proxy))
            args.extend(["-new-instance", "-profile", str(path), "-url", url])
        else:
            (path / "Default").mkdir()
            (path / "Default" / "Preferences").write_bytes(Path(sys.argv[2]).read_bytes())
            args.extend(["--no-first-run", "--no-default-browser-check", "--disable-background-networking",
                         "--disable-gpu", "--use-mock-keychain", f"--user-data-dir={path}"])
            args.extend(a.replace("12345", proxy) for a in sys.argv[3:])
            args.append(url)
        instance = subprocess.Popen(args, env=env, stdout=subprocess.DEVNULL)
        print(f"{browser} launched for local route fixture", flush=True)
        stack.callback(terminate, instance)
        profiles.append((browser, site, local, xray, instance, udp))
    host = f"{ORIGIN}:{test_port}"
    for browser, site, local, xray, instance, udp in profiles:
        wait_for(lambda: all(site.requests[host, path] for path in [f"/{browser}", "/downloaded", "/ws-ok", "/tick"])
            and site.requests[f"[{V6}]:{test_port}", "/ipv6"]
            and local.requests[f"127.0.0.1:{local.server_port}", "/no-rtc" if browser == "firefox" else "/rtc"],
            lambda: f"{browser} worker={xray.poll()} browser={instance.poll()} network={site.requests} local={local.requests}")
        assert not any(key[1] == "/loopback" for key in site.requests)
        assert not site.requests[host, "/chromium" if browser == "firefox" else "/firefox"]
        try:
            udp.recvfrom(1024)
        except socket.timeout:
            pass
        else:
            raise AssertionError(f"{browser} sent direct STUN")
        print(f"{browser}: hostname, IPv6, attachment, WebSocket, local origin and WebRTC checked", flush=True)
    stopped_local = profiles[0][2]
    stopped_origin = f"127.0.0.1:{stopped_local.server_port}"
    blocked = stopped_local.requests[stopped_origin, "/blocked"]
    profiles[0][3].kill()
    profiles[0][3].wait(10)
    time.sleep(0.5)
    before = [p[1].requests[host, "/tick"] for p in profiles]
    wait_for(lambda: profiles[1][1].requests[host, "/tick"] >= before[1] + 3, lambda: "sibling route stalled")
    wait_for(lambda: stopped_local.requests[stopped_origin, "/blocked"] > blocked,
             lambda: "browser did not report blocked requests after Xray stopped")
    assert profiles[0][1].requests[host, "/tick"] == before[0]
    assert all(p[4].poll() is None for p in profiles)
    print("Xray stopped on the first route; its sibling is still loading", flush=True)


if __name__ == "__main__":
    from contextlib import ExitStack
    with tempfile.TemporaryDirectory() as work, ExitStack() as stack:
        run(stack, Path(work))
