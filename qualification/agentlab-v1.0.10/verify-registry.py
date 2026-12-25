#!/usr/bin/env python3
"""Read public registry metadata and supervisor layers without a Docker host."""
import hashlib
import io
import json
import re
import tarfile
import urllib.parse
import urllib.request

RUNTIME_REPO = "cyanautomation/rusty-fossil"
WORKER_REPO = "cyanautomation/rusty-fossil-pi-worker"
RUNTIME = "sha256:d1c087f505edb865c4fc53d47e1df3a3cab50ba2d355c2b2b6f81aba29cfb3ac"
ROLLBACK = "sha256:cfb39bcf1306e92e24380f1298ef971087fe2be506661a80549a07e2262be6ea"
WORKER = "sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597"
NEW_WORKER = "sha256:3368e5c85e4b72a374e667fc7420b4f7a4900f03f32b26d74a0a81896149ef76"
PIN = ("docker.io/" + WORKER_REPO + "@" + WORKER).encode()
ACCEPT = ", ".join(("application/vnd.oci.image.index.v1+json",
                    "application/vnd.docker.distribution.manifest.list.v2+json",
                    "application/vnd.oci.image.manifest.v1+json",
                    "application/vnd.docker.distribution.manifest.v2+json"))
LIMIT = 100 * 1024 * 1024


class SafeRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        result = super().redirect_request(req, fp, code, msg, headers, newurl)
        if result and urllib.parse.urlsplit(req.full_url).netloc != urllib.parse.urlsplit(newurl).netloc:
            result.remove_header("Authorization")
        return result


OPENER = urllib.request.build_opener(SafeRedirect)


def get(url, headers=None):
    request = urllib.request.Request(url, headers=headers or {})
    with OPENER.open(request, timeout=60) as response:
        data = response.read(LIMIT + 1)
    if len(data) > LIMIT:
        raise ValueError("registry response exceeds limit")
    return data


def digest(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def verified(repo, kind, pin, headers):
    parts = repo.split("/")
    if (not all(re.fullmatch(r"[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*", part) for part in parts)
            or kind not in ("manifests", "blobs")
            or not re.fullmatch(r"sha256:[0-9a-f]{64}", pin)):
        raise ValueError("invalid registry path")
    # Keep repository separators while encoding each path component.
    repository = "/".join(urllib.parse.quote(part, safe="") for part in parts)
    kind = urllib.parse.quote(kind, safe="")
    pin_segment = urllib.parse.quote(pin, safe="")
    data = get(f"https://registry-1.docker.io/v2/{repository}/{kind}/{pin_segment}", headers)
    if digest(data) != pin:
        raise ValueError("registry content digest mismatch")
    return data


def inspect(repo, index, supervisor=False):
    query = urllib.parse.urlencode({"service": "registry.docker.io", "scope": f"repository:{repo}:pull"})
    token = json.loads(get("https://auth.docker.io/token?" + query))["token"]
    headers = {"Authorization": "Bearer " + token, "Accept": ACCEPT}
    descriptor = json.loads(verified(repo, "manifests", index, headers))
    platforms = {}
    for entry in descriptor["manifests"]:
        platform = entry.get("platform", {})
        arch = platform.get("architecture")
        if platform.get("os") != "linux" or arch not in ("amd64", "arm64"):
            continue
        child = entry["digest"]
        if arch in platforms:
            raise ValueError("duplicate platform")
        manifest = json.loads(verified(repo, "manifests", child, headers))
        config = json.loads(verified(repo, "blobs", manifest["config"]["digest"], headers))
        labels = (config.get("config") or {}).get("Labels") or {}
        result = {"manifest": child, "revision": labels.get("org.opencontainers.image.revision")}
        if supervisor:
            layer = manifest["layers"][-2]
            data = verified(repo, "blobs", layer["digest"], headers)
            with tarfile.open(fileobj=io.BytesIO(data), mode="r:*") as archive:
                matches = [m for m in archive if m.name.lstrip("./") == "usr/local/bin/fossil-supervisord" and m.isfile()]
                if len(matches) != 1:
                    raise ValueError("supervisor missing from expected layer")
                binary = archive.extractfile(matches[0]).read()
            if PIN not in binary:
                raise ValueError("embedded worker pin mismatch")
            result.update(supervisorSha256=digest(binary), embeddedWorker=PIN.decode())
        platforms["linux/" + arch] = result
    if set(platforms) != {"linux/amd64", "linux/arm64"}:
        raise ValueError("missing platform")
    return {"repository": repo, "index": index, "platforms": platforms}


if __name__ == "__main__":
    print(json.dumps({
        "runtime": inspect(RUNTIME_REPO, RUNTIME, True),
        "rollback": inspect(RUNTIME_REPO, ROLLBACK, True),
        "embeddedWorker": inspect(WORKER_REPO, WORKER),
        "newerWorker": inspect(WORKER_REPO, NEW_WORKER),
    }, indent=2))
