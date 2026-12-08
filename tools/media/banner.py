"""README banner: the press comes down on the blob, winds up, slams it flat, holds it
there trembling, then lets go: the blob pops up tall, wobbles back to round and cheers.

The squash is the one the tray and Dock icon play while a file shrinks
(apps/kompacter/tools/tray_icons.py), drawn here at 50 fps with motion blur on the fast
moves. Files float on either side: the big ones jump when the press hits, the shrunk ones
hop when it lets go.

Uses the app's own art (apps/kompacter/frontend/*.png). Run from the repo root:
    python3 tools/media/banner.py      (needs Pillow + numpy, ffmpeg and the Inter font)
Writes docs/media/banner.gif. `python3 tools/media/banner.py --video out.mp4 [seconds]`
plays the same scene full screen on changing colours instead (record.py's sample clip).
"""
import math
import os
import subprocess
import sys
import tempfile
from functools import lru_cache

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

UI = "apps/kompacter/frontend"
OUT = "docs/media/banner.gif"
FONT_DIR = "/usr/share/fonts/opentype/inter"
FACE = (19, 33, 63, 255)          # Theme.face
ACCENT = (0, 113, 227)            # Theme.accent
POUCH = (156, 196, 255)           # Theme.pouch-b
GOOD = (36, 138, 61)
FPS = 50
SECONDS = 4.8
pi = math.pi


def load(name):
    return Image.open(os.path.join(UI, name)).convert("RGBA")


BODY = load("blob-light.png")
GLOSS = load("blob-gloss.png")
SHADOW = load("blob-shadow.png")
PRESS_TOP = load("press-top.png")
PRESS_BOT = load("press-bottom.png")


@lru_cache(None)
def font(size, weight="Medium"):
    return ImageFont.truetype(os.path.join(FONT_DIR, f"Inter-{weight}.otf"), size)


# ---------------------------------------------------------------- timing

def clamp(u):
    return min(max(u, 0.0), 1.0)


def ease_in(u):
    return clamp(u) ** 3


def ease_out(u):
    return 1 - (1 - clamp(u)) ** 3


def ease_in_out(u):
    return 0.5 - 0.5 * math.cos(pi * clamp(u))


def ease_out_back(u, s=1.7):
    u = clamp(u) - 1
    return 1 + (s + 1) * u ** 3 + s * u ** 2


def lerp(a, b, u):
    return a + (b - a) * u


def bump(t, t0, length):
    """0 → 1 → 0 over `length` seconds from t0 (a sine hump)."""
    u = (t - t0) / length
    return math.sin(pi * u) if 0 < u < 1 else 0.0


# The beats, in seconds.
IN, TOUCH = 0.55, 1.0        # the press comes down until it touches
WIND = 1.30                  # ...lifts a little (the blob stretches up)
HIT = 1.44                   # ...slams it flat
HOLD = 1.62                  # ...rebounds, then holds it trembling
LET_GO = 2.40                # ...lets go: the press flies open, the blob pops up tall
POPPED = 2.54
SETTLED = 3.30               # wobbled back to round
HAPPY, SPARKS = 2.78, 2.84
HOP, LAND = 3.12, 3.56
IDLE_AGAIN = 4.15


