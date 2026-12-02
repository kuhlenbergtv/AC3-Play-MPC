//! sampler-core — shared, plugin-agnostic sample engine for the MPC CLAP wave.
//!
//! CONTRACT (plugin workers: this API is stable for the wave; see project README):
//! - Build an [`Instrument`] either from a sidecar `instrument.json`
//!   ([`Instrument::load_from_dir`]) or in code ([`InstrumentBuilder`]).
//! - Construct an [`Engine`] with it, set the host sample rate with
//!   [`Engine::set_sample_rate`], then per audio block either
//!   (a) collect the block's `nih_plug::prelude::NoteEvent<()>`s in timing order and call
//!       [`Engine::process_block`] (sample-accurate, preferred), or
//!   (b) drive [`Engine::handle_event`] + [`Engine::render_sample`] sample by sample.
//! - The plugin's own nih-plug params are read by the plugin and passed in as a
//!   [`CoreParams`] snapshot. Core never knows plugin param types.
//! - Silence contract: note-off, CC123, CC120, pedal-up (for pedal-held notes) and
//!   [`Engine::reset`] all terminate every voice; after `reset()` + one
//!   `process_block`, [`Engine::voices_active`] is 0. Plugins MUST call `reset()`
//!   from their nih-plug `reset()` and when deactivated.
//!
//! Interpolation: **cubic Catmull-Rom (Hermite)**, 4-point, per channel.
//! Events: in this pinned nih-plug rev there is no separate `MidiEvent` type —
//! MIDI CCs arrive as `NoteEvent::MidiCC` (requires `MidiConfig::MidiCCs` on the
//! plugin). Core handles NoteOn/NoteOff/Choke/MidiCC/MidiProgramChange.

pub mod manifest;
pub mod paths;
pub mod pool;

use nih_plug::prelude::NoteEvent;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

pub use pool::{PoolRule, PoolStatus, SamplePool};
pub use manifest::{
    InstrumentManifest, LoopManifest, NoiseAccentManifest, NoiseBandManifest, NoisePoolManifest,
    PitchModManifest, ReleaseManifest, ResonanceManifest, ZoneManifest,
};

// ---------------------------------------------------------------- samples

/// One decoded WAV: f32 stereo interleaved as [L,R] frames, at the file's own rate.
#[derive(Debug, Clone)]
pub struct SampleData {
    pub sample_rate: f32,
    pub frames: Arc<Vec<[f32; 2]>>,
}
impl SampleData {
    pub fn len_frames(&self) -> usize { self.frames.len() }
    /// Cubic Catmull-Rom sample at fractional frame position `pos` (clamped at edges).
    #[inline]
    pub fn sample_cubic(&self, pos: f64) -> [f32; 2] {
        let n = self.frames.len();
        if n == 0 { return [0.0, 0.0]; }
        let i = pos.floor() as isize;
        let t = (pos - i as f64) as f32;
        let get = |k: isize| self.frames[k.clamp(0, n as isize - 1) as usize];
        let (p0, p1, p2, p3) = (get(i - 1), get(i), get(i + 1), get(i + 2));
        let mut out = [0.0f32; 2];
        for ch in 0..2 {
            let (a, b, c, d) = (p0[ch], p1[ch], p2[ch], p3[ch]);
            out[ch] = 0.5 * ((2.0 * b) + (-a + c) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t * t
                + (-a + 3.0 * b - 3.0 * c + d) * t * t * t);
        }
        out
    }
}

fn load_wav(path: &std::path::Path) -> Result<SampleData, String> {
    let mut r = hound::WavReader::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let spec = r.spec();
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().collect::<Result<_, _>>().map_err(|e| e.to_string())?,
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>().map(|s| s.map(|v| v as f32 / max)).collect::<Result<_, _>>().map_err(|e| e.to_string())?
        }
    };
    let ch = spec.channels.max(1) as usize;
    let frames = raw.chunks_exact(ch).map(|f| if ch >= 2 { [f[0], f[1]] } else { [f[0], f[0]] }).collect();
    Ok(SampleData { sample_rate: spec.sample_rate as f32, frames: Arc::new(frames) })
}

// ---------------------------------------------------------------- instrument model

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopMode { None, Loop { start: usize, end: usize, xfade_len: usize } }

/// Per-group amp envelope override (AC3 Play vendored-core extension).
/// Zones without one fall back to the instrument-level env defaults.
#[derive(Debug, Clone, Copy)]
pub struct EnvSpec { pub attack_ms: f32, pub decay_ms: f32, pub sustain: f32, pub release_ms: f32 }

#[derive(Debug, Clone)]
pub struct Zone {
    pub key_lo: u8, pub key_hi: u8, pub root_note: u8,
    pub vel_lo: u8, pub vel_hi: u8,
    pub sample: SampleData, pub gain: f32,
    pub loop_mode: LoopMode, pub group: String,
    // AC3 Play vendored-core extensions (defaults reproduce prior behaviour):
    /// Selection group: zones sharing a nonzero tag compete via `sel_mode`
    /// (round-robin / random) instead of the plain scored pick.
    pub sel_tag: u32,
    /// 0 = scored pick, 1 = round-robin cycle, 2 = random.
    pub sel_mode: u8,
    /// -1 = always active; >= 0 = active only while the engine's keyswitch
    /// state equals this note number.
    pub keyswitch: i16,
    /// Per-zone amp envelope override; None = instrument env defaults.
    pub env: Option<EnvSpec>,
    /// One-shot zone: note-off (and the pedal) never release its voices.
    pub one_shot: bool,
}
#[derive(Debug, Clone)]
pub struct ReleaseZone { pub root_note: u8, pub sample: SampleData, pub gain: f32 }
#[derive(Debug, Clone)]
pub struct NoisePool {
    pub samples: Vec<SampleData>,
    /// Parallel to `samples`: true = exempt from no-immediate-repeat (manifest
    /// `files_exempt_repeat`). The guitar pools exempt nothing (spec rule F6).
    pub exempt_repeat: Vec<bool>,
    pub rr_index: usize, pub last_index: Option<usize>,
}
#[derive(Debug, Clone, Copy)]
pub struct NoiseAccent { pub min_st: u8, pub pool: usize, pub sample_index: usize, pub probability: f32 }
#[derive(Debug, Clone)]
pub struct NoiseBand { pub min_st: u8, pub pool: usize, pub accent: Option<NoiseAccent> } // indexes into Instrument::noise_pools

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SustainMode { Off, Simple, FullDamper }

#[derive(Debug, Clone)]
pub struct ResonanceConfig { pub enabled: bool, pub gain: f32 }
impl Default for ResonanceConfig { fn default() -> Self { Self { enabled: false, gain: 0.0 } } }

/// Per-voice pitch modulation config (wow = slow drift, flutter = fast
/// wobble). Rates in Hz, depths in cents at FULL amount. The engine scales
/// both depths by `Engine::pitch_mod_amount` (0.0 by default = OFF), so an
/// instrument carrying this config behaves exactly as before until a plugin
/// opts in via `Engine::set_pitch_mod_amount`. Each main voice gets a random
/// starting phase for both oscillators at note-on (deterministic per engine
/// seed), so voices drift independently like separate tape strips.
#[derive(Debug, Clone, Copy)]
pub struct PitchModConfig {
    pub wow_rate_hz: f32,
    pub wow_depth_cents: f32,
    pub flutter_rate_hz: f32,
    pub flutter_depth_cents: f32,
}
impl Default for PitchModConfig { fn default() -> Self { Self { wow_rate_hz: 0.0, wow_depth_cents: 0.0, flutter_rate_hz: 0.0, flutter_depth_cents: 0.0 } } }
impl PitchModConfig {
    pub fn is_off(&self) -> bool {
        self.wow_depth_cents == 0.0 && self.flutter_depth_cents == 0.0
    }
}

#[derive(Debug, Clone)]
pub struct Instrument {
    pub name: String,
    pub zones: Vec<Zone>,
    pub release_zones: Vec<ReleaseZone>,
    pub noise_pools: Vec<NoisePool>,
    pub noise_bands: Vec<NoiseBand>,      // sorted ascending by min_st
    pub noise_probability: f32,           // default 0.7
    pub noise_min_interval_st: u8,        // default 2
    pub noise_chord_window_ms: f32,       // default 0 = disabled; guitar sets 30 (spec rule F2)
    pub one_shot: bool,
    pub sustain_mode: SustainMode,
    pub release_fade_ms: f32,             // default 30
    // AC3 Play extension: instrument-level amp envelope defaults
    // (5 ms / 0 / 1.0 reproduce the original fixed attack ramp exactly).
    pub env_attack_ms: f32,               // default 5
    pub env_decay_ms: f32,                // default 0
    pub env_sustain: f32,                 // default 1.0
    pub release_gain_divisor: f32,        // default 90
    pub release_gain_max: f32,            // default 1.6
    pub release_pitch_follow: bool,       // default true; false = releases never pitch-shifted (guitar rule)
    pub release_gain_from_on_velocity: bool, // default false; true = release gain uses note-on velocity (guitar rule S5)
    pub resonance: ResonanceConfig,
    pub voice_cap: usize,                 // default 64
    pub rng_seed: u64,                    // default 0x5EED_0001
    /// Optional wow/flutter config; default all-zero (feature off).
    pub pitch_mod: PitchModConfig,
}

