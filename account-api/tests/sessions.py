"""Integration check against an isolated local API, database and SMTP sink."""
import base64
import os
import email
import email.policy
import json
import queue
import re
import socketserver
import sys
import threading
import urllib.error
import urllib.request
import uuid
import time

from archive_checks import check_archives, check_sync

api_port, smtp_port = map(int, sys.argv[1:3])
sync_port = int(sys.argv[3]) if len(sys.argv) > 3 else None
messages = queue.Queue()


class MailSink(socketserver.StreamRequestHandler):
    def handle(self):
        def reply(line):
            self.wfile.write(line + b"\r\n")
        reply(b"220 localhost")
        for raw in self.rfile:
            command = raw.partition(b" ")[0].strip().upper()
            if command == b"DATA":
                reply(b"354 end with dot")
                body = bytearray()
                for line in self.rfile:
                    if line == b".\r\n":
                        break
                    body.extend(line)
                msg = email.message_from_bytes(body, policy=email.policy.default)
                messages.put((str(msg["To"]), re.search(r"\b\d{8}\b", msg.get_content()).group()))
                reply(b"250 delivered")
            elif command == b"QUIT":
                reply(b"221 bye")
                return
            else:
                reply(b"250 localhost")


def api(path, body=None, *, method=None, token=None, status=200):
    req = urllib.request.Request(f"http://127.0.0.1:{api_port}/api/auth/{path}",
        data=None if body is None else json.dumps(body).encode(), method=method,
        headers={"Content-Type": "application/json", **({"Authorization": f"Bearer {token}"} if token else {})})
    try:
        response = urllib.request.urlopen(req, timeout=15)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        assert response.status == status, (path, response.status, status)
        data = response.read()
        return json.loads(data) if data else None


def challenge(address=None):
    address = address or f"{uuid.uuid4()}@example.test"
    result = api("email/request", {"email": address})
    recipient, code = messages.get(timeout=5)
    assert recipient == address
    api("email/request", {"email": address}, status=429)
    return {"challengeId": result["challengeId"], "code": code}


def login(address=None):
    verification = challenge(address)
    session = api("email/verify", verification)
    api("email/verify", verification, status=401)
    return session


with socketserver.ThreadingTCPServer(("127.0.0.1", smtp_port), MailSink) as sink:
    sink.daemon_threads = True
    threading.Thread(target=sink.serve_forever, daemon=True).start()
    try:
        exhausted = challenge()
        for attempt in range(5):
            api("email/verify", dict(exhausted, code="invalid"), status=401)
        api("email/verify", exhausted, status=401)
        alice_address = f"{uuid.uuid4()}@example.test"
        alice, bob = login(alice_address), login()
        a, b = alice["accessToken"], bob["accessToken"]
        assert api("me", token=a)["id"] != api("me", token=b)["id"]
        def encoded(size):
            return base64.b64encode(os.urandom(size)).decode("ascii")

        envelope = dict(revision=0, salt=encoded(16), wrapped=encoded(60), rotation=encoded(32))
        assert api("vault", token=a) is None
        api("vault", dict(envelope, salt="bad"), method="PUT", token=a, status=400)
        assert api("vault", envelope, method="PUT", token=a) == {"revision": 1}
        api("vault", envelope, method="PUT", token=a, status=409)
        assert api("vault", token=b) is None
        assert api("vault", token=a) == dict(revision=1, salt=envelope["salt"], wrapped=envelope["wrapped"])
        update = dict(envelope, revision=1, wrapped=encoded(60))
        api("vault", dict(update, rotation=encoded(32)), method="PUT", token=a, status=409)
        api("vault", update, method="PUT", token=b, status=409)
        assert api("vault", update, method="PUT", token=a) == {"revision": 2}
        api("vault", update, method="PUT", token=a, status=409)
        if sync_port:
            check_sync(sync_port, api("sync-token", {}, token=a)["syncToken"],
                api("sync-token", {}, token=b)["syncToken"], a)
            # A second real email login to the same account observes the resend cooldown.
            time.sleep(61)
            second = login(alice_address)
            check_archives(api_port, a, b, second["accessToken"])
        device = next(d for d in api("devices", token=a) if d["current"])
        assert device["current"]
        api(f'devices/{device["id"]}', method="DELETE", token=b, status=404)
        next_session = api("token/refresh", {"refreshToken": alice["refreshToken"]})
        api("token/refresh", {"refreshToken": alice["refreshToken"]}, status=401)
        assert api("sync-token", {}, token=next_session["accessToken"])["syncToken"]
        api(f'devices/{device["id"]}', method="DELETE", token=a, status=204)
        api("me", token=next_session["accessToken"], status=401)
        api("token/refresh", {"refreshToken": next_session["refreshToken"]}, status=401)
        api("logout-all", {}, token=b, status=204)
        api("devices", token=b, status=401)
        third = login()
        api("logout", {"refreshToken": third["refreshToken"]}, status=204)
        api("token/refresh", {"refreshToken": third["refreshToken"]}, status=401)
        print("PASS vault ownership, vault revision, rotation proof, logout with refresh, email, cooldown, attempt limit, single use, rotation, tenant isolation, device revocation, logout-all")
    finally:
        sink.shutdown()