def pose(t):
    """Where everything is at time t: blob height scale, gap between plates and blob (in
    blob units), how far the press has come in (0 rest … 1 on the blob), face, and extras."""
    p = dict(sy=1.0, gap=0.0, reach=0.0, face="idle", blink=0.0, look=0.0, lift=0.0,
             shake=0.0, sparks=-1.0, sx=1.0)
    # Two slow breaths per loop.
    breath = (1 - math.cos(t / SECONDS * 4 * pi)) / 2
    for b0 in (0.22, 4.35):
        p["blink"] = max(p["blink"], bump(t, b0, 0.16))
    if t < IN:
        pass
    elif t < TOUCH:
        u = (t - IN) / (TOUCH - IN)
        p["reach"] = ease_out(u)
        p["face"] = "worried" if u > 0.25 else "idle"
        p["look"] = -ease_in_out(u / 0.4)        # eyes up at what's coming
        p["sy"] = 1 - 0.03 * bump(t, TOUCH - 0.08, 0.16)
    elif t < WIND:                               # wind-up: the press lifts, the blob stretches up
        u = ease_out((t - TOUCH) / (WIND - TOUCH))
        p.update(reach=1, sy=lerp(1.0, 1.10, u), gap=lerp(0, 18, u), face="busy")
    elif t < HIT:                                # slam
        u = ease_in((t - WIND) / (HIT - WIND))
        p.update(reach=1, sy=lerp(1.10, 0.26, u), gap=lerp(18, 0, u),
                 face="busy" if u < 0.5 else "squished")
    elif t < HOLD:                               # impact rebound
        u = (t - HIT) / (HOLD - HIT)
        p.update(reach=1, sy=0.26 + 0.10 * math.sin(u * pi) * (1 - u) + 0.04 * u, face="squished")
    elif t < LET_GO:                             # hold, trembling
        u = t - HOLD
        p.update(reach=1, sy=0.30 + 0.018 * math.sin(u * 2 * pi * 11), face="squished")
    elif t < POPPED:                             # let go: pops up tall
        u = ease_out((t - LET_GO) / (POPPED - LET_GO))
        p.update(sy=lerp(0.30, 1.32, u), gap=lerp(0, 70, u), face="pop")
    else:                                        # wobble back to round
        u = clamp((t - POPPED) / (SETTLED - POPPED))
        p.update(sy=1 + 0.32 * math.exp(-4.5 * u) * math.cos(u * 3.2 * pi) * (1 - u ** 4),
                 gap=70, face="pop")
    if t >= LET_GO:                              # the press flies open, then back to rest
        p["reach"] = 1 - ease_out((t - LET_GO) / 0.8)
    if HAPPY <= t < IDLE_AGAIN:
        p["face"] = "happy"
    if t >= SPARKS:
        p["sparks"] = (t - SPARKS) / 0.6
    # A happy hop: crouch, stretch on the way up, squash on landing.
    p["sy"] *= 1 - 0.10 * bump(t, HOP - 0.12, 0.16) - 0.12 * bump(t, LAND - 0.02, 0.2)
    if HOP < t < LAND:
        u = (t - HOP) / (LAND - HOP)
        p["lift"] = 4 * u * (1 - u)
        p["sy"] *= 1 + 0.08 * max(0.0, 1 - 2.2 * u) + 0.05 * max(0.0, 2.2 * u - 1.2)
    # Impact: everything shakes for a moment.
    if t > HIT:
        d = t - HIT
        p["shake"] = math.exp(-d / 0.06) * math.sin(d * 2 * pi * 17)
    # Breathing, fading out as the press comes in.
    b = breath * (1 - p["reach"])
    p["sx"] = (1 + 0.02 * b) * squash_x(p["sy"])
    p["sy"] *= 1 - 0.015 * b
    return p


def squash_x(sy):
    """Cartoon squash: wider when flat, thinner when tall (tray_icons.py's)."""
    return sy ** -0.25 if sy < 1 else 1 / sy ** 0.7


# ---------------------------------------------------------------- drawing

def background(w, h, palette):
    """A pale gradient with a few big blurred colour fields (the demo desktop's look)."""
    top, bot, fields = palette
    y = np.linspace(0, 1, h)[:, None, None]
    x = np.linspace(0, 1, w)[None, :, None]
    img = np.array(top, float) * (1 - y) + np.array(bot, float) * y + 0 * x
    scale = max(w, h * 3)
    for cx, cy, r, col, a in fields:
        d = np.sqrt(((x - cx) * w / (r * scale)) ** 2 + ((y - cy) * h / (r * scale)) ** 2)
        k = np.clip(1 - d, 0, 1) ** 2 * a
        img = img + k * (np.array(col, float) - img)
    return Image.fromarray(np.clip(img, 0, 255).astype(np.uint8), "RGB").convert("RGBA")


BANNER_PALETTE = ((243, 247, 255), (238, 240, 252), [
    (0.5, 0.5, 0.30, (255, 255, 255), 0.85),
    (0.08, 0.1, 0.30, (200, 218, 255), 0.55),
    (0.93, 0.9, 0.30, (226, 210, 255), 0.55),
    (0.72, 0.05, 0.22, (205, 240, 246), 0.45),
    (0.25, 1.0, 0.22, (214, 236, 255), 0.45),
])


def stroke(d, pts, w):
    d.line(pts, fill=FACE, width=max(1, round(w)), joint="curve")
    r = w / 2
    for x, y in (pts[0], pts[-1]):
        d.ellipse((x - r, y - r, x + r, y + r), fill=FACE)


