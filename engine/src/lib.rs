//! AC3 Play — multi-format instrument player for MPC (AC3 Technologies).
//!
//! Browses device storage and plays instrument files in place: SFZ and
//! Decent Sampler (.dspreset) in v1. Runtime parsers feed sampler-core's
//! InstrumentBuilder — nothing is converted or written to disk. Samples
//! decode whole into RAM under a hard 256 MB cap; an over-cap instrument
//! is refused with the reason on the display, never a crash or half-load.
//! Loads happen on the set_param path (never the audio thread); the new
//! engine swaps in on a block boundary.

pub mod browser;
pub mod decode;
pub mod ds;
pub mod model;
pub mod sfz;

use browser::{Entry, EntryKind, RootKind};
use model::Parsed;
use nih_plug::prelude::NoteEvent;
use sampler_core::{CoreParams, Engine};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::path::PathBuf;
use std::time::Instant;

pub const HOST_RATE: f32 = 44100.0;
pub const RAM_CAP: usize = 256_000_000;

#[derive(Clone)]
struct LoadedMeta {
    name: String,
    path: PathBuf,
    format_label: String,
    format_detail: String,
    zones: usize,
    layers: usize,
    bytes: usize,
    found: usize,
    referenced: usize,
    missing_names: Vec<String>,
    key_lo: u8,
    key_hi: u8,
    rr_max: usize,
    load_secs: f32,
}

/// Stereo lowpass for the player's Cutoff/Reso knobs. State and
/// coefficients are f64: at low cutoff frequencies the direct-form
/// poles sit close to z=1 and f32 state audibly self-destructs
/// (measured in the proof suite: reso 100 at 330 Hz collapsed to
/// silence in f32; f64 is exact there).
#[derive(Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Biquad {
    fn new() -> Self {
        Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0, x1: 0.0, x2: 0.0, y1: 0.0, y2: 0.0 }
    }
    fn set_lowpass(&mut self, fc: f32, q: f32, rate: f32) {
        let w = 2.0 * std::f64::consts::PI * (fc as f64).clamp(20.0, rate as f64 * 0.49) / rate as f64;
        let alpha = w.sin() / (2.0 * (q as f64).max(0.05));
        let cos = w.cos();
        let a0 = 1.0 + alpha;
        self.b0 = (1.0 - cos) / 2.0 / a0;
        self.b1 = (1.0 - cos) / a0;
        self.b2 = self.b0;
        self.a1 = -2.0 * cos / a0;
        self.a2 = (1.0 - alpha) / a0;
    }
    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2 - self.a1 * self.y1 - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y as f32
    }
}

fn note_name(n: u8) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[(n % 12) as usize], (n / 12) as i32 - 2)
}

fn fmt_mb(bytes: usize) -> String {
    if bytes >= 1_000_000 {
        format!("{:.0} MB", bytes as f64 / 1_000_000.0)
    } else {
        format!("{:.0} KB", bytes as f64 / 1_000.0)
    }
}

pub struct Player {
    data_dir: PathBuf,
    core: Engine,
    pending: Option<Engine>,
    pending_meta: Option<LoadedMeta>,
    // browser
    root: RootKind,
    dir: PathBuf,
    folders: Vec<Entry>,
    instruments: Vec<Entry>,
    filter: i32,
    folder_sel_raw: i32,
    inst_sel_raw: i32,
    cursor_is_folder: bool,
    window: usize,
    favourites: Vec<PathBuf>,
    parse_cache: HashMap<PathBuf, Parsed>,
    // loaded instrument
    loaded: Option<LoadedMeta>,
    loaded_parsed: Option<Parsed>,
    status: String,
    last_message: String,
    // player controls
    volume: f32, // 0..100
    pan: i32,    // -50..50
    transpose: i32,
    tune: i32,
    cutoff: f32, // 0..100
    reso: f32,
    attack: f32,
    decay: f32,
    sustain: f32,
    release: f32,
    vel_curve: i32,
    glide_ms: i32,
    polyphony: i32, // index 0..3 -> 8/16/24/32
    bend_cents: f32,
    level: f32,
    filt: [Biquad; 2],
    filt_fc: f32,
    filt_q: f32,
    // midi
    events: Vec<NoteEvent<()>>,
    active_groups: HashMap<(u8, u8), u32>,
    last_note: Option<u8>,
    held_count: usize,
    glide_from: f32,
    glide_left: usize,
    glide_total: usize,
    ram_cap: usize,
}

