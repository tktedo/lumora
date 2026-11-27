from PIL import Image, ImageDraw, ImageFilter
import math, sys

S = 4096  # 4x supersample of 1024
def sc(v): return int(v * S / 1024)

# background: diagonal gradient (soft violet -> pink)
c1, c2 = (124, 108, 240), (255, 150, 190)
bg = Image.new("RGB", (S, S))
px = bg.load()
from PIL import ImageChops
gv = Image.linear_gradient("L").resize((S, S))
gh = gv.rotate(90).transpose(Image.FLIP_LEFT_RIGHT)
grad = ImageChops.add(gv.point(lambda v: v // 2), gh.point(lambda v: v // 2))
bg = Image.composite(Image.new("RGB", (S, S), c2), Image.new("RGB", (S, S), c1), grad)
bg = bg.convert("RGBA")

# rounded square mask
mask = Image.new("L", (S, S), 0)
ImageDraw.Draw(mask).rounded_rectangle([sc(24), sc(24), sc(1000), sc(1000)], radius=sc(230), fill=255)
canvas = Image.new("RGBA", (S, S), (0, 0, 0, 0))
canvas.paste(bg, (0, 0), mask)

# glow behind the coin
ga = Image.new("L", (S, S), 0)
ImageDraw.Draw(ga).ellipse([sc(200), sc(200), sc(824), sc(824)], fill=170)
ga = ga.filter(ImageFilter.GaussianBlur(sc(55)))
glow = Image.new("RGBA", (S, S), (255, 245, 200, 255)); glow.putalpha(ga)
canvas = Image.alpha_composite(canvas, glow)

# soft shadow of the coin
sa = Image.new("L", (S, S), 0)
ImageDraw.Draw(sa).ellipse([sc(262), sc(300), sc(762), sc(800)], fill=80)
sa = sa.filter(ImageFilter.GaussianBlur(sc(25)))
sh = Image.new("RGBA", (S, S), (90, 40, 150, 255)); sh.putalpha(sa)
canvas = Image.alpha_composite(canvas, sh)

d = ImageDraw.Draw(canvas)
# coin: golden rim + cream face
d.ellipse([sc(262), sc(262), sc(762), sc(762)], fill=(255, 200, 70))
d.ellipse([sc(290), sc(290), sc(734), sc(734)], fill=(255, 238, 160))
d.ellipse([sc(290), sc(290), sc(734), sc(734)], outline=(255, 214, 100), width=sc(8))

# face
ink = (92, 52, 120)
for cx in (432, 592):
    d.ellipse([sc(cx - 30), sc(468 - 38), sc(cx + 30), sc(468 + 38)], fill=ink)
    d.ellipse([sc(cx - 4), sc(468 - 24), sc(cx + 14), sc(468 - 6)], fill=(255, 255, 255))  # highlight
# cheeks
for cx in (372, 652):
    d.ellipse([sc(cx - 38), sc(548 - 24), sc(cx + 38), sc(548 + 24)], fill=(255, 150, 160, 255))
# smile
d.arc([sc(462), sc(500), sc(562), sc(590)], start=20, end=160, fill=ink, width=sc(16))
# round the ends of the smile
for ang in (20, 160):
    x = 512 + 50 * math.cos(math.radians(ang)); y = 545 + 45 * math.sin(math.radians(ang))
    d.ellipse([sc(x - 8), sc(y - 8), sc(x + 8), sc(y + 8)], fill=ink)

# sparkles
def sparkle(cx, cy, r, fill):
    pts = []
    for i in range(8):
        a = math.radians(i * 45 - 90)
        rr = r if i % 2 == 0 else r * 0.28
        pts.append((sc(cx + rr * math.cos(a)), sc(cy + rr * math.sin(a))))
    d.polygon(pts, fill=fill)
sparkle(790, 230, 90, (255, 255, 255))
sparkle(236, 760, 56, (255, 255, 255))
sparkle(850, 400, 34, (255, 255, 255, 230))

out = canvas.resize((1024, 1024), Image.LANCZOS)
out.save(sys.argv[1])
