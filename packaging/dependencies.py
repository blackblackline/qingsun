"""Generate the Windows desktop dependency inventory from the locked Cargo graph."""
import argparse
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def inventory() -> str:
    packages = {}
    raw = subprocess.check_output(
        ["cargo", "tree", "--locked", "-p", "apiclient-ui",
         "--target", "x86_64-pc-windows-msvc", "--edges", "normal,build",
         "--prefix", "none", "--format", "{p}|{l}"],
        cwd=ROOT, encoding="utf-8"
    )
    for line in raw.splitlines():
        package, license_id = line.removesuffix(" (*)").rsplit("|", 1)
        if package.startswith("apiclient-"):
            continue
        name, version = package.removesuffix(" (proc-macro)").split(" ", 1)
        if not re.fullmatch(r"[a-zA-Z0-9_-]+", name) or not re.fullmatch(r"v[0-9a-zA-Z.+_-]+", version):
            raise ValueError(f"Unexpected package source for {name}. Review before including.")
        packages[name, version[1:]] = license_id or "See crate license file"
    lines = [
        "# Windows dependency inventory", "",
        f"The locked Windows x64 desktop build uses {len(packages)} third-party Rust package versions, "
        "including build tools and procedural macros. The table lists the license expressions "
        "declared by the packages. Some packages offer more than one license.", "",
        "Run `python packaging/dependencies.py` after changing Cargo.lock. "
        "Review bundled native sources and third-party notices before distributing binaries. "
        "The NSIS installer compiler is a separate tool. Its terms are available "
        "[from the NSIS project](https://nsis.sourceforge.io/License).", "",
        "| Crate | Version | Declared license |", "| --- | --- | --- |",
    ]
    for (name, version), license_id in sorted(packages.items()):
        lines.append(f"| [{name}](https://crates.io/crates/{name}/{version}) | {version} | {license_id} |")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    path = ROOT / "docs/DEPENDENCIES.md"
    report = inventory()
    if args.check:
        if not path.is_file() or path.read_text(encoding="utf-8") != report:
            raise SystemExit("Run python packaging/dependencies.py to update the inventory.")
    else:
        path.write_text(report, encoding="utf-8", newline="\n")
    print(report.splitlines()[2])