def arc(cx, cy, rx, ry, a0, a1, n=24):
    return [(cx + rx * math.cos(a0 + (a1 - a0) * i / n), cy + ry * math.sin(a0 + (a1 - a0) * i / n))
            for i in range(n + 1)]


def draw_face(d, mood, cx, top, kx, ky, k, blink=0.0, look=0.0):
    """stage.slint's faces (52×28 units, centred on cx, top edge at `top`), plus the
    tray icon's squished and pop faces. kx/ky squash it with the body; k sets line widths."""
    top += look * 3 * ky
    P = lambda x, y: (cx + (x - 26) * kx, top + y * ky)
    if mood in ("idle", "worried"):
        ey, eh = (3, 10) if mood == "worried" else (0, 13)
        eh *= 1 - 0.88 * blink
        for x in (9, 35):
            y = ey + (13 - eh) * 0.6 if mood == "idle" else ey + (10 - eh) * 0.6
            x0, y0 = P(x, y)
            x1, y1 = P(x + 8, y + eh)
            d.rounded_rectangle((x0, y0, x1, y1), radius=min(x1 - x0, y1 - y0) / 2, fill=FACE)
        if mood == "idle":
            stroke(d, [P(*q) for q in arc(26, 18, 6, 6, 0, pi)], 2.2 * k)
        else:
            stroke(d, [P(*q) for q in arc(26, 26, 6, 5, pi, 2 * pi)], 2.2 * k)
    elif mood == "busy":                         # squinting
        stroke(d, [P(8, 4), P(19, 8)], 3 * k)
        stroke(d, [P(33, 8), P(44, 4)], 3 * k)
        x, y = P(26, 20.5)
        r = 3.5 * k
        d.ellipse((x - r, y - r, x + r, y + r), outline=FACE, width=round(2 * k))
    elif mood == "squished":                     # > <  and a wavy, strained mouth
        stroke(d, [P(8, 2), P(18, 6.5), P(8, 11)], 3.2 * k)
        stroke(d, [P(44, 2), P(34, 6.5), P(44, 11)], 3.2 * k)
        stroke(d, [P(14 + i, 19 + 2.2 * math.sin(i / 3 * pi)) for i in range(25)], 2.6 * k)
    elif mood == "pop":                          # wide round eyes and a little "o": boing!
        for ex in (13, 39):
            x, y = P(ex, 6)
            r = 5.2 * k
            d.ellipse((x - r, y - r * 1.2, x + r, y + r * 1.2), fill=FACE)
        x, y = P(26, 21)
        r = 3.8 * k
        d.ellipse((x - r, y - r, x + r, y + r), outline=FACE, width=round(2.4 * k))
    elif mood == "happy":                        # arched eyes and a big smile
        for x in (8, 33):
            stroke(d, [P(*q) for q in arc(x + 5.5, 10, 5.5, 6, pi, 2 * pi)], 2.4 * k)
        pts = [P(17, 18), P(35, 18)] + [P(*q) for q in arc(26, 18, 9, 9, 0, pi)]
        d.polygon(pts, fill=FACE)