impl Player {
    pub fn new(data_dir: &str) -> Self {
        let data_dir = PathBuf::from(data_dir);
        let _ = std::fs::create_dir_all(data_dir.join("Library"));
        let mut p = Self {
            data_dir: data_dir.clone(),
            core: Engine::new(sampler_core::Instrument::empty("AC3 Play")),
            pending: None,
            pending_meta: None,
            root: RootKind::Library,
            dir: data_dir.join("Library"),
            folders: Vec::new(),
            instruments: Vec::new(),
            filter: 0,
            folder_sel_raw: 0,
            inst_sel_raw: 0,
            cursor_is_folder: false,
            window: 0,
            favourites: Vec::new(),
            parse_cache: HashMap::new(),
            loaded: None,
            loaded_parsed: None,
            status: "READY".into(),
            last_message: "OK".into(),
            volume: 71.0,
            pan: 0,
            transpose: 0,
            tune: 0,
            cutoff: 100.0,
            reso: 0.0,
            attack: 2.0,
            decay: 25.0,
            sustain: 100.0,
            release: 20.0,
            vel_curve: 1,
            glide_ms: 0,
            polyphony: 3,
            bend_cents: 0.0,
            level: 0.0,
            filt: [Biquad::new(), Biquad::new()],
            filt_fc: 18000.0,
            filt_q: 0.5,
            events: Vec::new(),
            active_groups: HashMap::new(),
            last_note: None,
            held_count: 0,
            glide_from: 0.0,
            glide_left: 0,
            glide_total: 0,
            ram_cap: RAM_CAP,
        };
        p.core.set_sample_rate(HOST_RATE);
        // Favourites persist next to the plugin.
        if let Ok(text) = std::fs::read_to_string(p.data_dir.join("favourites.txt")) {
            p.favourites = text.lines().filter(|l| !l.trim().is_empty()).map(PathBuf::from).collect();
        }
        p.rescan();
        // Project-state pattern: reload the last-loaded instrument.
        if let Ok(saved) = std::fs::read_to_string(p.data_dir.join("state.txt")) {
            let path = PathBuf::from(saved.trim());
            if path.is_file() {
                if let Some(kind) = browser::format_of(&path) {
                    p.load(&path, kind);
                }
            }
        }
        p
    }

    /// Test hook: shrink the RAM cap to prove the refusal path.
    pub fn set_ram_cap(&mut self, bytes: usize) {
        self.ram_cap = bytes;
    }
    pub fn ram_cap(&self) -> usize {
        self.ram_cap
    }
    pub fn loaded_name(&self) -> Option<String> {
        self.pending_meta.as_ref().or(self.loaded.as_ref()).map(|m| m.name.clone())
    }

    // ------------------------------------------------------------ browser

    fn fs_root(&self) -> PathBuf {
        self.root.fs_root(&self.data_dir).unwrap_or_else(|| self.data_dir.join("Library"))
    }

    fn rescan(&mut self) {
        match self.root {
            RootKind::Favourites => {
                self.folders = Vec::new();
                self.instruments = browser::scan_favourites(&self.favourites);
            }
            _ => {
                let scan = browser::scan_dir(&self.dir, self.filter);
                self.folders = scan.folders;
                self.instruments = scan.instruments;
            }
        }
        self.fix_window();
    }

    /// Effective cursors: the stored Q-Link values are raw (the host
    /// round-trips them 0..max); the browser clamps them to the list
    /// lengths only when using them.
    fn eff_folder(&self) -> usize {
        if self.folders.is_empty() { 0 } else { (self.folder_sel_raw.clamp(0, self.folders.len() as i32 - 1)) as usize }
    }
    fn eff_inst(&self) -> usize {
        if self.instruments.is_empty() { 0 } else { (self.inst_sel_raw.clamp(0, self.instruments.len() as i32 - 1)) as usize }
    }

    fn has_up(&self) -> bool {
        self.root != RootKind::Favourites && self.dir != self.fs_root()
    }

    /// Merged row count: [up?] + folders + instruments.
    fn row_count(&self) -> usize {
        (if self.has_up() { 1 } else { 0 }) + self.folders.len() + self.instruments.len()
    }

    fn cursor_row(&self) -> usize {
        let up = if self.has_up() { 1 } else { 0 };
        if self.cursor_is_folder {
            up + self.eff_folder()
        } else {
            up + self.folders.len() + self.eff_inst()
        }
    }

    fn fix_window(&mut self) {
        let c = self.cursor_row();
        if c < self.window {
            self.window = c;
        }
        if c >= self.window + 8 {
            self.window = c - 7;
        }
        let max_start = self.row_count().saturating_sub(8);
        if self.window > max_start {
            self.window = max_start;
        }
    }

