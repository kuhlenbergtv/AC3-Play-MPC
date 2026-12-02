//! SFZ parser (v1 subset, aligned with the fleet's SFZ Studio opcode
//! coverage): <control>/<global>/<group>/<region> inheritance, #define,
//! #include, default_path; key/velocity ranges, pitch_keycenter, tune,
//! transpose, volume, offset/end; loop modes with points + crossfade;
//! round-robin (seq_length/seq_position), random (lorand/hirand);
//! keyswitches (sw_last/sw_default); trigger=release; choke groups
//! (group/off_by); per-group ampeg envelope. Filter opcodes are read and
//! ignored — AC3 Play's own Cutoff/Reso knobs are the filter in v1.

use crate::model::{Parsed, PRelease, PZone};
use sampler_core::{EnvSpec, LoopMode};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

type Ops = HashMap<String, String>;

#[derive(Debug, Clone)]
enum Tok {
    Header(String),
    Op(String, String),
}

fn note_value(v: &str) -> Option<i32> {
    if let Ok(n) = v.trim().parse::<i32>() {
        return Some(n);
    }
    // Note names, Yamaha convention (C3 = 60): c4, F#3, eb2 ...
    let v = v.trim().to_ascii_lowercase();
    let mut chars = v.chars();
    let base = match chars.next()? {
        'c' => 0,
        'd' => 2,
        'e' => 4,
        'f' => 5,
        'g' => 7,
        'a' => 9,
        'b' => 11,
        _ => return None,
    };
    let rest: String = chars.collect();
    let (acc, oct) = if let Some(r) = rest.strip_prefix('#') {
        (1, r)
    } else if let Some(r) = rest.strip_prefix('b') {
        (-1, r)
    } else {
        (0, rest.as_str())
    };
    let oct: i32 = oct.parse().ok()?;
    Some((oct + 2) * 12 + base + acc)
}

fn get_i(ops: &Ops, key: &str) -> Option<i32> {
    ops.get(key).and_then(|v| note_value(v).or_else(|| v.parse::<f32>().ok().map(|f| f as i32)))
}
fn get_f(ops: &Ops, key: &str) -> Option<f32> {
    ops.get(key).and_then(|v| v.parse::<f32>().ok())
}

fn subst(s: &str, defines: &HashMap<String, String>) -> String {
    if !s.contains('$') {
        return s.to_string();
    }
    let mut out = s.to_string();
    let mut names: Vec<&String> = defines.keys().collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    for n in names {
        out = out.replace(&format!("${}", n), &defines[n]);
    }
    out
}

/// Tokenize one SFZ text (directives handled line-wise first).
fn tokenize(text: &str, base_dir: &Path, defines: &mut HashMap<String, String>, depth: usize) -> Vec<Tok> {
    let mut toks = Vec::new();
    if depth > 8 {
        return toks;
    }
    let mut body = String::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("#define") {
            let mut it = rest.trim().splitn(2, char::is_whitespace);
            if let (Some(name), Some(val)) = (it.next(), it.next()) {
                defines.insert(name.trim().trim_start_matches('$').to_string(), val.trim().to_string());
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("#include") {
            let inc = rest.trim().trim_matches('"');
            if !inc.is_empty() {
                if let Ok(inc_text) = std::fs::read_to_string(base_dir.join(inc.replace('\\', "/"))) {
                    toks.extend(tokenize(&inc_text, base_dir, defines, depth + 1));
                }
            }
            continue;
        }
        // Strip // comments (sample paths never contain //).
        let clean = match line.find("//") {
            Some(i) => &line[..i],
            None => line,
        };
        body.push_str(clean);
        body.push('\n');
    }
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '<' {
            let mut j = i + 1;
            let mut name = String::new();
            while j < chars.len() && chars[j] != '>' {
                name.push(chars[j]);
                j += 1;
            }
            toks.push(Tok::Header(name.trim().to_ascii_lowercase()));
            i = j + 1;
            continue;
        }
        // opcode name
        let mut name = String::new();
        while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
            name.push(chars[i]);
            i += 1;
        }
        if name.is_empty() {
            i += 1;
            continue;
        }
        if i < chars.len() && chars[i] == '=' {
            i += 1;
            let value = if i < chars.len() && chars[i] == '"' {
                i += 1;
                let mut v = String::new();
                while i < chars.len() && chars[i] != '"' {
                    v.push(chars[i]);
                    i += 1;
                }
                i += 1;
                v
            } else {
                let mut v = String::new();
                while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '<' {
                    v.push(chars[i]);
                    i += 1;
                }
                v
            };
            toks.push(Tok::Op(subst(&name.to_ascii_lowercase(), defines), subst(&value, defines)));
        }
    }
    toks
}

