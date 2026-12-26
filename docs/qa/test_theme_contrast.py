"""Check WCAG contrast of actual Slint tokens; run: python docs/qa/test_theme_contrast.py."""

from itertools import product
import unittest

if __package__:
    from .theme_tokens import palettes
else:
    from theme_tokens import palettes


SURFACES = ("background", "panel", "response-bg", "panel-raised", "panel-hover", "accent-soft")
BADGES = ("success-surface", "warning-surface", "notice-surface", "danger-surface")
FILLS = ("accent-fill", "accent-fill-hover", "accent-fill-pressed")

# Borderless text buttons are identified by their label. Hairlines between
# panes are decorative, unlike borders that identify fields or focus.
CHECKS = {
    "text": (4.5, [
        *product(("text", "text-dim", "text-faint", "accent"), SURFACES),
        *product(("success", "warning", "danger"), ("panel", "panel-raised", "panel-hover")),
        *product(("json-key", "json-string", "json-number", "warning", "gutter-text"),
                 ("background", "panel", "response-bg")),
        *product(("method-get", "method-post"), SURFACES),
        ("editor-line-number", "gutter-surface"),
        *zip(("success", "warning", "notice-text", "danger"), BADGES),
        ("warning-text", "info-surface"), ("fail-text", "fail-surface"),
        ("text-dim", "fail-surface"), ("text-faint", "fail-surface"),
        ("on-accent", "close-hover"), ("accent", "fail-surface"), ("text-faint", "accent-soft"),
    ]),
    "primary ink": (4.5, list(product(("on-accent-ink",), FILLS))),
    "send glyph": (3.0, list(product(("send-accent",), FILLS))),
    "interactive edge": (3.0, [
        *product(("border-strong",), SURFACES + BADGES + ("fail-surface",)),
        *product(("accent", "accent-edge"), SURFACES),
    ]),
    "focus": (3.0, list(product(("focus-ring",), SURFACES + BADGES + ("fail-surface",)))),
}


def rgba(code):
    if len(code) in (3, 4):
        code = "".join(ch * 2 for ch in code)
    if len(code) == 6:
        code += "ff"
    if len(code) != 8:
        raise ValueError(f"Invalid Slint hex color: #{code}")
    return tuple(int(code[i:i + 2], 16) / 255 for i in range(0, 8, 2))


def luminance(rgb):
    linear = (v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4 for v in rgb)
    return sum(weight * v for weight, v in zip((0.2126, 0.7152, 0.0722), linear))


def contrast(foreground, background):
    fr, fg, fb, alpha = rgba(foreground)
    br, bg, bb, surface_alpha = rgba(background)
    if surface_alpha != 1:
        raise ValueError("A translucent background needs an explicit backing surface")
    surface = (br, bg, bb)
    painted = tuple(alpha * f + (1 - alpha) * b for f, b in zip((fr, fg, fb), surface))
    dark, light = sorted((luminance(painted), luminance(surface)))
    return (light + 0.05) / (dark + 0.05)


class ThemeContrast(unittest.TestCase):
    def test_wcag_reference(self):
        self.assertAlmostEqual(contrast("fff", "000"), 21.0)
        self.assertAlmostEqual(contrast("0000", "fff"), 1.0)
        self.assertAlmostEqual(contrast("0008", "fff"), contrast("777", "fff"))

    def test_palette_names_and_neutral_surfaces(self):
        themes = list(palettes())
        self.assertEqual([name for name, _ in themes],
                         ["墨灰薄荷", "素白薄荷", "薄荷青", "海盐蓝", "蜜柚橙", "陶土橙"])
        for accent in ("brand-accent", "send-accent"):
            self.assertEqual(len({palette[accent] for _, palette in themes}), 6)
        for key in themes[1][1].keys() - {"brand-accent", "send-accent"}:
            self.assertEqual(len({palette[key] for _, palette in themes[1:]}), 1, key)

    def test_theme_pairs(self):
        for name, palette in palettes():
            for usage, (minimum, pairs) in CHECKS.items():
                with self.subTest(mode=name, usage=usage):
                    ratio, fg, bg = min((contrast(palette[f], palette[b]), f, b) for f, b in pairs)
                    print(f"{name} / {usage}: lowest {ratio:.3f}:1 ({fg} on {bg})")
                    self.assertGreaterEqual(ratio, minimum, f"{fg} on {bg} must reach {minimum}:1")


if __name__ == "__main__":
    unittest.main()
