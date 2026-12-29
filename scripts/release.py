"""Build, check and publish the two Linux CLI archives for one release."""
import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import tomllib

NAME = "ascent-interpreter"
TARGETS = {"x86_64-unknown-linux-gnu": 62, "aarch64-unknown-linux-musl": 183}
DIST = Path("target/dist")
LIMIT = 64 * 1024 * 1024
SUMS = "SHA256SUMS"
EXAMPLE = "examples/paths.dl"
MACRO_EXAMPLE = "examples/macros.dl"
SHARED_EXAMPLE = "examples/shared.dl"
MACRO_OUTPUT = """edge (3 tuples):
  (1, 2)
  (2, 3)
  (3, 4)

mirror (2 tuples):
  (3, 1)
  (4, 2)

two_hop (2 tuples):
  (1, 3)
  (2, 4)
"""
OUTPUT = """edge (3 tuples):
  (1, 2)
  (2, 3)
  (3, 4)

path (6 tuples):
  (1, 2)
  (1, 3)
  (1, 4)
  (2, 3)
  (2, 4)
  (3, 4)
"""


def require(valid, message):
    if not valid:
        raise ValueError(message)


def version(manifest, lock, ref=None):
    package = manifest["package"]
    v = package["version"]
    number = r"(?:0|[1-9][0-9]*)"
    part = rf"(?:{number}|[0-9]*[A-Za-z-][A-Za-z0-9-]*)"
    pattern = rf"{number}\.{number}\.{number}(?:-{part}(?:\.{part})*)?"
    require(package["name"] == NAME and len(v) <= 80 and re.fullmatch(pattern, v),
            "expected a release version without build metadata")
    require([p["version"] for p in lock["package"] if p["name"] == NAME] == [v],
            "Cargo.lock does not match Cargo.toml")
    tag = "v" + v
    require(ref is None or ref == "refs/tags/" + tag, f"expected tag {tag}, got {ref!r}")
    return tag


def tag_ref(event, ref):
    """Branch, pull request and manual builds only produce Actions artifacts."""
    if event == "workflow_dispatch":
        return None
    if event == "push" and ref.startswith("refs/heads/"):
        return None
    if event == "pull_request" and ref.startswith("refs/pull/"):
        return None
    require(event in ("push", "release") and ref.startswith("refs/tags/"),
            "unexpected event or ref")
    return ref


def metadata():
    event = os.environ.get("GITHUB_EVENT_NAME", "workflow_dispatch")
    ref = tag_ref(event, os.environ.get("GITHUB_REF", ""))
    tag = version(tomllib.loads(Path("Cargo.toml").read_text()),
                  tomllib.loads(Path("Cargo.lock").read_text()), ref)
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    if "GITHUB_SHA" in os.environ:
        event_sha = subprocess.check_output(
            ["git", "rev-parse", "--verify", os.environ["GITHUB_SHA"] + "^{commit}"], text=True).strip()
        require(commit == event_sha, "checkout differs from event commit")
    print(f"{tag} at {commit} ({event})", flush=True)
    return tag, commit


def base(tag, target):
    return f"{NAME}-{tag}-{target}"


def contents(tag, commit, target, binary):
    require(binary[:6] == b"\x7fELF\x02\x01" and int.from_bytes(binary[18:20], "little") == TARGETS[target],
            f"expected a 64-bit Linux binary for {target}")
    info = dict(tag=tag, commit=commit, target=target, license="MIT OR Apache-2.0",
                repository="https://github.com/doiito/ascent-interpreter",
                binary_sha256=hashlib.sha256(binary).hexdigest())
    return {NAME: binary, "BUILD.json": (json.dumps(info, indent=2) + "\n").encode(),
            **{p: Path(p).read_bytes() for p in ("README.md", "CHANGELOG.md", "LICENSE-MIT", "LICENSE-APACHE", EXAMPLE, MACRO_EXAMPLE, SHARED_EXAMPLE)}}


def archive(tag, commit, target, binary):
    files = contents(tag, commit, target, binary)
    require(sum(map(len, files.values())) < LIMIT, "release files too large")
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w") as tar:
        for name, data in files.items():
            item = tarfile.TarInfo(base(tag, target) + "/" + name)
            item.size = len(data)
            item.mode = 0o755 if name == NAME else 0o644
            tar.addfile(item, io.BytesIO(data))
    require(raw.tell() <= LIMIT, "archive too large")
    return gzip.compress(raw.getvalue(), compresslevel=9, mtime=0)


