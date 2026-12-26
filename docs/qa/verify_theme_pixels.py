#!/usr/bin/env python3
"""Check theme colours in 1320×840 side-by-side renders.

python docs/qa/verify_theme_pixels.py --shot PATH_TO_APICLIENT_SHOT
    Render every theme in a temporary directory without opening a window.

python docs/qa/verify_theme_pixels.py DIR
    Check existing dark/tab-0.png and light/tab-0.png renders, plus any
    lagoon, seaSalt, pomelo and terracotta directories present in DIR.
"""
import argparse
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from PIL import Image

if __package__:
    from .theme_tokens import palettes
else:
    from theme_tokens import palettes


FOLDERS = ("dark", "light", "lagoon", "seaSalt", "pomelo", "terracotta")

# Count pixels across regions so text and dividers may move. Pale surfaces
# differ by only two RGB levels, so only anti-aliased glyphs allow tolerance.
# (token, bounding box, minimum matching pixels, per-channel tolerance)
REGIONS = (
    ("background", (0, 80, 225, 800), 30000, 0),
    ("panel", (265, 220, 680, 800), 30000, 0),
    ("response-bg", (850, 225, 1300, 800), 30000, 0),
    ("brand-accent", (0, 0, 56, 50), 15, 3),
    ("send-accent", (260, 50, 1320, 224), 3, 3),
)


def check(path, name, palette):
    with Image.open(path) as source:
        image = source.convert("RGB")
    if image.size != (1320, 840):
        raise ValueError(f"{path} must be 1320×840")
    ok = True
    print(f"=== {name} ===")
    for token, box, minimum, tolerance in REGIONS:
        want = bytes.fromhex(palette[token])
        region = image.crop(box)
        counts = region.getcolors(region.width * region.height)
        matches = sum(count for count, color in counts
                      if all(abs(c - w) <= tolerance for c, w in zip(color, want)))
        print(f"  {token:<16} #{palette[token]}: {matches} pixels, minimum {minimum}")
        ok &= matches >= minimum
    return ok


def verify(base, shot=None):
    ok = True
    for mode, (folder, (name, palette)) in enumerate(zip(FOLDERS, palettes(), strict=True)):
        path = base / folder / "tab-0.png"
        if shot:
            path.parent.mkdir()
            subprocess.run([shot, "--theme", str(mode), "--layout", "side", "--demo",
                            "--tab", "0", "--out", path], check=True)
        elif mode > 1 and not path.is_file():
            continue
        ok &= check(path, name, palette)
    print("RESULT:", "PASS" if ok else "FAIL")
    return ok


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    inputs = parser.add_mutually_exclusive_group(required=True)
    inputs.add_argument("directory", nargs="?", type=Path)
    inputs.add_argument("--shot", type=Path)
    args = parser.parse_args()
    if args.shot:
        with TemporaryDirectory() as temp:
            result = verify(Path(temp), args.shot.resolve())
    else:
        result = verify(args.directory)
    raise SystemExit(0 if result else 1)
