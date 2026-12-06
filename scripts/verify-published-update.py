"""Upgrade an actual previous release on a disposable macOS or Windows desktop."""

import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tempfile
import time
import uuid
from contextlib import contextmanager


PROJECT = Path(__file__).resolve().parents[1]
MAC = sys.platform == "darwin"


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def release(version, scratch):
    folder = scratch / version
    folder.mkdir()
    name = f"mcBrowser_{version}_" + ("aarch64.dmg" if MAC else "x64-setup.exe")
    subprocess.run(["gh", "release", "download", "v" + version, "--repo", os.environ["GITHUB_REPOSITORY"],
                    "--dir", folder, "--pattern", name, "--pattern", "SHA256SUMS.txt*"], check=True, timeout=600)
    sums = folder / "SHA256SUMS.txt"
    subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", PROJECT / "deploy/update-public.pem",
                    "-in", sums, "-sigfile", folder / "SHA256SUMS.txt.sig"], check=True)
    records = {filename.lstrip("*"): value for value, filename in
               (line.split(maxsplit=1) for line in sums.read_text().splitlines() if line)}
    path = folder / name
    if digest(path) != records[name]:
        raise RuntimeError(f"Incorrect signed digest for {name}")
    return path


@contextmanager
def mac_image(dmg):
    data = plistlib.loads(subprocess.check_output(["hdiutil", "attach", "-readonly", "-nobrowse", "-plist", dmg]))
    mount, = [Path(e["mount-point"]) for e in data["system-entities"] if "mount-point" in e]
    try:
        app, = mount.glob("*.app")
        yield app
    finally:
        subprocess.run(["hdiutil", "detach", mount], check=True)


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=12)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def click_restart(pid):
    # The published 0.37.0 Windows client defers its verified NSIS installer to this button.
    command = r"""
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$window = (Get-Process -Id $env:MC_QA_OLD_PID).MainWindowHandle
if (!$window) { exit 2 }
$root = [System.Windows.Automation.AutomationElement]::FromHandle($window)
$condition = [System.Windows.Automation.PropertyCondition]::new(
  [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
  [System.Windows.Automation.ControlType]::Button)
$buttons = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)
foreach ($button in $buttons) {
  if (($env:MC_QA_RESTART_LABELS | ConvertFrom-Json) -contains $button.Current.Name) {
    $button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    exit 0
  }
}
exit 2
"""
    labels = set()
    for path in (PROJECT / "src/i18n/locales").glob("*.json"):
        def collect(obj):
            for key, value in obj.items():
                if isinstance(value, dict):
                    collect(value)
                elif key == "restartNow":
                    labels.add(value)
        collect(json.loads(path.read_bytes()))
    result = subprocess.run(["powershell", "-NoProfile", "-Command", command], timeout=30,
                            env={**os.environ, "MC_QA_OLD_PID": str(pid), "MC_QA_RESTART_LABELS": json.dumps(sorted(labels))})
    return result.returncode == 0


def verify(previous, target, scratch):
    old_package = release(previous, scratch)
    target_package = release(target, scratch)
    if MAC:
        bundle = scratch / "mcBrowser.app"
        with mac_image(old_package) as app:
            subprocess.run(["ditto", app, bundle], check=True)
        executable = bundle / "Contents/MacOS/mcbrowser"
        with mac_image(target_package) as app:
            expected = digest(app / "Contents/MacOS/mcbrowser")
        def upgraded():
            return executable.is_file() and digest(executable) == expected
    else:
        install = scratch / "mcBrowser"
        subprocess.run(f'"{old_package}" /S /D={install}', check=True, timeout=300)
        executable = install / "mcbrowser.exe"
        def upgraded():
            if not executable.is_file():
                return False
            version = subprocess.check_output(["powershell", "-NoProfile", "-Command",
                "(Get-Item -LiteralPath $env:MC_QA_EXE).VersionInfo.ProductVersion"],
                env={**os.environ, "MC_QA_EXE": str(executable)}, text=True, timeout=15).strip()
            return version.split("+")[0] in (target, target + ".0")

    profile_id = str(uuid.uuid4())
    user = scratch / "state"
    directory = user / "data/profiles" / profile_id
    marker = directory / "profile/upgrade-check.txt"
    marker.parent.mkdir(parents=True)
    original = uuid.uuid4().bytes
    marker.write_bytes(original)
    metadata = directory / "metadata.json"
    metadata.write_text(json.dumps({"id": profile_id, "name": "Upgrade check", "browser": "firefox", "version": "stable"}))
    settings = user / "data/settings/app_settings.json"
    settings.parent.mkdir(parents=True)
    settings.write_text(json.dumps({"theme": "dark", "onboarding_completed": True, "first_launch_timestamp": 1}))
    env = {**os.environ, "MCBROWSER_DATA_ROOT": str(user)}
    capture = scratch / "desktop-output.log"
    def logs():
        files = [capture, *(user / "logs").glob("*.log")]
        return "\n".join(f.read_text(errors="replace")[-512000:] for f in files if f.is_file())

    print(f"Starting the published {previous} client with automatic updates at their default.", flush=True)
    if upgraded():
        raise RuntimeError("The starting installation is already the target version")
    with capture.open("wb") as stream:
        proc = subprocess.Popen([executable], env=env, stdout=stream, stderr=subprocess.STDOUT)
        clicked = False
        try:
            until = time.monotonic() + 780
            while time.monotonic() < until:
                output = logs()
                if "App update ready" in output and f"to=v{target}" in output:
                    if not MAC and not clicked and proc.poll() is None:
                        clicked = click_restart(proc.pid)
                    if (MAC or clicked) and upgraded():
                        break
                time.sleep(2)
            else:
                raise TimeoutError("The prior client did not apply the published update.\n" + logs()[-6000:])
        finally:
            stop(proc)
    if MAC:
        subprocess.run(["codesign", "--verify", "--deep", "--strict", bundle], check=True)
    with capture.open("ab") as stream:
        proc = subprocess.Popen([executable], env=env, stdout=stream, stderr=subprocess.STDOUT)
        try:
            until = time.monotonic() + 75
            while f"version=v{target}" not in logs():
                if time.monotonic() >= until:
                    raise RuntimeError("Updated desktop did not start.\n" + logs()[-4800:])
                time.sleep(1)
            if marker.read_bytes() != original or json.loads(metadata.read_bytes())["id"] != profile_id:
                raise RuntimeError("The profile changed during the update")
        finally:
            stop(proc)
    print(f"Verified the signed update from {previous} to {target} and preserved the profile.")
    if not MAC:
        print("The prior Windows client downloaded automatically. Its native Restart Now button applied the installer.")


if __name__ == "__main__":
    if sys.platform not in ("darwin", "win32") or os.environ.get("GITHUB_ACTIONS") != "true":
        raise SystemExit("Run on a disposable desktop runner.")
    previous = os.environ["PREVIOUS_VERSION"]
    target = json.loads((PROJECT / "package.json").read_bytes())["version"]
    if not re.fullmatch(r"\d+\.\d+\.\d+", previous) or previous == target:
        raise SystemExit("A distinct previous release version is required")
    with tempfile.TemporaryDirectory(prefix="mcBrowser upgrade ", ignore_cleanup_errors=True) as temp:
        verify(previous, target, Path(temp))