def read_archive(path, tag, commit, target):
    require(not path.is_symlink() and path.is_file() and path.stat().st_size <= LIMIT,
            f"missing or oversized archive {path}")
    with gzip.open(path, "rb") as gz:
        raw = gz.read(LIMIT + 1)
    require(len(raw) <= LIMIT, "oversized uncompressed archive")
    # Never extract paths supplied by a downloaded archive.
    root = base(tag, target) + "/"
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as tar:
        member = tar.next()
        require(member and member.isfile() and member.name == root + NAME and 0 < member.size <= LIMIT,
                "missing release executable")
        binary = tar.extractfile(member).read()
        for name, data in contents(tag, commit, target, binary).items():
            require(member and member.isfile() and member.name == root + name
                    and member.mode == (0o755 if name == NAME else 0o644)
                    and member.size == len(data) and tar.extractfile(member).read() == data,
                    f"invalid member {name}")
            member = tar.next()
        require(member is None, "unexpected archive members")
    return binary


def smoke(binary, target):
    arch = target.split("-")[0]
    runner = [] if arch == "x86_64" else [os.environ["ASCENT_ARM64_RUNNER"]]
    with tempfile.TemporaryDirectory(dir="target") as tmp:
        program = Path(tmp) / NAME
        program.write_bytes(binary)
        program.chmod(0o755)
        for jit in (False, True):
            flags = ["--jit-stats"] if jit else []
            result = subprocess.run([*runner, str(program), "--profile", *flags, EXAMPLE],
                                    capture_output=True, check=True, text=True, timeout=60)
            require(result.stdout == OUTPUT, "unexpected transitive closure")
            require(result.stderr.count("path=Jit ") == (2 if jit else 0), "unexpected JIT path")
            if jit:
                require(f"JIT {arch} compiled=2 cache_hits=0 fallback=0" in result.stderr.splitlines(),
                        "missing native execution evidence")
            else:
                require("adjacency_builds=1 adjacency_reuses=2" in result.stderr, "missing index reuse")
            result = subprocess.run([*runner, str(program), "--profile", *flags,
                                     "--expand-macros", MACRO_EXAMPLE],
                                    capture_output=True, check=True, text=True, timeout=60)
            require(result.stdout == MACRO_OUTPUT, "unexpected macro expansion result")
            require(result.stderr.count("path=Jit ") == int(jit), "unexpected macro JIT path")
            if jit:
                require(f"JIT {arch} compiled=1 cache_hits=0 fallback=0" in result.stderr.splitlines(),
                        "missing macro native execution evidence")
            print(f"{target} jit={jit} verified six reachable pairs and local macros")

        ring = Path(tmp) / "ring.dl"
        ring.write_text("".join(f"relation r{i}(i32); r{(i + 1) % 128}(x) <-- r{i}(x);\n"
                                for i in range(128)) + "r1(8);\n")
        whole, split = [
            subprocess.run([*runner, str(program), "--jit-stats", *flags, ring],
                           capture_output=True, check=True, text=True, timeout=60)
            for flags in (["--no-segments"], ["--jit-workers", "2"])
        ]
        require(split.stdout == whole.stdout and split.stdout.count("  (8)\n") == 128,
                "unexpected segmented ring output")
        for result in (whole, split):
            require(f"JIT {arch} compiled=1 cache_hits=0 fallback=0" in result.stderr.splitlines(),
                    "ring did not execute as one compiled stratum")
        require("segmented_strata=" not in whole.stderr and
                "segmented_strata=1 segment_hits=0 segments_compiled=4" in split.stderr and
                "compile_workers=2" in split.stderr, "missing segment execution evidence")
        print(f"{target} verified four compiled segments against a whole-stratum entry")

        serial = subprocess.run([*runner, str(program), "--no-compact-joins", SHARED_EXAMPLE],
                                capture_output=True, check=True, text=True, timeout=60)
        batch = subprocess.run([*runner, str(program), "--profile", "--layer-workers", "4", SHARED_EXAMPLE],
                               capture_output=True, check=True, text=True, timeout=60)
        require(serial.stdout == batch.stdout and "less (6 tuples):" in batch.stdout,
                "parallel output differs from the generic interpreter")
        for evidence in ("parallel_strata=4 peak_layer_workers=4 layer_capacity_fallbacks=0",
                         "adjacency_builds=1 adjacency_reuses=3 snapshot_reuses=6", "pruned_probes=4084"):
            require(evidence in batch.stderr, f"missing batch evidence: {evidence}")
        print(f"{target} verified ordered parallel output and shared index")


