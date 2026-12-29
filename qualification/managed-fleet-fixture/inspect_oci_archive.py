#!/usr/bin/env python3
"""Verify and report the platform manifest in an unpublished OCI archive."""

import hashlib
import json
from pathlib import Path
import sys
import tarfile


def inspect_archive(path: Path, expected_platform: str) -> dict[str, str]:
    with tarfile.open(path, "r:*") as archive:
        members = {member.name.removeprefix("./"): member for member in archive.getmembers()}
        index_member = members.get("index.json")
        if index_member is None:
            raise ValueError("OCI archive has no root index.json")
        index_file = archive.extractfile(index_member)
        if index_file is None:
            raise ValueError("OCI archive index.json is not readable")
        index = json.load(index_file)
        matches: list[tuple[dict[str, str], dict[str, object]]] = []
        for descriptor in index.get("manifests", []):
            digest = descriptor.get("digest", "")
            if not digest.startswith("sha256:"):
                continue
            platform = descriptor.get("platform") or {}
            member = members.get(f"blobs/sha256/{digest.removeprefix('sha256:')}")
            if member is None:
                raise ValueError(f"OCI archive is missing manifest blob {digest}")
            manifest_file = archive.extractfile(member)
            if manifest_file is None:
                raise ValueError(f"OCI manifest blob {digest} is not readable")
            manifest_bytes = manifest_file.read()
            if hashlib.sha256(manifest_bytes).hexdigest() != digest.removeprefix("sha256:"):
                raise ValueError(f"OCI manifest digest mismatch for {digest}")
            manifest = json.loads(manifest_bytes)
            config_descriptor = manifest.get("config")
            if not isinstance(config_descriptor, dict):
                continue
            config_digest = config_descriptor.get("digest", "")
            if not config_digest.startswith("sha256:"):
                continue
            config_member = members.get(
                f"blobs/sha256/{config_digest.removeprefix('sha256:')}"
            )
            if config_member is None:
                raise ValueError(f"OCI archive is missing config blob {config_digest}")
            config_file = archive.extractfile(config_member)
            if config_file is None:
                raise ValueError(f"OCI config blob {config_digest} is not readable")
            config_bytes = config_file.read()
            if hashlib.sha256(config_bytes).hexdigest() != config_digest.removeprefix("sha256:"):
                raise ValueError(f"OCI config digest mismatch for {config_digest}")
            image_config = json.loads(config_bytes)
            image_platform = f"{image_config.get('os')}/{image_config.get('architecture')}"
            if platform and f"{platform.get('os')}/{platform.get('architecture')}" != image_platform:
                raise ValueError("OCI descriptor platform does not match image config")
            matches.append(({"digest": digest, "platform": image_platform}, manifest))

    if len(matches) != 1:
        raise ValueError(f"expected one image manifest in OCI archive; found {len(matches)}")
    identity, _ = matches[0]
    if identity["platform"] != expected_platform:
        raise ValueError(
            f"OCI archive platform {identity['platform']} does not match {expected_platform}"
        )
    archive_hash = hashlib.sha256()
    with path.open("rb") as archive_file:
        for chunk in iter(lambda: archive_file.read(1024 * 1024), b""):
            archive_hash.update(chunk)
    return {
        "archiveSha256": f"sha256:{archive_hash.hexdigest()}",
        "manifest": identity["digest"],
        "platform": identity["platform"],
    }


def main() -> None:
    if len(sys.argv) != 3:
        raise SystemExit("usage: inspect_oci_archive.py ARCHIVE PLATFORM")
    path = Path(sys.argv[1])
    print(json.dumps(inspect_archive(path, sys.argv[2]), sort_keys=True, indent=2))


if __name__ == "__main__":
    main()