class Scene:
    """The press, the blob and the effects, drawn at `ss`× on a w×h canvas (output px);
    `unit` is output px per blob design unit."""

    def __init__(self, w, h, unit, ss, palette, chips):
        self.w, self.h, self.ss = w, h, ss
        self.k = unit * ss
        self.cx, self.cy = w * ss / 2, h * ss / 2
        self.bg = background(w * ss, h * ss, palette)
        pw = int(124 * self.k * 0.92)
        ph = int(504 * pw / 248)
        self.top = PRESS_TOP.resize((pw, ph), Image.LANCZOS)
        self.bot = PRESS_BOT.resize((pw, ph), Image.LANCZOS)
        # At rest the plates wait near the edges.
        self.rest = max(h * ss / 2 - 26 * ss, 58 * self.k * 1.35)
        self.chips = chips and make_chips(ss)

    def blob(self, frame, p, shake):
        k, cx = self.k, self.cx
        sy, sx = p["sy"], p["sx"]
        bw, bh = max(8, int(132 * k * sx)), max(8, int(116 * k * sy))
        lift = p["lift"] * 30 * self.ss
        cy = self.cy + shake - lift
        # Shadow on the floor while the press is away.
        floor = self.cy + 58 * k + 12 * self.ss
        a = (1 - p["reach"]) * (1 - 0.45 * p["lift"])
        if a > 0.02:
            sw, sh = int(132 * k * 0.7 * sx * (1 - 0.25 * p["lift"])), int(12 * k)
            s = SHADOW.resize((sw, sh), Image.LANCZOS)
            s.putalpha(s.getchannel("A").point(lambda v: int(v * a)))
            frame.alpha_composite(s, (int(cx - sw / 2), int(floor - sh / 2)))
        x0, y0 = int(cx - bw / 2), int(cy - bh / 2)
        frame.alpha_composite(BODY.resize((bw, bh), Image.LANCZOS), (x0, y0))
        frame.alpha_composite(GLOSS.resize((bw, bh), Image.LANCZOS), (x0, y0))
        # The face squashes with the body but stays readable.
        kx, ky = k * min(sx, 1.35), k * max(sy, 0.55)
        top = y0 + bh * 0.44 - 6 * ky * clamp((1 - sy) / 0.7)
        draw_face(ImageDraw.Draw(frame), p["face"], cx, top, kx, ky, k, p["blink"], p["look"])
        return bw, bh, cy

    def press(self, frame, p, bh, cy):
        off_on = bh / 2 + p["gap"] * self.k
        off = lerp(self.rest, off_on, p["reach"])
        pw, ph = self.top.size
        x = int(self.cx - pw / 2)
        frame.alpha_composite(self.top, (x, int(cy - off - ph + 2 * self.ss)))
        frame.alpha_composite(self.bot, (x, int(cy + off - 2 * self.ss)))

    def impact(self, frame, t, bw, cy):
        """Puffs and speed lines out of both ends of the pancake."""
        d = t - HIT
        if not 0 <= d < 0.45:
            return
        u = d / 0.45
        ss = self.ss
        layer = Image.new("RGBA", frame.size, (0, 0, 0, 0))
        g = ImageDraw.Draw(layer)
        for side in (-1, 1):
            ex = self.cx + side * (bw / 2 + 4 * ss)
            for i, (dy, size) in enumerate(((-9, 7), (0, 10), (9, 6.5), (-3, 5))):
                r = (size + 9 * ease_out(u)) * ss * self.k / (1.25 * ss)
                x = ex + side * (8 + 46 * ease_out(u) * (0.7 + 0.15 * i)) * ss
                y = cy + (dy * (1 + u)) * ss - 6 * u * ss
                al = int(200 * (1 - u) ** 1.5)
                g.ellipse((x - r, y - r, x + r, y + r), fill=(255, 255, 255, al), outline=(196, 210, 236, al),
                          width=max(1, int(1.2 * ss)))
            for dy, ln in ((-14, 18), (0, 26), (14, 18)):
                x0 = ex + side * (14 + 60 * ease_out(u)) * ss
                x1 = x0 + side * ln * (1 - u) * ss
                y0 = cy + dy * (1 + 0.6 * u) * ss
                y1 = y0 + dy * 0.25 * (1 - u) * ss
                g.line((x0, y0, x1, y1), fill=(120, 150, 210, int(230 * (1 - u))), width=int(2.4 * ss))
        frame.alpha_composite(layer)

    def sweat(self, frame, t, bw, bh, cy):
        """Two drops fly off while it's held flat."""
        g = ImageDraw.Draw(frame)
        for t0, side in ((1.72, -1), (2.02, 1)):
            d = t - t0
            if not 0 <= d < 0.42:
                continue
            ss = self.ss
            x = self.cx + side * (bw * 0.36 + 70 * d * ss)
            y = cy - bh / 2 - (150 * d - 520 * d * d) * ss
            a = int(255 * clamp((0.42 - d) / 0.15))
            r = 5.5 * ss
            vx, vy = side * 70, -(150 - 1040 * d)  # tip points back along the motion
            n = math.hypot(vx, vy)
            tx, ty = x - vx / n * r * 2.1, y + vy / n * r * 2.1
            px, py = -vy / n * r, -vx / n * r
            g.polygon([(tx, ty), (x + px, y - py), (x - px, y + py)], fill=(120, 178, 255, a))
            g.ellipse((x - r, y - r, x + r, y + r), fill=(120, 178, 255, a))
            g.ellipse((x - r * 0.45, y - r * 0.55, x - r * 0.05, y - r * 0.1), fill=(255, 255, 255, a))

    def sparks(self, frame, u, cy):
        if not 0 < u < 1:
            return
        g = ImageDraw.Draw(frame)
        for i in range(10):
            a = math.radians(i * 36 + 18)
            r = (76 + 46 * ease_out(u)) * self.k
            s = 4.6 * (1 - 0.8 * u) * self.k
            x, y = self.cx + r * math.cos(a), cy + r * math.sin(a) * 0.86
            g.ellipse((x - s, y - s, x + s, y + s), fill=(ACCENT if i % 2 else POUCH) + (int(255 * (1 - u ** 2)),))

    def render(self, t):
        t %= SECONDS
        p = pose(t)
        frame = self.bg.copy()
        shake = p["shake"] * 5 * self.ss
        if self.chips:
            draw_chips(frame, self.chips, t, self.ss)
        bw, bh, cy = self.blob(frame, p, shake)
        self.sweat(frame, t, bw, bh, cy)
        self.press(frame, p, bh, self.cy + shake)
        self.impact(frame, t, bw, self.cy + shake)
        self.sparks(frame, p["sparks"], cy)
        return frame.resize((self.w, self.h), Image.LANCZOS).convert("RGB")

    def speed(self, t):
        """How far things move in one frame (output px): more motion blur when fast."""
        a, b = pose(t % SECONDS), pose((t + 1 / FPS) % SECONDS)
        k = self.k / self.ss
        def off(p):
            return lerp(self.rest / self.ss, (116 * k * p["sy"] / 2 + p["gap"] * k), p["reach"])
        return max(abs(a["sy"] - b["sy"]) * 116 * k, abs(off(a) - off(b)), abs(a["lift"] - b["lift"]) * 30)

    def frame(self, t):
        """One output frame with motion blur: a few renders across half a frame, averaged."""
        n = min(6, 1 + int(self.speed(t) / 5))
        if n == 1:
            return self.render(t)
        acc = sum(np.asarray(self.render(t + (j / n - 0.25) / FPS), float) for j in range(n))
        return Image.fromarray((acc / n + 0.5).astype(np.uint8), "RGB")


