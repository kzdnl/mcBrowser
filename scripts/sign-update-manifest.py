"""Sign the final NSIS and DMG checksums with the operator's Ed25519 key."""

import base64
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def sign(installers, output):
    private = os.environ.pop("MCBROWSER_UPDATE_PRIVATE_KEY").encode()
    public = base64.b64decode(os.environ["MCBROWSER_UPDATE_PUBLIC_KEY"], validate=True)
    ed25519_header = bytes.fromhex("302a300506032b6570032100")
    expected = ed25519_header + public
    derived = subprocess.check_output(["openssl", "pkey", "-pubout", "-outform", "DER"], input=private)
    if len(public) != 32 or derived != expected:
        raise ValueError("The signing key does not match the public key in the installer builds")
    windows, = installers.glob("*.exe")
    macos, = installers.glob("*.dmg")
    lines = []
    for path in sorted([windows, macos, *installers.glob("*_x64-portable.zip")]):
        if not path.name.isascii() or not all(c.isalnum() or c in "._-+" for c in path.name):
            raise ValueError("Unexpected installer filename")
        with path.open("rb") as binary:
            digest = hashlib.file_digest(binary, "sha256").hexdigest()
        lines.append(f"{digest}  {path.name}\n")

    # Publish the directory only after a successful independent verification.
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        stage = Path(temp) / "manifest"
        stage.mkdir()
        sums = stage / "SHA256SUMS.txt"
        signature = stage / "SHA256SUMS.txt.sig"
        sums.write_bytes("".join(lines).encode("ascii"))
        subprocess.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "/dev/stdin",
                        "-in", sums, "-out", signature], input=private, check=True)
        pub = Path(temp) / "public.der"
        pub.write_bytes(expected)
        subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                        "-inkey", pub, "-in", sums, "-sigfile", signature], check=True)
        stage.rename(output)


if __name__ == "__main__":
    sign(Path(sys.argv[1]), Path(sys.argv[2]))
