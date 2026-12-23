# Contact sheet: thumbnails in a grid with a caption strip, so one image shows many themes.
import sys, os
from PIL import Image, ImageDraw
out, cols, tw = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]); files = sys.argv[4:]
thumbs = []
for f in files:
    im = Image.open(f).convert('RGB'); h = int(im.height * tw / im.width); thumbs.append((os.path.basename(f).split('--')[-1].replace('.png', ''), im.resize((tw, h), Image.LANCZOS)))
th = max(t.height for _, t in thumbs) + 16; rows = (len(thumbs) + cols - 1) // cols
sheet = Image.new('RGB', (cols * (tw + 8) + 8, rows * (th + 8) + 8), (255, 255, 255)); d = ImageDraw.Draw(sheet)
for i, (name, t) in enumerate(thumbs):
    x, y = 8 + (i % cols) * (tw + 8), 8 + (i // cols) * (th + 8); d.text((x, y), name, fill=(0, 0, 0)); sheet.paste(t, (x, y + 14))
sheet.save(out); print(out, sheet.size)
