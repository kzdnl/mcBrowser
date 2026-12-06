"""Install or mount an mcBrowser package and check recovery on its first start."""

import glob
import hashlib
import http.server
import json
import mmap
import os
from pathlib import Path
import plistlib
import queue
import shutil
import sqlite3
import struct
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from contextlib import contextmanager


PINS = json.loads((Path(__file__).resolve().parents[1] / "packaging/desktop-runtimes.json").read_bytes())
OFFLINE = os.environ.get("MCBROWSER_VERIFY_OFFLINE") == "1"


def start_desktop(executable, root):
    return subprocess.Popen([str(executable)], env={**os.environ, "MCBROWSER_DATA_ROOT": str(root)})


def file_hash(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def installed_chrome():
    if sys.platform == "darwin":
        homes = (Path("/Applications"), Path.home() / "Applications")
        binary = "Google Chrome.app/Contents/MacOS/Google Chrome"
    else:
        keys = ("LOCALAPPDATA", "ProgramW6432", "ProgramFiles", "ProgramFiles(x86)")
        homes = (Path(os.environ[key]) for key in keys if os.environ.get(key))
        binary = "Google/Chrome/Application/chrome.exe"
    return next((home / binary for home in homes if (home / binary).is_file()), None)


def chromium_cookie_digest(profile):
    cookies = profile / "Default/Network/Cookies"
    if not cookies.is_file():
        cookies = profile / "Default/Cookies"
    if not cookies.is_file():
        return None
    try:
        with sqlite3.connect(cookies.as_uri() + "?mode=ro", uri=True, timeout=1) as db:
            row = db.execute("SELECT encrypted_value FROM cookies WHERE name = 'mcqa' AND is_persistent = 1").fetchone()
        return hashlib.sha256(row[0]).hexdigest() if row and row[0] else None
    except sqlite3.OperationalError:
        return None


def windows_cookie_key_written(profile):
    try:
        keys = json.loads((profile / "Local State").read_bytes()).get("os_crypt", {})
        return bool(keys.get("encrypted_key") or keys.get("app_bound_encrypted_key"))
    except (FileNotFoundError, PermissionError, json.JSONDecodeError):
        return False


@contextmanager
def windows_offline(package, destination, scratch):
    if not OFFLINE:
        yield
        return
    group = "mcBrowser-offline-" + uuid.uuid4().hex
    programs = [package, destination / "mcbrowser.exe", destination / "runtime/WebView2/msedgewebview2.exe",
                destination / "runtime/firefox/FirefoxSetup.exe",
                scratch / "user/data/mozilla-firefox" / PINS["firefoxVersion"] / "firefox.exe",
                scratch / "user/data/chromium" / PINS["chromiumVersion"] / "chrome.exe"]
    if chrome := installed_chrome():
        programs.append(chrome)
    probe = scratch / "offline-probe.exe"
    shutil.copy2(Path(os.environ["SystemRoot"]) / "System32/curl.exe", probe)
    programs.append(probe)
    request = [str(probe), "--noproxy", "*", "--silent", "--output", "NUL",
               "--connect-timeout", "6", "https://api.github.com/zen"]
    subprocess.run(request, check=True, timeout=15)
    env = {**os.environ, "MC_QA_PROGRAMS": json.dumps(list(map(str, programs))), "MC_QA_GROUP": group}

    def powershell(command):
        subprocess.run(["powershell", "-NoProfile", "-Command", "$ErrorActionPreference='Stop';" + command],
                       env=env, check=True, timeout=90)

    try:
        powershell("if (!(Get-NetFirewallProfile | Where-Object Enabled)) { throw 'Firewall is inactive' };"
                   "foreach ($program in (ConvertFrom-Json $env:MC_QA_PROGRAMS)) {"
                   "Write-Output ('Filtering outbound traffic for ' + $program);"
                   "New-NetFirewallRule -DisplayName $env:MC_QA_GROUP -Group $env:MC_QA_GROUP -Direction Outbound "
                   "-Program $program -Action Block -Profile Any | Out-Null }")
        if subprocess.run(request, timeout=15).returncode == 0:
            raise RuntimeError("The test programs still have internet access")
        yield
    finally:
        powershell("Get-NetFirewallRule | Where-Object Group -eq $env:MC_QA_GROUP | Remove-NetFirewallRule")



def verify_profile_windows(executable, root, engine, installed=None):
    """Use the desktop's normal reopen action and two independent browser windows on one origin."""
    profiles = root / "data" / "profiles"
    settings = root / "data" / "settings"
    settings.mkdir(parents=True, exist_ok=True)
    (settings / "app_settings.json").write_text(json.dumps({
        "theme": "dark", "reopen_running_profiles": True, "onboarding_completed": True,
    }))
    firefox = engine == "firefox"
    ua = "Firefox/" if firefox else "Chrome/"
    if installed:
        browser_dir, binary = installed.parent, installed.name
        history = "Default/History"
    elif firefox:
        browser_dir = root / "data/mozilla-firefox" / PINS["firefoxVersion"]
        binary = "Firefox.app/Contents/MacOS/firefox" if sys.platform == "darwin" else "firefox.exe"
        history = "places.sqlite"
    else:
        browser_dir = root / "data/chromium" / PINS["chromiumVersion"]
        binary = "chrome-mac/Chromium.app/Contents/MacOS/Chromium" if sys.platform == "darwin" else "chrome.exe"
        history = "Default/History"
    ids = [str(uuid.uuid4()), str(uuid.uuid4())]
    reports = queue.Queue()
    # Standalone Chrome and Chromium on the hosted Windows desktop retain
    # encrypted loopback cookies that a new process may not send. The test
    # still requires isolation and preservation of the actual cookie record.
    windows_chromium = sys.platform == "win32" and not firefox
    encrypted_cookies = {}
    cookies_unavailable = set()

    class TestSite(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            path = self.path.strip("/").split("/")
            if len(path) == 3 and path[0] == "result":
                reports.put((path[1], path[2], self.headers.get("User-Agent", "")))
                self.send_response(204)
                self.end_headers()
                return
            if len(path) != 2 or path[0] not in ids or path[1] not in ("write", "read"):
                self.send_error(404)
                return
            marker, step = path
            # A restored tab from the previous session must not write new markers.
            if step != self.server.active_stage:
                self.send_response(204)
                self.end_headers()
                return
            # The fixture contains synthetic markers only. Both profiles share an origin.
            html = f"""<!doctype html><meta charset="utf-8"><title>mcBrowser profile check</title>
            <script>
            const marker = '{marker}';
            const readCookie = () => document.cookie.split('; ').find(x => x.startsWith('mcqa='));
            const readLocal = () => localStorage.getItem('mcqa');
            const cookie = readCookie();
            const local = readLocal();
            const writing = '{step}' === 'write';
            const cookieUnavailable = {str(windows_chromium).lower()} && !writing && !cookie;
            const failures = [];
            if (!cookieUnavailable && (writing ? cookie : cookie !== 'mcqa=' + marker)) failures.push('cookie');
            if (writing ? local : local !== marker) failures.push('localStorage');
            if (writing && !failures.length) {{
              document.cookie = 'mcqa=' + marker + '; Path=/; Max-Age=86400';
              localStorage.setItem('mcqa', marker);
              if (readCookie() !== 'mcqa=' + marker) failures.push('cookie-write');
              if (readLocal() !== marker) failures.push('localStorage-write');
            }}
            const report = (result) => fetch('/result/' + marker + '/' + result);
            const db = indexedDB.open('mcqa', 1);
            db.onupgradeneeded = () => db.result.createObjectStore('fixture');
            db.onerror = () => report('indexeddb-open-error');
            db.onsuccess = () => {{
              const tx = db.result.transaction('fixture', writing ? 'readwrite' : 'readonly');
              const store = tx.objectStore('fixture');
              const read = store.get('marker');
              read.onsuccess = () => {{
                if (writing ? read.result !== undefined : read.result !== marker) failures.push('indexedDB');
                if (writing && !failures.length) store.put(marker, 'marker');
              }};
              tx.oncomplete = () => {{
                db.result.close();
                report(failures.join('+') || (cookieUnavailable ? 'cookie-unavailable' : '{step}'));
              }};
              tx.onabort = () => report('indexeddb-abort');
            }};
            </script>""".encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(html)))
            self.end_headers()
            self.wfile.write(html)

    # Send the same native quit request as mcBrowser's Stop action. SIGTERM can
    # abandon pending Firefox localStorage writes on macOS.
    mac_quit = root / "quit-firefox"
    if sys.platform == "darwin":
        swift = root / "quit-firefox.swift"
        swift.write_text("import AppKit\nfor arg in CommandLine.arguments.dropFirst() {\n"
                         "  if let id = Int32(arg), let app = NSRunningApplication(processIdentifier: id) { _ = app.terminate() }\n}\n")
        subprocess.run(["swiftc", "-module-cache-path", str(root / "swift-cache"), str(swift), "-o", str(mac_quit)],
                       check=True, timeout=100)

    def close_windows():
        pids = []
        for ident in ids:
            metadata = profiles / ident / "metadata.json"
            if metadata.is_file():
                pid = json.loads(metadata.read_bytes()).get("process_id")
                if pid:
                    pids.append(str(pid))
        if sys.platform == "darwin" and pids:
            subprocess.run([mac_quit, *pids], check=True, timeout=15)
        elif sys.platform == "win32":
            for pid in pids:
                subprocess.run(["taskkill", "/PID", pid], capture_output=True, timeout=20)

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), TestSite) as server:
        server.daemon_threads = True
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for stage in ("write", "read"):
                server.active_stage = stage
                for ident in ids:
                    directory = profiles / ident
                    (directory / "profile").mkdir(parents=True, exist_ok=True)
                    (directory / "metadata.json").write_text(json.dumps({
                        "id": ident, "name": "Browser test " + ident[:8],
                        "browser": engine, "version": "stable",
                        "start_urls": [f"http://127.0.0.1:{server.server_port}/{ident}/{stage}"],
                    }))
                (settings / "reopen_profiles.json").write_text(json.dumps({"profile_ids": ids}))
                app = start_desktop(executable, root)
                try:
                    deadline = time.monotonic() + 420
                    waiting = set(ids)
                    while waiting and time.monotonic() < deadline:
                        if app.poll() is not None:
                            raise RuntimeError(f"Desktop exited while opening profiles ({app.returncode})")
                        try:
                            ident, value, agent = reports.get(timeout=1)
                        except queue.Empty:
                            continue
                        persisted_only = windows_chromium and stage == "read" and value == "cookie-unavailable"
                        if ua not in agent or (value != stage and not persisted_only):
                            raise RuntimeError(f"{engine} check failed at {stage}: {value}, expected browser={ua in agent}")
                        if persisted_only:
                            cookies_unavailable.add(ident)
                        waiting.discard(ident)
                    if waiting:
                        raise TimeoutError(f"{engine} did not open {len(waiting)} profile(s) at {stage}")
                    # The page can report before the desktop saves the launch
                    # metadata, especially while Windows settles the child PID.
                    deadline = time.monotonic() + 20
                    while True:
                        launched = [json.loads((profiles / i / "metadata.json").read_bytes()) for i in ids]
                        if all(profile.get("last_launch") and profile.get("process_id") for profile in launched):
                            break
                        if time.monotonic() >= deadline:
                            raise RuntimeError("The launch timestamp and browser PID were not saved")
                        time.sleep(0.25)
                    if not (browser_dir / binary).is_file():
                        raise RuntimeError(f"The selected {engine} executable is missing")
                    if installed and stage == "write":
                        for ident in ids:
                            pid = json.loads((profiles / ident / "metadata.json").read_bytes())["process_id"]
                            if sys.platform == "darwin":
                                command = subprocess.check_output(["ps", "-ww", "-p", str(pid), "-o", "command="], text=True)
                                correct = command.strip().startswith(str(installed) + " ")
                            else:
                                path = subprocess.check_output(["powershell", "-NoProfile", "-Command",
                                    f"(Get-Process -Id {int(pid)}).Path"], text=True).strip()
                                correct = bool(path) and os.path.samefile(path, installed)
                            if not correct:
                                raise RuntimeError(f"The profile did not open the selected {engine} executable")
                    if sys.platform == "win32" and stage == "write":
                        subprocess.run(["powershell", "-NoProfile", "-Command",
                            "if (!(Get-Process msedgewebview2 -ErrorAction SilentlyContinue | Where-Object "
                            "{ $_.Path -eq $env:MC_QA_WEBVIEW })) {throw 'App-local WebView2 did not run'}"],
                            env={**os.environ, "MC_QA_WEBVIEW": str(executable.parent / "runtime/WebView2/msedgewebview2.exe")},
                            check=True, timeout=30)
                    if stage == "write" and windows_chromium:
                        # The OS-encrypted key is batched in Local State. The
                        # live browser can hold an exclusive lock on SQLite.
                        deadline = time.monotonic() + 30
                        while not all(windows_cookie_key_written(profiles / ident / "profile") for ident in ids):
                            if time.monotonic() >= deadline:
                                raise RuntimeError(f"{engine} did not persist both Windows cookie keys")
                            time.sleep(0.5)
                    close_windows()
                    deadline = time.monotonic() + 45
                    while any(json.loads((profiles / i / "metadata.json").read_bytes()).get("process_id") for i in ids):
                        if time.monotonic() >= deadline:
                            raise TimeoutError(f"Desktop did not observe both {engine} windows closing")
                        time.sleep(0.25)
                    for ident in ids:
                        profile = profiles / ident / "profile"
                        if not (profile / history).is_file():
                            raise RuntimeError("Browser history is missing from its own profile")
                    check = ids if stage == "write" and not firefox else cookies_unavailable
                    if check:
                        deadline = time.monotonic() + 15
                        saved = {}
                        while len(saved) != len(check):
                            for ident in check:
                                if ident not in saved and (digest := chromium_cookie_digest(profiles / ident / "profile")):
                                    saved[ident] = digest
                            if time.monotonic() >= deadline:
                                raise RuntimeError(f"{engine} did not persist both encrypted test cookies")
                            if len(saved) != len(check):
                                time.sleep(0.5)
                        if stage == "write":
                            encrypted_cookies.update(saved)
                        elif any(encrypted_cookies[ident] != saved[ident] for ident in check):
                            raise RuntimeError(f"{engine} changed an encrypted cookie while it was unavailable to the page")
                finally:
                    close_windows()
                    app.terminate()
                    try:
                        app.wait(timeout=12)
                    except subprocess.TimeoutExpired:
                        app.kill()
                        app.wait()
        finally:
            server.shutdown()
    print(f"Verified two {engine} profiles isolated and persisted cookies, localStorage and IndexedDB across restarts.", flush=True)
    if cookies_unavailable:
        print(f"{engine} preserved the encrypted cookie records for {len(cookies_unavailable)} profiles without returning those cookies to the Windows fixture after reopening.", flush=True)


