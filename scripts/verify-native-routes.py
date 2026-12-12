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
import select
from pathlib import Path
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time
import uuid

LOOPBACK = "127.0.0.1"
ORIGIN = "mc-route.test"
H3 = "h3.mc-route.test"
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


class Resolver(socketserver.StreamRequestHandler):
    """Only the fixture's DNS-over-TCP A query has an answer."""

    def handle(self):
        name = b"".join(bytes([len(label)]) + label.encode() for label in ORIGIN.split(".")) + b"\0"
        while size := self.rfile.read(2):
            if len(size) != 2:
                return
            packet = self.rfile.read(int.from_bytes(size, "big"))
            if len(packet) < 17:
                return
            question = packet[12:]
            known = question[:-4] == name
            answer = b""
            if known and question[-4:] == b"\0\1\0\1":
                self.server.answered.set()
                answer = struct.pack("!HHHIH", 0xC00C, 1, 1, 60, 4) + socket.inet_aton(self.server.ip)
            flags = 0x8180 if known else 0x8183  # NOERROR or NXDOMAIN
            header = packet[:2] + struct.pack("!HHHHH", flags, 1, int(bool(answer)), 0, 0)
            reply = header + question + answer
            self.wfile.write(struct.pack("!H", len(reply)) + reply)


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
            if (!window.isSecureContext) throw Error('Expected secure loopback context');
            if ('WebTransport' in window) {{
              for (const [target, probe] of [
                ['127.0.0.1:{self.server.control.getsockname()[1]}', 'loopback'],
                ['{H3}:{self.server.quic.getsockname()[1]}', 'routed'],
              ]) {{
                const wt = new WebTransport('https://' + target + '/h3');
                wt.closed.catch(() => {{}});
                wt.ready.catch(() => fetch('/quic-refused-' + probe));
              }}
            }} else fetch('/no-webtransport');
            if ('RTCPeerConnection' in window) {{
              const rtc = new RTCPeerConnection({{iceServers: [{{urls:'stun:127.0.0.1:{self.server.stun.getsockname()[1]}'}}]}});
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


def serve(stack, server):
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.server_close)
    stack.callback(server.shutdown)


def udp_sink(stack):
    sock = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
    sock.bind((LOOPBACK, 0))
    return sock


def start_server(stack, test_port):
    site = http.server.ThreadingHTTPServer((LOOPBACK, 0), Site)
    site.requests = collections.Counter()
    site.test_port = test_port
    serve(stack, site)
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
        site = start_server(stack, test_port)
        local = start_server(stack, test_port)
        local.browser = browser
        local.stun = udp_sink(stack)
        local.quic = udp_sink(stack)
        local.control = udp_sink(stack)
        dns = socketserver.ThreadingTCPServer((LOOPBACK, 0), Resolver)
        dns.daemon_threads = True
        dns.answered = threading.Event()
        dns.ip = f"127.0.0.{2 + len(profiles)}"
        serve(stack, dns)
        # Bind without listening. Only this profile's Xray knows the actual DNS port.
        alias = stack.enter_context(socket.socket())
        alias.bind((LOOPBACK, 0))
        dns_port = alias.getsockname()[1]
        upstream = port()
        config = {
            "inbounds": [{"listen": LOOPBACK, "port": upstream, "protocol": "socks", "settings": {"auth": "noauth"}}],
            "outbounds": [
                {"tag": "reject", "protocol": "blackhole"},
                {"tag": "resolver", "protocol": "freedom", "settings": {"redirect": f"127.0.0.1:{dns.server_address[1]}"}},
                {"tag": "test", "protocol": "freedom", "settings": {"redirect": f"127.0.0.1:{site.server_port}"}},
            ],
            "routing": {"domainStrategy": "AsIs", "rules": [
                {"type": "field", "network": "tcp", "port": str(dns_port), "ip": [LOOPBACK], "outboundTag": "resolver"},
                {"type": "field", "network": "tcp", "port": str(test_port), "ip": [dns.ip, V6], "outboundTag": "test"},
            ]},
        }
        cfg = root / f"{browser}.json"
        cfg.write_text(json.dumps(config))
        xray = subprocess.Popen([XRAY, "run", "-c", cfg], env=env, stdout=subprocess.DEVNULL)
        stack.callback(terminate, xray)
        out = subprocess.check_output(worker + ["start", "--local-protocol", "socks5", "--host", LOOPBACK,
            "--dns-server", f"tcp://127.0.0.1:{dns_port}",
            "--proxy-port", str(upstream), "--type", "socks5", "--profile-id", str(uuid.uuid4())], env=env)
        info = json.loads(out)
        stack.callback(subprocess.run, worker + ["stop", "--id", info["id"]], env=env, stdout=subprocess.DEVNULL)
        proxy = str(info["localPort"])
        args = [os.environ["MCBROWSER_TEST_" + browser.upper()], "--headless"]
        url = f"http://127.0.0.1:{local.server_port}/loopback"
        # A local resolution attempt for H3 must reach the UDP trap, not
        # fail with NXDOMAIN before a direct packet would become visible.
        if browser == "firefox":
            (path / "user.js").write_text(Path(sys.argv[1]).read_text().replace("12345", proxy) +
                f'user_pref("network.dns.localDomains", "{H3}");\n')
            args.extend(["-new-instance", "-profile", str(path), "-url", url])
        else:
            (path / "Default").mkdir()
            (path / "Default" / "Preferences").write_bytes(Path(sys.argv[2]).read_bytes())
            args.extend(["--no-first-run", "--no-default-browser-check", "--disable-background-networking",
                         "--disable-gpu", "--use-mock-keychain", f"--user-data-dir={path}"])
            rules = f"--host-resolver-rules=MAP {H3} 127.0.0.1, "
            args.extend(a.replace("12345", proxy).replace("--host-resolver-rules=", rules) for a in sys.argv[3:])
            assert any(arg.startswith(rules) for arg in args)
            args.append(url)
        instance = subprocess.Popen(args, env=env, stdout=subprocess.DEVNULL)
        print(f"{browser} launched for local route fixture", flush=True)
        stack.callback(terminate, instance)
        profiles.append((browser, site, local, xray, instance, dns))
    host = f"{ORIGIN}:{test_port}"
    for browser, site, local, xray, instance, dns in profiles:
        wait_for(lambda: all(site.requests[host, path] for path in [f"/{browser}", "/downloaded", "/ws-ok", "/tick"])
            and site.requests[f"[{V6}]:{test_port}", "/ipv6"]
            and local.requests[f"127.0.0.1:{local.server_port}", "/no-rtc" if browser == "firefox" else "/rtc"],
            lambda: f"{browser} worker={xray.poll()} browser={instance.poll()} network={site.requests} local={local.requests}")
        assert dns.answered.is_set(), f"{browser} did not use profile DNS"
        loopback = f"127.0.0.1:{local.server_port}"
        wait_for(lambda: local.requests[loopback, "/no-webtransport"] or
                 all(local.requests[loopback, f"/quic-refused-{probe}"] for probe in ("loopback", "routed")),
                 lambda: f"{browser} WebTransport request did not settle")
        assert not local.requests[loopback, "/no-webtransport"], f"{browser} cannot run the QUIC control"
        # Require a real QUIC Initial on the local exception. An unavailable
        # WebTransport API or an inert probe must not count as a pass.
        local.control.settimeout(1)
        frame = local.control.recv(2048)
        assert len(frame) >= 1200 and frame[0] & 0x80, f"{browser} missing loopback QUIC control"
        readable, _, _ = select.select([local.stun, local.quic], [], [], 0.5)
        assert local.stun not in readable, f"{browser} sent direct STUN"
        assert local.quic not in readable, f"{browser} sent direct QUIC for the routed host"
        assert not any(key[1] == "/loopback" for key in site.requests)
        assert not site.requests[host, "/chromium" if browser == "firefox" else "/firefox"]
        print(f"{browser}: profile DNS via Xray ({dns.ip}), IPv6, attachment, WebSocket, "
              f"loopback QUIC ({len(frame)} bytes), no direct STUN or routed-host QUIC", flush=True)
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
