//! Decent Sampler `.dspreset` parser (v1): a small hand-rolled XML
//! reader (no external crates) walks <groups>/<group>/<sample>, reading
//! key/velocity ranges, root notes, start/end, loops, per-group amp
//! envelope (attributes on <groups>/<group> or an <envelope> child) and
//! seqLength/seqPosition round-robin where authored. The preset's own
//! UI, effects and LFO definitions are not carried in v1 (the study is
//! explicit: the sounds play, the preset's personal face and FX do not).
//! Samples may be WAV or AIFF; FLAC samples are reported missing with
//! the reason, never silently dropped.

use crate::model::{Parsed, PZone};
use sampler_core::{EnvSpec, LoopMode};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
struct Node {
    name: String,
    attrs: HashMap<String, String>,
    children: Vec<Node>,
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail.find(';').map(|e| e + 1).unwrap_or(1);
        let ent = &tail[..end];
        out.push_str(match ent {
            "&amp;" => "&",
            "&lt;" => "<",
            "&gt;" => ">",
            "&quot;" => "\"",
            "&apos;" => "'",
            _ => {
                if let Some(num) = ent.strip_prefix("&#").and_then(|n| n.strip_suffix(';')) {
                    if let Ok(n) = num.parse::<u32>() {
                        if let Some(c) = char::from_u32(n) {
                            out.push(c);
                            rest = &tail[end..];
                            continue;
                        }
                    }
                }
                ent
            }
        });
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn parse_xml(text: &str) -> Result<Node, String> {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut stack: Vec<Node> = Vec::new();
    let mut root: Option<Node> = None;
    let push_node = |stack: &mut Vec<Node>, root: &mut Option<Node>, node: Node| {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(node);
        } else {
            *root = Some(node);
        }
    };
    while pos < bytes.len() {
        let lt = match text[pos..].find('<') {
            Some(i) => pos + i,
            None => break,
        };
        pos = lt;
        if text[pos..].starts_with("<!--") {
            pos = text[pos..].find("-->").map(|i| pos + i + 3).unwrap_or(bytes.len());
            continue;
        }
        if text[pos..].starts_with("<?") || text[pos..].starts_with("<!") {
            pos = text[pos..].find('>').map(|i| pos + i + 1).unwrap_or(bytes.len());
            continue;
        }
        let gt = text[pos..].find('>').ok_or("unterminated tag")? + pos;
        let inner = &text[pos + 1..gt];
        pos = gt + 1;
        if let Some(name) = inner.strip_prefix('/') {
            let name = name.trim().to_ascii_lowercase();
            if let Some(node) = stack.pop() {
                if node.name != name {
                    // Tolerate mismatched closes in the wild: keep going.
                }
                push_node(&mut stack, &mut root, node);
            }
            continue;
        }
        let self_closing = inner.ends_with('/');
        let inner = if self_closing { &inner[..inner.len() - 1] } else { inner };
        let mut parts = inner.splitn(2, char::is_whitespace);
        let name = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let mut node = Node { name, ..Default::default() };
        if let Some(attr_text) = parts.next() {
            node.attrs = parse_attrs(attr_text);
        }
        if self_closing {
            push_node(&mut stack, &mut root, node);
        } else {
            stack.push(node);
        }
    }
    while let Some(node) = stack.pop() {
        push_node(&mut stack, &mut root, node);
    }
    root.ok_or_else(|| "empty XML".to_string())
}

fn parse_attrs(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let mut name = String::new();
        while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '-' || chars[i] == ':') {
            name.push(chars[i]);
            i += 1;
        }
        if name.is_empty() {
            if i < chars.len() {
                i += 1;
            }
            continue;
        }
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i < chars.len() && chars[i] == '=' {
            i += 1;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i < chars.len() && (chars[i] == '"' || chars[i] == '\'') {
                let q = chars[i];
                i += 1;
                let mut v = String::new();
                while i < chars.len() && chars[i] != q {
                    v.push(chars[i]);
                    i += 1;
                }
                i += 1;
                out.insert(name.to_ascii_lowercase(), unescape(&v));
            }
        }
    }
    out
}

fn ai(attrs: &HashMap<String, String>, key: &str) -> Option<i32> {
    attrs.get(key).and_then(|v| v.parse::<f32>().ok()).map(|f| f as i32)
}
fn af(attrs: &HashMap<String, String>, key: &str) -> Option<f32> {
    attrs.get(key).and_then(|v| v.parse::<f32>().ok())
}
fn abool(attrs: &HashMap<String, String>, key: &str) -> bool {
    attrs.get(key).map(|v| v == "true" || v == "1").unwrap_or(false)
}

