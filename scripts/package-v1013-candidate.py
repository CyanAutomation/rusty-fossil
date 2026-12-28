#!/usr/bin/env python3
"""Package the v1.0.13 fleet candidate deterministically."""
import gzip
import hashlib
import io
import json
import re
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
VERSION = "1.0.13"
BUNDLE = ROOT / "deploy/compose" / ("v" + VERSION)
FILES = (
    "README.md",
    "bundle.lock.json",
    "compose.managed-fleet.yaml",
    "compose.networks.yaml",
    "compose.pi.yaml",
    "compose.yaml",
    "fossil-release.sh",
    "network-preflight.py",
    "pi-worker-image",
    "release.version",
    "state-format",
)
RUNTIME = "cyanautomation/rusty-fossil@sha256:22a58021a2752de87588f24844793e3f01aa012feea393e9ac3837341ab0b3e6"
WORKER = "docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597"


def main():
    lock = json.loads((BUNDLE / "bundle.lock.json").read_text(encoding="utf-8"))
    runtime = lock["images"]["runtime"]
    worker = lock["images"]["piWorker"]["reference"]
    managed = (BUNDLE / "compose.managed-fleet.yaml").read_text(encoding="utf-8")
    pi = (BUNDLE / "compose.pi.yaml").read_text(encoding="utf-8")
    compose_text = "\n".join((BUNDLE / file).read_text(encoding="utf-8")
                               for file in FILES if file.endswith(".yaml"))
    image_references = re.findall(r"^\s*image:\s*(\S+)", compose_text, flags=re.MULTILINE)
    if (lock["bundleVersion"] != VERSION
            or lock["sourceCommit"] != "4461d1d253c4aeaaec08988f80905d5881db64ac"
            or lock["stateFormat"] != "rusty-fossil-sqlite-v10"
            or lock["releaseStatus"] != "candidate_qualification_pending"
            or runtime["reference"] != RUNTIME
            or runtime["trustedPiWorkerReference"] != worker
            or worker != WORKER
            or worker != (BUNDLE / "pi-worker-image").read_text(encoding="utf-8").strip()
            or worker != (ROOT / "crates/fossil-storage/src/pi-worker-release-image.txt").read_text(encoding="utf-8").strip()
            or any(RUNTIME not in (BUNDLE / file).read_text(encoding="utf-8")
                   for file in ("compose.yaml", "compose.pi.yaml", "compose.managed-fleet.yaml"))
            or "SOYUZ_WORKER_API_TOKEN_FILE" in managed
            or "soyuz_worker_api_token" in managed
            or "CLOUDFLARE_QUEUE_TOKEN" in managed
            or "FOSSIL_GATEWAY_SIGNING_KEY_FILE: /run/secrets/fossil_gateway_broker_signing_key" not in pi
            or "target: /run/rusty-fossil/gateway-ca.pem" in pi
            or not image_references
            or any("@sha256:" not in reference for reference in image_references)):
        raise ValueError("fleet candidate pins or Compose security settings do not match")

    name = f"rusty-fossil-compose-v{VERSION}.tar.gz"
    destination = ROOT / "deploy/compose/releases" / name
    destination.parent.mkdir(parents=True, exist_ok=True)
    with destination.open("wb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as archive:
            for leaf in sorted(FILES):
                data = (BUNDLE / leaf).read_bytes()
                entry = tarfile.TarInfo(f"v{VERSION}/{leaf}")
                entry.size = len(data)
                entry.mode = 0o755 if leaf == "fossil-release.sh" else 0o644
                archive.addfile(entry, io.BytesIO(data))
    digest = hashlib.sha256(destination.read_bytes()).hexdigest()
    destination.with_name(name + ".sha256").write_text(f"{digest}  {name}\n", encoding="utf-8")
    manifest = {
        "schemaVersion": 1,
        "bundleVersion": VERSION,
        "archive": name,
        "archiveSha256": digest,
        "stateFormat": lock["stateFormat"],
        "runtime": runtime["reference"],
        "piWorker": worker,
        "releaseStatus": lock["releaseStatus"],
    }
    (ROOT / "deploy/bootstrap/manifests" / f"v{VERSION}.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )
    print(f"{name}: {digest}")


if __name__ == "__main__":
    main()
