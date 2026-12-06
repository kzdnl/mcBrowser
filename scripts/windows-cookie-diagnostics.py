import http.server
import json
import os
from pathlib import Path
import queue
import runpy
import subprocess
import shutil
import sqlite3
from contextlib import closing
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
    if mode == "preference":
        p = subprocess.Popen([*args, "chrome://settings/onStartup"])
        command = r"""
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
for ($n=0; $n -lt 12; $n++) {
    $win=(Get-Process -Id $env:QA_PID).MainWindowHandle
    if ($win) {
        $root=[System.Windows.Automation.AutomationElement]::FromHandle($win)
        $condition=[System.Windows.Automation.PropertyCondition]::new(
            [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
            [System.Windows.Automation.ControlType]::RadioButton)
        $matches=$root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)
        foreach ($radio in $matches) {
            Write-Output $radio.Current.Name
            if ($radio.Current.Name -match 'Continue where you left off') {
                $pattern=$null
                if ($radio.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern)) {
                    $pattern.Select()
                } elseif ($radio.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$pattern)) {
                    $pattern.Invoke()
                } else { throw 'No selection action' }
                exit 0
            }
        }
    }
    Start-Sleep -Seconds 1
}
exit 2
"""
        try:
            subprocess.run(["powershell", "-NoProfile", "-Command", command], check=True, timeout=30,
                           env={**os.environ, "QA_PID": str(p.pid)})
            time.sleep(2)
        finally:
            subprocess.run(["taskkill", "/PID", str(p.pid)], capture_output=True, timeout=10)
            p.wait(timeout=12)
        for label in ("Preferences", "Secure Preferences"):
            path = state / "Default" / label
            if path.exists():
                print(name, label, "restore", json.loads(path.read_bytes()).get("session", {}).get("restore_on_startup"), flush=True)
    else:
        subprocess.run([*args, "--headless", "--dump-dom", "about:blank"],
                       capture_output=True, timeout=18, check=True)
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
            database = state / "Default/Network/Cookies"
            snapshot = base / f"{name}-{step}.sqlite"
            if database.is_file():
                shutil.copyfile(database, snapshot)
                with closing(sqlite3.connect(snapshot.as_uri() + "?mode=ro", uri=True)) as db:
                    print(name, step, "synthetic rows", db.execute(
                        "SELECT name, is_persistent, length(encrypted_value) FROM cookies WHERE name IN ('persistent','session')"
                    ).fetchall(), flush=True)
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
                for mode in ("flag", "preference"):
                    try:
                        check(browser, root, f"{name}-{mode}", mode, server)
                    except (AssertionError, subprocess.SubprocessError, queue.Empty) as error:
                        print(name, mode, "diagnostic failure", type(error).__name__, flush=True)
        finally:
            server.shutdown()
