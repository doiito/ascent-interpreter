"""Exercise a WASI command and assemble its standalone CI artifact."""
from pathlib import Path
import hashlib
import json
import shutil
import subprocess
import tomllib

from release import MACRO_OUTPUT, OUTPUT

MODULE = "ascent-interpreter.wasm"
TARGET = "wasm32-wasip1"
ARTIFACT = Path("target/wasi")
GRAPH = OUTPUT.rstrip("\n")
MACROS = MACRO_OUTPUT.rstrip("\n")


def verify(result, status, expected, diagnostic):
    actual = result.stdout.rstrip("\n") if expected else result.stdout
    if (result.returncode != status or actual != expected
            or (diagnostic not in result.stderr if diagnostic else result.stderr != "")):
        raise SystemExit(f"unexpected WASI result: {result}")


def smoke(folder):
    runner = ["node", "--no-warnings", folder / "run-wasi.mjs", folder / MODULE]
    graph = folder / "examples/paths.dl"
    cases = [
        (["--max-rows", "9", "--max-bytes", "4096", graph], 0, GRAPH, ""),
        (["--profile", graph], 0, GRAPH, "path=Interpreter"),
        (["--expand-macros", folder / "examples/macros.dl"], 0, MACROS, ""),
        ([folder / "examples/macros.dl"], 1, "", "emit!"),
        (["--max-rows", "8", graph], 1, "", "budget exceeded"),
        (["--checked-arithmetic", "tests/support/overflow.dl"], 1, "", "integer overflow"),
        (["--jit", graph], 2, "", "JIT unavailable"),
        (["--layer-workers", "2", graph], 2, "", "single worker"),
        (["--join-workers", "2", graph], 2, "", "single worker"),
    ]
    for args, status, expected, diagnostic in cases:
        result = subprocess.run(runner + args, text=True, capture_output=True, timeout=30)
        verify(result, status, expected, diagnostic)
    print(f"Verified {len(cases)} WASI executions")


def inventory(folder):
    names = {"BUILD.json", MODULE, "run-wasi.mjs", "README.md", "LICENSE-APACHE", "LICENSE-MIT",
             "examples/paths.dl", "examples/macros.dl"}
    entries = list(folder.rglob("*"))
    if any(p.is_symlink() for p in entries):
        raise SystemExit("unexpected symlink in WASI artifact")
    found = {p.relative_to(folder).as_posix() for p in entries if p.is_file()}
    if found - {"SHA256SUMS"} != names:
        raise SystemExit("unexpected WASI artifact contents")
    return [folder / name for name in sorted(names)]


def assemble():
    folder = ARTIFACT
    if folder.is_symlink() or (folder.exists() and any(p.is_symlink() for p in folder.rglob("*"))):
        raise SystemExit("unexpected symlink in WASI output directory")
    (folder / "examples").mkdir(parents=True, exist_ok=True)
    shutil.copyfile(Path("target") / TARGET / "release" / MODULE, folder / MODULE)
    shutil.copyfile("scripts/run-wasi.mjs", folder / "run-wasi.mjs")
    for path in ["examples/paths.dl", "examples/macros.dl", "LICENSE-APACHE", "LICENSE-MIT", "README.md"]:
        shutil.copyfile(path, folder / path)
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    package = tomllib.loads(Path("Cargo.toml").read_text())["package"]
    info = {"target": TARGET, "commit": commit, "version": package["version"],
            "binary_sha256": hashlib.sha256((folder / MODULE).read_bytes()).hexdigest()}
    (folder / "BUILD.json").write_text(json.dumps(info, indent=2) + "\n")
    files = inventory(folder)
    smoke(folder)
    (folder / "SHA256SUMS").write_text("".join(
        f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.relative_to(folder)}\n" for p in files))
    subprocess.run(["sha256sum", "--check", "SHA256SUMS"], cwd=folder, check=True)


if __name__ == "__main__":
    assemble()