# ---------------------------------------------------------------- the files on either side

FILES = [  # type, colour, name, before, after
    ("MP4", (0, 113, 227), "intro.mp4", "61.4 MB", "19.5 MB"),
    ("PNG", (14, 150, 120), "IMG_2041.png", "24.8 MB", "3.1 MB"),
    ("PDF", (215, 0, 21), "slides.pdf", "38.2 MB", "4.6 MB"),
]
# Card centres (output px) on the left; the right side mirrors them.
SPOTS = [(250, 78), (318, 150), (236, 222)]


def chip(ss, kind, colour, name, size, done):
    """A floating file card: a type tag, the name, the size (green with a check after)."""
    w, h, r = 200 * ss, 52 * ss, 14 * ss
    pad = 18 * ss
    im = Image.new("RGBA", (w + 2 * pad, h + 2 * pad), (0, 0, 0, 0))
    sh = Image.new("L", im.size, 0)
    ImageDraw.Draw(sh).rounded_rectangle((pad, pad + 4 * ss, pad + w, pad + h + 4 * ss), r, fill=60)
    im.paste((40, 60, 120, 255), (0, 0), sh.filter(ImageFilter.GaussianBlur(8 * ss)))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle((pad, pad, pad + w, pad + h), r, fill=(255, 255, 255, 246),
                        outline=(222, 228, 240, 255), width=ss)
    tx, ty = pad + 10 * ss, pad + 10 * ss
    d.rounded_rectangle((tx, ty, tx + 32 * ss, ty + 32 * ss), 8 * ss, fill=colour + (255,))
    d.text((tx + 16 * ss, ty + 16.5 * ss), kind, font=font(10 * ss, "Bold"), fill="white", anchor="mm")
    d.text((tx + 44 * ss, ty + 9 * ss), name, font=font(14 * ss, "SemiBold"), fill=(29, 29, 31), anchor="lm")
    if done:
        cx, cy, cr = tx + 50 * ss, ty + 24.5 * ss, 6 * ss
        d.ellipse((cx - cr, cy - cr, cx + cr, cy + cr), fill=GOOD + (255,))
        d.line([(cx - 3 * ss, cy), (cx - 0.8 * ss, cy + 2.4 * ss), (cx + 3.2 * ss, cy - 2.4 * ss)],
               fill="white", width=int(1.6 * ss), joint="curve")
        d.text((tx + 61 * ss, ty + 24.5 * ss), size, font=font(13 * ss, "SemiBold"), fill=GOOD, anchor="lm")
    else:
        d.text((tx + 44 * ss, ty + 24.5 * ss), size, font=font(13 * ss, "Medium"), fill=(95, 95, 102),
               anchor="lm")
    return im


