"""Prepare a local source candidate from the current tree without Git history or user data."""
import argparse
import hashlib
from pathlib import Path, PurePosixPath
import re
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[1]
REQUIRED = {
    "Cargo.lock", "Cargo.toml", "rust-toolchain.toml", ".cargo/config.toml",
    ".gitignore", ".gitattributes", "LICENSE", "README.md", "README.zh-CN.md",
    "SECURITY.md", "CODE_OF_CONDUCT.md", "CONTRIBUTING.md", "CHANGELOG.md",
    "docs/DEPENDENCIES.md", "docs/images/workbench.png",
    "docs/qa/theme_tokens.py", "docs/qa/test_theme_contrast.py", "docs/qa/verify_theme_pixels.py",
    "packaging/dependencies.py", "packaging/source.py", ".github/workflows/ci.yml",
    "crates/apiclient-ui/assets/qingsun.png",
    "packaging/windows/build.ps1", "packaging/windows/qingsun.nsi", "packaging/windows/test.ps1",
    "packaging/windows/sign.ps1", "packaging/windows/test-signing.ps1", "packaging/windows/SIGNING.md",
}
SUFFIXES = {
    ".github": {".md", ".yml"},
    "crates": {".rs", ".toml", ".rc", ".res", ".ico", ".slint", ".js", ".md"},
    "xtask": {".rs", ".toml"},
    "packaging": {".ps1", ".nsi", ".py", ".md"},
}


def collect():
    # Include new implementation files during local review, even before the
    # maintainer's first commit. Keep the manifest explicit and reviewable.
    data = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=ROOT
    )
    files = set()
    for name in data.decode("utf-8").split("\0"):
        if not name:
            continue
        rel = PurePosixPath(name)
        if name not in REQUIRED and rel.suffix not in SUFFIXES.get(rel.parts[0], set()):
            continue
        if any(p.lower() in {"target", "workspace", "secrets", "node_modules", ".git"} for p in rel.parts):
            if name != "crates/apiclient-core/src/storage/secrets/windows.rs":
                raise ValueError(f"Unexpected runtime path: {name}")
        path = ROOT / rel
        if not path.is_file() or path.resolve() != path.absolute() or path.is_symlink():
            raise ValueError(f"Missing file or link: {name}")
        files.add(name)
    missing = REQUIRED - files
    if missing:
        raise ValueError(f"Missing required sources: {sorted(missing)}")
    return sorted(files)


def package(dest: Path):
    files = collect()
    version = re.search(r'(?m)^version = "([\d.]+)"', (ROOT / "Cargo.toml").read_text("utf-8"))[1]
    prefix = f"qingsun-{version}/"
    dest.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(dest, "x", zipfile.ZIP_DEFLATED) as archive:
        for name in files:
            info = zipfile.ZipInfo(prefix + name, (1980, 1, 1, 0, 0, 0))
            info.create_system = 3
            info.external_attr = 0o100644 << 16
            archive.writestr(info, (ROOT / name).read_bytes(), compress_type=zipfile.ZIP_DEFLATED)
    with zipfile.ZipFile(dest) as archive:
        if archive.testzip() is not None:
            raise ValueError("Corrupt archive")
    print(len(files), "files", hashlib.sha256(dest.read_bytes()).hexdigest(), dest.name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    package(parser.parse_args().destination)