fn env_from(groups_attrs: &HashMap<String, String>, group: &Node) -> Option<EnvSpec> {
    let mut src: HashMap<String, String> = groups_attrs.clone();
    for (k, v) in &group.attrs {
        src.insert(k.clone(), v.clone());
    }
    if let Some(env_node) = group.children.iter().find(|c| c.name == "envelope") {
        for (k, v) in &env_node.attrs {
            src.insert(k.clone(), v.clone());
        }
    }
    if !["attack", "decay", "sustain", "release"].iter().any(|k| src.contains_key(*k)) {
        return None;
    }
    Some(EnvSpec {
        attack_ms: af(&src, "attack").unwrap_or(0.0).max(0.0) * 1000.0,
        decay_ms: af(&src, "decay").unwrap_or(0.0).max(0.0) * 1000.0,
        sustain: af(&src, "sustain").unwrap_or(1.0).clamp(0.0, 1.0),
        release_ms: af(&src, "release").map(|r| r.max(0.0) * 1000.0).unwrap_or(30.0),
    })
}

pub fn parse(path: &Path) -> Result<Parsed, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let root = parse_xml(&text)?;
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Decent Sampler".into());
    let mut parsed = Parsed {
        name,
        format_label: "DS".into(),
        format_detail: "Decent Sampler".into(),
        zones: Vec::new(),
        releases: Vec::new(),
        referenced: 0,
        missing: Vec::new(),
        initial_keyswitch: None,
        choke_pairs: Vec::new(),
    };
    let Some(groups) = root.children.iter().find(|c| c.name == "groups") else {
        return Ok(parsed);
    };
    let mut sel_tags: HashMap<(u8, u8, u8, u8), u32> = HashMap::new();
    let mut next_tag = 1u32;
    // Samples may sit directly under <groups> or inside <group> children.
    let mut group_nodes: Vec<&Node> = groups.children.iter().filter(|c| c.name == "group").collect();
    if group_nodes.is_empty() {
        group_nodes.push(groups);
    }
    for group in group_nodes {
        let env = env_from(&groups.attrs, group);
        let g_lo = ai(&group.attrs, "lonote");
        let g_hi = ai(&group.attrs, "hinote");
        let g_vol = af(&group.attrs, "volume").unwrap_or(0.0);
        for s in group.children.iter().filter(|c| c.name == "sample") {
            parsed.referenced += 1;
            let Some(spath) = s.attrs.get("path") else { continue };
            let ext = Path::new(spath).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if ext == "flac" || ext == "ogg" {
                parsed.missing.push(format!("{} ({} not supported in v1)",
                    spath.rsplit('/').next().unwrap_or(spath), ext.to_uppercase()));
                continue;
            }
            let full: PathBuf = dir.join(spath.replace('\\', "/"));
            if !full.is_file() {
                parsed.missing.push(spath.clone());
                continue;
            }
            let lo = ai(&s.attrs, "lonote").or(g_lo).unwrap_or(0);
            let hi = ai(&s.attrs, "hinote").or(g_hi).unwrap_or(127);
            let root_note = ai(&s.attrs, "rootnote").unwrap_or(lo);
            let mut z = PZone::new(full);
            z.key_lo = lo.clamp(0, 127) as u8;
            z.key_hi = hi.clamp(0, 127) as u8;
            z.root = root_note.clamp(0, 127) as u8;
            z.vel_lo = ai(&s.attrs, "lovel").unwrap_or(0).clamp(0, 127) as u8;
            z.vel_hi = ai(&s.attrs, "hivel").unwrap_or(127).clamp(0, 127) as u8;
            let s_vol = af(&s.attrs, "volume").unwrap_or(0.0);
            z.gain = 10f32.powf((g_vol + s_vol) / 20.0);
            z.tune_cents = af(&s.attrs, "tune").unwrap_or(0.0)
                + af(&s.attrs, "transpose").unwrap_or(0.0) * 100.0;
            z.start = ai(&s.attrs, "start").unwrap_or(0).max(0) as usize;
            let end = ai(&s.attrs, "end").unwrap_or(0);
            z.end = if end > 0 { Some((end as usize).max(z.start)) } else { None };
            if abool(&s.attrs, "loopenabled") || s.attrs.contains_key("loopstart") {
                let ls = ai(&s.attrs, "loopstart").unwrap_or(0).max(0) as usize;
                let le = ai(&s.attrs, "loopend").unwrap_or(0);
                z.loop_mode = LoopMode::Loop {
                    start: ls,
                    end: if le > 0 { le as usize } else { usize::MAX },
                    xfade_len: 0,
                };
                z.loop_xfade_sec = af(&s.attrs, "loopcrossfade").unwrap_or(0.0).max(0.0);
            }
            if abool(&s.attrs, "oneshot") {
                z.one_shot = true;
            }
            z.env = env;
            let seq_len = ai(&s.attrs, "seqlength").unwrap_or(1);
            if seq_len > 1 {
                let key = (z.key_lo, z.key_hi, z.vel_lo, z.vel_hi);
                let tag = *sel_tags.entry(key).or_insert_with(|| {
                    let t = next_tag;
                    next_tag += 1;
                    t
                });
                z.sel_tag = tag;
                z.sel_mode = 1;
            }
            parsed.zones.push(z);
        }
    }
    Ok(parsed)
}
