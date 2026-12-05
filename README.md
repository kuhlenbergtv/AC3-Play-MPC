![AC3 Play — face](vst/art/bg_ac3play.jpg)

# AC3 Play — MPC instrument player

**AC3 Play** (AC3 Technologies) is a player plug-in for MPC standalone
hardware. Copy a library folder onto the device's storage, browse to it
on the plug-in's own page, tap an instrument, and play it — in place,
through AC3 Play's own engine. Nothing is converted, nothing goes back
to a desktop.

## Formats in v1.0.0

- **SFZ** — regions, velocity layers, loops, round-robin, random,
  keyswitches, release triggers, choke groups, per-group amp envelopes.
- **Decent Sampler (.dspreset)** — groups/samples, velocity layers,
  loops, per-group amp envelopes, round-robin where authored. WAV and
  AIFF samples (FLAC is reported, not played, in v1).

Planned: EXS24 + NCW decode (phase 2), unlocked Kontakt generations
(phase 3, gated on the Kontakt converter's Phase 0 spike). Encrypted
Player libraries (.nicnt/.nkx) are refused at every phase, by design.

## Memory discipline

Samples decode whole into RAM under a hard **256 MB cap**. An over-cap
instrument is refused with the reason on the display — never a crash or
a half-load. Missing samples are counted per instrument (found X / Y),
never silent. Multi-GB orchestral instruments will not load in v1:
there is no disk streaming, and the cap says so up front.

## Browsing

Storage roots: **Favourites**, **Library** (the `engine/Library` folder
inside the plug-in's own folder — drop library folders there over USB),
**Internal** (/sdcard) and **Card / USB** (/media). The browser shows
preflight facts per instrument (format, zones, decoded size) before
you commit to a load. Tap a row to open a folder or load an instrument;
the Q-Links walk the same lists. Tap **FAVOURITE** to star the loaded
instrument into the Favourites root.

## Player controls

Volume, Pan, Transpose, Tune, Cutoff, Resonance, Attack, Decay,
Sustain, Release — plus Velocity Curve, Glide and Polyphony (8/16/24/32)
on the INFO tab. Every control is live on the loaded instrument.

Rust engine on the fleet instrument route (sampler-core), original AC3
DSP throughout.
