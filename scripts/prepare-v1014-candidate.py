#!/usr/bin/env python3
"""Package a verified feature image as a new candidate in an empty output directory.

The release workflow verifies the image attestation and platform manifests before
calling this script. This script never publishes or signs anything.
"""
import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import re
import tarfile


ROOT = Path(__file__).resolve().parents[1]
VERSION = "1.0.14"
TEMPLATE = ROOT / "deploy/compose/v1.0.13"
OLD_RUNTIME = "cyanautomation/rusty-fossil@sha256:22a58021a2752de87588f24844793e3f01aa012feea393e9ac3837341ab0b3e6"
WORKER = ("docker.io/cyanautomation/rusty-fossil-pi-worker@"
          "sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597")
FILES = (
    "README.md", "bundle.lock.json", "compose.managed-fleet.yaml",
    "compose.networks.yaml", "compose.pi.yaml", "compose.yaml", "fossil-release.sh",
    "network-preflight.py", "pi-worker-image", "release.version", "state-format",
)
STATUS = "candidate_qualification_pending"


def validate(evidence):
    if set(evidence) != {"sourceCommit", "runtimeIndex", "platformDigests", "workflowRun"}:
        raise ValueError("unexpected candidate evidence fields")
    if not re.fullmatch(r"[0-9a-f]{40}", evidence["sourceCommit"]):
        raise ValueError("sourceCommit must be a full commit SHA")
    digests = evidence["platformDigests"]
    if not isinstance(digests, dict) or set(digests) != {"linux/amd64", "linux/arm64"}:
        raise ValueError("both native platform digests are required")
    values = [evidence["runtimeIndex"], *digests.values()]
    if any(not isinstance(value, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", value)
           for value in values) or len(set(values)) != 3:
        raise ValueError("distinct immutable index and platform digests are required")
    if evidence["runtimeIndex"] in (OLD_RUNTIME.split("@")[1],
            "sha256:71bfa28c1b32ee9c104ae37615ab5f2ae9198600553f0eea84d0012c54489a24"):
        raise ValueError("an ordinary or frozen runtime cannot be used")
    if not re.fullmatch(r"https://github\.com/CyanAutomation/rusty-fossil/actions/runs/[1-9][0-9]*",
                        evidence["workflowRun"]):
        raise ValueError("workflowRun must identify the repository's Actions run")


def prepare(evidence, output):
    validate(evidence)
    output = Path(output)
    archive_name = f"rusty-fossil-compose-v{VERSION}.tar.gz"
    manifest_name = f"rusty-fossil-release-manifest-v{VERSION}.json"
    destinations = [output / name for name in (archive_name, archive_name + ".sha256", manifest_name)]
    if any(path.exists() for path in destinations):
        raise FileExistsError("candidate output already exists")
    if not output.is_dir():
        raise ValueError("output directory must already exist")

    old = json.loads((TEMPLATE / "bundle.lock.json").read_text(encoding="utf-8"))
    worker = old["images"]["piWorker"]
    if (worker["reference"] != WORKER or
            (ROOT / "crates/fossil-storage/src/pi-worker-release-image.txt").read_text().strip() != WORKER):
        raise ValueError("trusted worker pin changed")
    runtime = "cyanautomation/rusty-fossil@" + evidence["runtimeIndex"]
    lock = {
        "formatVersion": 1, "bundleVersion": VERSION, "releaseStatus": STATUS,
        "stateFormat": old["stateFormat"], "sourceCommit": evidence["sourceCommit"],
        "images": {
            "runtime": {
                "reference": runtime, "platforms": ["linux/amd64", "linux/arm64"],
                "digestKind": "registry index", "platformDigests": evidence["platformDigests"],
                "workflowRun": evidence["workflowRun"], "provenance": "GitHub signed attestation",
                "sbom": "SPDX", "trustedPiWorkerReference": WORKER,
                "embeddedWorkerVerifiedOn": ["linux/amd64", "linux/arm64"],
                "buildProfile": "managed-fleet-qualification",
            },
            "piWorker": worker,
        },
        "execution": old["execution"], "managedFleet": old["managedFleet"],
        "qualification": {"replayDiagnostic": "see_source_ci", "hostInstall": "pending_separate_approval",
                          "positiveExecution": "pending_separate_approval",
                          "physicalTwoHostQualification": "pending"},
        "rollback": old["rollback"],
    }
    contents = {}
    for name in FILES:
        contents[name] = (TEMPLATE / name).read_text(encoding="utf-8")
    for name in ("compose.yaml", "compose.pi.yaml", "compose.managed-fleet.yaml"):
        if contents[name].count(OLD_RUNTIME) != 1:
            raise ValueError(f"unexpected runtime pin in {name}")
        contents[name] = contents[name].replace(OLD_RUNTIME, runtime)
    if contents["release.version"].strip() != "1.0.13":
        raise ValueError("unexpected template version")
    contents["release.version"] = VERSION + "\n"
    guard = '  [[ "$transport" == direct-pull || "$transport" == managed-fleet ]] || fail "--transport must be direct-pull or managed-fleet"'
    if contents["fossil-release.sh"].count(guard) != 1:
        raise ValueError("candidate transport guard could not be installed")
    contents["fossil-release.sh"] = contents["fossil-release.sh"].replace(
        guard, guard + '\n  [[ "$transport" == managed-fleet ]] || fail "v1.0.14 candidate requires managed-fleet transport"')
    contents["bundle.lock.json"] = json.dumps(lock, indent=2) + "\n"
    contents["README.md"] = (
        "# Rusty Fossil managed fleet candidate 1.0.14\n\n"
        "This candidate contains the feature-enabled qualification runtime. "
        "Installation requires a unique project and explicit candidate approval. "
        "The managed fleet profile starts with execution disabled. "
        "A separately reviewed fixture configuration and host approvals are required for execution.\n\n"
        "Keep SQLite v10 and the matching identity together. Pause and drain before rollback. "
        "Older v8 binaries require a verified matching v8 database restore.\n"
    )
    for name in ("compose.yaml", "compose.pi.yaml", "compose.managed-fleet.yaml"):
        if runtime not in contents[name] or OLD_RUNTIME in contents[name]:
            raise ValueError("runtime replacement failed")
    raw = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as archive:
            for name in sorted(FILES):
                data = contents[name].encode()
                entry = tarfile.TarInfo(f"v{VERSION}/{name}")
                entry.size = len(data)
                entry.mode = 0o755 if name == "fossil-release.sh" else 0o644
                archive.addfile(entry, io.BytesIO(data))
    data = raw.getvalue()
    digest = hashlib.sha256(data).hexdigest()
    manifest = {"schemaVersion": 1, "bundleVersion": VERSION, "archive": archive_name,
                "archiveSha256": digest, "stateFormat": lock["stateFormat"], "runtime": runtime,
                "piWorker": WORKER, "releaseStatus": STATUS}
    for path, payload in zip(destinations, (data, f"{digest}  {archive_name}\n".encode(),
                                           (json.dumps(manifest, indent=2) + "\n").encode())):
        with path.open("xb") as target:
            target.write(payload)
    return destinations


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    prepare(json.loads(args.evidence.read_text(encoding="utf-8")), args.output)


if __name__ == "__main__":
    main()
