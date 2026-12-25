#!/usr/bin/env python3
"""Build a qualification-only installer from the reviewed merged candidate."""
import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import tarfile

ROOT = Path(__file__).resolve().parents[2]
BASE = ROOT / "deploy/compose/v1.0.10"
BOOTSTRAP = ROOT / "deploy/bootstrap/install-rusty-fossil.sh"
MERGE = "2c29c5ff535a98e13ac00cffe6f5bee476123a4d"
RUNTIME = "cyanautomation/rusty-fossil@sha256:d1c087f505edb865c4fc53d47e1df3a3cab50ba2d355c2b2b6f81aba29cfb3ac"
WORKER = "docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597"
LOCAL = "sha256:2185e2ff1e45be30dfe6aa402c3d58b3c3510e1fc4ceaca4d90e09b5ae0f4bad"
STATUS = "candidate_published_qualification_pending"
FILES = ("README.md", "bundle.lock.json", "compose.networks.yaml", "compose.pi.yaml",
         "compose.yaml", "fossil-release.sh", "network-preflight.py", "pi-worker-image",
         "release.version", "state-format")
SOURCE_HASHES = {
    "bootstrap": "237eca4da7b35bb6b35a13d41a1bc634accd50479a92dc53915fb5fbe6af0a49",
    "README.md": "924bd0da0d95e04d6a44d0a6c8c7a7385c2ed351df78f14a534bc9f89b7d508e",
    "bundle.lock.json": "5a7f53d6dc581857fb33ab0e28f76eca6badba5168d15abc247b0b6b2b06bb9e",
    "compose.networks.yaml": "3eb65c2426bdc34fb267cde2691828feaa361d97dbad30d49176ae1adf01791f",
    "compose.pi.yaml": "25acfb3ffab936d4e9523149ae36207ba4a42c511de8a900c8cb6b60fa4782fa",
    "compose.yaml": "84a597038cbf67f5401499f54bd900d950fff7cc9e452912e6cb6ee0eaeb31db",
    "fossil-release.sh": "450f6351fd16095e944e1eb71ad643f75d3d5ddec33849198fe0b9afc2e5a15f",
    "network-preflight.py": "a649704a36599894ae447fb830eee9732de1f9473c788c1350e0418676a36c8e",
    "pi-worker-image": "b664cae05a6156fb21ad06f659f57764c046df73a945efcde80b65317dc1de37",
    "release.version": "00251bee1d03f658c2324926785a996dd040dff16bf993b2c520a20edbba72c8",
    "state-format": "84c9cc1bc7a38fed75277f0fd5cf1dd57004b1b8b13059f65eeb159d55cc7c69",
}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def replace_once(text, old, new):
    if text.count(old) != 1:
        raise ValueError("reviewed source does not match the expected replacement")
    return text.replace(old, new, 1)


def replace_section(text, start, end, replacement):
    if text.count(start) != 1 or text.count(end) != 1:
        raise ValueError("reviewed source does not match the expected section")
    first, last = text.index(start), text.index(end, text.index(start))
    return text[:first] + replacement + text[last:]


def source_files():
    result = {}
    for name, expected in SOURCE_HASHES.items():
        path = BOOTSTRAP if name == "bootstrap" else BASE / name
        data = path.read_bytes()
        if sha(data) != expected:
            raise ValueError("source hash mismatch for " + name)
        result[name] = data.decode("utf-8")
    return result


