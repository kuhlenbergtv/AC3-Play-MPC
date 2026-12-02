#!/usr/bin/env python3
"""Generate the small demo library that ships inside AC3 Play's
engine/Library folder, so the plug-in makes sound on first load and
both v1 formats are exercised on the device: a two-velocity-layer SFZ
keys instrument and a looped Decent Sampler pad. All tones are
synthesised here (original AC3 test content, no third-party audio)."""
import math
import os
import struct
import wave

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEMO = os.path.join(ROOT, "Library", "Demo")
RATE = 44100


def write_wav(path, frames):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with wave.open(path, "wb") as w:
        w.setnchannels(2)
        w.setsampwidth(2)
        w.setframerate(RATE)
        out = bytearray()
        for l, r in frames:
            out += struct.pack("<hh", int(max(-1.0, min(1.0, l)) * 32767),
                               int(max(-1.0, min(1.0, r)) * 32767))
        w.writeframes(bytes(out))


def midi_hz(n):
    return 440.0 * 2 ** ((n - 69) / 12.0)


def keys_tone(root, bright):
    """Decaying keys tone, 2.5 s: fundamental + harmonics, slight stereo
    detune. `bright` adds upper harmonics (the hard velocity layer)."""
    f = midi_hz(root)
    secs = 2.5
    n = int(RATE * secs)
    frames = []
    for i in range(n):
        t = i / RATE
        env = math.exp(-t * 2.2)
        v = math.sin(2 * math.pi * f * t) * 0.55
        v += math.sin(2 * math.pi * f * 2 * t) * (0.30 if bright else 0.16) * math.exp(-t * 3.5)
        v += math.sin(2 * math.pi * f * 3 * t) * (0.20 if bright else 0.05) * math.exp(-t * 5.0)
        v += math.sin(2 * math.pi * f * 4.01 * t) * (0.10 if bright else 0.0) * math.exp(-t * 7.0)
        l = v * env * 0.8
        r = math.sin(2 * math.pi * f * 1.001 * t) * 0.55 * env * 0.8
        frames.append((l, r))
    return frames


def pad_tone(root):
    """Looped pad tone, 4 s, steady-state (loopable): two detuned saws
    through a slow tremolo, wrapped so the loop seam is continuous."""
    f = midi_hz(root)
    secs = 4.0
    n = int(RATE * secs)
    frames = []
    # Integer cycles of the fundamental in the buffer = seamless loop.
    cycles = round(f * secs)
    f = cycles / secs
    for i in range(n):
        t = i / RATE
        def saw(ph):
            return 2.0 * (ph - math.floor(ph + 0.5))
        v = (saw(f * t) * 0.30 + saw(f * 1.003 * t) * 0.30
             + math.sin(2 * math.pi * f * 0.5 * t) * 0.25)
        trem = 0.9 + 0.1 * math.sin(2 * math.pi * 0.25 * t)
        frames.append((v * trem * 0.5, v * trem * 0.5))
    return frames


def main():
    keys_dir = os.path.join(DEMO, "samples-keys")
    pad_dir = os.path.join(DEMO, "samples-pad")
    roots = [48, 55, 62, 69, 76]
    sfz = ["// AC3 Play demo keys - two velocity layers, minor-third roots",
           "<control> default_path=samples-keys/", ""]
    for root in roots:
        for layer, bright in (("soft", False), ("hard", True)):
            name = f"keys_{root}_{layer}.wav"
            write_wav(os.path.join(keys_dir, name), keys_tone(root, bright))
        lo = max(0, root - 3)
        hi = min(127, root + 4)
        sfz.append("<group> ampeg_attack=0.002 ampeg_decay=2.8 ampeg_sustain=0 ampeg_release=0.12")
        sfz.append(f"<region> sample=keys_{root}_soft.wav key={root} lokey={lo} hikey={hi} lovel=0 hivel=80")
        sfz.append(f"<region> sample=keys_{root}_hard.wav key={root} lokey={lo} hikey={hi} lovel=81 hivel=127")
        sfz.append("")
    with open(os.path.join(DEMO, "AC3 Demo Keys.sfz"), "w") as fh:
        fh.write("\n".join(sfz))

    proots = [48, 60, 72]
    samples = []
    for root in proots:
        name = f"pad_{root}.wav"
        write_wav(os.path.join(pad_dir, name), pad_tone(root))
        lo = max(0, root - 6)
        hi = min(127, root + 5)
        samples.append(
            f'      <sample path="samples-pad/{name}" loNote="{lo}" hiNote="{hi}" '
            f'rootNote="{root}" loopStart="0" loopEnd="176400" loopEnabled="true"/>')
    ds = f"""<?xml version="1.0" encoding="UTF-8"?>
<DecentSampler minVersion="1.0.0">
  <groups attack="0.35" decay="0.0" sustain="1.0" release="1.2">
    <group name="Demo Pad">
{chr(10).join(samples)}
    </group>
  </groups>
</DecentSampler>
"""
    with open(os.path.join(DEMO, "AC3 Demo Pad.dspreset"), "w") as fh:
        fh.write(ds)
    print("demo library written to", DEMO)


if __name__ == "__main__":
    main()
