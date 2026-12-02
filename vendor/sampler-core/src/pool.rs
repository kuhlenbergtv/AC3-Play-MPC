//! THE shared Sample Pool — one pool for all five plugins (Wallace's architecture
//! change, 2026-11-03). No per-plugin private sample copies exist anywhere in
//! the delivery; GRAIL instruments reference PIANO/GUITAR/STRINGS files by
//! pool-relative `../` paths in their manifests instead of copying them.
//!
//! Layout:
//! ```text
//! SAMPLE POOL/
//!   PIANO/      instrument.json + WAVs
//!   GUITAR/     instrument.json + WAVs
//!   STRINGS/    instrument.json + WAVs
//!   ONE-SHOTS/  flat WAVs, NO manifest (sorted-name mapping, note 36 = first)
//!   GRAIL/      instrument.json(s); zones may reference ../PIANO/... etc.
//! ```
//!
//! Resolution — [`SamplePool::resolve`], FIRST HIT WINS, order is contractual:
//! 1. **Settings file**: `sample-pool.txt` next to the `.clap` bundle; its first
//!    non-empty line is the pool path (absolute, or relative to the bundle dir).
//!    Only counts if that directory exists.
//! 2. **Relative search**: from the bundle's own folder, then parent folders up
//!    to 3 levels, looking for a `SAMPLE POOL` folder (the card layout is:
//!    plugins folder and `SAMPLE POOL` side by side at card root).
//! 3. **Env var** `MPC_SAMPLE_POOL` (harness / desktop proof route).
//!
//! If nothing resolves: status is MISSING, the plugin must still initialise
//! with an EMPTY instrument and render silence. Never substitute sounds.

use crate::Instrument;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolRule { SettingsFile, RelativeSearch, EnvVar }
impl PoolRule {
    /// Stable code surfaced to hosts (stub's "Pool Status" param, measurements).
    pub fn code(&self) -> i32 { match self { PoolRule::SettingsFile => 1, PoolRule::RelativeSearch => 2, PoolRule::EnvVar => 3 } }
    pub fn name(&self) -> &'static str { match self { PoolRule::SettingsFile => "settings-file", PoolRule::RelativeSearch => "relative-search", PoolRule::EnvVar => "env-var" } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolStatus {
    pub found: bool,
    pub path: Option<PathBuf>,
    pub rule: Option<PoolRule>,
}
impl PoolStatus {
    pub fn missing() -> Self { Self { found: false, path: None, rule: None } }
    /// 0 = MISSING, 1/2/3 = FOUND via SettingsFile/RelativeSearch/EnvVar.
    pub fn code(&self) -> i32 { if self.found { self.rule.map(|r| r.code()).unwrap_or(0) } else { 0 } }
    pub fn describe(&self) -> String {
        if self.found { format!("FOUND {} via {}", self.path.as_ref().unwrap().display(), self.rule.map(|r| r.name()).unwrap_or("?")) }
        else { "MISSING".to_string() }
    }
}

#[derive(Debug, Clone)]
pub struct SamplePool {
    pub root: Option<PathBuf>,
    pub status: PoolStatus,
}

impl SamplePool {
    /// Resolve the pool for a plugin whose `.clap` file is at `bundle_path`.
    pub fn resolve(bundle_path: &Path) -> Self { Self::resolve_opt(Some(bundle_path)) }