    fn row_text(&self, idx: usize) -> String {
        let up = if self.has_up() { 1 } else { 0 };
        if idx < up {
            return "DIR  ..  (up a level)".into();
        }
        let i = idx - up;
        if i < self.folders.len() {
            let f = &self.folders[i];
            return format!("DIR  {} · {} instruments", f.name, f.folder_instruments);
        }
        let i = i - self.folders.len();
        if i >= self.instruments.len() {
            return String::new();
        }
        let e = &self.instruments[i];
        let tag = match e.kind {
            EntryKind::Sfz => "SFZ",
            EntryKind::Ds => "DS",
            EntryKind::Folder => "DIR",
        };
        if e.stale {
            return format!("{}  {} · FILE MISSING", tag, e.name);
        }
        let loaded_here = self
            .pending_meta
            .as_ref()
            .or(self.loaded.as_ref())
            .map(|m| m.path == e.path)
            .unwrap_or(false);
        let mut s = match &e.preflight {
            Some(pf) => format!("{}  {} · {} zones · {}", tag, e.name, pf.zones, fmt_mb(pf.bytes)),
            None => format!("{}  {}", tag, e.name),
        };
        if let Some(pf) = &e.preflight {
            if pf.bytes > self.ram_cap {
                s.push_str(" · OVER CAP");
            }
            if pf.missing > 0 {
                s.push_str(&format!(" · {} missing", pf.missing));
            }
        }
        if loaded_here {
            s.push_str(" · LOADED");
        }
        s
    }

    fn activate_row(&mut self, idx: usize) {
        let up = if self.has_up() { 1 } else { 0 };
        if idx < up {
            self.go_up();
            return;
        }
        let i = idx - up;
        if i < self.folders.len() {
            self.cursor_is_folder = true;
            let path = self.folders[i].path.clone();
            self.dir = path;
            self.folder_sel_raw = 0;
            self.inst_sel_raw = 0;
            self.window = 0;
            self.rescan();
            return;
        }
        let i = i - self.folders.len();
        if i < self.instruments.len() {
            self.inst_sel_raw = i as i32;
            self.cursor_is_folder = false;
            self.fix_window();
            let (path, kind) = (self.instruments[i].path.clone(), self.instruments[i].kind);
            if !self.instruments[i].stale {
                self.load(&path, kind);
            }
        }
    }

    fn go_up(&mut self) {
        if !self.has_up() {
            return;
        }
        if let Some(parent) = self.dir.parent().map(|p| p.to_path_buf()) {
            // Never climb above the storage root.
            let root = self.fs_root();
            if parent.as_path() == root.as_path() || self.dir.as_path().starts_with(&root) {
                self.dir = parent;
            }
        }
        self.folder_sel_raw = 0;
        self.inst_sel_raw = 0;
        self.window = 0;
        self.rescan();
    }

    // ------------------------------------------------------------ loading

    fn parse_cached(&mut self, path: &PathBuf, kind: EntryKind) -> Result<Parsed, String> {
        if let Some(p) = self.parse_cache.get(path) {
            return Ok(p.clone());
        }
        let parsed = match kind {
            EntryKind::Sfz => sfz::parse(path)?,
            EntryKind::Ds => ds::parse(path)?,
            EntryKind::Folder => return Err("not an instrument".into()),
        };
        if self.parse_cache.len() > 64 {
            self.parse_cache.clear();
        }
        self.parse_cache.insert(path.clone(), parsed.clone());
        Ok(parsed)
    }

    pub fn load(&mut self, path: &PathBuf, kind: EntryKind) {
        let t0 = Instant::now();
        let parsed = match self.parse_cached(path, kind) {
            Ok(p) => p,
            Err(e) => {
                self.status = "REFUSED".into();
                self.last_message = format!("PARSE FAILED: {}", trim_msg(&e));
                return;
            }
        };
        if parsed.zones.is_empty() && parsed.releases.is_empty() {
            self.status = "REFUSED".into();
            self.last_message = format!(
                "NO PLAYABLE ZONES: {} of {} samples missing",
                parsed.missing.len(),
                parsed.referenced
            );
            return;
        }
        let (built, extra_missing) = match model::build(&parsed, self.ram_cap) {
            Ok(v) => v,
            Err(e) => {
                self.status = "REFUSED".into();
                self.last_message = format!("REFUSED: {}", trim_msg(&e));
                return;
            }
        };
        let mut missing_names = parsed.missing.clone();
        missing_names.extend(extra_missing);
        let mut eng = Engine::new(built.instrument);
        eng.set_sample_rate(HOST_RATE);
        eng.set_keyswitch_state(parsed.initial_keyswitch.map(|k| k as i16).unwrap_or(-1));
        let meta = LoadedMeta {
            name: parsed.name.clone(),
            path: path.clone(),
            format_label: parsed.format_label.clone(),
            format_detail: parsed.format_detail.clone(),
            zones: built.found,
            layers: built.layers,
            bytes: built.decoded_bytes,
            found: built.found,
            referenced: parsed.referenced,
            missing_names,
            key_lo: built.key_lo,
            key_hi: built.key_hi,
            rr_max: built.rr_max,
            load_secs: t0.elapsed().as_secs_f32(),
        };
        self.loaded_parsed = Some(parsed);
        self.pending = Some(eng);
        self.pending_meta = Some(meta);
        self.status = "LOADED".into();
        self.last_message = if self.pending_meta.as_ref().map(|m| m.missing_names.len()).unwrap_or(0) > 0 {
            let m = self.pending_meta.as_ref().unwrap();
            format!("MISSING: {}", m.missing_names.iter().take(3).cloned().collect::<Vec<_>>().join(", "))
        } else {
            "OK".into()
        };
        let _ = std::fs::write(self.data_dir.join("state.txt"), path.to_string_lossy().as_bytes());
    }