impl Instrument {
    /// Load `instrument.json` + WAVs from a sidecar folder.
    pub fn load_from_dir(dir: &std::path::Path) -> Result<Instrument, String> {
        let text = std::fs::read_to_string(dir.join("instrument.json"))
            .map_err(|e| format!("{}: {e}", dir.join("instrument.json").display()))?;
        let m: InstrumentManifest = serde_json::from_str(&text).map_err(|e| format!("instrument.json: {e}"))?;
        Self::from_manifest(&m, dir)
    }
    pub fn from_manifest(m: &InstrumentManifest, base: &std::path::Path) -> Result<Instrument, String> {
        // Per-manifest decode cache (Electric Mint vendored-core fix,
        // storage-only and bit-identical): banks where one recording
        // serves many zones (string-assignment transposition, layer
        // fills) previously re-decoded the same file once per zone,
        // multiplying the decoded-bank RAM by the duplication factor.
        // SampleData is Arc-backed, so zones now share one decode.
        let mut cache: std::collections::HashMap<std::path::PathBuf, SampleData> =
            std::collections::HashMap::new();
        let mut load_cached = |cache: &mut std::collections::HashMap<std::path::PathBuf, SampleData>,
                               file: &str| -> Result<SampleData, String> {
            let path = base.join(file);
            if let Some(s) = cache.get(&path) { return Ok(s.clone()); }
            let s = load_wav(&path)?;
            cache.insert(path, s.clone());
            Ok(s)
        };
        let mut zones = Vec::new();
        for z in &m.zones {
            zones.push(Zone {
                key_lo: z.key_range[0], key_hi: z.key_range[1], root_note: z.root_note,
                vel_lo: z.vel_range[0], vel_hi: z.vel_range[1],
                sample: load_cached(&mut cache, &z.file)?, gain: z.gain,
                loop_mode: match &z.loop_ { None => LoopMode::None, Some(l) => LoopMode::Loop { start: l.start, end: l.end, xfade_len: l.xfade_len } },
                group: z.group.clone().unwrap_or_default(),
                sel_tag: 0, sel_mode: 0, keyswitch: -1, env: None, one_shot: false,
            });
        }
        let mut release_zones = Vec::new();
        if let Some(rel) = &m.releases {
            for rz in &rel.zones {
                release_zones.push(ReleaseZone { root_note: rz.root_note, sample: load_cached(&mut cache, &rz.file)?, gain: rz.gain });
            }
        }
        let mut noise_pools = Vec::new();
        let mut noise_bands = Vec::new();
        if let Some(np) = &m.noise {
            for p in &np.pools {
                let mut samples = Vec::new();
                for f in &p.files { samples.push(load_cached(&mut cache, f)?); }
                let exempt_repeat = p.files.iter().map(|f| p.files_exempt_repeat.contains(f)).collect();
                noise_pools.push(NoisePool { samples, exempt_repeat, rr_index: 0, last_index: None });
            }
            for (i, b) in np.bands.iter().enumerate() {
                let pool = np.pools.iter().position(|p| p.name == b.pool).ok_or(format!("noise band {} references unknown pool {}", i, b.pool))?;
                let accent = match &b.accent {
                    None => None,
                    Some(a) => {
                        let apool = np.pools.iter().position(|p| p.name == a.pool).ok_or(format!("noise band {} accent references unknown pool {}", i, a.pool))?;
                        let sample_index = np.pools[apool].files.iter().position(|f| f == &a.file)
                            .ok_or(format!("noise band {} accent file {} not in pool {}", i, a.file, a.pool))?;
                        Some(NoiseAccent { min_st: a.min_st, pool: apool, sample_index, probability: a.probability })
                    }
                };
                noise_bands.push(NoiseBand { min_st: b.min_st, pool, accent });
            }
            noise_bands.sort_by_key(|b| b.min_st);
        }
        let b = &m.behaviour;
        Ok(Instrument {
            name: m.name.clone(), zones, release_zones, noise_pools, noise_bands,
            noise_probability: m.noise.as_ref().map(|n| n.probability).unwrap_or(0.7),
            noise_min_interval_st: m.noise.as_ref().map(|n| n.min_interval_st).unwrap_or(2),
            noise_chord_window_ms: m.noise.as_ref().map(|n| n.chord_window_ms).unwrap_or(0.0),
            one_shot: b.one_shot,
            env_attack_ms: 5.0, env_decay_ms: 0.0, env_sustain: 1.0,
            sustain_mode: match b.sustain.as_str() { "full" => SustainMode::FullDamper, "simple" => SustainMode::Simple, _ => SustainMode::Off },
            release_fade_ms: b.release_fade_ms,
            release_gain_divisor: b.release_gain_divisor,
            release_gain_max: b.release_gain_max,
            release_pitch_follow: b.release_pitch_follow,
            release_gain_from_on_velocity: b.release_gain_from_on_velocity,
            resonance: m.resonance.as_ref().map(|r| ResonanceConfig { enabled: r.enabled, gain: r.gain }).unwrap_or_default(),
            voice_cap: b.voice_cap, rng_seed: b.rng_seed,
            pitch_mod: m.pitch_mod.as_ref().map(|p| PitchModConfig {
                wow_rate_hz: p.wow_rate_hz, wow_depth_cents: p.wow_depth_cents,
                flutter_rate_hz: p.flutter_rate_hz, flutter_depth_cents: p.flutter_depth_cents,
            }).unwrap_or_default(),
        })
    }
    /// An instrument with no zones: renders silence. The missing-pool state.
    pub fn empty(name: &str) -> Instrument { InstrumentBuilder::new(name).build() }

    /// Flat-folder mode (the ONE-SHOTS plugin's contract): every WAV in `dir`,
    /// sorted by file name, becomes a one-shot zone on successive notes starting
    /// at note 36 (36 = first file). No manifest is read or required.
    pub fn load_flat_dir(dir: &std::path::Path) -> Result<Instrument, String> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(|e| e.ok()).map(|e| e.path())
            .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("wav")).unwrap_or(false)).collect();
        files.sort_by(|a, b| a.file_name().unwrap_or_default().cmp(b.file_name().unwrap_or_default()));
        let mut b = InstrumentBuilder::new(&format!("flat:{}", dir.display())).one_shot(true).sustain(SustainMode::Off);
        for (i, f) in files.iter().enumerate() {
            let note = 36u8.saturating_add(i as u8);
            b = b.zone_wav((note, note), note, (0, 127), f, 1.0, LoopMode::None)?;
        }
        Ok(b.build())
    }

    /// Nearest zone for (note, vel127): among zones whose key range contains the note,
    /// prefer a velocity range containing vel; else nearest velocity range; key-distance breaks ties.
    pub fn pick_zone(&self, note: u8, vel127: u8) -> Option<usize> {
        let mut best: Option<(i32, usize)> = None;
        for (i, z) in self.zones.iter().enumerate() {
            let key_dist = if note < z.key_lo { (z.key_lo - note) as i32 } else if note > z.key_hi { (note - z.key_hi) as i32 } else { 0 };
            let vel_dist = if vel127 < z.vel_lo { (z.vel_lo - vel127) as i32 } else if vel127 > z.vel_hi { (vel127 - z.vel_hi) as i32 } else { 0 };
            let score = vel_dist * 1000 + key_dist;
            if best.map_or(true, |(s, _)| score < s) { best = Some((score, i)); }
        }
        best.map(|(_, i)| i)
    }
    pub fn pick_release(&self, note: u8) -> Option<usize> {
        self.release_zones.iter().enumerate().min_by_key(|(_, r)| (r.root_note as i32 - note as i32).abs()).map(|(i, _)| i)
    }
}