    pub fn resolve_opt(bundle_path: Option<&Path>) -> Self {
        // Rule 1 — settings file next to the bundle.
        if let Some(bp) = bundle_path {
            if let Some(dir) = bp.parent() {
                if let Ok(text) = std::fs::read_to_string(dir.join("sample-pool.txt")) {
                    if let Some(line) = text.lines().map(|l| l.trim()).find(|l| !l.is_empty()) {
                        let cand = { let p = PathBuf::from(line); if p.is_absolute() { p } else { dir.join(p) } };
                        if cand.is_dir() { return Self::found(cand, PoolRule::SettingsFile); }
                    }
                }
                // Rule 2 — relative search: own folder, then up to 3 parents.
                let mut cur: Option<&Path> = Some(dir);
                for _ in 0..=3 {
                    let Some(d) = cur else { break };
                    if d.file_name().map(|f| f == "SAMPLE POOL").unwrap_or(false) && d.is_dir() {
                        return Self::found(d.to_path_buf(), PoolRule::RelativeSearch);
                    }
                    let cand = d.join("SAMPLE POOL");
                    if cand.is_dir() { return Self::found(cand, PoolRule::RelativeSearch); }
                    cur = d.parent();
                }
            }
        }
        // Rule 3 — env var (harness/desktop).
        if let Ok(v) = std::env::var("MPC_SAMPLE_POOL") {
            let p = PathBuf::from(v);
            if p.is_dir() { return Self::found(p, PoolRule::EnvVar); }
        }
        Self { root: None, status: PoolStatus::missing() }
    }
    fn found(root: PathBuf, rule: PoolRule) -> Self {
        let status = PoolStatus { found: true, path: Some(root.clone()), rule: Some(rule) };
        Self { root: Some(root), status }
    }
    pub fn instrument_dir(&self, subfolder: &str) -> Option<PathBuf> {
        self.root.as_ref().map(|r| r.join(subfolder))
    }
    /// Load `SAMPLE POOL/<subfolder>/instrument.json` (+ its WAVs; `../` references work).
    pub fn load_instrument(&self, subfolder: &str) -> Result<Instrument, String> {
        let dir = self.instrument_dir(subfolder).ok_or("pool MISSING".to_string())?;
        Instrument::load_from_dir(&dir)
    }
    /// Flat-folder mode (ONE-SHOTS): sorted WAV names, note 36 = first file.
    pub fn load_flat_oneshots(&self, subfolder: &str) -> Result<Instrument, String> {
        let dir = self.instrument_dir(subfolder).ok_or("pool MISSING".to_string())?;
        Instrument::load_flat_dir(&dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn write_wav(path: &Path, secs: f32) {
        let spec = hound::WavSpec { channels: 1, sample_rate: 48000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..(48000.0 * secs) as usize { w.write_sample(((i % 100) as i16) * 10).unwrap(); }
        w.finalize().unwrap();
    }
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pooltest-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d
    }
    #[test]
    fn relative_search_finds_card_layout() {
        let root = tmp("card"); let plugins = root.join("plugins"); std::fs::create_dir_all(&plugins).unwrap();
        std::fs::create_dir_all(root.join("SAMPLE POOL/PIANO")).unwrap();
        let pool = SamplePool::resolve(&plugins.join("X.clap"));
        assert!(pool.status.found && pool.status.rule == Some(PoolRule::RelativeSearch), "{:?}", pool.status);
        assert_eq!(pool.status.code(), 2);
    }
    #[test]
    fn settings_file_wins_over_relative() {
        let root = tmp("settings"); let plugins = root.join("plugins"); std::fs::create_dir_all(&plugins).unwrap();
        std::fs::create_dir_all(root.join("SAMPLE POOL")).unwrap();
        let elsewhere = root.join("elsewhere-pool"); std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(plugins.join("sample-pool.txt"), format!("\n{}\n", elsewhere.display())).unwrap();
        let pool = SamplePool::resolve(&plugins.join("X.clap"));
        assert_eq!(pool.status.rule, Some(PoolRule::SettingsFile)); assert_eq!(pool.root.unwrap(), elsewhere);
    }
    #[test]
    fn missing_pool_reports_missing() {
        let root = tmp("missing"); std::fs::create_dir_all(root.join("plugins")).unwrap();
        // env rule could interfere on a developer machine; this asserts the shape when nothing hits:
        let pool = SamplePool::resolve(&root.join("plugins/X.clap"));
        if std::env::var("MPC_SAMPLE_POOL").is_err() { assert!(!pool.status.found && pool.status.code() == 0); }
    }
    #[test]
    fn flat_dir_sorted_note36() {
        let d = tmp("flat"); write_wav(&d.join("b.wav"), 0.05); write_wav(&d.join("a.wav"), 0.05);
        let inst = Instrument::load_flat_dir(&d).unwrap();
        assert_eq!(inst.zones.len(), 2); assert_eq!(inst.zones[0].root_note, 36); assert_eq!(inst.zones[1].root_note, 37);
        assert!(inst.one_shot);
    }
    #[test]
    fn grail_manifest_references_piano_files() {
        let root = tmp("grail"); let piano = root.join("SAMPLE POOL/PIANO"); let grail = root.join("SAMPLE POOL/GRAIL");
        std::fs::create_dir_all(&piano).unwrap(); std::fs::create_dir_all(&grail).unwrap();
        write_wav(&piano.join("C4.wav"), 0.05);
        std::fs::write(grail.join("instrument.json"), r#"{"name":"grail-test","zones":[{"key_range":[0,127],"root_note":60,"file":"../PIANO/C4.wav"}]}"#).unwrap();
        let inst = Instrument::load_from_dir(&grail).unwrap();
        assert_eq!(inst.zones.len(), 1); assert_eq!(inst.zones[0].sample.len_frames(), 2400);
    }
}
