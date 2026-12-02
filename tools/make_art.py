#!/usr/bin/env python3
"""AC3 Play skin art, generated from the APPROVED face
(~/workspace/ac3-play/face.html — Wallace approved the face Dec 2, 2026).

Following the fleet pattern (Lester): the shipped background is the
approved face itself with exactly the widget-drawn elements hidden —
the MPC widgets (list tiles, readouts, knob strips, buttons, meter)
seat into the same geometry the mock was approved in.

Outputs (vst/art/):
  bg_ac3play.jpg  the PLAY page background (1280x628)
  bg_info.jpg     the INFO page background (same plate + header)
  knob.png        128-frame knob filmstrip (76x76 frames) from the
                  mock's own knob CSS (fluted ring + silver cap), with a
                  blue pointer rotated per frame in PIL
  meter.png       64-frame level meter strip (382x12 frames)
  row_off.png / row_on.png   list tile pictures (720x40)
  tile.png        270x110 browser tile (centre crop of the approved mock)
"""
import math
import os
import re
import subprocess
import sys

from PIL import Image, ImageDraw, ImageFilter

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ART = os.path.join(ROOT, "vst", "art")
STUDY = os.path.expanduser("~/workspace/ac3-play")
CHROME = os.path.expanduser("~/.cache/ms-playwright/chromium-1255/chrome-linux64/chrome")


def shoot(html_path, out_png, w=5120, h=2752):
    subprocess.run(
        [CHROME, "--headless", "--disable-gpu", "--no-sandbox", "--hide-scrollbars",
         "--disable-dev-shm-usage", "--force-device-scale-factor=1",
         f"--window-size={w},{h}", f"--screenshot={out_png}", f"file://{html_path}"],
        check=True, capture_output=True)


def render_bg():
    src = open(os.path.join(STUDY, "face.html")).read()
    skin_css = """
<style>
  body.skin .brow { visibility:hidden; }
  body.skin .crumb { visibility:hidden; }
  body.skin .pill { visibility:hidden; }
  body.skin .pathchip, body.skin .pathchip b { color:transparent; }
  body.skin .headstat, body.skin .headstat .ok { color:transparent; }
  body.skin .np-name, body.skin .np-sub { visibility:hidden; }
  body.skin .fact .fv { visibility:hidden; }
  body.skin .kblabel { visibility:hidden; }
  body.skin .kbband { visibility:hidden; }
  body.skin .meter .mseg { visibility:hidden; }
  body.skin .meterrow .mlabel:last-child { color:transparent; }
  body.skin .sibs { visibility:hidden; }
  body.skin .knob { visibility:hidden; }
  body.skin .knoblabel, body.skin .knobval { visibility:hidden; }
  body.skin .footer div { color:transparent; }
</style>"""
    src = src.replace("<body>", '<body class="skin">' + skin_css)
    html = os.path.join(ART, "face-skin.html")
    open(html, "w").write(src)
    raw = os.path.join(ART, "bg-raw.png")
    shoot(html, raw)
    im = Image.open(raw).crop((0, 0, 5120, 2512)).resize((1280, 628), Image.LANCZOS)
    im.convert("RGB").save(os.path.join(ART, "bg_ac3play.jpg"), quality=92)
    print("bg_ac3play.jpg", im.size)


def render_info_bg():
    src = open(os.path.join(STUDY, "face.html")).read()
    # Keep the plate + header (brand, title); replace everything from
    # .main on with the INFO panel (readouts/widgets draw the content).
    head = src.split('<div class="main">')[0]
    info = """
  <div class="panel" style="position:absolute; left:48px; right:48px; top:340px; height:1150px;">
    <div style="font-size:46px; letter-spacing:8px; color:#aeb4c0; font-weight:bold;">INFO</div>
    <div style="margin-top:26px; font-size:36px; letter-spacing:4px; color:#8f96a3;">FILE FACTS</div>
    <div style="margin-top:560px; font-size:36px; letter-spacing:4px; color:#8f96a3;">PLAYER</div>
  </div>
</div></body></html>"""
    html = os.path.join(ART, "info-skin.html")
    open(html, "w").write(head + info)
    raw = os.path.join(ART, "bg-info-raw.png")
    shoot(html, raw)
    im = Image.open(raw).crop((0, 0, 5120, 2512)).resize((1280, 628), Image.LANCZOS)
    im.convert("RGB").save(os.path.join(ART, "bg_info.jpg"), quality=92)
    print("bg_info.jpg", im.size)