/// Builder API for plugins that construct instruments in code.
pub struct InstrumentBuilder { inst: Instrument }
impl InstrumentBuilder {
    pub fn new(name: &str) -> Self {
        Self { inst: Instrument { name: name.into(), zones: vec![], release_zones: vec![], noise_pools: vec![], noise_bands: vec![],
            noise_probability: 0.7, noise_min_interval_st: 2, noise_chord_window_ms: 0.0, one_shot: false,
            env_attack_ms: 5.0, env_decay_ms: 0.0, env_sustain: 1.0, sustain_mode: SustainMode::FullDamper,
            release_fade_ms: 30.0, release_gain_divisor: 90.0, release_gain_max: 1.6, release_pitch_follow: true, release_gain_from_on_velocity: false,
            resonance: ResonanceConfig::default(), voice_cap: 64, rng_seed: 0x5EED_0001, pitch_mod: PitchModConfig::default() } }
    }
    pub fn zone(mut self, z: Zone) -> Self { self.inst.zones.push(z); self }
    pub fn zone_wav(mut self, key: (u8, u8), root: u8, vel: (u8, u8), path: &std::path::Path, gain: f32, loop_mode: LoopMode) -> Result<Self, String> {
        self.inst.zones.push(Zone { key_lo: key.0, key_hi: key.1, root_note: root, vel_lo: vel.0, vel_hi: vel.1, sample: load_wav(path)?, gain, loop_mode, group: String::new(), sel_tag: 0, sel_mode: 0, keyswitch: -1, env: None, one_shot: false });
        Ok(self)
    }
    /// AC3 Play extension: add a release zone from an already-decoded sample.
    pub fn release_sample(mut self, root: u8, sample: SampleData, gain: f32) -> Self {
        self.inst.release_zones.push(ReleaseZone { root_note: root, sample, gain }); self
    }
    pub fn release_wav(mut self, root: u8, path: &std::path::Path, gain: f32) -> Result<Self, String> {
        self.inst.release_zones.push(ReleaseZone { root_note: root, sample: load_wav(path)?, gain }); Ok(self)
    }
    pub fn one_shot(mut self, v: bool) -> Self { self.inst.one_shot = v; self }
    pub fn sustain(mut self, v: SustainMode) -> Self { self.inst.sustain_mode = v; self }
    pub fn release_fade_ms(mut self, v: f32) -> Self { self.inst.release_fade_ms = v; self }
    pub fn voice_cap(mut self, v: usize) -> Self { self.inst.voice_cap = v.max(1); self }
    pub fn rng_seed(mut self, v: u64) -> Self { self.inst.rng_seed = v; self }
    pub fn pitch_mod(mut self, v: PitchModConfig) -> Self { self.inst.pitch_mod = v; self }
    /// AC3 Play extension: instrument-level amp envelope defaults.
    pub fn env_defaults(mut self, attack_ms: f32, decay_ms: f32, sustain: f32) -> Self {
        self.inst.env_attack_ms = attack_ms; self.inst.env_decay_ms = decay_ms; self.inst.env_sustain = sustain; self
    }
    pub fn build(self) -> Instrument { self.inst }
}

// ---------------------------------------------------------------- engine

#[derive(Debug, Clone, Copy)]
pub struct CoreParams { pub master_gain: f32, pub program: i32 }
impl Default for CoreParams { fn default() -> Self { Self { master_gain: 1.0, program: 0 } } }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VoiceKind { Main, Release, Noise }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VoiceState { Playing, Releasing, Killing }

struct Voice {
    kind: VoiceKind, state: VoiceState,
    sample: SampleData, pos: f64, ratio: f64, loop_mode: LoopMode,
    note: u8, channel: u8, vel127: u8, gain: f32,
    // AC3 Play extension: per-voice ADSR snapshot (zone env override or
    // instrument defaults). Defaults reproduce the original fixed 5 ms
    // attack ramp with no decay at sustain 1.0.
    env_stage: u8, env_level: f32,
    env_atk_total: usize, env_dec_left: usize, env_dec_total: usize, env_sustain: f32,
    rel_override: Option<f32>, one_shot: bool,
    fade_left: usize, fade_total: usize, fade_from: f32,
    pedal_held: bool, seq: u64,
    // Wow/flutter (main voices only; zero depths = no modulation, ever).
    // Rates/depths are snapshotted from the instrument at spawn; phases are
    // per-voice random; `mod_amount` is refreshed from the engine each sample.
    wow_phase: f64, fl_phase: f64,
    wow_rate: f64, wow_depth: f32, fl_rate: f64, fl_depth: f32,
    mod_amount: f32,
    // Global pitch offset (tuning + pitch bend), snapshotted at spawn
    // and refreshed on every live voice by Engine::set_pitch_offset_cents.
    po_cents: f64,
}

pub struct Engine {
    pub instrument: Instrument,
    host_rate: f32,
    voices: Vec<Voice>,
    pedal_down: bool,
    pedal_deferred: Vec<(u8, u8, u8)>, // (channel, note, off_vel127)
    held: BTreeSet<(u8, u8)>,          // (channel, note) physically held (note-on without note-off)
    last_note_on: Option<(u8, u8)>,    // (channel, note) for interval/noise rules — per part = per channel
    last_by_channel: [Option<u8>; 16],
    last_on_frame: [Option<u64>; 16],  // frame of the last note-on per channel (chord/strum window, spec F2)
    frame_pos: u64,                    // absolute frame at the start of the current process block
    event_frame: u64,                  // absolute frame of the event currently being handled
    rng_state: u64, note_counter: u64, seq_counter: u64,
    reset_pending: bool,
    pub last_error: Option<String>,
    pub samples_dir_used: Option<PathBuf>,
    /// Set by `Engine::from_pool`; `None` for builder/manifest-constructed engines.
    pub pool_status: Option<PoolStatus>,
    pub instrument_loaded: bool,
    /// Wow/flutter amount 0.0..=1.0 scaling the instrument's `pitch_mod`
    /// depths. Default 0.0 = OFF: with amount 0 (or zero depths) rendering is
    /// bit-identical to the unmodulated engine.
    pitch_mod_amount: f32,
    /// Global pitch offset in cents (tuning + pitch bend), applied to
    /// every voice's step on top of the wow/flutter modulation. Default
    /// 0.0 = off: rendering is bit-identical to the unoffset engine.
    pitch_offset_cents: f32,
    /// Plugin-controlled noise suppression (default FALSE = previous
    /// behaviour everywhere). While suppressed, `maybe_fire_noise` returns
    /// immediately: no noise voice, no probability roll (the RNG state is
    /// untouched), and the per-channel interval reference is NOT updated —
    /// suppressed note-ons leave no trace in the noise rules at all. The
    /// Acoustic Guitar uses this in CHORD STRUM mode, where the plugin
    /// itself generates the string note-ons for one hand placement and
    /// fret noise must neither fire nor consume determinism.
    noise_suppressed: bool,
    /// AC3 Play extension: active keyswitch note (-1 = none yet); zones
    /// with `keyswitch >= 0` sound only while it equals their value.
    ks_state: i16,
    /// AC3 Play extension: round-robin cursors per selection-group tag.
    rr_counters: std::collections::HashMap<u32, u32>,
}

