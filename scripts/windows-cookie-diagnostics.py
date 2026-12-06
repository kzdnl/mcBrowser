import http.server
import json
import os
from pathlib import Path
import queue
import runpy
import subprocess
import tempfile
import threading
import time
import zipfile


verifier = runpy.run_path("scripts/verify-installer.py")
results = queue.Queue()


class Fixture(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        parts = self.path.strip("/").split("/")
        if len(parts) != 2 or parts[1] not in self.server.stages:
            self.send_response(204)
            self.end_headers()
            return
        marker, stage = parts
        incoming = self.headers.get("Cookie", "").split("; ")
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Cache-Control", "no-store")
        if stage == "write":
            self.send_header("Set-Cookie", f"persistent={marker}; Path=/; Max-Age=86400; HttpOnly; SameSite=Lax")
            self.send_header("Set-Cookie", f"session={marker}; Path=/; HttpOnly; SameSite=Lax")
        self.end_headers()
        if stage == "write":
            self.wfile.write(f"""<!doctype html><title>mcBrowser fixture</title><script>
            fetch('/{marker}/probe');</script>""".encode())
        else:
            self.wfile.write(b"<!doctype html><title>mcBrowser fixture</title>")
        if stage != "write":
            results.put((marker, stage, (f"persistent={marker}" in incoming, f"session={marker}" in incoming)))


def check(browser, base, name, mode, server):
    state = base / name
    state.mkdir()
    args = [browser, f"--user-data-dir={state}", "--no-first-run",
            "--no-default-browser-check", "--disable-background-mode"]
    if mode == "empty-pref":
        default = state / "Default"
        default.mkdir()
        (default / "Preferences").write_text("{}")
    elif mode == "headless":
        prime = subprocess.run([*args, "--headless", "--dump-dom", "about:blank"],
                               capture_output=True, timeout=16)
        print(name, "initialized browser", prime.returncode, flush=True)
        assert prime.returncode == 0 and (state / "Default/Preferences").is_file()
    else:
        priming = subprocess.Popen([*args, "about:blank"])
        time.sleep(3)
        subprocess.run(["taskkill", "/PID", str(priming.pid)], check=True, capture_output=True, timeout=10)
        priming.wait(timeout=15)
        assert (state / "Default/Preferences").is_file()
    args.append("--restore-last-session")
    for step in ("write", "read"):
        server.stages = ("write", "probe") if step == "write" else ("read",)
        log = base / f"{name}-{step}.json"
        p = subprocess.Popen([*args, f"--log-net-log={log}", f"http://127.0.0.1:{server.server_port}/{name}/{step}"])
        try:
            marker, observed, carries = results.get(timeout=35)
            assert marker == name and observed == ("probe" if step == "write" else step), (marker, observed)
            print(name, step, "persistent/session cookie sent", carries, flush=True)
            if step == "write":
                assert all(carries), (name, step, carries)
                time.sleep(3)
        finally:
            subprocess.run(["taskkill", "/PID", str(p.pid)], capture_output=True, timeout=10)
            try:
                p.wait(timeout=12)
            except subprocess.TimeoutExpired:
                p.terminate()
                p.wait(timeout=10)
                raise
            if log.is_file():
                capture = json.loads(log.read_bytes())
                kinds = {v: k for k, v in capture["constants"]["logEventTypes"].items()}
                print(name, step, sorted({kinds.get(e["type"], "") for e in capture["events"]
                                         if "COOKIE_PERSISTENT_STORE" in kinds.get(e["type"], "")}), flush=True)


with tempfile.TemporaryDirectory(prefix="mcbrowser-cookie-diag-", ignore_cleanup_errors=True) as scratch:
    root = Path(scratch)
    archive = root / "Chromium.zip"
    pin = verifier["PINS"]["chromiumWindows"]
    subprocess.run(["curl.exe", "--fail", "--location", "--retry", "2", "--output", archive, pin["url"]],
                   check=True, timeout=200)
    assert verifier["file_hash"](archive) == pin["sha256"]
    with zipfile.ZipFile(archive) as source:
        source.extractall(root / "runtime")
    chromium = root / "runtime/chrome-win/chrome.exe"
    chrome = verifier["installed_chrome"]()
    assert chromium.is_file() and chrome
    subprocess.run(["icacls", chromium.parent, "/grant", "*S-1-15-2-1:(OI)(CI)(RX)", "*S-1-15-2-2:(OI)(CI)(RX)"],
                   check=True, timeout=30)
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.daemon_threads = True
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for browser, name in ((chromium, "chromium"), (chrome, "chrome")):
                for mode in ("empty-pref", "primed-window", "headless"):
                    try:
                        check(browser, root, f"{name}-{mode}", mode, server)
                    except (AssertionError, subprocess.SubprocessError, queue.Empty) as error:
                        print(name, mode, "diagnostic failure", type(error).__name__, flush=True)
        finally:
            server.shutdown()
