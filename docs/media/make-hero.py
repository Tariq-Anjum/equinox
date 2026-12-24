"""Draws hero.svg, the moving picture at the top of the README.

python3 docs/media/make-hero.py    needs fontTools and the free font Adwaita Sans (SIL OFL); words become shapes.
"""
import math
import pathlib

from fontTools.misc.transform import Transform
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

FONT = "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf"
SUN, MINT, PINK, GREY = "#ffc799", "#99ffe4", "#f7a8ff", "#5b5b66"
DASHES = 72


def words(text, x, y, size, weight):
    font = instantiateVariableFont(TTFont(FONT), {"wght": weight, "opsz": 32})
    glyphs, names, scale = font.getGlyphSet(), font.getBestCmap(), size / font["head"].unitsPerEm
    pen = SVGPathPen(glyphs, ntos=lambda v: f"{v:.1f}")
    for letter in text:
        glyph = glyphs[names[ord(letter)]]
        glyph.draw(TransformPen(pen, Transform(scale, 0, 0, -scale, x, y)))
        x += glyph.width * scale - size * 0.012
    return pen.getCommands()


def ring():
    """Every dash starts in the colour of what waits and turns mint, one after the other."""
    out = []
    for i in range(DASHES):
        a = 2 * math.pi * i / DASHES
        colour = SUN if i < 14 else PINK if i < 20 else GREY if i < 24 else MINT
        ends = " ".join(f"{r * math.sin(a):.1f} {-r * math.cos(a):.1f}" for r in (112, 140))
        turns = f' class="d" style="animation-delay:{i * 0.09:.2f}s"' if i < 24 else ""
        out.append(f'<path d="M{ends}" stroke="{colour}"{turns}/>')
    return "".join(out)


CSS = (
    f"@keyframes d{{0%,12%{{}}18%,88%{{stroke:{MINT}}}}}.d{{animation:d 12s infinite}}"
    "@keyframes tick{0%,30%{stroke-dashoffset:110}38%,88%{stroke-dashoffset:0}94%,100%{stroke-dashoffset:110}}#tick{animation:tick 12s ease-in-out infinite}"
    "@keyframes day{50%{opacity:.45}}#day{animation:day 12s ease-in-out infinite}#night{animation:day 12s ease-in-out -6s infinite}"
    "@media(prefers-reduced-motion:reduce){*{animation:none!important}}"
)
SVG = f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 420" role="img" aria-label="Equinox. Every update on your computer, in balance.">
<style>{CSS}</style>
<defs><radialGradient id="s"><stop stop-color="{SUN}" stop-opacity=".5"/><stop offset="1" stop-color="{SUN}" stop-opacity="0"/></radialGradient>
<radialGradient id="m"><stop stop-color="{MINT}" stop-opacity=".34"/><stop offset="1" stop-color="{MINT}" stop-opacity="0"/></radialGradient>
<clipPath id="c"><rect width="1280" height="420" rx="28"/></clipPath></defs>
<g clip-path="url(#c)"><rect width="1280" height="420" fill="#0d0c11"/>
<ellipse id="day" cx="150" cy="40" rx="620" ry="420" fill="url(#s)"/><ellipse id="night" cx="1160" cy="430" rx="700" ry="420" fill="url(#m)"/></g>
<g transform="translate(250 210)" fill="none" stroke-width="6" stroke-linecap="round">{ring()}
<path id="tick" d="M-36 4L-10 30L40 -26" stroke="{MINT}" stroke-width="13" stroke-linejoin="round" stroke-dasharray="110"/></g>
<path fill="#fff" d="{words("Equinox", 470, 208, 124, 800)}"/>
<path fill="#d9d7e0" d="{words("Every update on your computer,", 476, 272, 36, 500)}"/>
<path fill="#d9d7e0" d="{words("read, explained and in balance.", 476, 318, 36, 500)}"/>
</svg>
"""
pathlib.Path(__file__).with_name("hero.svg").write_text(SVG)