impl Engine {
    pub fn new(instrument: Instrument) -> Self {
        let seed = instrument.rng_seed;
        Self { instrument, host_rate: 48000.0, voices: vec![], pedal_down: false, pedal_deferred: vec![],
            held: BTreeSet::new(), last_note_on: None, last_by_channel: [None; 16],
            last_on_frame: [None; 16], frame_pos: 0, event_frame: 0,
            rng_state: seed ^ 0x9E37_79B9_7F4A_7C15, note_counter: 0, seq_counter: 0,
            reset_pending: false, last_error: None, samples_dir_used: None, pool_status: None, instrument_loaded: true,
            pitch_mod_amount: 0.0, pitch_offset_cents: 0.0, noise_suppressed: false,
            ks_state: -1, rr_counters: std::collections::HashMap::new() }
    }
    /// Load from a resolved sidecar dir (direct manifest folder; used by tests/tools).
    pub fn from_sidecar(dir: &std::path::Path) -> Result<Self, String> {
        let inst = Instrument::load_from_dir(dir)?;
        let mut e = Self::new(inst); e.samples_dir_used = Some(dir.to_path_buf()); Ok(e)
    }
    /// THE plugin entry path: load `pool/<subfolder>/instrument.json`.
    /// Never fails: a missing pool or missing/unloadable manifest yields an
    /// engine with an EMPTY instrument (digital silence) whose `pool_status`
    /// and `instrument_loaded=false` tell the truth about why.
    pub fn from_pool(pool: &SamplePool, subfolder: &str) -> Self {
        match pool.load_instrument(subfolder) {
            Ok(inst) => { let mut e = Self::new(inst); e.pool_status = Some(pool.status.clone());
                          e.samples_dir_used = pool.instrument_dir(subfolder); e }
            Err(err) => { let mut e = Self::new(Instrument::empty(subfolder));
                          e.pool_status = Some(pool.status.clone()); e.instrument_loaded = false;
                          e.last_error = Some(err); e.samples_dir_used = pool.instrument_dir(subfolder); e }
        }
    }
    /// Same contract for the flat ONE-SHOTS folder (no manifest).
    pub fn from_pool_flat(pool: &SamplePool, subfolder: &str) -> Self {
        match pool.load_flat_oneshots(subfolder) {
            Ok(inst) => { let mut e = Self::new(inst); e.pool_status = Some(pool.status.clone());
                          e.samples_dir_used = pool.instrument_dir(subfolder); e }
            Err(err) => { let mut e = Self::new(Instrument::empty(subfolder));
                          e.pool_status = Some(pool.status.clone()); e.instrument_loaded = false;
                          e.last_error = Some(err); e.samples_dir_used = pool.instrument_dir(subfolder); e }
        }
    }
    /// Pool-status code for host surfacing: 0 MISSING/not-loaded, 1/2/3 = rule that hit.
    pub fn pool_status_code(&self) -> i32 {
        if !self.instrument_loaded { return 0; }
        self.pool_status.as_ref().map(|s| s.code()).unwrap_or(0)
    }
    pub fn set_sample_rate(&mut self, rate: f32) { self.host_rate = rate.max(1.0); }
    /// Set the wow/flutter amount (0.0..=1.0) scaling this instrument's
    /// `pitch_mod` depths. Default is 0.0 (off). Plugins call this per block
    /// from their amount parameter; instruments without a `pitch_mod` config
    /// (all-zero depths) are unaffected at any amount.
    pub fn set_pitch_mod_amount(&mut self, amount: f32) { self.pitch_mod_amount = amount.clamp(0.0, 1.0); }
    /// Set the global pitch offset in cents (tuning + pitch bend).
    /// Applies to voices spawned later AND refreshes every live voice,
    /// so a bend moves sounding notes. 0.0 restores bit-identical
    /// unoffset rendering. Noise voices never take the offset.
    pub fn set_pitch_offset_cents(&mut self, cents: f32) {
        self.pitch_offset_cents = cents;
        for v in self.voices.iter_mut() {
            if v.kind != VoiceKind::Noise { v.po_cents = cents as f64; }
        }
    }
    pub fn pitch_offset_cents(&self) -> f32 { self.pitch_offset_cents }
    /// AC3 Play extension: set the active keyswitch state (parsers set the
    /// file's default keyswitch right after a load).
    pub fn set_keyswitch_state(&mut self, note: i16) { self.ks_state = note; }
    pub fn keyswitch_state(&self) -> i16 { self.ks_state }
    /// Suppress (or re-enable) the fret-noise rules entirely. While
    /// suppressed, note-ons consume no RNG and do not update the noise
    /// interval reference — see the `noise_suppressed` field docs.
    pub fn set_noise_suppressed(&mut self, suppressed: bool) { self.noise_suppressed = suppressed; }
    pub fn noise_suppressed(&self) -> bool { self.noise_suppressed }
    pub fn pitch_mod_amount(&self) -> f32 { self.pitch_mod_amount }
    pub fn voices_active(&self) -> usize { self.voices.len() }
    pub fn pedal_down(&self) -> bool { self.pedal_down }
    pub fn held_notes(&self) -> Vec<u8> { self.held.iter().map(|&(_, n)| n).collect() }
    pub fn pedal_held_notes(&self) -> Vec<u8> {
        self.voices.iter().filter(|v| v.pedal_held && v.kind == VoiceKind::Main).map(|v| v.note).collect()
    }

