#!/usr/bin/env python3
"""Package the local ARM64 candidate without publishing or changing frozen releases."""
import gzip
import hashlib
import io
import json
import re
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
VERSION = "1.0.10"
BUNDLE = ROOT / "deploy/compose" / ("v" + VERSION)
FILES = ("README.md", "bundle.lock.json", "compose.networks.yaml", "compose.pi.yaml",
         "compose.yaml", "fossil-release.sh", "network-preflight.py", "pi-worker-image",
         "release.version", "state-format")


def main():
    lock = json.loads((BUNDLE / "bundle.lock.json").read_text())
    if (lock["bundleVersion"] != VERSION or lock["releaseStatus"] != "candidate_local_arm64"
            or not re.fullmatch(r"sha256:[a-f0-9]{64}", lock["images"]["runtime"]["reference"])
            or lock["images"]["runtime"]["trustedPiWorkerReference"] != (BUNDLE / "pi-worker-image").read_text().strip()):
        raise ValueError("local candidate pins do not match")
    name = f"rusty-fossil-compose-v{VERSION}.tar.gz"
    destination = ROOT / "deploy/compose/releases" / name
    with destination.open("wb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as archive:
            for leaf in sorted(FILES):
                data = (BUNDLE / leaf).read_bytes()
                entry = tarfile.TarInfo(f"v{VERSION}/{leaf}")
                entry.size = len(data)
                entry.mode = 0o755 if leaf == "fossil-release.sh" else 0o644
                archive.addfile(entry, io.BytesIO(data))
    digest = hashlib.sha256(destination.read_bytes()).hexdigest()
    destination.with_name(name + ".sha256").write_text(f"{digest}  {name}\n")
    manifest = {"schemaVersion": 1, "bundleVersion": VERSION, "archive": name, "archiveSha256": digest,
                "stateFormat": lock["stateFormat"], "runtime": lock["images"]["runtime"]["reference"],
                "piWorker": lock["images"]["piWorker"]["reference"], "releaseStatus": lock["releaseStatus"]}
    (ROOT / "deploy/bootstrap/manifests" / f"v{VERSION}.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"{name}: {digest}")


if __name__ == "__main__":
    main()