def start_and_check(executable, scratch):
    resources = executable.parent if sys.platform == "win32" else executable.parents[1] / "Resources"
    pin = PINS[sys.platform]
    if file_hash(resources / "runtime/firefox" / pin["archive"]) != pin["sha256"]:
        raise RuntimeError("The installer contains the wrong Firefox distribution")
    chromium = PINS["chromiumMac" if sys.platform == "darwin" else "chromiumWindows"]
    checksum = file_hash(resources / "runtime/chromium" / chromium["archive"])
    if sys.platform == "darwin":
        # The build verifies the pinned upstream ZIP, seals the app, and embeds
        # the sealed ZIP's digest. Check the actual distributed program and ZIP.
        with executable.open("rb") as binary, mmap.mmap(binary.fileno(), 0, access=mmap.ACCESS_READ) as app:
            if any(app.find(value.encode("ascii")) < 0 for value in (chromium["sha256"], checksum)):
                raise RuntimeError("The installed Chromium archive does not match the desktop's build pins")
    elif checksum != chromium["sha256"]:
        raise RuntimeError("The installer contains the wrong Chromium distribution")
    if sys.platform == "win32" and file_hash(resources / "runtime/optional/winfsp.msi") != PINS["winfsp"]["sha256"]:
        raise RuntimeError("The optional Windows driver is missing or damaged")
    suffix = executable.suffix
    for worker in ("mcbrowser-proxy", "xray"):
        if not (executable.parent / (worker + suffix)).is_file():
            raise RuntimeError(f"Missing packaged worker {worker}")

    config = Path(__file__).resolve().parents[1] / "src-tauri" / "tauri.conf.json"
    expected_version = "v" + json.loads(config.read_bytes())["version"]
    worker = executable.parent / ("mcbrowser-proxy" + suffix)
    if subprocess.check_output([worker, "--version"], text=True, timeout=15).split()[-1] != expected_version:
        raise RuntimeError("The installed worker does not report the release version")
    public_key = os.environ.get("MCBROWSER_UPDATE_PUBLIC_KEY")
    if public_key:
        with executable.open("rb") as binary, mmap.mmap(binary.fileno(), 0, access=mmap.ACCESS_READ) as app:
            if app.find(public_key.encode("ascii")) < 0:
                raise RuntimeError("The installed application lacks the configured update key")

    root = scratch / "user"
    profiles = root / "data" / "profiles"
    fixtures = []
    before = {"password_protected": False, "password_salt": None}
    after = {"password_protected": True, "password_salt": "smoke-test-salt"}
    for published in (False, True):
        profile_id = str(uuid.uuid4())
        directory = profiles / profile_id
        transaction = profiles / ".mcbrowser-protection" / profile_id
        live = directory / "profile"
        live.mkdir(parents=True)
        previous = transaction / "previous"
        previous.mkdir(parents=True)
        (previous / "version").write_bytes(b"old")
        (live / "version").write_bytes(b"new")
        metadata = {"id": profile_id, "name": "Recovery test", "browser": "wayfern", "version": "test"}
        (directory / "metadata.json").write_text(json.dumps({**metadata, **(after if published else before)}))
        (transaction / "change.json").write_text(json.dumps({"before": before, "after": after}))
        fixtures.append((live / "version", b"new" if published else b"old", transaction))

    process = start_desktop(executable, root)
    try:
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(f"Installed application exited with {process.returncode}")
            if all(not work.exists() for _, _, work in fixtures):
                for path, expected, _ in fixtures:
                    if path.read_bytes() != expected:
                        raise RuntimeError("Installed application recovered the wrong profile revision")
                print("Verified packaged workers, native startup and both password recovery outcomes.")
                break
            time.sleep(0.25)
        else:
            raise TimeoutError("Installed application did not finish profile recovery")
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()

    for engine in ("firefox", "chromium"):
        verify_profile_windows(executable, root, engine)
    if chrome := installed_chrome():
        verify_profile_windows(executable, root, "chrome", chrome)