def knob_strip():
    """128 frames of 76x76: the mock's fluted ring + silver cap rendered
    once in Chromium (pointer removed), then the blue pointer drawn in
    PIL and rotated per frame. Angle law: -135 .. +135 degrees."""
    S = 76
    html = os.path.join(ART, "knob-master.html")
    open(html, "w").write("""<!DOCTYPE html><html><head><meta charset="utf-8"><style>
  html,body{margin:0;padding:0;background:transparent;}
  .knob { position:relative; width:288px; height:288px; margin:8px; }
  .knobring { position:absolute; inset:0; border-radius:50%;
    background: repeating-conic-gradient(from 0deg, #3c3d45 0deg 3deg, #17181c 3deg 6deg);
    box-shadow: 0 14px 26px rgba(0,0,0,.65), inset 0 3px 6px rgba(255,255,255,.14), inset 0 -8px 14px rgba(0,0,0,.7); }
  .knobcap { position:absolute; inset:30px; border-radius:50%;
    background: radial-gradient(circle at 34% 28%, #fdfefe 0%, #d7dde4 30%, #878e99 55%, #565d67 78%, #33373f 100%);
    box-shadow: inset 0 -10px 22px rgba(0,0,0,.45), inset 0 8px 16px rgba(255,255,255,.55), 0 4px 10px rgba(0,0,0,.6); }
</style></head><body><div class="knob"><div class="knobring"></div><div class="knobcap"></div></div></body></html>""")
    raw = os.path.join(ART, "knob-master-raw.png")
    subprocess.run([CHROME, "--headless", "--disable-gpu", "--no-sandbox",
                    "--hide-scrollbars", "--disable-dev-shm-usage",
                    "--default-background-color=00000000",
                    "--window-size=304,304", f"--screenshot={raw}",
                    f"file://{html}"], check=True, capture_output=True)
    master = Image.open(raw).convert("RGBA").resize((S, S), Image.LANCZOS)

    frames = []
    cx = cy = (S - 1) / 2.0
    for i in range(128):
        v = i / 127.0
        a_deg = -135.0 + 270.0 * v
        img = master.copy()
        ptr = Image.new("RGBA", (S, S), (0, 0, 0, 0))
        d = ImageDraw.Draw(ptr)
        # pointer line pointing straight up (mock: near the rim, blue)
        d.line([cx, 6, cx, 30], fill=(46, 124, 246, 255), width=5)
        d.ellipse([cx - 2.5, 4, cx + 2.5, 9], fill=(120, 180, 255, 255))
        ptr = ptr.rotate(-a_deg, resample=Image.BICUBIC, center=(cx, cy))
        img.alpha_composite(ptr)
        frames.append(img)
    strip = Image.new("RGBA", (S, S * 128), (0, 0, 0, 0))
    for i, f in enumerate(frames):
        strip.paste(f, (0, i * S))
    strip.save(os.path.join(ART, "knob.png"))
    print("knob.png", strip.size)


def meter_strip():
    W, H, N = 382, 12, 64
    strip = Image.new("RGBA", (W, H * N), (0, 0, 0, 0))
    for i in range(N):
        fr = Image.new("RGBA", (W, H), (10, 10, 13, 255))
        d = ImageDraw.Draw(fr)
        fill = int(round(W * i / (N - 1)))
        for x in range(fill):
            t = x / W
            if t < 0.70:
                col = (47 + int(40 * t / 0.70), 174 + int(41 * t / 0.70), 92, 255)
            elif t < 0.88:
                col = (232, 195, 58, 255)
            else:
                col = (232, 72, 58, 255)
            d.line([x, 1, x, H - 2], fill=col)
        strip.paste(fr, (0, i * H))
    strip.save(os.path.join(ART, "meter.png"))
    print("meter.png", strip.size)


def row_tiles():
    W, H, SS = 720, 40, 2
    for name, on in (("row_off.png", False), ("row_on.png", True)):
        im = Image.new("RGBA", (W * SS, H * SS), (0, 0, 0, 0))
        d = ImageDraw.Draw(im)
        r = 9 * SS
        if on:
            fill = (35, 78, 148, 255)
            outline = (46, 124, 246, 255)
        else:
            fill = (26, 27, 34, 255)
            outline = (58, 59, 69, 255)
        d.rounded_rectangle([1, 1, W * SS - 2, H * SS - 2], radius=r, fill=fill, outline=outline, width=2 * SS)
        if on:
            glow = Image.new("RGBA", im.size, (0, 0, 0, 0))
            dg = ImageDraw.Draw(glow)
            dg.rounded_rectangle([4, 4, 14 * SS, H * SS - 4], radius=5 * SS, fill=(46, 124, 246, 200))
            im.alpha_composite(glow.filter(ImageFilter.GaussianBlur(2 * SS)))
        im = im.resize((W, H), Image.LANCZOS)
        im.save(os.path.join(ART, name))
        print(name, im.size)


def seg_pills():
    W, H = 240, 64
    for name, on in (("seg_off.png", False), ("seg_on.png", True)):
        im = Image.new("RGBA", (W, H), (0, 0, 0, 0))
        d = ImageDraw.Draw(im)
        fill = (23, 38, 66, 255) if on else (19, 20, 25, 255)
        outline = (46, 124, 246, 255) if on else (69, 70, 80, 255)
        d.rounded_rectangle([1, 1, W - 2, H - 2], radius=14, fill=fill, outline=outline, width=2)
        if on:
            d.rounded_rectangle([W * 0.18, H - 12, W * 0.82, H - 7], radius=2, fill=(46, 124, 246, 255))
        im.save(os.path.join(ART, name))
        print(name, im.size)


def tile():
    face = Image.open(os.path.join(STUDY, "face_mock.png")).convert("RGB")
    t = face.crop((505, 259, 775, 369))
    assert t.size == (270, 110), t.size
    t.save(os.path.join(ART, "tile.png"))
    print("tile.png", t.size)


if __name__ == "__main__":
    render_bg()
    render_info_bg()
    knob_strip()
    meter_strip()
    seg_pills()
    row_tiles()
    tile()