    fn toggle_favourite(&mut self) {
        let Some(m) = self.pending_meta.as_ref().or(self.loaded.as_ref()) else { return };
        let path = m.path.clone();
        if let Some(pos) = self.favourites.iter().position(|f| f == &path) {
            self.favourites.remove(pos);
        } else {
            self.favourites.push(path);
        }
        let text = self.favourites.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n");
        let _ = std::fs::write(self.data_dir.join("favourites.txt"), text);
        if self.root == RootKind::Favourites {
            self.rescan();
        }
    }

    // ------------------------------------------------------------ params

    pub fn set_param_str(&mut self, key: &str, val: &str) {
        match key {
            "root" => {
                let r = RootKind::from_index(parse_i(val).unwrap_or(1));
                if r != self.root {
                    self.root = r;
                    self.dir = self.fs_root();
                    self.folder_sel_raw = 0;
                    self.inst_sel_raw = 0;
                    self.window = 0;
                    self.parse_cache.clear();
                    self.rescan();
                }
            }
            "folder_sel" => {
                self.folder_sel_raw = parse_i(val).unwrap_or(self.folder_sel_raw);
                self.cursor_is_folder = true;
                self.fix_window();
            }
            "inst_sel" => {
                self.inst_sel_raw = parse_i(val).unwrap_or(self.inst_sel_raw);
                self.cursor_is_folder = false;
                self.fix_window();
            }
            "fmt_filter" => {
                self.filter = parse_i(val).unwrap_or(0);
                self.folder_sel_raw = 0;
                self.inst_sel_raw = 0;
                self.window = 0;
                self.rescan();
            }
            "load_btn" => {
                if val == "1" {
                    let row = self.cursor_row();
                    self.activate_row(row);
                }
            }
            "up_btn" => {
                if val == "1" {
                    self.go_up();
                }
            }
            "rescan" => {
                if val == "1" {
                    self.parse_cache.clear();
                    self.rescan();
                }
            }
            "fav_btn" => {
                if val == "1" {
                    self.toggle_favourite();
                }
            }
            "volume" => self.volume = val.parse().unwrap_or(self.volume),
            "pan" => self.pan = parse_i(val).unwrap_or(self.pan),
            "transpose" => self.transpose = parse_i(val).unwrap_or(self.transpose),
            "tune" => self.tune = parse_i(val).unwrap_or(self.tune),
            "cutoff" => self.cutoff = val.parse().unwrap_or(self.cutoff),
            "reso" => self.reso = val.parse().unwrap_or(self.reso),
            "attack" => self.attack = val.parse().unwrap_or(self.attack),
            "decay" => self.decay = val.parse().unwrap_or(self.decay),
            "sustain" => self.sustain = val.parse().unwrap_or(self.sustain),
            "release" => self.release = val.parse().unwrap_or(self.release),
            "vel_curve" => self.vel_curve = parse_i(val).unwrap_or(self.vel_curve),
            "glide" => self.glide_ms = parse_i(val).unwrap_or(self.glide_ms),
            "polyphony" => self.polyphony = parse_i(val).unwrap_or(self.polyphony),
            _ => {
                if let Some(n) = key.strip_prefix("row_") {
                    if val == "1" {
                        if let Ok(n) = n.parse::<usize>() {
                            if n >= 1 && n <= 8 {
                                let idx = self.window + n - 1;
                                if idx < self.row_count() {
                                    self.activate_row(idx);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn meta(&self) -> Option<&LoadedMeta> {
        self.pending_meta.as_ref().or(self.loaded.as_ref())
    }

    pub fn get_param_str(&self, key: &str) -> Option<String> {
        match key {
            "root" => Some(self.root.index().to_string()),
            "folder_sel" => Some(self.folder_sel_raw.to_string()),
            "inst_sel" => Some(self.inst_sel_raw.to_string()),
            "fmt_filter" => Some(self.filter.to_string()),
            "load_btn" | "up_btn" | "rescan" | "fav_btn" => Some("0".into()),
            "volume" => Some(self.volume.to_string()),
            "pan" => Some(self.pan.to_string()),
            "transpose" => Some(self.transpose.to_string()),
            "tune" => Some(self.tune.to_string()),
            "cutoff" => Some(self.cutoff.to_string()),
            "reso" => Some(self.reso.to_string()),
            "attack" => Some(self.attack.to_string()),
            "decay" => Some(self.decay.to_string()),
            "sustain" => Some(self.sustain.to_string()),
            "release" => Some(self.release.to_string()),
            "vel_curve" => Some(self.vel_curve.to_string()),
            "glide" => Some(self.glide_ms.to_string()),
            "polyphony" => Some(self.polyphony.to_string()),
            "volume_display" => {
                let g = (self.volume / 100.0).powi(2);
                if g <= 0.0001 {
                    Some("-inf dB".into())
                } else {
                    Some(format!("{:.1} dB", 20.0 * g.log10()))
                }
            }
            "pan_display" => Some(match self.pan {
                0 => "Centre".into(),
                v if v < 0 => format!("L{}", -v),
                v => format!("R{}", v),
            }),
            "transpose_display" => Some(if self.transpose > 0 {
                format!("+{} st", self.transpose)
            } else {
                format!("{} st", self.transpose)
            }),
            "tune_display" => Some(if self.tune > 0 {
                format!("+{} ct", self.tune)
            } else {
                format!("{} ct", self.tune)
            }),
            "cutoff_display" => {
                let fc = cutoff_hz(self.cutoff);
                Some(if fc >= 1000.0 { format!("{:.1} kHz", fc / 1000.0) } else { format!("{:.0} Hz", fc) })
            }
            "reso_display" => Some(format!("{:.0} %", self.reso)),
            "attack_display" => Some(fmt_time(attack_ms(self.attack))),
            "decay_display" => Some(fmt_time(decay_ms(self.decay))),
            "sustain_display" => Some(format!("{:.0} %", self.sustain)),
            "release_display" => Some(fmt_time(release_ms(self.release))),
            "path_text" => Some(self.path_text()),
            "status_text" => Some(self.status.clone()),
            "crumb_text" => {
                let name = if self.root == RootKind::Favourites {
                    "Favourites".to_string()
                } else if self.dir == self.fs_root() {
                    self.root.label().to_string()
                } else {
                    self.dir.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()
                };
                Some(format!("{} · {} found", name, self.folders.len() + self.instruments.len()))
            }
            "footer_text" => Some(self.footer_text()),
            "np_name" => Some(self.meta().map(|m| m.name.clone()).unwrap_or_else(|| "No instrument loaded".into())),
            "np_fmt" => Some(match self.meta() {
                Some(m) => {
                    let mut s = format!("{} · unlocked · samples in place", m.format_detail);
                    if !m.missing_names.is_empty() {
                        s.push_str(&format!(" · {} SAMPLES MISSING", m.missing_names.len()));
                    }
                    s
                }
                None => "Browse the library and tap an instrument to load it".into(),
            }),
            "fact_zones" => Some(self.meta().map(|m| m.zones.to_string()).unwrap_or_else(|| "-".into())),
            "fact_layers" => Some(self.meta().map(|m| m.layers.to_string()).unwrap_or_else(|| "-".into())),
            "fact_ram" => Some(self.meta().map(|m| fmt_mb(m.bytes)).unwrap_or_else(|| "-".into())),
            "fact_load" => Some(self.meta().map(|m| format!("{:.1} s", m.load_secs)).unwrap_or_else(|| "-".into())),
            "keymap_text" => Some(match self.meta() {
                Some(m) => {
                    let mut s = format!("KEY MAP · {}-{}", note_name(m.key_lo), note_name(m.key_hi));
                    if m.rr_max > 1 {
                        s.push_str(&format!(" · ROUND-ROBIN x{}", m.rr_max));
                    }
                    if m.layers > 1 {
                        s.push_str(&format!(" · {} VELOCITY LAYERS", m.layers));
                    }
                    s
                }
                None => "KEY MAP".into(),
            }),
            "level" => Some(self.level.to_string()),
            "level_db" => {
                if self.level < 0.001 {
                    Some("-60 dB".into())
                } else {
                    Some(format!("{:.0} dB", 20.0 * self.level.log10()))
                }
            }
            "info_l1" => Some(match self.meta() {
                Some(m) => format!("PATH  {}", m.path.display()),
                None => "PATH  -".into(),
            }),
            "info_l2" => Some(match self.meta() {
                Some(m) => format!(
                    "FORMAT  {} · {} zones · {} layers · samples found {} / {}",
                    m.format_detail, m.zones, m.layers, m.found, m.referenced
                ),
                None => "FORMAT  -".into(),
            }),
            "info_l3" => Some(match self.meta() {
                Some(m) => format!(
                    "RAM  {} of {} cap · load {:.1} s · keys {}-{}",
                    fmt_mb(m.bytes),
                    fmt_mb(self.ram_cap),
                    m.load_secs,
                    note_name(m.key_lo),
                    note_name(m.key_hi)
                ),
                None => format!("RAM  0 of {} cap", fmt_mb(self.ram_cap)),
            }),
            "info_l4" => Some(self.last_message.clone()),
            _ => {
                if let Some(rest) = key.strip_prefix("row_") {
                    if let Some(n) = rest.strip_suffix("_on") {
                        if let Ok(n) = n.parse::<usize>() {
                            let idx = self.window + n - 1;
                            return Some(if idx == self.cursor_row() && idx < self.row_count() { "1".into() } else { "0".into() });
                        }
                        return Some("0".into());
                    }
                    if let Ok(n) = rest.parse::<usize>() {
                        if (1..=8).contains(&n) {
                            let idx = self.window + n - 1;
                            if idx < self.row_count() {
                                return Some(self.row_text(idx));
                            }
                            if self.row_count() == 0 && n == 1 {
                                return Some(match self.root {
                                    RootKind::Favourites => "(no favourites yet - load an instrument, tap FAVOURITE)".into(),
                                    _ => "(empty folder)".into(),
                                });
                            }
                            return Some(String::new());
                        }
                    }
                }
                None
            }
        }
    }

    fn path_text(&self) -> String {
        if self.root == RootKind::Favourites {
            return "Favourites".into();
        }
        let root = self.fs_root();
        let rel = self.dir.strip_prefix(&root).unwrap_or(&self.dir);
        let mut parts = vec![self.root.label().to_string()];
        for c in rel.components() {
            parts.push(c.as_os_str().to_string_lossy().into_owned());
        }
        let s = parts.join(" > ");
        if s.chars().count() > 44 {
            let tail: String = s.chars().rev().take(41).collect::<String>().chars().rev().collect();
            format!("...{}", tail)
        } else {
            s
        }
    }

    fn footer_text(&self) -> String {
        let cap_voices = [8, 16, 24, 32][self.polyphony.clamp(0, 3) as usize];
        match self.meta() {
            Some(m) => {
                // found counts decoded zones; referenced counts file refs.
                let mut s = format!(
                    "RAM {} / {} · POLYPHONY {} · SAMPLES FOUND {} / {}",
                    fmt_mb(m.bytes),
                    fmt_mb(self.ram_cap),
                    cap_voices,
                    m.found,
                    m.referenced
                );
                if self.favourites.contains(&m.path) {
                    s.push_str(" · * FAVOURITE");
                }
                s
            }
            None => format!("RAM 0 / {} · POLYPHONY {} · NO INSTRUMENT LOADED", fmt_mb(self.ram_cap), cap_voices),
        }
    }

    // ------------------------------------------------------------ midi

    pub fn push_midi(&mut self, msg: &[u8]) {
        if msg.len() < 2 {
            return;
        }
        let status = msg[0] & 0xF0;
        let ch = msg[0] & 0x0F;
        match status {
            0x90 | 0x80 => {
                if msg.len() < 3 {
                    return;
                }
                let (note, vel) = (msg[1] & 0x7F, msg[2] & 0x7F);
                if status == 0x90 && vel > 0 {
                    // Velocity curve (player control).
                    let v = vel as f32 / 127.0;
                    let curved = match self.vel_curve {
                        0 => v.sqrt(),
                        2 => v * v,
                        _ => v,
                    };
                    let vel127 = (curved * 127.0).round().clamp(1.0, 127.0) as u8;
                    // Choke groups: this note's zones may silence others.
                    self.apply_choke(ch, note);
                    // Glide: a note-on while another is held starts the
                    // pitch at the previous note and slides.
                    if self.held_count > 0 && self.glide_ms > 0 {
                        if let Some(last) = self.last_note {
                            self.glide_from = (last as f32 - note as f32) * 100.0;
                            self.glide_total = ((self.glide_ms as f32 / 1000.0) * HOST_RATE) as usize;
                            self.glide_left = self.glide_total;
                        }
                    }
                    self.last_note = Some(note);
                    self.held_count += 1;
                    self.events.push(NoteEvent::NoteOn {
                        timing: 0,
                        voice_id: None,
                        channel: ch,
                        note,
                        velocity: vel127 as f32 / 127.0,
                    });
                } else {
                    self.held_count = self.held_count.saturating_sub(1);
                    self.active_groups.remove(&(ch, note));
                    self.events.push(NoteEvent::NoteOff {
                        timing: 0,
                        voice_id: None,
                        channel: ch,
                        note,
                        velocity: 0.5,
                    });
                }
            }
            0xB0 => {
                if msg.len() < 3 {
                    return;
                }
                let (cc, v) = (msg[1] & 0x7F, msg[2] & 0x7F);
                if cc == 64 || cc == 120 || cc == 123 {
                    self.events.push(NoteEvent::MidiCC {
                        timing: 0,
                        channel: ch,
                        cc,
                        value: v as f32 / 127.0,
                    });
                }
            }
            0xE0 => {
                if msg.len() < 3 {
                    return;
                }
                let raw = ((msg[2] as i32) << 7 | msg[1] as i32) - 8192;
                self.bend_cents = raw as f32 / 8192.0 * 200.0;
            }
            _ => {}
        }
    }

    fn apply_choke(&mut self, ch: u8, note: u8) {
        let Some(parsed) = &self.loaded_parsed else { return };
        // The new note's choke group: first parsed zone covering it.
        let g = parsed
            .zones
            .iter()
            .find(|z| note >= z.key_lo && note <= z.key_hi && z.choke_group != 0)
            .map(|z| z.choke_group)
            .unwrap_or(0);
        if g == 0 {
            return;
        }
        let victims: Vec<u32> = parsed
            .choke_pairs
            .iter()
            .filter(|(attacker, _)| *attacker == g)
            .map(|(_, victim)| *victim)
            .collect();
        if !victims.is_empty() {
            let notes: Vec<(u8, u8)> = self
                .active_groups
                .iter()
                .filter(|((_, n), vg)| victims.contains(vg) && *n != note)
                .map(|(k, _)| *k)
                .collect();
            for (c2, n2) in notes {
                self.events.push(NoteEvent::Choke { timing: 0, voice_id: None, channel: c2, note: n2 });
                self.active_groups.remove(&(c2, n2));
            }
        }
        self.active_groups.insert((ch, note), g);
    }

    pub fn song_pos(&mut self, _ppq: f64, _bpm: f64, _playing: bool, _frames: usize) {}

    // ------------------------------------------------------------ render

    pub fn render_block(&mut self, out: &mut [i16]) {
        let frames = out.len() / 2;
        if let Some(eng) = self.pending.take() {
            self.core = eng;
            if let Some(m) = self.pending_meta.take() {
                self.loaded = Some(m);
            }
        }
        // Player envelope + voice cap ride the instrument defaults; zones
        // with their own authored envelope keep theirs.
        {
            let inst = &mut self.core.instrument;
            inst.env_attack_ms = attack_ms(self.attack);
            inst.env_decay_ms = decay_ms(self.decay);
            inst.env_sustain = (self.sustain / 100.0).clamp(0.0, 1.0);
            inst.release_fade_ms = release_ms(self.release);
            inst.voice_cap = [8, 16, 24, 32][self.polyphony.clamp(0, 3) as usize];
        }
        // Glide advance.
        let mut glide_cents = 0.0f32;
        if self.glide_left > 0 && self.glide_total > 0 {
            let total = self.glide_total as f32;
            let before = self.glide_left as f32 / total;
            self.glide_left = self.glide_left.saturating_sub(frames);
            let after = self.glide_left as f32 / total;
            glide_cents = self.glide_from * (before + after) * 0.5;
            if self.glide_left == 0 {
                self.glide_from = 0.0;
            }
        }
        self.core.set_pitch_offset_cents(self.transpose as f32 * 100.0 + self.tune as f32 + self.bend_cents + glide_cents);

        let evs = std::mem::take(&mut self.events);
        let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
        let vol_gain = (self.volume / 100.0).powi(2);
        self.core.process_block(&evs, &mut l, &mut r, CoreParams { master_gain: vol_gain, program: 0 });

        // Player filter (stereo lowpass, coefficients eased per block).
        let fc = cutoff_hz(self.cutoff);
        let q = 0.5 + (self.reso / 100.0).powi(2) * 11.5;
        self.filt_fc += (fc - self.filt_fc) * 0.35;
        self.filt_q += (q - self.filt_q) * 0.35;
        let mut co = Biquad::new();
        co.set_lowpass(self.filt_fc, self.filt_q, HOST_RATE);
        for ch in 0..2 {
            self.filt[ch].b0 = co.b0;
            self.filt[ch].b1 = co.b1;
            self.filt[ch].b2 = co.b2;
            self.filt[ch].a1 = co.a1;
            self.filt[ch].a2 = co.a2;
        }
        // Pan: equal-power with centre compensation.
        let x = self.pan as f32 / 50.0;
        let ang = (x + 1.0) * std::f32::consts::FRAC_PI_4;
        let lg = ang.cos() / std::f32::consts::FRAC_1_SQRT_2;
        let rg = ang.sin() / std::f32::consts::FRAC_1_SQRT_2;

        let mut peak = 0.0f32;
        for i in 0..frames {
            let sl = self.filt[0].run(l[i]) * lg;
            let sr = self.filt[1].run(r[i]) * rg;
            peak = peak.max(sl.abs()).max(sr.abs());
            out[2 * i] = (sl * 0.9 * 32767.0).clamp(-32768.0, 32767.0) as i16;
            out[2 * i + 1] = (sr * 0.9 * 32767.0).clamp(-32768.0, 32767.0) as i16;
        }
        self.level = peak.max(self.level * 0.92);
    }

    pub fn voices_active(&self) -> usize {
        self.core.voices_active()
    }
}

// ------------------------------------------------------------ mappings

pub fn cutoff_hz(v: f32) -> f32 {
    100.0 * 180.0f32.powf((v / 100.0).clamp(0.0, 1.0))
}
pub fn attack_ms(v: f32) -> f32 {
    1.0 * 4000.0f32.powf((v / 100.0).clamp(0.0, 1.0))
}
pub fn decay_ms(v: f32) -> f32 {
    5.0 * 1200.0f32.powf((v / 100.0).clamp(0.0, 1.0))
}
pub fn release_ms(v: f32) -> f32 {
    10.0 * 800.0f32.powf((v / 100.0).clamp(0.0, 1.0))
}
fn fmt_time(ms: f32) -> String {
    if ms < 1000.0 {
        format!("{:.0} ms", ms)
    } else {
        format!("{:.2} s", ms / 1000.0)
    }
}
/// The wrapper delivers whole-number params as float strings
/// ("63.75"); parse them the way the fleet's other engines do.
fn parse_i(val: &str) -> Option<i32> {
    val.parse::<i32>().ok().or_else(|| val.parse::<f32>().ok().map(|f| f.round() as i32))
}

fn trim_msg(e: &str) -> String {
    let s = e.replace('\n', " ");
    if s.chars().count() > 110 {
        s.chars().take(110).collect()
    } else {
        s
    }
}

// ------------------------------------------------------------ C ABI

fn player<'a>(p: *mut c_void) -> &'a mut Player {
    unsafe { &mut *(p as *mut Player) }
}

#[no_mangle]
pub extern "C" fn ac3play_create(data_dir: *const c_char) -> *mut c_void {
    let dir = if data_dir.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(data_dir) }.to_string_lossy().into_owned()
    };
    Box::into_raw(Box::new(Player::new(&dir))) as *mut c_void
}

#[no_mangle]
pub extern "C" fn ac3play_destroy(p: *mut c_void) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p as *mut Player)) };
    }
}

#[no_mangle]
pub extern "C" fn ac3play_midi(p: *mut c_void, msg: *const u8, len: i32) {
    if p.is_null() || msg.is_null() || len <= 0 {
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(msg, len as usize) };
    player(p).push_midi(bytes);
}

#[no_mangle]
pub extern "C" fn ac3play_set_param(p: *mut c_void, key: *const c_char, val: *const c_char) {
    if p.is_null() || key.is_null() || val.is_null() {
        return;
    }
    let (k, v) = unsafe { (CStr::from_ptr(key), CStr::from_ptr(val)) };
    player(p).set_param_str(&k.to_string_lossy(), &v.to_string_lossy());
}

#[no_mangle]
pub extern "C" fn ac3play_get_param(p: *mut c_void, key: *const c_char, buf: *mut c_char, buf_len: i32) -> i32 {
    if p.is_null() || key.is_null() || buf.is_null() || buf_len <= 0 {
        return 0;
    }
    let k = unsafe { CStr::from_ptr(key) }.to_string_lossy().into_owned();
    match player(p).get_param_str(&k) {
        Some(v) => {
            let cs = CString::new(v).unwrap_or_default();
            let bytes = cs.as_bytes_with_nul();
            let n = bytes.len().min(buf_len as usize);
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, buf, n) };
            1
        }
        None => 0,
    }
}

#[no_mangle]
pub extern "C" fn ac3play_render(p: *mut c_void, out: *mut i16, frames: i32) {
    if p.is_null() || out.is_null() || frames <= 0 {
        return;
    }
    let buf = unsafe { std::slice::from_raw_parts_mut(out, frames as usize * 2) };
    player(p).render_block(buf);
}

#[no_mangle]
pub extern "C" fn ac3play_song_pos(p: *mut c_void, ppq: f64, bpm: f64, playing: bool, frames: i32) {
    if p.is_null() {
        return;
    }
    player(p).song_pos(ppq, bpm, playing, frames as usize);
}
