//! Bundle-path discovery + the LEGACY per-plugin sidecar resolution.
//! New plugins use `pool::SamplePool::resolve(bundle_path)` — the shared-pool
//! architecture supersedes per-plugin sidecars. `resolve_bundle_path` below is
//! the piece plugins still need: finding their own `.clap` file path (Linux:
//! `/proc/self/maps`; nih-plug exposes no bundle-path API in this rev).
//!
//! Legacy sidecar contract (superseded, kept for tests/tools) in priority order:
//! 1. Env var `MPC_SAMPLES_DIR` — if set and it contains `instrument.json`, it wins.
//!    (This is the harness route and the documented Windows fallback.)
//! 2. Linux, no env var: scan `/proc/self/maps` for the loaded `<PluginName>.clap`
//!    module; the sidecar is `<dir-of-.clap>/<PluginName>-samples/`.
//!    nih-plug gives no bundle-path API in this rev, and this route is PROVEN by
//!    the foundation proof (bundle+samples copied to a fresh dir, no env var).
//! 3. A `<PluginName>-samples/` folder in the current working directory.
//! Returns `None` if none of these contain an `instrument.json`.
use std::path::PathBuf;

pub fn resolve_samples_dir(plugin_name: &str) -> Option<PathBuf> {
    if let Ok(v) = std::env::var("MPC_SAMPLES_DIR") {
        let p = PathBuf::from(v);
        if p.join("instrument.json").exists() { return Some(p); }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(p) = samples_next_to_mapped_clap(plugin_name) { return Some(p); }
    }
    let cwd_candidate = PathBuf::from(format!("{plugin_name}-samples"));
    if cwd_candidate.join("instrument.json").exists() { return Some(cwd_candidate); }
    None
}

/// The pathname field of a /proc/self/maps line. Pathnames may contain SPACES
/// (e.g. "Acoustic Piano.clap"), so this skips the five fixed leading fields
/// (address, perms, offset, dev, inode) and takes the remainder verbatim
/// instead of splitting the whole line on whitespace.
#[cfg(target_os = "linux")]
fn maps_pathname(line: &str) -> Option<&str> {
    let mut rest = line;
    for _ in 0..5 {
        let t = rest.trim_start();
        let end = t.find(char::is_whitespace)?;
        rest = &t[end..];
    }
    let p = rest.trim();
    if p.is_empty() { None } else { Some(p) }
}

#[cfg(target_os = "linux")]
fn samples_next_to_mapped_clap(plugin_name: &str) -> Option<PathBuf> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    let mut any_clap_dir: Option<PathBuf> = None;
    for line in maps.lines() {
        let Some(path) = maps_pathname(line) else { continue };
        if !path.ends_with(".clap") { continue; }
        let p = PathBuf::from(path);
        let dir = p.parent()?.to_path_buf();
        if p.file_name().map(|f| f.to_string_lossy().contains(plugin_name)).unwrap_or(false) {
            let cand = dir.join(format!("{plugin_name}-samples"));
            if cand.join("instrument.json").exists() { return Some(cand); }
        }
        any_clap_dir = any_clap_dir.or(Some(dir));
    }
    // Fallback: any mapped .clap's directory (single-plugin hosts are the norm here).
    let dir = any_clap_dir?;
    let cand = dir.join(format!("{plugin_name}-samples"));
    if cand.join("instrument.json").exists() { Some(cand) } else { None }
}

/// Direct helper when a caller already knows its own module path.
pub fn samples_dir_next_to(module_path: &std::path::Path, plugin_name: &str) -> Option<PathBuf> {
    let cand = module_path.parent()?.join(format!("{plugin_name}-samples"));
    if cand.join("instrument.json").exists() { Some(cand) } else { None }
}

/// Path of this process's loaded `.clap` for `plugin_name` (Linux /proc/self/maps).
/// Prefers a mapped file whose name contains `plugin_name`; falls back to the
/// first mapped `.clap`. None on non-Linux or if nothing is mapped yet.
pub fn resolve_bundle_path(plugin_name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
        let mut first: Option<PathBuf> = None;
        for line in maps.lines() {
            let Some(path) = maps_pathname(line) else { continue };
            if !path.ends_with(".clap") { continue; }
            let p = PathBuf::from(path);
            if p.file_name().map(|f| f.to_string_lossy().contains(plugin_name)).unwrap_or(false) { return Some(p); }
            first = first.or(Some(p));
        }
        return first;
    }
    #[cfg(not(target_os = "linux"))]
    { let _ = plugin_name; None }
}
