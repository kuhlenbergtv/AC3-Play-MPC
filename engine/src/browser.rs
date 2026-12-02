//! Device-storage browser: storage roots, folder scanning, and the
//! preflight parse (headers only) that gives every instrument row its
//! facts — format, zone count, decoded size, missing samples — before
//! the user commits to a full load.

use crate::model::Parsed;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    Favourites,
    Library,
    Internal,
    Card,
}

impl RootKind {
    pub fn from_index(i: i32) -> RootKind {
        match i {
            0 => RootKind::Favourites,
            2 => RootKind::Internal,
            3 => RootKind::Card,
            _ => RootKind::Library,
        }
    }
    pub fn index(self) -> i32 {
        match self {
            RootKind::Favourites => 0,
            RootKind::Library => 1,
            RootKind::Internal => 2,
            RootKind::Card => 3,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            RootKind::Favourites => "Favourites",
            RootKind::Library => "Library",
            RootKind::Internal => "Internal",
            RootKind::Card => "Card / USB",
        }
    }
    /// Filesystem root for the storage roots; None for the virtual
    /// Favourites root.
    pub fn fs_root(self, data_dir: &Path) -> Option<PathBuf> {
        match self {
            RootKind::Favourites => None,
            RootKind::Library => Some(data_dir.join("Library")),
            RootKind::Internal => Some(PathBuf::from("/sdcard")),
            RootKind::Card => Some(PathBuf::from("/media")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Folder,
    Sfz,
    Ds,
}

#[derive(Debug, Clone)]
pub struct Preflight {
    pub zones: usize,
    pub layers: usize,
    pub bytes: usize,
    pub referenced: usize,
    pub missing: usize,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub kind: EntryKind,
    pub folder_instruments: usize, // folders only: recursive instrument count
    pub preflight: Option<Preflight>,
    pub stale: bool, // favourites entry whose file is gone
}

pub fn format_of(path: &Path) -> Option<EntryKind> {
    let ext = path.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
    match ext.as_str() {
        "sfz" => Some(EntryKind::Sfz),
        "dspreset" => Some(EntryKind::Ds),
        _ => None,
    }
}

/// Parse an instrument file and estimate its decoded size from sample
/// headers alone (no audio is decoded here).
pub fn preflight(path: &Path, kind: EntryKind) -> Option<(Preflight, Parsed)> {
    let parsed = match kind {
        EntryKind::Sfz => crate::sfz::parse(path).ok()?,
        EntryKind::Ds => crate::ds::parse(path).ok()?,
        EntryKind::Folder => return None,
    };
    let mut seen: HashMap<(PathBuf, usize, Option<usize>), ()> = HashMap::new();
    let mut bytes = 0usize;
    let mut est = |path: &PathBuf, start: usize, end: Option<usize>, bytes: &mut usize| {
        if seen.insert((path.clone(), start, end), ()).is_some() {
            return;
        }
        if let Ok((total, _rate)) = crate::decode::file_frames(path) {
            let s = start.min(total);
            let e = end.unwrap_or(total).min(total).max(s);
            *bytes += (e - s) * 8;
        }
    };
    for z in &parsed.zones {
        est(&z.path, z.start, z.end, &mut bytes);
    }
    for r in &parsed.releases {
        est(&r.path, r.start, r.end, &mut bytes);
    }
    let mut layer_set = std::collections::HashSet::new();
    for z in &parsed.zones {
        layer_set.insert((z.vel_lo, z.vel_hi));
    }
    Some((Preflight {
        zones: parsed.zones.len() + parsed.releases.len(),
        layers: layer_set.len().max(1),
        bytes,
        referenced: parsed.referenced,
        missing: parsed.missing.len(),
    }, parsed))
}

/// Recursive instrument count under a folder (bounded walk).
pub fn count_instruments(dir: &Path, depth: usize, budget: &mut usize) -> usize {
    if depth > 6 || *budget == 0 {
        return 0;
    }
    let mut n = 0usize;
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    for e in rd.flatten() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let p = e.path();
        if p.is_dir() {
            n += count_instruments(&p, depth + 1, budget);
        } else if format_of(&p).is_some() {
            n += 1;
        }
    }
    n
}

pub struct Scan {
    pub folders: Vec<Entry>,
    pub instruments: Vec<Entry>,
}

/// Scan one folder (non-recursive). Instruments are preflighted (cap 80
/// per folder; beyond that facts stay unknown rather than stalling the
/// browser).
pub fn scan_dir(dir: &Path, filter: i32) -> Scan {
    let mut folders = Vec::new();
    let mut instruments = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        paths.sort_by(|a, b| a.file_name().unwrap_or_default().cmp(b.file_name().unwrap_or_default()));
        for p in paths {
            let name = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            if name.starts_with('.') {
                continue;
            }
            if p.is_dir() {
                let mut budget = 600usize;
                let n = count_instruments(&p, 0, &mut budget);
                folders.push(Entry {
                    name,
                    path: p,
                    kind: EntryKind::Folder,
                    folder_instruments: n,
                    preflight: None,
                    stale: false,
                });
            } else if let Some(kind) = format_of(&p) {
                let wanted = filter == 0
                    || (filter == 1 && kind == EntryKind::Sfz)
                    || (filter == 2 && kind == EntryKind::Ds);
                if !wanted {
                    continue;
                }
                let pf = if instruments.len() < 80 {
                    preflight(&p, kind).map(|(pf, _)| pf)
                } else {
                    None
                };
                instruments.push(Entry {
                    name: name.trim_end_matches(".dspreset").trim_end_matches(".sfz").trim_end_matches(".SFZ").to_string(),
                    path: p,
                    kind,
                    folder_instruments: 0,
                    preflight: pf,
                    stale: false,
                });
            }
        }
    }
    Scan { folders, instruments }
}

/// The Favourites root: one entry per saved path.
pub fn scan_favourites(paths: &[PathBuf]) -> Vec<Entry> {
    let mut out = Vec::new();
    for p in paths {
        let Some(kind) = format_of(p) else { continue };
        let stale = !p.is_file();
        let pf = if stale { None } else { preflight(p, kind).map(|(pf, _)| pf) };
        out.push(Entry {
            name: p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            path: p.clone(),
            kind,
            folder_instruments: 0,
            preflight: pf,
            stale,
        });
    }
    out
}