    fn rng_next(&mut self) -> u64 { // xorshift64*
        let mut x = self.rng_state; x ^= x >> 12; x ^= x << 25; x ^= x >> 27; self.rng_state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn ms_to_samples(&self, ms: f32) -> usize { ((ms / 1000.0) * self.host_rate).round().max(1.0) as usize }

    fn spawn(&mut self, v: Voice) {
        // Voice cap: steal oldest first (already-fading voices are removed outright first).
        let cap = self.instrument.voice_cap.max(1);
        if self.voices.len() >= cap {
            if let Some(pos) = self.voices.iter().position(|x| x.state != VoiceState::Playing) { self.voices.remove(pos); }
            else if let Some(oldest) = self.voices.iter().enumerate().min_by_key(|(_, x)| x.seq).map(|(i, _)| i) {
                let n = self.ms_to_samples(5.0);
                self.voices[oldest].state = VoiceState::Killing;
                self.voices[oldest].fade_total = n; self.voices[oldest].fade_left = n; self.voices[oldest].fade_from = self.voices[oldest].env_level;
                // If still over cap after marking, drop the oldest killing voice to keep the cap hard.
                if self.voices.len() >= cap { self.voices.remove(oldest); }
            }
        }
        self.voices.push(v);
    }

    /// AC3 Play extension: scored zone pick honouring the keyswitch
    /// filter, with round-robin / random selection among zones that tie
    /// at the best score inside one `sel_tag` group.
    fn pick_zone_sel(&mut self, note: u8, vel127: u8) -> Option<usize> {
        let ks = self.ks_state;
        let score_of = |z: &Zone| -> i32 {
            let key_dist = if note < z.key_lo { (z.key_lo - note) as i32 } else if note > z.key_hi { (note - z.key_hi) as i32 } else { 0 };
            let vel_dist = if vel127 < z.vel_lo { (z.vel_lo - vel127) as i32 } else if vel127 > z.vel_hi { (vel127 - z.vel_hi) as i32 } else { 0 };
            vel_dist * 1000 + key_dist
        };
        let mut best: Option<(i32, usize)> = None;
        for (i, z) in self.instrument.zones.iter().enumerate() {
            if z.keyswitch >= 0 && z.keyswitch != ks { continue; }
            let score = score_of(z);
            if best.map_or(true, |(bs, _)| score < bs) { best = Some((score, i)); }
        }
        let (bs, bi) = best?;
        let (tag, mode) = (self.instrument.zones[bi].sel_tag, self.instrument.zones[bi].sel_mode);
        if tag == 0 || mode == 0 { return Some(bi); }
        let group: Vec<usize> = self.instrument.zones.iter().enumerate()
            .filter(|(_, z)| z.sel_tag == tag && z.sel_mode == mode && (z.keyswitch < 0 || z.keyswitch == ks) && score_of(z) == bs)
            .map(|(i, _)| i).collect();
        if group.len() <= 1 { return Some(bi); }
        let pick = match mode {
            1 => { let c = self.rr_counters.entry(tag).or_insert(0); let p = group[(*c as usize) % group.len()]; *c = c.wrapping_add(1); p }
            _ => { let r = self.rng_next(); group[(r % group.len() as u64) as usize] }
        };
        Some(pick)
    }

    fn start_main_voice(&mut self, channel: u8, note: u8, vel127: u8) {
        let Some(zi) = self.pick_zone_sel(note, vel127) else { return };
        let z = &self.instrument.zones[zi];
        let sample = z.sample.clone();
        let loop_mode = z.loop_mode;
        let zone_env = z.env;
        let zone_one_shot = z.one_shot;
        let ratio = (z.sample.sample_rate / self.host_rate) as f64 * 2f64.powf((note as f64 - z.root_note as f64) / 12.0);
        // Residual velocity gain (documented rule): zones are assumed recorded at their
        // vel_hi, so gain = zone.gain * (vel / vel_hi) keeps loudness continuous where
        // one velocity layer hands off to the next (the louder layer starts attenuated).
        let gain = z.gain * (vel127 as f32 / z.vel_hi.max(1) as f32).clamp(0.0, 1.0);
        // AC3 Play extension: envelope snapshot — the zone's override, or
        // the instrument defaults (5 ms / 0 / 1.0 = original behaviour).
        let env = zone_env.unwrap_or(EnvSpec { attack_ms: self.instrument.env_attack_ms,
            decay_ms: self.instrument.env_decay_ms, sustain: self.instrument.env_sustain,
            release_ms: self.instrument.release_fade_ms });
        let atk = self.ms_to_samples(env.attack_ms.max(0.0));
        let dec = if env.decay_ms > 0.0 { self.ms_to_samples(env.decay_ms) } else { 0 };
        self.seq_counter += 1;
        // Wow/flutter: snapshot the instrument config; per-voice random phases
        // from the engine RNG (deterministic per seed) so voices drift apart.
        let pm = self.instrument.pitch_mod;
        // Instruments without a pitch_mod config consume NO rng here, so
        // their noise-rule determinism is exactly as before this feature.
        let (wow_phase, fl_phase) = if pm.is_off() { (0.0, 0.0) } else {
            ((self.rng_next() % 1_000_000) as f64 / 1_000_000.0,
             (self.rng_next() % 1_000_000) as f64 / 1_000_000.0)
        };
        self.spawn(Voice { kind: VoiceKind::Main, state: VoiceState::Playing, sample, pos: 0.0, ratio, loop_mode,
            note, channel, vel127, gain, env_stage: 0, env_level: 0.0, env_atk_total: atk,
            env_dec_left: dec, env_dec_total: dec, env_sustain: env.sustain.clamp(0.0, 1.0),
            rel_override: zone_env.map(|e| e.release_ms), one_shot: zone_one_shot || self.instrument.one_shot,
            fade_left: 0, fade_total: 1, fade_from: 1.0,
            pedal_held: false, seq: self.seq_counter,
            wow_phase, fl_phase, wow_rate: pm.wow_rate_hz as f64, wow_depth: pm.wow_depth_cents,
            fl_rate: pm.flutter_rate_hz as f64, fl_depth: pm.flutter_depth_cents, mod_amount: 0.0,
            po_cents: self.pitch_offset_cents as f64 });
    }

    /// `gain_vel127` is the velocity the release gain law scales by: the
    /// note-off velocity by default, or the note-on velocity when the
    /// instrument sets `release_gain_from_on_velocity` (spec rule S5);
    /// `release_main_voices` resolves which one applies.
    fn fire_release(&mut self, channel: u8, note: u8, gain_vel127: u8) {
        if self.instrument.release_zones.is_empty() { return; }
        let Some(ri) = self.instrument.pick_release(note) else { return };
        let rz = &self.instrument.release_zones[ri];
        let gain_rule = (gain_vel127 as f32 / self.instrument.release_gain_divisor).clamp(0.0, self.instrument.release_gain_max);
        let gain = rz.gain * gain_rule.max(0.05);
        // Guitar rule (release_pitch_follow=false, spec rule S4): releases play
        // at their natural rate only — nearest-root selection, never pitch-shifted.
        let ratio = (rz.sample.sample_rate / self.host_rate) as f64
            * if self.instrument.release_pitch_follow { 2f64.powf((note as f64 - rz.root_note as f64) / 12.0) } else { 1.0 };
        let atk = self.ms_to_samples(5.0); self.seq_counter += 1;
        let (sample, loop_mode) = (rz.sample.clone(), LoopMode::None);
        self.spawn(Voice { kind: VoiceKind::Release, state: VoiceState::Playing, sample, pos: 0.0, ratio, loop_mode,
            note, channel, vel127: gain_vel127, gain, env_stage: 0, env_level: 0.0, env_atk_total: atk,
            env_dec_left: 0, env_dec_total: 0, env_sustain: 1.0, rel_override: None, one_shot: false,
            fade_left: 0, fade_total: 1,
            fade_from: 1.0, pedal_held: false, seq: self.seq_counter,
            wow_phase: 0.0, fl_phase: 0.0, wow_rate: 0.0, wow_depth: 0.0, fl_rate: 0.0, fl_depth: 0.0, mod_amount: 0.0,
            po_cents: self.pitch_offset_cents as f64 });
    }

    fn maybe_fire_noise(&mut self, channel: u8, note: u8, vel127: u8) {
        // Plugin-level suppression (default off): leave no trace — no roll,
        // no reference update — so unsuppressing resumes exactly as if the
        // suppressed note-ons had never happened.
        if self.noise_suppressed { return; }
        let ch = channel as usize % 16;
        // Chord/strum exemption (spec rule F2, guitar): a note-on landing
        // within `noise_chord_window_ms` of the previous note-on on this
        // channel belongs to the same hand placement — it is not a position
        // shift, so no fire decision is made (and no probability roll is
        // consumed). The channel reference still updates below.
        let within_chord = self.instrument.noise_chord_window_ms > 0.0
            && matches!(self.last_on_frame[ch], Some(f)
                if self.event_frame.saturating_sub(f)
                    < (self.instrument.noise_chord_window_ms as f64 * self.host_rate as f64 / 1000.0) as u64);
        let prev = self.last_by_channel[ch];
        if let Some(prev_note) = prev {
            let interval = (note as i32 - prev_note as i32).abs() as u8;
            if !within_chord && interval >= self.instrument.noise_min_interval_st && prev_note != note && !self.instrument.noise_bands.is_empty() {
                self.note_counter += 1;
                let roll = ((self.rng_next() ^ self.note_counter.wrapping_mul(0x9E37_79B9)) % 1000) as f32 / 1000.0;
                if roll < self.instrument.noise_probability {
                    let band = self.instrument.noise_bands.iter().rev().find(|b| interval >= b.min_st).cloned();
                    if let Some(band) = band {
                        // Accent rule (guitar, spec rule F8): on intervals at/above
                        // the accent's own min_st, with the accent probability, play
                        // the accent file from its pool instead of this band's pool
                        // pick. The pick below records it as that pool's last-played
                        // file, so a following round-robin pick cannot repeat it.
                        let mut accent_pick: Option<(usize, usize)> = None;
                        if let Some(acc) = band.accent {
                            if interval >= acc.min_st && acc.pool < self.instrument.noise_pools.len()
                                && acc.sample_index < self.instrument.noise_pools[acc.pool].samples.len() {
                                let aroll = ((self.rng_next() ^ self.note_counter.wrapping_mul(0x85EB_CA6B)) % 1000) as f32 / 1000.0;
                                if aroll < acc.probability { accent_pick = Some((acc.pool, acc.sample_index)); }
                            }
                        }
                        let pick: Option<(usize, usize)> = if let Some(ap) = accent_pick {
                            let pool = &mut self.instrument.noise_pools[ap.0];
                            pool.last_index = Some(ap.1); // accent does not advance the pool's round-robin
                            Some(ap)
                        } else {
                            let pool_idx = band.pool;
                            if pool_idx < self.instrument.noise_pools.len() && !self.instrument.noise_pools[pool_idx].samples.is_empty() {
                                let pool = &mut self.instrument.noise_pools[pool_idx];
                                let mut idx = pool.rr_index % pool.samples.len();
                                let exempt = pool.exempt_repeat.get(idx).copied().unwrap_or(false);
                                if pool.samples.len() > 1 && pool.last_index == Some(idx) && !exempt { idx = (idx + 1) % pool.samples.len(); }
                                pool.rr_index = idx + 1; pool.last_index = Some(idx);
                                Some((pool_idx, idx))
                            } else { None }
                        };
                        if let Some((pool_idx, idx)) = pick {
                            let sample = self.instrument.noise_pools[pool_idx].samples[idx].clone();
                            let gain = 0.7 + 0.3 * (vel127 as f32 / 128.0);
                            // Never pitch-shifted: play at the file's natural rate at any host rate.
                            let ratio = (sample.sample_rate / self.host_rate) as f64;
                            let atk = self.ms_to_samples(5.0); self.seq_counter += 1;
                            self.spawn(Voice { kind: VoiceKind::Noise, state: VoiceState::Playing, sample, pos: 0.0, ratio,
                                loop_mode: LoopMode::None, note, channel, vel127, gain, env_stage: 0, env_level: 0.0, env_atk_total: atk,
                                env_dec_left: 0, env_dec_total: 0, env_sustain: 1.0, rel_override: None, one_shot: false,
                                fade_left: 0, fade_total: 1, fade_from: 1.0, pedal_held: false, seq: self.seq_counter,
                                wow_phase: 0.0, fl_phase: 0.0, wow_rate: 0.0, wow_depth: 0.0, fl_rate: 0.0, fl_depth: 0.0, mod_amount: 0.0,
                                po_cents: 0.0 });
                        }
                    }
                }
            }
        }
        self.last_by_channel[ch] = Some(note);
        self.last_on_frame[ch] = Some(self.event_frame);
        self.last_note_on = Some((channel, note));
    }

    fn release_main_voices(&mut self, channel: u8, note: u8, off_vel127: u8, fire_release_sample: bool) {
        // Spec rule S5 (guitar): when the instrument asks for it, the release
        // gain scales by the velocity the note was PLAYED at — taken from the
        // sounding main voice — not by the note-off velocity. Falls back to
        // the off-velocity when no main voice is sounding.
        let gain_vel = if self.instrument.release_gain_from_on_velocity {
            self.voices.iter()
                .find(|v| v.kind == VoiceKind::Main && v.channel == channel && v.note == note && v.state == VoiceState::Playing)
                .map(|v| v.vel127).unwrap_or(off_vel127)
        } else { off_vel127 };
        let fade_default = self.instrument.release_fade_ms;
        let hr = self.host_rate;
        for v in self.voices.iter_mut().filter(|v| v.kind == VoiceKind::Main && v.channel == channel && v.note == note && v.state == VoiceState::Playing) {
            if v.one_shot { continue; }
            // AC3 Play extension: a zone env override pins this voice's
            // release time; otherwise the instrument's CURRENT release
            // time applies (read live at note-off, as before).
            let fade = ((v.rel_override.unwrap_or(fade_default) / 1000.0) * hr).round().max(1.0) as usize;
            v.state = VoiceState::Releasing; v.fade_total = fade; v.fade_left = fade; v.fade_from = v.env_level; v.pedal_held = false;
        }
        if fire_release_sample { self.fire_release(channel, note, gain_vel); }
    }

    /// Handle one nih-plug event (timing is ignored here; `process_block` orders by timing).
    pub fn handle_event(&mut self, event: &NoteEvent<()>) {
        match *event {
            NoteEvent::NoteOn { channel, note, velocity, .. } => {
                let vel127 = (velocity * 127.0).round().clamp(1.0, 127.0) as u8;
                // AC3 Play extension: a note any zone names as its
                // keyswitch selects that group and never sounds.
                if self.instrument.zones.iter().any(|z| z.keyswitch == note as i16) {
                    self.ks_state = note as i16;
                    return;
                }
                self.held.insert((channel, note));
                self.maybe_fire_noise(channel, note, vel127);
                self.start_main_voice(channel, note, vel127);
            }
            NoteEvent::NoteOff { channel, note, velocity, .. } => {
                let off_vel = (velocity * 127.0).round().clamp(0.0, 127.0) as u8;
                let off_vel = if off_vel == 0 { 64 } else { off_vel };
                self.held.remove(&(channel, note));
                if self.instrument.one_shot { return; }
                if self.pedal_down && self.instrument.sustain_mode != SustainMode::Off {
                    for v in self.voices.iter_mut().filter(|v| v.kind == VoiceKind::Main && v.channel == channel && v.note == note && !v.one_shot) { v.pedal_held = true; }
                    self.pedal_deferred.push((channel, note, off_vel));
                } else {
                    self.release_main_voices(channel, note, off_vel, true);
                }
            }
            NoteEvent::Choke { channel, note, .. } => {
                self.held.remove(&(channel, note));
                let n = self.ms_to_samples(5.0);
                for v in self.voices.iter_mut().filter(|v| v.channel == channel && v.note == note) {
                    v.state = VoiceState::Killing; v.fade_total = n; v.fade_left = n; v.fade_from = v.env_level;
                }
            }
            NoteEvent::MidiCC { channel: _, cc, value, .. } => {
                let v127 = (value * 127.0).round() as u8;
                match cc {
                    64 => {
                        let was = self.pedal_down; self.pedal_down = v127 >= 64;
                        if was && !self.pedal_down {
                            let deferred = std::mem::take(&mut self.pedal_deferred);
                            let fire = self.instrument.sustain_mode == SustainMode::FullDamper;
                            for (ch, note, offv) in deferred { self.release_main_voices(ch, note, offv, fire); }
                            for v in self.voices.iter_mut() { v.pedal_held = false; }
                        }
                    }
                    120 => self.all_sound_off(),
                    123 => self.all_notes_off(),
                    _ => {}
                }
            }
            NoteEvent::MidiProgramChange { .. } => {}
            _ => {}
        }
    }

    pub fn all_notes_off(&mut self) {
        // Graceful: every main voice releases (with release samples), like individual note-offs.
        let notes: Vec<(u8, u8, u8)> = self.voices.iter().filter(|v| v.kind == VoiceKind::Main && v.state == VoiceState::Playing)
            .map(|v| (v.channel, v.note, 64)).collect();
        self.pedal_deferred.clear();
        for (ch, n, ov) in notes { self.release_main_voices(ch, n, ov, true); }
        self.held.clear();
    }
    pub fn all_sound_off(&mut self) {
        let n = self.ms_to_samples(5.0);
        for v in self.voices.iter_mut() { v.state = VoiceState::Killing; v.fade_total = n; v.fade_left = n; v.fade_from = v.env_level; v.pedal_held = false; }
        self.pedal_deferred.clear(); self.held.clear();
    }
    /// Host reset/deactivate: every voice silences within the next process block
    /// (fade <=10 ms, then the voice list is emptied at that block's end).
    pub fn reset(&mut self) {
        self.reset_pending = true; self.pedal_down = false; self.pedal_deferred.clear(); self.held.clear();
        let n = self.ms_to_samples(10.0);
        for v in self.voices.iter_mut() { v.state = VoiceState::Killing; v.fade_total = n; v.fade_left = n.min(v.fade_left.max(1)); v.fade_from = v.env_level; }
    }

    #[inline]
    fn render_voice_sample(v: &mut Voice, v_host_rate: f32) -> [f32; 2] {
        let mut s = v.sample.sample_cubic(v.pos);
        if let LoopMode::Loop { start, end, xfade_len } = v.loop_mode {
            let (start, end, xf) = (start as f64, end as f64, xfade_len as f64);
            if xf > 0.0 && v.pos >= end - xf && v.pos < end {
                let t = ((v.pos - (end - xf)) / xf) as f32;
                let a = (t * std::f32::consts::FRAC_PI_2).sin(); // equal-power
                let b = (t * std::f32::consts::FRAC_PI_2).cos();
                let head = v.sample.sample_cubic(start + (v.pos - (end - xf)));
                s = [s[0] * b + head[0] * a, s[1] * b + head[1] * a];
            }
        }
        // envelope: per-voice ADSR (AC3 Play extension). The level runs
        // while the voice is Playing; release/kill fades multiply it from
        // `fade_from` (the level at the moment the fade began). With the
        // default snapshot (5 ms attack, no decay, sustain 1.0) this is
        // sample-identical to the original fixed attack ramp.
        if v.state == VoiceState::Playing {
            match v.env_stage {
                0 => {
                    v.env_level += 1.0 / v.env_atk_total.max(1) as f32;
                    if v.env_level >= 1.0 {
                        v.env_level = 1.0;
                        if v.env_dec_total > 0 { v.env_stage = 1; v.env_dec_left = v.env_dec_total; }
                        else { v.env_level = v.env_sustain; v.env_stage = 2; }
                    }
                }
                1 => {
                    let step = (1.0 - v.env_sustain) / v.env_dec_total.max(1) as f32;
                    v.env_level -= step;
                    if v.env_dec_left > 0 { v.env_dec_left -= 1; }
                    if v.env_dec_left == 0 { v.env_level = v.env_sustain; v.env_stage = 2; }
                }
                _ => { v.env_level = v.env_sustain; }
            }
        }
        let mut env = v.env_level;
        if v.state != VoiceState::Playing {
            if v.fade_left > 0 { env *= v.fade_from * (v.fade_left as f32 / v.fade_total.max(1) as f32); v.fade_left -= 1; } else { env = 0.0; }
        }
        let out = [s[0] * v.gain * env, s[1] * v.gain * env];
        // Wow/flutter: advance the read position by a pitch-modulated step.
        // With amount 0 or zero depths the step is exactly v.ratio, so the
        // unmodulated path is bit-identical to the pre-feature engine.
        let mut step = v.ratio;
        let mut cents = v.po_cents;
        if v.mod_amount > 0.0 && (v.wow_depth != 0.0 || v.fl_depth != 0.0) {
            cents += v.mod_amount as f64
                * (v.wow_depth as f64 * (2.0 * std::f64::consts::PI * v.wow_phase).sin()
                    + v.fl_depth as f64 * (2.0 * std::f64::consts::PI * v.fl_phase).sin());
            v.wow_phase = (v.wow_phase + v.wow_rate / v_host_rate.max(1.0) as f64).rem_euclid(1.0);
            v.fl_phase = (v.fl_phase + v.fl_rate / v_host_rate.max(1.0) as f64).rem_euclid(1.0);
        }
        if cents != 0.0 {
            step = v.ratio * 2f64.powf(cents / 1200.0);
        }
        v.pos += step;
        if let LoopMode::Loop { start, end, .. } = v.loop_mode {
            if v.pos >= end as f64 { v.pos = start as f64 + (v.pos - end as f64); }
        }
        out
    }
    fn voice_finished(v: &Voice) -> bool {
        if v.state != VoiceState::Playing && v.fade_left == 0 { return true; }
        match v.loop_mode { LoopMode::Loop { .. } => false, LoopMode::None => v.pos >= v.sample.len_frames() as f64 }
    }

    pub fn render_sample(&mut self) -> [f32; 2] {
        let mut out = [0.0f32; 2];
        let amount = self.pitch_mod_amount;
        let host_rate = self.host_rate;
        for v in self.voices.iter_mut() {
            if v.kind == VoiceKind::Main { v.mod_amount = amount; }
            let s = Self::render_voice_sample(v, host_rate); out[0] += s[0]; out[1] += s[1];
        }
        self.voices.retain(|v| !Self::voice_finished(v));
        out
    }

    /// Sample-accurate block process. `events` must be in nondecreasing timing order
    /// (nih-plug delivers them that way). Output is *added into* nothing: buffers are
    /// overwritten (zeroed first by this function via the render loop assignments).
    pub fn process_block(&mut self, events: &[NoteEvent<()>], out_l: &mut [f32], out_r: &mut [f32], params: CoreParams) {
        let n = out_l.len().min(out_r.len());
        let base = self.frame_pos;
        let mut ei = 0usize;
        for i in 0..n {
            self.event_frame = base + i as u64;
            while ei < events.len() && (events[ei].timing() as usize) <= i { self.handle_event(&events[ei]); ei += 1; }
            let s = self.render_sample();
            out_l[i] = s[0] * params.master_gain; out_r[i] = s[1] * params.master_gain;
        }
        self.event_frame = base + n as u64;
        while ei < events.len() { self.handle_event(&events[ei]); ei += 1; }
        self.frame_pos = base + n as u64;
        if self.reset_pending { self.voices.clear(); self.reset_pending = false; }
    }
    /// Convenience for stereo interleaved buffers used by tests / non-nih hosts.
    pub fn process_interleaved(&mut self, events: &[NoteEvent<()>], buf: &mut [f32], params: CoreParams) {
        let frames = buf.len() / 2;
        let (mut l, mut r) = (vec![0.0; frames], vec![0.0; frames]);
        self.process_block(events, &mut l, &mut r, params);
        for i in 0..frames { buf[2 * i] = l[i]; buf[2 * i + 1] = r[i]; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sine_sample(freq: f32, rate: f32, secs: f32) -> SampleData {
        let n = (rate * secs) as usize;
        SampleData { sample_rate: rate, frames: Arc::new((0..n).map(|i| { let v = (2.0 * std::f32::consts::PI * freq * i as f32 / rate).sin() * 0.5; [v, v] }).collect()) }
    }
    fn test_engine() -> Engine {
        let inst = InstrumentBuilder::new("t").zone(Zone { key_lo: 0, key_hi: 127, root_note: 60, vel_lo: 0, vel_hi: 127,
            sample: sine_sample(261.63, 48000.0, 1.0), gain: 1.0, loop_mode: LoopMode::None, group: String::new(), sel_tag: 0, sel_mode: 0, keyswitch: -1, env: None, one_shot: false }).build();
        Engine::new(inst)
    }
    fn on(note: u8, t: u32) -> NoteEvent<()> { NoteEvent::NoteOn { timing: t, voice_id: None, channel: 0, note, velocity: 1.0 } }
    fn off(note: u8, t: u32) -> NoteEvent<()> { NoteEvent::NoteOff { timing: t, voice_id: None, channel: 0, note, velocity: 0.5 } }
    #[test]
    fn note_off_silences() {
        let mut e = test_engine(); let (mut l, mut r) = (vec![0.0; 4800], vec![0.0; 4800]);
        e.process_block(&[on(60, 0)], &mut l, &mut r, CoreParams::default()); assert!(e.voices_active() > 0);
        e.process_block(&[off(60, 0)], &mut l, &mut r, CoreParams::default());
        // release fade is 30ms = 1440 samples < block, voice may already be gone or fading
        e.process_block(&[], &mut l, &mut r, CoreParams::default()); assert_eq!(e.voices_active(), 0);
    }
    #[test]
    fn reset_silences_in_one_block() {
        let mut e = test_engine(); let (mut l, mut r) = (vec![0.0; 512], vec![0.0; 512]);
        e.process_block(&[on(60, 0)], &mut l, &mut r, CoreParams::default()); e.reset();
        e.process_block(&[], &mut l, &mut r, CoreParams::default()); assert_eq!(e.voices_active(), 0);
    }
    fn named_sample(len: usize, rate: f32) -> SampleData {
        SampleData { sample_rate: rate, frames: Arc::new(vec![[0.25, 0.25]; len]) }
    }
    fn noise_engine() -> Engine {
        let mut e = test_engine();
        e.instrument.noise_probability = 1.0;
        e.instrument.noise_pools = vec![
            NoisePool { samples: vec![named_sample(10_000, 48000.0), named_sample(20_000, 48000.0)], exempt_repeat: vec![false, false], rr_index: 0, last_index: None },
            NoisePool { samples: vec![named_sample(30_000, 48000.0), named_sample(40_000, 48000.0)], exempt_repeat: vec![true, false], rr_index: 0, last_index: None },
        ];
        e.instrument.noise_bands = vec![
            NoiseBand { min_st: 5, pool: 0, accent: Some(NoiseAccent { min_st: 7, pool: 1, sample_index: 0, probability: 1.0 }) },
            NoiseBand { min_st: 12, pool: 1, accent: None },
        ];
        e
    }
    fn noise_lens(e: &Engine) -> Vec<usize> {
        e.voices.iter().filter(|v| v.kind == VoiceKind::Noise).map(|v| v.sample.len_frames()).collect()
    }
    fn play_on(e: &mut Engine, note: u8) {
        let (mut l, mut r) = (vec![0.0; 64], vec![0.0; 64]);
        e.process_block(&[on(note, 0)], &mut l, &mut r, CoreParams::default());
    }
    #[test]
    fn noise_accent_only_at_or_above_its_min_st() {
        let mut e = noise_engine();
        play_on(&mut e, 60); assert!(noise_lens(&e).is_empty(), "first note never fires");
        play_on(&mut e, 65); // 5 st: medium pool, below accent min 7
        let lens = noise_lens(&e); assert_eq!(lens.len(), 1); assert!(lens[0] == 10_000 || lens[0] == 20_000, "medium pick, got {lens:?}");
        play_on(&mut e, 72); // 7 st: accent fires (prob 1.0)
        let lens = noise_lens(&e); assert_eq!(lens.len(), 2); assert_eq!(lens[1], 30_000, "accent file");
        play_on(&mut e, 65); // 7 st down: accent fires again (its own probability gate, prob 1.0 here)
        let lens = noise_lens(&e); assert_eq!(lens.len(), 3); assert_eq!(lens[2], 30_000, "accent repeat exempt");
    }
    #[test]
    fn noise_repeat_exemption_is_per_file() {
        let mut e = noise_engine();
        e.instrument.noise_bands = vec![NoiseBand { min_st: 2, pool: 1, accent: None }];
        play_on(&mut e, 60);
        // Force RR onto the last-played index: non-exempt file must be skipped.
        e.instrument.noise_pools[1].rr_index = 1; e.instrument.noise_pools[1].last_index = Some(1);
        play_on(&mut e, 64);
        assert_eq!(noise_lens(&e).last().copied(), Some(30_000), "non-exempt repeat skipped to idx0");
        // Same setup on the exempt file: repeat is allowed.
        e.instrument.noise_pools[1].rr_index = 0; e.instrument.noise_pools[1].last_index = Some(0);
        play_on(&mut e, 60);
        assert_eq!(noise_lens(&e).last().copied(), Some(30_000), "exempt file may repeat");
    }
    #[test]
    fn noise_plays_at_natural_file_rate() {
        let mut e = noise_engine();
        e.instrument.noise_pools[0].samples[0] = named_sample(10_000, 24000.0);
        e.instrument.noise_bands = vec![NoiseBand { min_st: 2, pool: 0, accent: None }];
        play_on(&mut e, 60); play_on(&mut e, 64);
        let v = e.voices.iter().find(|v| v.kind == VoiceKind::Noise).unwrap();
        assert!((v.ratio - 0.5).abs() < 1e-9, "noise ratio = file/host, got {}", v.ratio);
    }
    #[test]
    fn release_pitch_follow_flag() {
        for (follow, expect) in [(false, 1.0f64), (true, 2f64.powf(7.0 / 12.0))] {
            let mut e = test_engine();
            e.instrument.release_zones = vec![ReleaseZone { root_note: 60, sample: named_sample(10_000, 48000.0), gain: 1.0 }];
            e.instrument.release_pitch_follow = follow;
            let (mut l, mut r) = (vec![0.0; 4800], vec![0.0; 4800]);
            e.process_block(&[on(67, 0)], &mut l, &mut r, CoreParams::default());
            e.process_block(&[off(67, 0)], &mut l, &mut r, CoreParams::default());
            let v = e.voices.iter().find(|v| v.kind == VoiceKind::Release).expect("release voice");
            assert!((v.ratio - expect).abs() < 1e-9, "follow={follow} ratio {} vs {expect}", v.ratio);
        }
    }
    #[test]
    fn release_gain_from_on_velocity_flag() {
        // Spec rule S5: flag ON -> gain scales by note-on velocity (64/90),
        // ignoring the note-off velocity (127). Flag OFF (default) -> the
        // previous law: off-velocity (127/90).
        for (flag, expect_gain) in [(true, 64.0f32 / 90.0), (false, 127.0f32 / 90.0)] {
            let mut e = test_engine();
            e.instrument.release_zones = vec![ReleaseZone { root_note: 60, sample: named_sample(10_000, 48000.0), gain: 1.0 }];
            e.instrument.release_gain_from_on_velocity = flag;
            let on64 = NoteEvent::NoteOn { timing: 0, voice_id: None, channel: 0, note: 60, velocity: 0.5 }; // vel127 = 64
            let off127 = NoteEvent::NoteOff { timing: 0, voice_id: None, channel: 0, note: 60, velocity: 1.0 }; // off 127
            let (mut l, mut r) = (vec![0.0; 4800], vec![0.0; 4800]);
            e.process_block(&[on64], &mut l, &mut r, CoreParams::default());
            e.process_block(&[off127], &mut l, &mut r, CoreParams::default());
            let v = e.voices.iter().find(|v| v.kind == VoiceKind::Release).expect("release voice");
            assert!((v.gain - expect_gain).abs() < 1e-4, "flag={flag} gain {} vs {expect_gain}", v.gain);
        }
    }
    #[test]
    fn noise_chord_window_suppresses_same_placement() {
        // Spec rule F2: window 30 ms at 48 kHz = 1440 frames. Two note-ons in
        // one placement (0 and 100 frames apart, 12 st apart) fire nothing;
        // a leap after the window has passed fires normally.
        let mut e = noise_engine();
        e.instrument.noise_chord_window_ms = 30.0;
        e.instrument.noise_bands = vec![NoiseBand { min_st: 2, pool: 0, accent: None }];
        let (mut l, mut r) = (vec![0.0; 512], vec![0.0; 512]);
        e.process_block(&[on(48, 0), on(60, 100)], &mut l, &mut r, CoreParams::default());
        assert!(noise_lens(&e).is_empty(), "chord tones within 30 ms must not fire, got {:?}", noise_lens(&e));
        let (mut l, mut r) = (vec![0.0; 4800], vec![0.0; 4800]);
        e.process_block(&[], &mut l, &mut r, CoreParams::default()); // let >30 ms pass
        e.process_block(&[on(48, 0)], &mut l, &mut r, CoreParams::default());
        assert_eq!(noise_lens(&e).len(), 1, "leap after the window fires");
    }
    #[test]
    fn noise_suppression_leaves_no_trace() {
        // Suppressed note-ons: no noise voice, and the interval reference is
        // NOT updated — after unsuppressing, a leap is still measured from
        // the last unsuppressed note.
        let mut e = noise_engine();
        e.instrument.noise_bands = vec![NoiseBand { min_st: 2, pool: 0, accent: None }];
        play_on(&mut e, 60); // reference note
        e.set_noise_suppressed(true);
        play_on(&mut e, 72); // 12 st leap, suppressed: must not fire
        play_on(&mut e, 48); // another suppressed note-on
        assert!(noise_lens(&e).is_empty(), "suppressed leaps must not fire, got {:?}", noise_lens(&e));
        e.set_noise_suppressed(false);
        play_on(&mut e, 60); // interval vs pre-suppression reference (60) = 0: no fire
        assert!(noise_lens(&e).is_empty(), "suppressed notes must not move the reference, got {:?}", noise_lens(&e));
        play_on(&mut e, 72); // real 12 st leap from 60: fires
        assert_eq!(noise_lens(&e).len(), 1, "leap after unsuppress fires normally");
    }
    #[test]
    fn cc120_and_cc123_silence() {
        for cc in [120u8, 123] {
            let mut e = test_engine(); let (mut l, mut r) = (vec![0.0; 4800], vec![0.0; 4800]);
            e.process_block(&[on(60, 0)], &mut l, &mut r, CoreParams::default());
            let ev = NoteEvent::MidiCC { timing: 0, channel: 0, cc, value: 0.0 };
            e.process_block(&[ev], &mut l, &mut r, CoreParams::default());
            e.process_block(&[], &mut l, &mut r, CoreParams::default()); assert_eq!(e.voices_active(), 0, "cc{cc}");
        }
    }
    // ------------------------------------------------ pitch modulation (wow/flutter)
    fn pitch_mod_engine() -> Engine {
        let inst = InstrumentBuilder::new("pm").pitch_mod(PitchModConfig {
            wow_rate_hz: 2.0, wow_depth_cents: 100.0, flutter_rate_hz: 6.0, flutter_depth_cents: 10.0,
        }).zone(Zone { key_lo: 0, key_hi: 127, root_note: 60, vel_lo: 0, vel_hi: 127,
            sample: sine_sample(261.63, 48000.0, 4.0), gain: 1.0, loop_mode: LoopMode::None, group: String::new(), sel_tag: 0, sel_mode: 0, keyswitch: -1, env: None, one_shot: false }).build();
        Engine::new(inst)
    }
    fn render_secs(e: &mut Engine, secs: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for _ in 0..secs {
            let (mut l, mut r) = (vec![0.0; 48000], vec![0.0; 48000]);
            e.process_block(&[], &mut l, &mut r, CoreParams::default());
            out.extend_from_slice(&l);
        }
        out
    }
    #[test]
    fn pitch_mod_amount_zero_is_bit_identical() {
        // Config present but amount left at the default 0: audio must equal a
        // no-config engine sample-for-sample (other plugins' guarantee).
        let mut a = pitch_mod_engine();
        let mut b = test_engine();
        let (mut l1, mut r1) = (vec![0.0; 48000], vec![0.0; 48000]);
        let (mut l2, mut r2) = (vec![0.0; 48000], vec![0.0; 48000]);
        a.process_block(&[on(60, 0)], &mut l1, &mut r1, CoreParams::default());
        b.process_block(&[on(60, 0)], &mut l2, &mut r2, CoreParams::default());
        assert_eq!(l1, l2, "amount=0 must be bit-identical");
    }
    #[test]
    fn pitch_mod_moves_pitch_when_enabled() {
        let mut e = pitch_mod_engine();
        e.set_pitch_mod_amount(1.0);
        let (mut l, mut r) = (vec![0.0; 512], vec![0.0; 512]);
        e.process_block(&[on(60, 0)], &mut l, &mut r, CoreParams::default());
        let buf = render_secs(&mut e, 2);
        // Zero-crossing f0 in 0.25 s windows: with ±100-cent wow at 2 Hz the
        // windowed f0 must swing by well over 50 cents peak-to-peak.
        let mut cents: Vec<f64> = Vec::new();
        for w in buf.chunks(12000) {
            let mut crossings = 0usize;
            for i in 1..w.len() { if (w[i - 1] < 0.0) != (w[i] < 0.0) { crossings += 1; } }
            let f0 = crossings as f64 / 2.0 / (w.len() as f64 / 48000.0);
            cents.push(1200.0 * (f0 / 261.63).log2());
        }
        let (mn, mx) = (cents.iter().cloned().fold(f64::MAX, f64::min), cents.iter().cloned().fold(f64::MIN, f64::max));
        assert!(mx - mn > 50.0, "windowed f0 swing must exceed 50 cents, got {cents:?}");
    }
    #[test]
    fn pitch_mod_manifest_round_trip() {
        // The manifest path carries pitch_mod into the instrument.
        let m: InstrumentManifest = serde_json::from_str(r#"{"name":"x","zones":[],
            "pitch_mod":{"wow_rate_hz":0.55,"wow_depth_cents":30.0,"flutter_rate_hz":5.8,"flutter_depth_cents":10.0}}"#).unwrap();
        let inst = Instrument::from_manifest(&m, std::path::Path::new(".")).unwrap();
        assert_eq!(inst.pitch_mod.wow_depth_cents, 30.0);
        assert_eq!(inst.pitch_mod.flutter_rate_hz, 5.8);
        // And absent pitch_mod stays all-zero (off).
        let m2: InstrumentManifest = serde_json::from_str(r#"{"name":"x","zones":[]}"#).unwrap();
        let inst2 = Instrument::from_manifest(&m2, std::path::Path::new(".")).unwrap();
        assert!(inst2.pitch_mod.is_off());
    }
}