#[derive(PartialEq, Clone, Copy)]
enum Section {
    Control,
    Global,
    Group,
    Region,
    Other,
}

pub fn parse(path: &Path) -> Result<Parsed, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let mut defines = HashMap::new();
    let toks = tokenize(&text, &dir, &mut defines, 0);

    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "SFZ".into());
    let mut parsed = Parsed {
        name,
        format_label: "SFZ".into(),
        format_detail: "SFZ".into(),
        zones: Vec::new(),
        releases: Vec::new(),
        referenced: 0,
        missing: Vec::new(),
        initial_keyswitch: None,
        choke_pairs: Vec::new(),
    };

    let mut control: Ops = HashMap::new();
    let mut global: Ops = HashMap::new();
    let mut group: Ops = HashMap::new();
    let mut region: Ops = HashMap::new();
    let mut section = Section::Other;
    let mut group_seq = 0usize;
    let mut group_has_default = false;
    let mut sel_tags: HashMap<(usize, u8, u8, u8, u8, i16), u32> = HashMap::new();
    let mut next_tag = 1u32;

    // Emit the pending region with the merged effective opcodes.
    macro_rules! emit {
        () => {
            if section == Section::Region {
                let mut eff: Ops = HashMap::new();
                for m in [&control, &global, &group, &region] {
                    for (k, v) in m.iter() {
                        eff.insert(k.clone(), v.clone());
                    }
                }
                emit_region(&mut parsed, &eff, &dir, group_seq, group_has_default, &mut sel_tags, &mut next_tag);
            }
        };
    }

    for tok in &toks {
        match tok {
            Tok::Header(h) => {
                emit!();
                match h.as_str() {
                    "control" => {
                        section = Section::Control;
                        control = HashMap::new();
                    }
                    "global" | "master" => {
                        section = Section::Global;
                        global = control.clone();
                        group_seq += 1;
                    }
                    "group" => {
                        section = Section::Group;
                        group = global.clone();
                        for (k, v) in control.iter() {
                            group.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                        group_seq += 1;
                        group_has_default = false;
                    }
                    "region" => {
                        section = Section::Region;
                        region = HashMap::new();
                    }
                    _ => {
                        section = Section::Other;
                    }
                }
            }
            Tok::Op(k, v) => match section {
                Section::Control => {
                    control.insert(k.clone(), v.clone());
                }
                Section::Global => {
                    global.insert(k.clone(), v.clone());
                }
                Section::Group => {
                    if k == "sw_default" {
                        group_has_default = true;
                    }
                    group.insert(k.clone(), v.clone());
                }
                Section::Region => {
                    region.insert(k.clone(), v.clone());
                }
                Section::Other => {}
            },
        }
    }
    emit!();

    // Choke pairs: (attacker = off_by, victim = the zone's own group).
    let mut pairs = std::collections::HashSet::new();
    for z in &parsed.zones {
        if z.off_by != 0 && z.choke_group != 0 {
            pairs.insert((z.off_by, z.choke_group));
        }
    }
    parsed.choke_pairs = pairs.into_iter().collect();
    Ok(parsed)
}

