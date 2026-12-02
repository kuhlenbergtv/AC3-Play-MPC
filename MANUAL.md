# AC3 Play — quick manual

## Load an instrument

1. Put library folders on the device: into the plug-in's
   `engine/Library` folder (USB file-transfer mode), anywhere on the
   internal drive, or on a card/USB stick.
2. On the PLAY page, pick the storage root (first Q-Link or the
   on-screen browser), open folders, and tap an instrument row — or
   turn the Instrument Q-Link and press LOAD.
3. The NOW PLAYING panel shows the instrument's name, zones, layers,
   RAM use and load time. The footer always shows RAM used against the
   256 MB cap and samples found / referenced.

Rows show their facts before you load: zone count, decoded size, an
OVER CAP marker when an instrument cannot fit, and a missing-sample
count when the folder is incomplete.

## Play

Ten knobs: Volume, Pan, Transpose, Tune, Cutoff, Resonance, Attack,
Decay, Sustain, Release. On the INFO tab: Polyphony (8/16/24/32),
Velocity Curve (Soft/Normal/Hard) and Glide, plus the loaded file's
full path, format facts and the last load message (including the exact
refusal reason for an over-cap or incomplete instrument).

## Favourites

With an instrument loaded, tap FAVOURITE (bottom right) to star it.
Starred instruments live under the Favourites root.

## Notes

- One instance holds one instrument; the last-loaded instrument is
  restored when the project reopens.
- SFZ keyswitches, round-robin, release samples and choke groups play
  as authored. Per-group filter opcodes in SFZ/DS files are not voiced
  in v1 — the player's own Cutoff/Resonance knobs are the filter.
- FLAC samples inside Decent Sampler presets are reported as missing
  in v1 (WAV and AIFF play).
