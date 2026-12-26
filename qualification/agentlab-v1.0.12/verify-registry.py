#!/usr/bin/env python3
"""Verify the candidate's published runtime and compatible worker."""
import json
import runpy
from pathlib import Path

previous = runpy.run_path(str(Path(__file__).resolve().parents[1] / "agentlab-v1.0.11/verify-registry.py"))
registry = previous["REGISTRY"]
RUNTIME = "sha256:2004ac409d9349315995c937d8d4b8f2eba10fe86c081888b9e4509b36741613"
SOURCE = "18ed14161a16815bea443d492756784892460d5f"


def main():
    result = {}
    for name, repo, pin, revision, run in (
        ("runtime", registry["RUNTIME_REPO"], RUNTIME, SOURCE, "51986263263"),
        ("worker", registry["WORKER_REPO"], previous["WORKER"], previous["WORKER_SOURCE"], "51191100261"),
    ):
        info = registry["inspect"](repo, pin, name == "runtime")
        if any(platform["revision"] != revision for platform in info["platforms"].values()):
            raise ValueError("image revision mismatch")
        info["attestations"] = previous["attestations"](repo, pin, revision, run)
        result[name] = info
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