fn resolve_sample(dir: &Path, default_path: &str, sample: &str) -> Option<PathBuf> {
    let rel = sample.replace('\\', "/");
    let mut candidates = Vec::new();
    if !default_path.is_empty() {
        candidates.push(dir.join(default_path.replace('\\', "/")).join(&rel));
    }
    candidates.push(dir.join(&rel));
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

fn emit_region(
    parsed: &mut Parsed,
    eff: &Ops,
    dir: &Path,
    group_seq: usize,
    group_has_default: bool,
    sel_tags: &mut HashMap<(usize, u8, u8, u8, u8, i16), u32>,
    next_tag: &mut u32,
) {
    let Some(sample) = eff.get("sample") else { return };
    let sample = sample.clone();
    parsed.referenced += 1;
    if sample.starts_with('*') {
        parsed.missing.push(format!("{sample} (built-in oscillator, unsupported)"));
        return;
    }
    let default_path = eff.get("default_path").cloned().unwrap_or_default();
    let Some(path) = resolve_sample(dir, &default_path, &sample) else {
        parsed.missing.push(sample.clone());
        return;
    };
    let disp_name = sample.rsplit('/').next().unwrap_or(&sample).to_string();

    let key = get_i(eff, "key");
    let mut lokey = get_i(eff, "lokey").unwrap_or(0);
    let mut hikey = get_i(eff, "hikey").unwrap_or(127);
    if let Some(k) = key {
        lokey = k;
        hikey = k;
    }
    let root = get_i(eff, "pitch_keycenter").unwrap_or(key.unwrap_or(60));
    let lovel = get_i(eff, "lovel").unwrap_or(0);
    let hivel = get_i(eff, "hivel").unwrap_or(127);
    let vol_db = get_f(eff, "volume").unwrap_or(0.0);
    let amp = get_f(eff, "amplitude").unwrap_or(100.0);
    let gain = 10f32.powf(vol_db / 20.0) * (amp / 100.0);
    let tune = get_f(eff, "tune").unwrap_or(0.0) + get_f(eff, "transpose").unwrap_or(0.0) * 100.0;

    let trigger = eff.get("trigger").map(|s| s.as_str()).unwrap_or("attack");
    if trigger == "release" {
        parsed.releases.push(PRelease {
            root: root.clamp(0, 127) as u8,
            path,
            gain,
            start: get_i(eff, "offset").unwrap_or(0).max(0) as usize,
            end: get_i(eff, "end").map(|e| (e.max(0) as usize) + 1),
        });
        let _ = disp_name;
        return;
    }

    let mut z = PZone::new(path);
    z.key_lo = lokey.clamp(0, 127) as u8;
    z.key_hi = hikey.clamp(0, 127) as u8;
    z.root = root.clamp(0, 127) as u8;
    z.vel_lo = lovel.clamp(0, 127) as u8;
    z.vel_hi = hivel.clamp(0, 127) as u8;
    z.gain = gain;
    z.tune_cents = tune;
    z.start = get_i(eff, "offset").unwrap_or(0).max(0) as usize;
    z.end = get_i(eff, "end").map(|e| (e.max(0) as usize) + 1);
    z.choke_group = get_i(eff, "group").unwrap_or(0).max(0) as u32;
    z.off_by = get_i(eff, "off_by").unwrap_or(0).max(0) as u32;

    // Keyswitch: sw_last gates the group; a group carrying sw_default is
    // the power-on selection.
    if let Some(sw) = get_i(eff, "sw_last") {
        z.keyswitch = sw.clamp(0, 127) as i16;
        if group_has_default {
            parsed.initial_keyswitch = Some(z.keyswitch);
        }
    }

    // Loop.
    let loop_mode_s = eff.get("loop_mode").map(|s| s.as_str()).unwrap_or("");
    match loop_mode_s {
        "one_shot" => {
            z.one_shot = true;
        }
        "loop_continuous" | "loop_sustain" => {
            let ls = get_i(eff, "loop_start").unwrap_or(0).max(0) as usize;
            let le = get_i(eff, "loop_end").map(|e| (e.max(0) as usize) + 1).unwrap_or(usize::MAX);
            z.loop_mode = LoopMode::Loop { start: ls, end: le, xfade_len: 0 };
            z.loop_xfade_sec = get_f(eff, "loop_crossfade").unwrap_or(0.0).max(0.0);
        }
        _ => {}
    }

    // Selection rules: round-robin first, then random.
    let seq_len = get_i(eff, "seq_length").unwrap_or(1);
    let has_rand = eff.contains_key("lorand") || eff.contains_key("hirand");
    if seq_len > 1 || has_rand {
        let tag_key = (group_seq, z.key_lo, z.key_hi, z.vel_lo, z.vel_hi, z.keyswitch);
        let tag = *sel_tags.entry(tag_key).or_insert_with(|| {
            let t = *next_tag;
            *next_tag += 1;
            t
        });
        z.sel_tag = tag;
        z.sel_mode = if seq_len > 1 { 1 } else { 2 };
    }

    // Per-group amp envelope, only when the file authors one.
    if ["ampeg_attack", "ampeg_decay", "ampeg_sustain", "ampeg_release"].iter().any(|k| eff.contains_key(*k)) {
        z.env = Some(EnvSpec {
            attack_ms: get_f(eff, "ampeg_attack").unwrap_or(0.0).max(0.0) * 1000.0,
            decay_ms: get_f(eff, "ampeg_decay").unwrap_or(0.0).max(0.0) * 1000.0,
            sustain: (get_f(eff, "ampeg_sustain").unwrap_or(100.0) / 100.0).clamp(0.0, 1.0),
            release_ms: get_f(eff, "ampeg_release").map(|r| r.max(0.0) * 1000.0).unwrap_or(30.0),
        });
    }
    parsed.zones.push(z);
}
