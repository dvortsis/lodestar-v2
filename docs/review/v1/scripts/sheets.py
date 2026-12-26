#!/usr/bin/env python3
"""Contact sheets for the by-eye pass: many captures on few images, each still readable.

    sheets.py OUT '@390-light$' '@1440-dark$' '^theme-insights'

For each pattern (matched on the capture's name) it writes OUT/sheets/<pattern>-NN.png. A phone
capture is shown at full size, a wider one at a third of 2,400 px. A page taller than a tile goes on in
the next tile ("2/3"), so nothing is cut off; the pages that need a closer look are in the caption: a
capture whose JSON has overflow, axe findings, or a state that wasn't reached gets a red caption.
"""
import json, re, sys
from pathlib import Path
from PIL import Image, ImageDraw

WIDE, TALL, GAP, CAPTION = 2400, 2400, 8, 16


def problems(shot):
    try:
        d = json.loads(shot.with_suffix(".json").read_text())
    except (OSError, ValueError):
        return ""
    p = d.get("probe") or {}
    out = []
    if p.get("hOverflow", 0) > 0:
        out.append(f"overflow {p['hOverflow']}")
    if p.get("poke"):
        out.append(f"sticks out {len(p['poke'])}")
    if d.get("axe"):
        out.append("axe " + ",".join(v["id"] for v in d["axe"]))
    if d.get("reached") is False:
        out.append("NOT REACHED")
    if d.get("settled") is False:
        out.append("not settled")
    return "; ".join(out)


def tiles(shot):
    im = Image.open(shot).convert("RGB")
    width = im.width if im.width <= 400 else (WIDE - 4 * GAP) // 3
    if width != im.width:
        im = im.resize((width, round(im.height * width / im.width)), Image.LANCZOS)
    room = (TALL - 3 * GAP) // 2 - CAPTION
    parts = max(1, -(-im.height // room))
    for n in range(parts):
        yield shot.stem + (f" {n + 1}/{parts}" if parts > 1 else ""), problems(shot), im.crop((0, n * room, width, min(im.height, (n + 1) * room)))


def sheets(out, pattern):
    """Rows of tiles, each row as tall as its tallest tile."""
    shots = sorted(s for s in out.glob("*.png") if re.search(pattern, s.stem))
    pages, x, y, row = [[]], GAP, GAP, 0
    for shot in shots:
        for name, bad, im in tiles(shot):
            if x + im.width + GAP > WIDE:
                x, y, row = GAP, y + row + GAP, 0
            if y + im.height + CAPTION + GAP > TALL and pages[-1]:
                pages.append([])
                x, y, row = GAP, GAP, 0
            pages[-1].append((x, y, name, bad, im))
            x, row = x + im.width + GAP, max(row, im.height + CAPTION)
    folder = out / "sheets"
    folder.mkdir(exist_ok=True)
    slug = re.sub(r"[^a-z0-9]+", "-", pattern.lower()).strip("-")
    for n, page in enumerate(p for p in pages if p):
        height = max(y + im.height + CAPTION for _, y, _, _, im in page) + GAP
        sheet = Image.new("RGB", (WIDE, height), (255, 255, 255))
        draw = ImageDraw.Draw(sheet)
        for x, y, name, bad, im in page:
            draw.text((x, y), f"{name}  {bad}"[: im.width // 6], fill=(190, 0, 0) if bad else (0, 0, 0))
            sheet.paste(im, (x, y + CAPTION))
        path = folder / f"{slug}-{n + 1:02}.png"
        sheet.save(path)
        print(path, sheet.size, f"{len(page)} tiles")
    print(f"{pattern}: {len(shots)} captures")


if len(sys.argv) < 3:
    sys.exit(__doc__)
for pattern in sys.argv[2:]:
    sheets(Path(sys.argv[1]), pattern)
