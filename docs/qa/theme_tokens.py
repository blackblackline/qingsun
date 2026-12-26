"""Read the Slint palette table, light/dark colours and simple token aliases."""
from pathlib import Path
import re

THEME = Path(__file__).resolve().parents[2] / "crates/apiclient-ui/ui/theme.slint"
ACCENT = re.compile(
    r'\{\s*name:\s*"([^"]+)",\s*brand:\s*#([\da-fA-F]{6}),\s*'
    r'send:\s*#([\da-fA-F]{6})\s*\}'
)
TOKEN = re.compile(r"property\s+<color>\s+([\w-]+):\s*([^;]+);")
PAIR = re.compile(r"is-dark\s*\?\s*#([\da-fA-F]+)\s*:\s*#([\da-fA-F]+)")


def palettes():
    source = THEME.read_text(encoding="utf-8").split("export global Theme {")[1].split("\n}")[0]
    tokens = TOKEN.findall(source)
    for mode, (name, brand, send) in enumerate(ACCENT.findall(source)):
        palette = {"brand-accent": brand, "send-accent": send}
        for key, value in tokens:
            if pair := PAIR.fullmatch(value):
                palette[key] = pair.group(1 if mode == 0 else 2)
            elif value.startswith("#"):
                palette[key] = value[1:]
            elif key not in palette:
                # Aliases in Theme follow the token they refer to.
                palette[key] = palette[value]
        yield name, palette