def prepare_contents():
    files = source_files()
    for name in ("compose.yaml", "compose.pi.yaml"):
        if LOCAL not in files[name]:
            raise ValueError("local image reference missing")
        files[name] = files[name].replace(LOCAL, RUNTIME)
    files["compose.pi.yaml"] = files["compose.pi.yaml"].replace(
        "/srv/rusty-fossil-pi", "${FOSSIL_QUALIFICATION_PI_ROOT:?Set a fresh isolated qualification directory}")
    lock = json.loads(files["bundle.lock.json"])
    lock["releaseStatus"] = STATUS
    lock["sourceCommit"] = MERGE
    lock["images"]["runtime"].update({
        "reference": RUNTIME, "sourceCommit": MERGE, "platforms": ["linux/amd64", "linux/arm64"],
        "digestKind": "registry index", "platformDigests": {
            "linux/amd64": "sha256:a310d02caf4946aba8e2117cdb9a9950e6ee286e4146a2f92e31b7136c024bf4",
            "linux/arm64": "sha256:c9143778bfde4579a5975284123e2622ed49acc0122d51d16a9f74769f576ed5",
        },
    })
    evidence = lock["buildEvidence"]
    lock["buildEvidence"] = {
        "sourceTreeSha256": evidence["sourceTreeSha256"],
        "sourceTreeHashMethod": evidence["sourceTreeHashMethod"],
        "scope": "Published runtime verified by registry manifest and CI",
        "workflowRun": "https://github.com/CyanAutomation/rusty-fossil/actions/runs/51827174595",
    }
    files["bundle.lock.json"] = json.dumps(lock, indent=2) + "\n"
    files["README.md"] = (
        "# Agentlab qualification bundle 1.0.10\n\n"
        "This derived bundle is for a separately approved isolated qualification. "
        "It is not a qualified release. Queue intake is paused and execution is disabled. "
        "Preload the exact runtime and worker indexes before using the installer. "
        "Use a fresh project, private data directory and free loopback port.\n"
    )
    helper = files["fossil-release.sh"].replace("--local-candidate", "--published-candidate")
    helper = helper.replace("local_candidate", "published_candidate")
    pin_check = '''check_published_candidate() {
  local bundle="$1"
  [[ "$(cat "$bundle/release.version")" == 1.0.10 ]] || fail "qualification requires v1.0.10"
  [[ "$(engine_platform)" == linux/arm64 ]] || fail "qualification requires Linux ARM64"
  python3 - "$bundle" "${DOCKER_BIN:-docker}" <<'PY'
import json, subprocess, sys
from pathlib import Path
bundle, docker = Path(sys.argv[1]), sys.argv[2]
lock = json.loads((bundle / "bundle.lock.json").read_text())
runtime, worker = lock["images"]["runtime"]["reference"], lock["images"]["piWorker"]["reference"]
if (lock["releaseStatus"] != "@@STATUS@@" or runtime != "@@RUNTIME@@"
        or worker != "@@WORKER@@"
        or lock["images"]["runtime"]["trustedPiWorkerReference"] != worker
        or (bundle / "pi-worker-image").read_text().strip() != worker):
    sys.exit("qualification pins do not match")
for pin in (runtime, worker):
    result = subprocess.check_output([docker, "image", "inspect", pin, "--format",
        "{{json .RepoDigests}} {{.Os}}/{{.Architecture}}"], text=True).strip()
    digests, platform = result.rsplit(" ", 1)
    normalized = lambda value: value.removeprefix("docker.io/")
    if platform != "linux/arm64" or normalized(pin) not in [
            normalized(value) for value in (json.loads(digests) or [])]:
        sys.exit("exact published ARM64 image is not preloaded")
PY
}

'''.replace("@@STATUS@@", STATUS).replace("@@RUNTIME@@", RUNTIME).replace("@@WORKER@@", WORKER)
    helper = replace_section(helper, "check_published_candidate() {", "check_fresh_candidate_project() {", pin_check)
    helper = replace_once(helper, '    preflight) (($# == 0))', '''    verify-qualification-pins) (($# == 0)) || fail "unexpected options"; check_published_candidate "$BUNDLE_DIR" ;;
    preflight) (($# == 0))''')
    files["fossil-release.sh"] = helper
    bootstrap = files.pop("bootstrap")
    bootstrap = replace_section(bootstrap, "def local_candidate_check(", "def install_identity(", '''def local_candidate_check(staged, env, manifest):
    if manifest["releaseStatus"] == "candidate_published_qualification_pending":
        command([str(staged / "fossil-release.sh"), "verify-qualification-pins"], env)


''')
    bootstrap = replace_once(bootstrap,
        'files = FILES | LOCAL_CANDIDATE_FILES if manifest["releaseStatus"] == "candidate_local_arm64" else FILES',
        'files = FILES | LOCAL_CANDIDATE_FILES if manifest["releaseStatus"] == "candidate_published_qualification_pending" else FILES')
    bootstrap = replace_once(bootstrap,
        'if manifest["releaseStatus"] == "candidate_local_arm64" and not (args.manifest_file and args.allow_candidate):',
        'if manifest["releaseStatus"] != "qualified" and not (args.manifest_file and args.allow_candidate):')
    bootstrap = replace_once(bootstrap, 'fail("local candidate requires offline files and explicit --allow-candidate")',
                             'fail("candidate requires offline files and explicit --allow-candidate")')
    bootstrap = replace_once(bootstrap,
        'options = ["--local-candidate"] if manifest["releaseStatus"] == "candidate_local_arm64" else []',
        'options = ["--published-candidate"] if manifest["releaseStatus"] == "candidate_published_qualification_pending" else []')
    files["bootstrap"] = bootstrap
    return files


def build(output):
    contents = prepare_contents()
    output.mkdir(mode=0o700, parents=False, exist_ok=False)
    archive_name = "rusty-fossil-compose-v1.0.10.tar.gz"
    archive = output / archive_name
    with archive.open("wb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as tar:
            for name in sorted(FILES):
                data = contents[name].encode()
                item = tarfile.TarInfo("v1.0.10/" + name)
                item.size = len(data)
                item.mode = 0o755 if name == "fossil-release.sh" else 0o644
                tar.addfile(item, io.BytesIO(data))
    manifest = {"schemaVersion": 1, "bundleVersion": "1.0.10", "archive": archive_name,
                "archiveSha256": sha(archive.read_bytes()), "stateFormat": "rusty-fossil-sqlite-v8",
                "runtime": RUNTIME, "piWorker": WORKER, "releaseStatus": STATUS}
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    installer = output / "install-rusty-fossil-qualification.sh"
    installer.write_text(contents["bootstrap"])
    installer.chmod(0o700)
    (output / "manifest.sha256").write_text(sha((output / "manifest.json").read_bytes()) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path, help="new directory for the qualification files")
    args = parser.parse_args()
    build(args.output)