def verify(package, scratch):
    if sys.platform == "win32":
        destination = scratch / "installed"
        # NSIS consumes everything after /D= as the directory, including spaces.
        with windows_offline(package, destination, scratch):
            subprocess.run(f'"{package}" /S /D={destination}', check=True, timeout=300)
            verify_windows(destination, scratch)
        return
    if sys.platform == "darwin":
        verify_mac(package, scratch)
        return
    raise RuntimeError("Verify the package on its target platform")


def verify_windows(destination, scratch):
    publishers = subprocess.check_output([
        "powershell", "-NoProfile", "-Command",
        "$root='Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall'; "
        "Get-ItemProperty \"HKCU:\\$root\\*\",\"HKLM:\\$root\\*\","
        "'HKLM:\\Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*' "
        "-ErrorAction SilentlyContinue | Where-Object DisplayName -eq 'mcBrowser' "
        "| ForEach-Object Publisher; exit 0",
    ], text=True, timeout=15).splitlines()
    if "mcBrowser" not in publishers:
        raise RuntimeError("The installed application did not register mcBrowser as its publisher")
    executable = destination / "mcbrowser.exe"
    with executable.open("rb") as binary:
        binary.seek(0x3C)
        binary.seek(struct.unpack("<I", binary.read(4))[0])
        if binary.read(6) != b"PE\0\0\x64\x86":
            raise RuntimeError("Expected an x64 Windows executable")
    start_and_check(executable, scratch)