def package(tag, commit, target, folder=DIST):
    binary = Path("target", target, "release", NAME).read_bytes()
    folder.mkdir(exist_ok=True, parents=True)
    path = folder / (base(tag, target) + ".tar.gz")
    path.write_bytes(archive(tag, commit, target, binary))
    smoke(read_archive(path, tag, commit, target), target)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify(tag, commit, folder=DIST, *, create=False):
    packages = [folder / (base(tag, t) + ".tar.gz") for t in TARGETS]
    sums = folder / SUMS
    expected = packages if create else [*packages, sums]
    require(set(folder.iterdir()) == set(expected), "unexpected or missing release files")
    for path, target in zip(packages, TARGETS):
        read_archive(path, tag, commit, target)
    data = "".join(f"{digest(path)}  {path.name}\n" for path in sorted(packages))
    if create:
        sums.write_text(data)
    require(not sums.is_symlink() and sums.is_file() and sums.stat().st_size == len(data)
            and sums.read_bytes() == data.encode(), "invalid SHA256SUMS")
    print(data, end="")
    return [*packages, sums]


def gh(*args, allow_missing=False):
    result = subprocess.run(["gh", *args], capture_output=True, text=True, timeout=180)
    if allow_missing and result.returncode and result.stderr.strip() == "release not found":
        return None
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "GitHub CLI failed")
    return result.stdout


def check_remote_tag(repo, tag, commit):
    obj = json.loads(gh("api", f"repos/{repo}/git/ref/tags/{tag}"))["object"]
    for _ in range(8):
        if obj["type"] != "tag":
            break
        obj = json.loads(gh("api", f"repos/{repo}/git/tags/{obj['sha']}"))["object"]
    require(obj["type"] == "commit" and obj["sha"] == commit, "remote tag no longer points to this commit")


def missing_assets(release, files):
    remote = {entry["name"]: entry for entry in release["assets"]}
    missing = []
    for path in files:
        asset = remote.get(path.name)
        if asset is None:
            missing.append(path)
        else:
            require(asset["state"] == "uploaded" and asset.get("digest") == "sha256:" + digest(path),
                    f"refusing to replace {path.name}")
    require(not missing or not release.get("immutable"), "immutable release is missing files")
    return missing


def publish(tag, commit, event, ref, repo, files):
    require(tag_ref(event, ref) == "refs/tags/" + tag, "publication requires a matching tag event")
    check_remote_tag(repo, tag, commit)
    args = ["--repo", repo]
    current = gh("release", "view", tag, *args, "--json", "isDraft", allow_missing=True)
    endpoint = f"repos/{repo}/releases/tags/{tag}"
    if current is None:
        require(event == "push", "published release was removed")
        flags = ["--prerelease", "--latest=false"] if "-" in tag else []
        # The CLI uploads the files to a draft before making the release public.
        gh("release", "create", tag, *args, "--verify-tag", "--generate-notes", *flags, *map(str, files))
    else:
        require(not json.loads(current)["isDraft"], "review the existing draft before retrying")
        missing = missing_assets(json.loads(gh("api", endpoint)), files)
        if missing:
            gh("release", "upload", tag, *args, *map(str, missing))
    release = json.loads(gh("api", endpoint))
    require(not missing_assets(release, files), "published assets incomplete")
    print(release["html_url"])


def rehearse(tag, commit, folder):
    for target in TARGETS:
        package(tag, commit, target, folder)
    verify(tag, commit, folder, create=True)
    verify(tag, commit, folder)
    subprocess.run(["sha256sum", "--check", SUMS], cwd=folder, check=True)


def main():
    parser = argparse.ArgumentParser()
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("version")
    commands.add_parser("package").add_argument("target", choices=TARGETS)
    commands.add_parser("assemble")
    commands.add_parser("rehearse")
    commands.add_parser("publish")
    args = parser.parse_args()
    tag, commit = metadata()
    if args.action == "package":
        package(tag, commit, args.target)
    elif args.action == "assemble":
        verify(tag, commit, create=True)
    elif args.action == "rehearse":
        with tempfile.TemporaryDirectory(dir="target") as folder:
            rehearse(tag, commit, Path(folder))
    elif args.action == "publish":
        publish(tag, commit, os.environ["GITHUB_EVENT_NAME"], os.environ["GITHUB_REF"],
                os.environ["GITHUB_REPOSITORY"], verify(tag, commit))


if __name__ == "__main__":
    main()
