#!/usr/bin/env python3
"""Verify public registry content, source metadata and both embedded worker pins."""
import json
import runpy
import urllib.parse
from pathlib import Path

# Reuse the frozen verifier's bounded registry reads and content digest checks.
REGISTRY = runpy.run_path(str(Path(__file__).resolve().parents[1] / "agentlab-v1.0.10/verify-registry.py"))
RUNTIME = "sha256:bf8e4d97b95eedc21536fd34af349d03c7b35f72cc5130e55eb1375a51bd217d"
WORKER = "sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597"
NEW_WORKER = "sha256:a89ddfd96d967f9d640d6d1febe14eefed33e351a8bb0c9bd6ea0588c97ae434"
MERGE = "c1ab8266e44b69f28ecd3c411d598deb23bfabdb"
WORKER_SOURCE = "923ebebcd56431d8ab9116fb82149b503727d479"
SOURCE_URL = "https://github.com/CyanAutomation/rusty-fossil"


def verify_statement(statement, child, revision, run):
    if not any(s.get("digest", {}).get("sha256") == child.removeprefix("sha256:")
               for s in statement.get("subject", [])):
        raise ValueError("attestation subject mismatch")
    kind = statement["predicateType"]
    if kind == "https://spdx.dev/Document":
        if not statement["predicate"].get("spdxVersion", "").startswith("SPDX-"):
            raise ValueError("invalid SPDX document")
    elif kind == "https://slsa.dev/provenance/v1":
        details = statement["predicate"]["runDetails"]
        vcs = details["metadata"]["buildkit_metadata"]["vcs"]
        if vcs.get("revision") != revision or vcs.get("source") != SOURCE_URL:
            raise ValueError("provenance source mismatch")
        if details["builder"]["id"] != f"{SOURCE_URL}/actions/runs/{run}/attempts/1":
            raise ValueError("provenance workflow mismatch")
    else:
        raise ValueError("unexpected attestation type")
    return kind


def attestations(repo, index, revision, run):
    query = urllib.parse.urlencode({"service": "registry.docker.io", "scope": f"repository:{repo}:pull"})
    token = json.loads(REGISTRY["get"]("https://auth.docker.io/token?" + query))["token"]
    headers = {"Authorization": "Bearer " + token, "Accept": REGISTRY["ACCEPT"]}

    def manifest(pin):
        return json.loads(REGISTRY["verified"](repo, "manifests", pin, headers))

    entries = manifest(index)["manifests"]
    result = {}
    for item in entries:
        platform = item.get("platform", {})
        if platform.get("os") != "linux" or platform.get("architecture") not in ("amd64", "arm64"):
            continue
        arch = platform["architecture"]
        child = item["digest"]
        matches = [e for e in entries if e.get("annotations", {}).get("vnd.docker.reference.type") == "attestation-manifest"
                   and e["annotations"].get("vnd.docker.reference.digest") == child]
        if arch in result or len(matches) != 1:
            raise ValueError("missing or duplicate platform attestation")
        kinds = {}
        for layer in manifest(matches[0]["digest"])["layers"]:
            if "in-toto" not in layer.get("mediaType", ""):
                continue
            statement = json.loads(REGISTRY["verified"](repo, "blobs", layer["digest"], headers))
            kind = verify_statement(statement, child, revision, run)
            if kind in kinds:
                raise ValueError("duplicate attestation")
            kinds[kind] = layer["digest"]
        if set(kinds) != {"https://spdx.dev/Document", "https://slsa.dev/provenance/v1"}:
            raise ValueError("missing SBOM or provenance")
        result["linux/" + arch] = {"manifest": child, "attestations": kinds}
    if set(result) != {"linux/amd64", "linux/arm64"}:
        raise ValueError("missing platform")
    return result


def main():
    runtime_repo, worker_repo = REGISTRY["RUNTIME_REPO"], REGISTRY["WORKER_REPO"]
    images = {}
    for name, repo, index, source, run in (
        ("runtime", runtime_repo, RUNTIME, MERGE, "51859284990"),
        ("compatibleWorker", worker_repo, WORKER, WORKER_SOURCE, "51191100261"),
        ("newWorker", worker_repo, NEW_WORKER, MERGE, "51859284993"),
    ):
        info = REGISTRY["inspect"](repo, index, name == "runtime")
        if any(p["revision"] != source for p in info["platforms"].values()):
            raise ValueError("image revision mismatch")
        info["attestations"] = attestations(repo, index, source, run)
        images[name] = info
    print(json.dumps(images, indent=2))


if __name__ == "__main__":
    main()
