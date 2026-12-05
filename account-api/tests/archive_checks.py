"""Contract checks against a disposable loopback account API and object store."""
import hashlib
import json
import os
import urllib.error
import urllib.parse
import urllib.request
import uuid


def request(url, method="GET", body=None, token=None, status=200):
    target = urllib.parse.urlsplit(url)
    assert target.scheme == "http" and target.hostname == "127.0.0.1"
    headers = {"Content-Type": "application/octet-stream"}
    if body is not None and not isinstance(body, bytes):
        body = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, data=body, method=method, headers=headers)
    try:
        response = urllib.request.urlopen(req, timeout=20)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        assert response.status == status, (method, target.path, response.status, status)
        data = response.read()
        if response.headers.get_content_type() == "application/json":
            return json.loads(data)
        return data


def check_sync(port, a, b, access):
    url = f"http://127.0.0.1:{port}/v1/objects/"
    key = f"checks/{uuid.uuid4()}"
    def obj(route, token, status=200):
        return request(url + route, "POST", {"key": key}, token, status)
    obj("stat", access, 401)
    grant = obj("presign-upload", a)
    payload = os.urandom(2048)
    request(grant["transfer"]["url"], "PUT", payload)
    assert obj("stat", a)["exists"] and not obj("stat", b)["exists"]
    assert request(obj("presign-download", a)["url"]) == payload
    obj("delete", b)
    assert obj("stat", a)["exists"]
    obj("delete", a)
    assert not obj("stat", a)["exists"]
    print("PASS signed account-to-sync exchange, S3 upload and restore, cross-account isolation")


def check_archives(port, a, b, second_device):
    url = f"http://127.0.0.1:{port}/api/archives/"
    profile = str(uuid.uuid4())
    root = url + f"profiles/{profile}/"
    def lease(token, body, status=200):
        return request(root+"lease", "POST", body, token, status)
    def commit(record, token=a, status=200):
        return request(root+"revisions", "POST", record, token, status)
    def revision(id, token=a, status=200):
        return request(root+"revisions/"+id, token=token, status=status)
    payload = os.urandom(1024)
    sha = hashlib.sha256(payload).hexdigest()
    blob = url+"chunks/"+sha
    grant = lease(a,{})
    fence = grant["fence"]
    assert grant["head"] is None
    lease(second_device, {}, 409)
    lease(a, {"fence":fence})
    rev1 = dict(id=str(uuid.uuid4()), base=None, deleted=False, chunks=[sha], fence=fence)
    commit(rev1, status=409)
    assert request(url+"profiles", token=a) == []
    request(blob, "PUT", b"incorrect"*30, a, 400)
    request(blob, "PUT", payload, a, 204)
    request(blob, "PUT", payload, a, 204)
    assert request(blob, token=a) == payload
    request(blob, token=b, status=404)
    assert not commit(rev1)["conflict"]
    assert commit(rev1)["head"] == rev1["id"]
    request(root+"lease", "DELETE", {"fence":fence}, a, 204)
    grant2 = lease(second_device,{})
    assert grant2["fence"] > fence
    stale = dict(rev1, id=str(uuid.uuid4()))
    commit(stale, status=409)
    stale["fence"] = grant2["fence"]
    saved = commit(stale, second_device)
    assert saved["conflict"] and saved["head"] == rev1["id"]
    assert revision(stale["id"], second_device)["chunks"] == [sha]
    revision(stale["id"], b, 404)
    deleted = dict(id=str(uuid.uuid4()), base=rev1["id"], deleted=True, chunks=[], fence=grant2["fence"])
    assert commit(deleted, second_device)["head"] == deleted["id"]
    assert request(url+"profiles", token=second_device) == [dict(profile=profile, head=deleted["id"], deleted=True)]
    assert request(url+"profiles", token=b) == []
    recovered = revision(rev1["id"])
    assert request(url+"chunks/"+recovered["chunks"][0], token=a) == payload
    assert len(request(root+"revisions", token=a)) == 3
    print("PASS interrupted upload, fenced devices, stale commit, two retained versions, deletion and historical restore")
