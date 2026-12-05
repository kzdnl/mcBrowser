"""Install or mount an mcBrowser package and check recovery on its first start."""

import glob
import json
import mmap
import os
from pathlib import Path
import plistlib
import struct
import subprocess
import sys
import tempfile
import time
import uuid


def start_and_check(executable, scratch):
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

    process = subprocess.Popen([str(executable)], env={**os.environ, "MCBROWSER_DATA_ROOT": str(root)})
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
                return
            time.sleep(0.25)
        raise TimeoutError("Installed application did not finish profile recovery")
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def verify(package, scratch):
    if sys.platform == "win32":
        destination = scratch / "installed"
        # NSIS consumes everything after /D= as the directory, including spaces.
        subprocess.run(f'"{package}" /S /D={destination}', check=True, timeout=180)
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
    elif sys.platform == "darwin":
        subprocess.run(["hdiutil", "verify", package], check=True)
        image = plistlib.loads(subprocess.check_output(["hdiutil", "attach", "-readonly", "-nobrowse", "-plist", package]))
        mount, = [e["mount-point"] for e in image["system-entities"] if "mount-point" in e]
        try:
            app, = Path(mount).glob("*.app")
            info = plistlib.loads((app / "Contents" / "Info.plist").read_bytes())
            if info["CFBundleIdentifier"] != "su.mcdev.browser":
                raise RuntimeError("Unexpected application identifier")
            executable = app / "Contents" / "MacOS" / info["CFBundleExecutable"]
            subprocess.run(["lipo", "-verify_arch", "arm64", executable], check=True)
            subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
            start_and_check(executable, scratch)
        finally:
            subprocess.run(["hdiutil", "detach", mount], check=True)
    else:
        raise RuntimeError("Verify the package on its target platform")


if __name__ == "__main__":
    package, = glob.glob(sys.argv[1])
    with tempfile.TemporaryDirectory(prefix="mcbrowser-package-", ignore_cleanup_errors=True) as work:
        verify(Path(package).resolve(), Path(work))
