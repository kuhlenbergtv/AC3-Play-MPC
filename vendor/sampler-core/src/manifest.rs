//! JSON manifest types for `instrument.json` (schema documented in the project README).
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct InstrumentManifest {
    pub name: String,
    #[serde(default)] pub zones: Vec<ZoneManifest>,
    #[serde(default)] pub releases: Option<ReleaseManifest>,
    #[serde(default)] pub noise: Option<NoisePoolManifest>,
    #[serde(default)] pub behaviour: BehaviourManifest,
    #[serde(default)] pub resonance: Option<ResonanceManifest>,
    /// Optional per-voice pitch modulation (wow/flutter). Absent = feature
    /// absent from the instrument; present values are the FULL depths/rates,
    /// scaled at runtime by `Engine::set_pitch_mod_amount` (default 0 = off,
    /// so instruments that carry the config still play unmodulated until a
    /// plugin explicitly enables it).
    #[serde(default)] pub pitch_mod: Option<PitchModManifest>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PitchModManifest {
    #[serde(default)] pub wow_rate_hz: f32,
    #[serde(default)] pub wow_depth_cents: f32,
    #[serde(default)] pub flutter_rate_hz: f32,
    #[serde(default)] pub flutter_depth_cents: f32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ZoneManifest {
    pub key_range: [u8; 2],
    pub root_note: u8,
    #[serde(default = "default_vel")] pub vel_range: [u8; 2],
    pub file: String,
    #[serde(default = "one")] pub gain: f32,
    #[serde(default, rename = "loop")] pub loop_: Option<LoopManifest>,
    #[serde(default)] pub group: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct LoopManifest { pub start: usize, pub end: usize, #[serde(default)] pub xfade_len: usize }

#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseManifest { #[serde(default)] pub zones: Vec<ReleaseZoneManifest> }
#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseZoneManifest { pub root_note: u8, pub file: String, #[serde(default = "one")] pub gain: f32 }

#[derive(Debug, Clone, Deserialize)]
pub struct NoisePoolManifest {
    #[serde(default = "default_prob")] pub probability: f32,
    #[serde(default = "default_min_st")] pub min_interval_st: u8,
    /// Chord/strum window in ms (GUITAR-BEHAVIOUR-SPEC rule F2): note-ons
    /// landing within this long after the previous note-on on the same
    /// channel are one hand placement and never fire noise. 0 = disabled
    /// (the default; only the guitar pools set it).
    #[serde(default)] pub chord_window_ms: f32,
    #[serde(default)] pub pools: Vec<NoisePoolDef>,
    #[serde(default)] pub bands: Vec<NoiseBandManifest>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct NoisePoolDef {
    pub name: String,
    #[serde(default)] pub files: Vec<String>,
    /// Files (as listed in `files`) exempt from the no-immediate-repeat rule.
    /// Optional per instrument; the guitar pools exempt nothing
    /// (GUITAR-BEHAVIOUR-SPEC rule F6).
    #[serde(default)] pub files_exempt_repeat: Vec<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct NoiseBandManifest {
    pub min_st: u8,
    pub pool: String,
    /// Optional accent: on intervals >= `accent.min_st`, with probability
    /// `accent.probability`, one specific file from another pool is played
    /// instead of this band's pool pick. (The guitar's use of this is
    /// GUITAR-BEHAVIOUR-SPEC rule F8.)
    #[serde(default)] pub accent: Option<NoiseAccentManifest>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct NoiseAccentManifest {
    #[serde(default)] pub min_st: u8,
    pub pool: String,
    pub file: String,
    #[serde(default = "default_accent_prob")] pub probability: f32,
}
fn default_accent_prob() -> f32 { 0.5 }

#[derive(Debug, Clone, Deserialize)]
pub struct ResonanceManifest { #[serde(default)] pub enabled: bool, #[serde(default)] pub gain: f32 }

#[derive(Debug, Clone, Deserialize)]
pub struct BehaviourManifest {
    #[serde(default)] pub one_shot: bool,
    /// "off" | "simple" | "full" (damper)
    #[serde(default = "default_sustain")] pub sustain: String,
    #[serde(default = "default_release_fade")] pub release_fade_ms: f32,
    #[serde(default = "default_rel_div")] pub release_gain_divisor: f32,
    #[serde(default = "default_rel_max")] pub release_gain_max: f32,
    /// true (default, piano behaviour): release samples are pitch-shifted to the
    /// released note. false (guitar rule, GUITAR-BEHAVIOUR-SPEC S4):
    /// release samples play at their natural rate only, never pitch-shifted.
    #[serde(default = "default_true")] pub release_pitch_follow: bool,
    /// false (default): release-sample gain scales with the note-OFF velocity.
    /// true (guitar rule, GUITAR-BEHAVIOUR-SPEC S5): the gain scales with the
    /// velocity the note was played at (its note-on velocity), remembered
    /// from the sounding voice.
    #[serde(default)] pub release_gain_from_on_velocity: bool,
    #[serde(default = "default_cap")] pub voice_cap: usize,
    #[serde(default = "default_seed")] pub rng_seed: u64,
}
impl Default for BehaviourManifest {
    fn default() -> Self { Self { one_shot: false, sustain: default_sustain(), release_fade_ms: default_release_fade(),
        release_gain_divisor: default_rel_div(), release_gain_max: default_rel_max(), release_pitch_follow: true,
        release_gain_from_on_velocity: false, voice_cap: default_cap(), rng_seed: default_seed() } }
}
fn default_true() -> bool { true }

fn default_vel() -> [u8; 2] { [0, 127] }
fn one() -> f32 { 1.0 }
fn default_prob() -> f32 { 0.7 }
fn default_min_st() -> u8 { 2 }
fn default_sustain() -> String { "full".into() }
fn default_release_fade() -> f32 { 30.0 }
fn default_rel_div() -> f32 { 90.0 }
fn default_rel_max() -> f32 { 1.6 }
fn default_cap() -> usize { 64 }
fn default_seed() -> u64 { 0x5EED_0001 }
