//! The shared internal model every runtime parser feeds: zones with
//! key/velocity ranges, root, tune, gain, one sustain loop, selection rules
//! (round-robin / random / keyswitch / release), a per-group amp envelope,
//! and a decode cache so one recording serving many zones (or slices of
//! one consolidated file) is decoded — and counted — exactly once.

use sampler_core::{EnvSpec, Instrument, InstrumentBuilder, LoopMode, SampleData, SustainMode, Zone};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct PZone {
    pub key_lo: u8,
    pub key_hi: u8,
    pub root: u8,
    pub vel_lo: u8,
    pub vel_hi: u8,
    pub path: PathBuf,
    pub gain: f32,          // linear
    pub tune_cents: f32,    // baked into playback by pitch offset at build (see build())
    pub start: usize,       // first frame to play
    pub end: Option<usize>, // exclusive end frame; None = whole file
    pub loop_mode: LoopMode,
    pub loop_xfade_sec: f32,
    pub sel_tag: u32,
    pub sel_mode: u8, // 0 scored, 1 round-robin, 2 random
    pub keyswitch: i16,
    pub env: Option<EnvSpec>,
    pub one_shot: bool,
    pub choke_group: u32, // SFZ group= (0 = none)
    pub off_by: u32,      // SFZ off_by= (0 = none)
}