def make_chips(ss):
    out = []
    for i, (kind, col, name, before, after) in enumerate(FILES):
        x, y = SPOTS[i]
        out.append(dict(img=chip(ss, kind, col, name, before, False), x=x, y=y, side=-1, i=i))
        out.append(dict(img=chip(ss, kind, col, name, after, True), x=1280 - x, y=y, side=1, i=i))
    return out


def draw_chips(frame, chips, t, ss):
    for c in chips:
        # A slow float (one round per loop), each card out of step with the others.
        bob = 3.5 * math.sin(t / SECONDS * 2 * pi + c["i"] * 2.1 + (c["side"] > 0) * 1.3)
        # The big files jump when the press hits (nearest first); the shrunk ones hop
        # when it lets go.
        dist = abs(c["x"] - 640)
        if c["side"] < 0:
            hop = 10 * bump(t, HIT + dist / 3000, 0.3)
            tilt = 4 * bump(t, HIT + dist / 3000, 0.3) * (1 if c["i"] % 2 else -1)
        else:
            hop = 12 * bump(t, POPPED + 0.05 + dist / 2500, 0.34)
            tilt = 0
        im = c["img"].rotate(tilt, resample=Image.BICUBIC, expand=False) if tilt else c["img"]
        x = c["x"] * ss - im.width / 2
        y = (c["y"] + bob - hop) * ss - im.height / 2
        frame.alpha_composite(im, (int(x), int(y)))


# ---------------------------------------------------------------- output

def banner():
    scene = Scene(1280, 300, 1.25, 2, BANNER_PALETTE, chips=True)
    n = int(SECONDS * FPS)
    with tempfile.TemporaryDirectory() as tmp:
        for i in range(n):
            scene.frame(i / FPS).save(os.path.join(tmp, f"f{i:04d}.png"))
        vf = ("split[a][b];[a]palettegen=max_colors=160:stats_mode=diff[p];"
              "[b][p]paletteuse=dither=bayer:bayer_scale=3:diff_mode=rectangle")
        subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-framerate", str(FPS), "-i",
                        os.path.join(tmp, "f%04d.png"), "-vf", vf, "-loop", "0", OUT], check=True)
    print(OUT, os.path.getsize(OUT) // 1024, "KB")


# Full-screen scenes for the sample clip: the same squash on a new colour every loop.
VIDEO_PALETTES = [
    ((236, 244, 255), (214, 228, 255), [(0.5, 0.45, 0.35, (255, 255, 255), 0.8)]),
    ((255, 241, 230), (255, 220, 200), [(0.5, 0.45, 0.35, (255, 250, 244), 0.8)]),
    ((232, 250, 241), (200, 238, 220), [(0.5, 0.45, 0.35, (248, 255, 251), 0.8)]),
    ((244, 236, 255), (224, 208, 255), [(0.5, 0.45, 0.35, (252, 248, 255), 0.8)]),
    ((255, 248, 224), (255, 232, 170), [(0.5, 0.45, 0.35, (255, 253, 244), 0.8)]),
]


def video(out, seconds):
    """A 1080p clip of the scene, for record.py when no clip is given."""
    fps = 30
    scenes = [Scene(1920, 1080, 3.6, 1, pal, chips=False) for pal in VIDEO_PALETTES]
    ff = subprocess.Popen(["ffmpeg", "-y", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "rgb24",
                           "-s", "1920x1080", "-r", str(fps), "-i", "-", "-c:v", "libx264", "-preset",
                           "veryfast", "-crf", "16", "-pix_fmt", "yuv420p", out], stdin=subprocess.PIPE)
    for i in range(int(seconds * fps)):
        t = i / fps
        ff.stdin.write(scenes[int(t / SECONDS) % len(scenes)].render(t).tobytes())
    ff.stdin.close()
    ff.wait()


if __name__ == "__main__":
    if len(sys.argv) > 2 and sys.argv[1] == "--video":
        video(sys.argv[2], float(sys.argv[3]) if len(sys.argv) > 3 else 56)
    else:
        banner()