def verify_mac(package, scratch):
    subprocess.run(["hdiutil", "verify", package], check=True)
    image = plistlib.loads(subprocess.check_output(["hdiutil", "attach", "-readonly", "-nobrowse", "-plist", package]))
    mount, = [e["mount-point"] for e in image["system-entities"] if "mount-point" in e]
    try:
        app, = Path(mount).glob("*.app")
        info = plistlib.loads((app / "Contents" / "Info.plist").read_bytes())
        if info["CFBundleIdentifier"] != "su.mcdev.browser":
            raise RuntimeError("Unexpected application identifier")
        executable = app / "Contents" / "MacOS" / info["CFBundleExecutable"]
        subprocess.run(["lipo", executable, "-verify_arch", "arm64"], check=True)
        subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
        start_and_check(executable, scratch)
    finally:
        subprocess.run(["hdiutil", "detach", mount], check=True)


if __name__ == "__main__":
    package, = glob.glob(sys.argv[1])
    with tempfile.TemporaryDirectory(prefix="mcBrowser package ", ignore_cleanup_errors=True) as work:
        try:
            verify(Path(package).resolve(), Path(work).resolve())
        except Exception:
            # This directory contains just the generated QA profiles.
            for log in (Path(work) / "user/logs").glob("*.log"):
                print(log.read_text(errors="replace")[-8000:], file=sys.stderr)
            raise