impl PZone {
    pub fn new(path: PathBuf) -> Self {
        Self {
            key_lo: 0, key_hi: 127, root: 60, vel_lo: 0, vel_hi: 127,
            path, gain: 1.0, tune_cents: 0.0, start: 0, end: None,
            loop_mode: LoopMode::None, loop_xfade_sec: 0.0,
            sel_tag: 0, sel_mode: 0, keyswitch: -1, env: None, one_shot: false,
            choke_group: 0, off_by: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PRelease {
    pub root: u8,
    pub path: PathBuf,
    pub gain: f32,
    pub start: usize,
    pub end: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Parsed {
    pub name: String,
    pub format_label: String, // "SFZ" / "Decent Sampler"
    pub format_detail: String,
    pub zones: Vec<PZone>,
    pub releases: Vec<PRelease>,
    pub referenced: usize,   // sample references found in the file
    pub missing: Vec<String>, // file names that could not be resolved
    pub initial_keyswitch: Option<i16>,
    /// (attacker_group, victim_group) choke pairs from off_by/group.
    pub choke_pairs: Vec<(u32, u32)>,
}

/// Decode cache keyed by (path, start, end): one entry = one decoded
/// slice in RAM. `bytes` is the running decoded total (frames * 8).
pub struct DecodeCache {
    pub map: HashMap<(PathBuf, usize, Option<usize>), SampleData>,
    pub bytes: usize,
}

impl DecodeCache {
    pub fn new() -> Self { Self { map: HashMap::new(), bytes: 0 } }

    /// Decode (or reuse) one slice. Returns Err when the running total
    /// would exceed `cap` — the caller aborts the load with that reason.
    pub fn get(&mut self, path: &PathBuf, start: usize, end: Option<usize>, cap: usize) -> Result<SampleData, String> {
        let key = (path.clone(), start, end);
        if let Some(s) = self.map.get(&key) { return Ok(s.clone()); }
        let full = crate::decode::decode_file(path)?;
        let total = full.len_frames();
        let s = start.min(total);
        let e = end.unwrap_or(total).min(total).max(s);
        let frames = if s == 0 && e == total {
            full
        } else {
            SampleData { sample_rate: full.sample_rate, frames: std::sync::Arc::new(full.frames[s..e].to_vec()) }
        };
        let add = frames.len_frames() * 8;
        if self.bytes + add > cap {
            return Err(format!("decoded RAM would exceed the cap ({} MB > {} MB)",
                (self.bytes + add) / 1_000_000, cap / 1_000_000));
        }
        self.bytes += add;
        self.map.insert(key, frames.clone());
        Ok(frames)
    }
}

pub struct BuiltInstrument {
    pub instrument: Instrument,
    pub decoded_bytes: usize,
    pub found: usize,
    pub layers: usize,
    pub key_lo: u8,
    pub key_hi: u8,
    pub rr_max: usize,
}

/// Turn a parsed instrument into a sampler-core Instrument, decoding
/// samples under the RAM cap. Zones whose sample failed to resolve were
/// already dropped by the parser; a decode failure here (corrupt file)
/// drops that zone and is reported in the returned missing count delta
/// via `extra_missing`.
pub fn build(parsed: &Parsed, cap: usize) -> Result<(BuiltInstrument, Vec<String>), String> {
    let mut cache = DecodeCache::new();
    let mut extra_missing: Vec<String> = Vec::new();
    let mut b = InstrumentBuilder::new(&parsed.name).sustain(SustainMode::FullDamper);
    let mut found = 0usize;
    let mut key_lo = 127u8;
    let mut key_hi = 0u8;
    let mut rr_counts: HashMap<u32, usize> = HashMap::new();
    for z in &parsed.zones {
        let sample = match cache.get(&z.path, z.start, z.end, cap) {
            Ok(s) => s,
            Err(e) => {
                if e.contains("cap") { return Err(e); }
                extra_missing.push(z.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default());
                continue;
            }
        };
        found += 1;
        key_lo = key_lo.min(z.key_lo);
        key_hi = key_hi.max(z.key_hi);
        if z.sel_tag != 0 { *rr_counts.entry(z.sel_tag).or_insert(0) += 1; }
        // Loop points are stored against the SLICED sample: shift by the
        // slice start and clamp into the slice.
        let loop_mode = match z.loop_mode {
            LoopMode::Loop { start, end, .. } => {
                let len = sample.len_frames();
                let ls = start.saturating_sub(z.start).min(len);
                let le = end.saturating_sub(z.start).min(len).max(ls + 1).min(len.max(1));
                let xf = (z.loop_xfade_sec * sample.sample_rate) as usize;
                LoopMode::Loop { start: ls, end: le.max(1), xfade_len: xf }
            }
            LoopMode::None => LoopMode::None,
        };
        // Zone tune: the voice ratio is (sample_rate / host_rate) *
        // 2^((note - root) / 12), so scaling this zone's copy of the
        // sample rate by 2^(cents/1200) applies the tune exactly while
        // the shared frames stay untouched.
        let sample = if z.tune_cents != 0.0 {
            SampleData { sample_rate: sample.sample_rate * 2f32.powf(z.tune_cents / 1200.0), frames: sample.frames.clone() }
        } else { sample };
        b = b.zone(Zone {
            key_lo: z.key_lo, key_hi: z.key_hi, root_note: z.root,
            vel_lo: z.vel_lo, vel_hi: z.vel_hi,
            sample, gain: z.gain, loop_mode,
            group: if z.choke_group != 0 { z.choke_group.to_string() } else { String::new() },
            sel_tag: z.sel_tag, sel_mode: z.sel_mode, keyswitch: z.keyswitch,
            env: z.env, one_shot: z.one_shot,
        });
    }
    for r in &parsed.releases {
        match cache.get(&r.path, r.start, r.end, cap) {
            Ok(sample) => {
                b = b.release_sample(r.root, sample, r.gain);
            }
            Err(e) => {
                if e.contains("cap") { return Err(e); }
                extra_missing.push(r.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default());
            }
        }
    }
    let mut layer_set = std::collections::HashSet::new();
    for z in &parsed.zones { layer_set.insert((z.vel_lo, z.vel_hi)); }
    let inst = b.build();
    Ok((BuiltInstrument {
        instrument: inst,
        decoded_bytes: cache.bytes,
        found,
        layers: layer_set.len().max(1),
        key_lo: if found > 0 { key_lo } else { 0 },
        key_hi,
        rr_max: rr_counts.values().copied().max().unwrap_or(0),
    }, extra_missing))
}
