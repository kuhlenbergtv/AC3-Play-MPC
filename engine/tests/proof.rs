//! AC3 Play proof suite: every test drives the plug-in through its
//! actual entry path — Player::new on a data dir, browse via
//! folder_sel/inst_sel + load_btn (or row taps), load, raw MIDI bytes
//! in, render_block out — and measures the audio (frequency by zero
//! crossings, RMS windows) rather than trusting internal state.

use ac3play_engine::Player;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);
const RATE: u32 = 44100;

fn data_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ac3play-proof-{}-{}-{}", std::process::id(), tag, n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Library/TestLab")).unwrap();
    dir
}

fn write_wav(path: &PathBuf, freq: f32, secs: f32, saw: bool) {
    let spec = hound::WavSpec { channels: 2, sample_rate: RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    let n = (RATE as f32 * secs) as usize;
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        let v = if saw {
            let mut s = 0.0f32;
            for h in 1..=24 {
                s += (2.0 * std::f32::consts::PI * freq * h as f32 * t).sin() / h as f32;
            }
            s * 0.35
        } else {
            (2.0 * std::f32::consts::PI * freq * t).sin() * 0.6
        };
        w.write_sample((v * 32767.0) as i16).unwrap();
        w.write_sample((v * 32767.0) as i16).unwrap();
    }
    w.finalize().unwrap();
}

fn lab_file(dir: &PathBuf, name: &str) -> PathBuf {
    dir.join("Library/TestLab").join(name)
}

fn write_sfz(dir: &PathBuf, name: &str, body: &str) {
    std::fs::write(lab_file(dir, name), body).unwrap();
}

/// Player browsed into Library/TestLab.
fn player_in_lab(dir: &PathBuf) -> Player {
    let mut p = Player::new(dir.to_str().unwrap());
    p.set_param_str("folder_sel", "0");
    p.set_param_str("load_btn", "1");
    p
}

/// Load the instrument at scan index `idx` (alphabetical file order in
/// the folder) through the Q-Link path and swap it in with one block.
fn load_idx(p: &mut Player, idx: usize) {
    p.set_param_str("inst_sel", &idx.to_string());
    p.set_param_str("load_btn", "1");
    let mut out = vec![0i16; 512];
    p.render_block(&mut out);
}

fn render(p: &mut Player, secs: f32) -> Vec<[f32; 2]> {
    let frames = (RATE as f32 * secs) as usize;
    let mut audio = Vec::with_capacity(frames);
    let mut done = 0;
    while done < frames {
        let n = 512.min(frames - done);
        let mut out = vec![0i16; n * 2];
        p.render_block(&mut out);
        for i in 0..n {
            audio.push([out[2 * i] as f32 / 32768.0, out[2 * i + 1] as f32 / 32768.0]);
        }
        done += n;
    }
    audio
}

fn on(p: &mut Player, note: u8, vel: u8) {
    p.push_midi(&[0x90, note, vel]);
}
fn off(p: &mut Player, note: u8) {
    p.push_midi(&[0x80, note, 64]);
}

fn rms(audio: &[[f32; 2]], from: f32, to: f32) -> f32 {
    let (a, b) = ((from * RATE as f32) as usize, (to * RATE as f32) as usize);
    let b = b.min(audio.len());
    if a >= b {
        return 0.0;
    }
    let mut s = 0.0f64;
    for f in &audio[a..b] {
        s += (f[0] * f[0]) as f64;
    }
    ((s / (b - a) as f64).sqrt()) as f32
}

fn freq(audio: &[[f32; 2]], from: f32, to: f32) -> f32 {
    let (a, b) = ((from * RATE as f32) as usize, (to * RATE as f32) as usize);
    let b = b.min(audio.len());
    let mut crossings = 0usize;
    for i in a + 1..b {
        if (audio[i - 1][0] < 0.0) != (audio[i][0] < 0.0) {
            crossings += 1;
        }
    }
    crossings as f32 / 2.0 / ((b - a) as f32 / RATE as f32)
}

fn assert_freq(audio: &[[f32; 2]], from: f32, to: f32, expect: f32, tol_pct: f32, what: &str) {
    let f = freq(audio, from, to);
    assert!(
        (f - expect).abs() / expect < tol_pct,
        "{what}: expected ~{expect} Hz, measured {f:.1} Hz"
    );
}

// ------------------------------------------------------------ fixtures

fn layers_dir() -> PathBuf {
    let dir = data_dir("layers");
    write_wav(&lab_file(&dir, "soft.wav"), 261.63, 1.5, false);
    write_wav(&lab_file(&dir, "hard.wav"), 523.25, 1.5, false);
    write_wav(&lab_file(&dir, "hi.wav"), 1046.5, 1.5, false);
    write_sfz(&dir, "Layers.sfz", "\
<region> sample=soft.wav key=60 lovel=0 hivel=64
<region> sample=hard.wav key=60 lovel=65 hivel=127
<region> sample=hi.wav lokey=100 hikey=127 pitch_keycenter=108
");
    dir
}

fn loop_dir() -> PathBuf {
    let dir = data_dir("loop");
    write_wav(&lab_file(&dir, "loop.wav"), 220.0, 0.25, false);
    write_sfz(&dir, "LoopPad.sfz", "\
<region> sample=loop.wav key=60 loop_mode=loop_continuous loop_start=0 loop_end=11024
");
    dir
}

// ------------------------------------------------------------ SFZ proofs

#[test]
fn sfz_velocity_layers_and_key_mapping() {
    let dir = layers_dir();
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    assert_eq!(p.get_param_str("np_name").unwrap(), "Layers");
    // Soft layer at low velocity.
    on(&mut p, 60, 30);
    let a = render(&mut p, 0.6);
    off(&mut p, 60);
    assert_freq(&a, 0.1, 0.5, 261.63, 0.03, "soft layer");
    // Hard layer at high velocity.
    on(&mut p, 60, 120);
    let a = render(&mut p, 0.6);
    off(&mut p, 60);
    assert_freq(&a, 0.1, 0.5, 523.25, 0.03, "hard layer");
    // High zone maps by its own root.
    on(&mut p, 108, 100);
    let a = render(&mut p, 0.6);
    off(&mut p, 108);
    assert_freq(&a, 0.1, 0.5, 1046.5, 0.03, "high zone root");
}

#[test]
fn sfz_loop_sustains_past_sample_end() {
    let dir = loop_dir();
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    on(&mut p, 60, 100);
    let a = render(&mut p, 1.5);
    // The sample is 0.25 s; at 1.2 s a non-looped voice would be silent.
    assert!(rms(&a, 1.2, 1.45) > 0.05, "loop must still sound at 1.2 s, rms {}", rms(&a, 1.2, 1.45));
    off(&mut p, 60);
}

#[test]
fn sfz_release_trigger_plays_on_note_off() {
    let dir = data_dir("release");
    write_wav(&lab_file(&dir, "main.wav"), 261.63, 1.0, false);
    write_wav(&lab_file(&dir, "rel.wav"), 880.0, 0.8, false);
    write_sfz(&dir, "Release.sfz", "\
<region> sample=main.wav key=60
<region> sample=rel.wav key=60 trigger=release
");
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    on(&mut p, 60, 100);
    let _ = render(&mut p, 0.15);
    off(&mut p, 60);
    let a = render(&mut p, 0.7);
    assert_freq(&a, 0.05, 0.5, 880.0, 0.03, "release sample");
}

#[test]
fn sfz_round_robin_alternates() {
    let dir = data_dir("rr");
    write_wav(&lab_file(&dir, "rr1.wav"), 330.0, 0.6, false);
    write_wav(&lab_file(&dir, "rr2.wav"), 392.0, 0.6, false);
    write_sfz(&dir, "RR.sfz", "\
<region> sample=rr1.wav key=60 seq_length=2 seq_position=1
<region> sample=rr2.wav key=60 seq_length=2 seq_position=2
");
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    let expect = [330.0, 392.0, 330.0, 392.0];
    for (i, e) in expect.iter().enumerate() {
        on(&mut p, 60, 100);
        let a = render(&mut p, 0.3);
        off(&mut p, 60);
        let _ = render(&mut p, 0.1);
        assert_freq(&a, 0.05, 0.25, *e, 0.03, &format!("round-robin hit {}", i + 1));
    }
}

#[test]
fn sfz_keyswitch_selects_groups() {
    let dir = data_dir("ks");
    write_wav(&lab_file(&dir, "a.wav"), 440.0, 1.0, false);
    write_wav(&lab_file(&dir, "b.wav"), 550.0, 1.0, false);
    write_sfz(&dir, "KS.sfz", "\
<group> sw_last=24 sw_default=24
<region> sample=a.wav lokey=0 hikey=127 pitch_keycenter=60
<group> sw_last=25
<region> sample=b.wav lokey=0 hikey=127 pitch_keycenter=60
");
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    // Default group (sw_default) plays first.
    on(&mut p, 60, 100);
    let a = render(&mut p, 0.4);
    off(&mut p, 60);
    assert_freq(&a, 0.05, 0.35, 440.0, 0.03, "default keyswitch group");
    // Let the note-off release tail die before judging the KS press.
    let _ = render(&mut p, 0.2);
    // The keyswitch note itself is silent.
    on(&mut p, 25, 100);
    let a = render(&mut p, 0.2);
    off(&mut p, 25);
    assert!(rms(&a, 0.02, 0.2) < 0.005, "keyswitch note must not sound, rms {}", rms(&a, 0.02, 0.2));
    on(&mut p, 60, 100);
    let a = render(&mut p, 0.4);
    off(&mut p, 60);
    assert_freq(&a, 0.05, 0.35, 550.0, 0.03, "switched group");
}

#[test]
fn sfz_choke_group_silences_open_hat() {
    let dir = data_dir("choke");
    write_wav(&lab_file(&dir, "open.wav"), 300.0, 2.0, false);
    write_wav(&lab_file(&dir, "closed.wav"), 900.0, 0.15, false);
    write_sfz(&dir, "Choke.sfz", "\
<group> group=1 off_by=1
<region> sample=open.wav key=46
<region> sample=closed.wav key=42
");
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    on(&mut p, 46, 100);
    let a = render(&mut p, 0.3);
    assert!(rms(&a, 0.1, 0.3) > 0.05, "open hat sounds");
    on(&mut p, 42, 100); // closed hat chokes the open one
    let a = render(&mut p, 0.6);
    assert!(rms(&a, 0.35, 0.6) < 0.01, "open hat must be choked, rms {}", rms(&a, 0.35, 0.6));
    off(&mut p, 42);
    off(&mut p, 46);
}

// ------------------------------------------------------------ DS proof

#[test]
fn ds_ranges_and_group_envelope() {
    let dir = data_dir("ds");
    write_wav(&lab_file(&dir, "lo.wav"), 261.63, 1.5, false);
    write_wav(&lab_file(&dir, "hi.wav"), 440.0, 1.5, false);
    std::fs::write(lab_file(&dir, "TestPad.dspreset"), "\
<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<DecentSampler minVersion=\"1.0.0\">
  <groups attack=\"0.25\" decay=\"0.0\" sustain=\"1.0\" release=\"0.05\">
    <group name=\"Test\">
      <sample path=\"lo.wav\" loNote=\"0\" hiNote=\"63\" rootNote=\"60\"/>
      <sample path=\"hi.wav\" loNote=\"64\" hiNote=\"127\" rootNote=\"72\"/>
    </group>
  </groups>
</DecentSampler>
").unwrap();
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    assert_eq!(p.get_param_str("np_name").unwrap(), "TestPad");
    on(&mut p, 60, 100);
    let a = render(&mut p, 0.8);
    off(&mut p, 60);
    // Group envelope attack is 0.25 s: early energy well below later.
    assert!(rms(&a, 0.0, 0.03) < rms(&a, 0.35, 0.6) * 0.45, "DS group attack must shape the note");
    assert_freq(&a, 0.35, 0.7, 261.63, 0.03, "DS low range");
    on(&mut p, 72, 100);
    let a = render(&mut p, 0.8);
    off(&mut p, 72);
    assert_freq(&a, 0.35, 0.7, 440.0, 0.03, "DS high range");
}

// ------------------------------------------------------------ honesty proofs

#[test]
fn missing_samples_are_counted_and_reported() {
    let dir = data_dir("broken");
    write_wav(&lab_file(&dir, "present.wav"), 261.63, 1.0, false);
    write_sfz(&dir, "Broken.sfz", "\
<region> sample=present.wav key=60
<region> sample=absent.wav key=62
");
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    let footer = p.get_param_str("footer_text").unwrap();
    assert!(footer.contains("SAMPLES FOUND 1 / 2"), "footer: {footer}");
    assert!(p.get_param_str("np_fmt").unwrap().contains("1 SAMPLES MISSING"));
    assert!(p.get_param_str("info_l4").unwrap().contains("absent.wav"));
    // The present zone still plays.
    on(&mut p, 60, 100);
    let a = render(&mut p, 0.5);
    off(&mut p, 60);
    assert_freq(&a, 0.05, 0.4, 261.63, 0.03, "present zone");
}

#[test]
fn over_cap_load_is_refused_and_previous_instrument_survives() {
    let dir = layers_dir();
    write_wav(&lab_file(&dir, "big.wav"), 110.0, 1.0, false);
    write_sfz(&dir, "Big.sfz", "<region> sample=big.wav key=60\n");
    let mut p = player_in_lab(&dir);
    // Alphabetical: Big.sfz (0), Layers.sfz (1).
    load_idx(&mut p, 1);
    assert_eq!(p.get_param_str("np_name").unwrap(), "Layers");
    p.set_ram_cap(50_000); // the Big instrument decodes to ~353 KB
    load_idx(&mut p, 0);
    assert_eq!(p.get_param_str("status_text").unwrap(), "REFUSED");
    assert!(p.get_param_str("info_l4").unwrap().contains("REFUSED"), "info: {}", p.get_param_str("info_l4").unwrap());
    assert_eq!(p.get_param_str("np_name").unwrap(), "Layers");
    on(&mut p, 60, 30);
    let a = render(&mut p, 0.5);
    off(&mut p, 60);
    assert_freq(&a, 0.05, 0.4, 261.63, 0.03, "previous instrument still plays");
}

#[test]
fn last_loaded_instrument_is_restored_on_reopen() {
    let dir = layers_dir();
    {
        let mut p = player_in_lab(&dir);
        load_idx(&mut p, 0);
        assert_eq!(p.get_param_str("np_name").unwrap(), "Layers");
    }
    let mut p = Player::new(dir.to_str().unwrap());
    let mut out = vec![0i16; 512];
    p.render_block(&mut out);
    assert_eq!(p.get_param_str("np_name").unwrap(), "Layers");
    on(&mut p, 60, 120);
    let a = render(&mut p, 0.5);
    off(&mut p, 60);
    assert_freq(&a, 0.05, 0.4, 523.25, 0.03, "restored instrument plays");
}

// ------------------------------------------------------------ the ten knobs

fn saw_player() -> (PathBuf, Player) {
    let dir = data_dir("saw");
    write_wav(&lab_file(&dir, "saw.wav"), 110.0, 6.0, true);
    write_sfz(&dir, "Saw.sfz", "<region> sample=saw.wav key=60\n");
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    (dir, p)
}

#[test]
fn knob_volume_and_pan() {
    let dir = loop_dir();
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    on(&mut p, 60, 100);
    p.set_param_str("volume", "100");
    let a = render(&mut p, 0.5);
    let loud = rms(&a, 0.1, 0.5);
    p.set_param_str("volume", "25");
    let a = render(&mut p, 0.5);
    let quiet = rms(&a, 0.1, 0.5);
    let ratio = loud / quiet.max(1e-6);
    assert!((10.0..=24.0).contains(&ratio), "volume law ratio {ratio} (expect ~16)");
    // Pan hard left: right channel silent.
    p.set_param_str("volume", "71");
    p.set_param_str("pan", "-50");
    let a = render(&mut p, 0.5);
    let (mut l, mut r) = (0.0f64, 0.0f64);
    for f in &a {
        l += (f[0] * f[0]) as f64;
        r += (f[1] * f[1]) as f64;
    }
    assert!(r.sqrt() < l.sqrt() * 0.02, "hard-left pan leaks right: L {} R {}", l.sqrt(), r.sqrt());
    off(&mut p, 60);
    let _ = dir;
}

#[test]
fn knob_transpose_and_tune() {
    let dir = layers_dir();
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    p.set_param_str("transpose", "12");
    on(&mut p, 60, 30);
    let a = render(&mut p, 0.6);
    off(&mut p, 60);
    assert_freq(&a, 0.1, 0.5, 523.25, 0.03, "transpose +12 doubles");
    p.set_param_str("transpose", "0");
    p.set_param_str("tune", "100");
    on(&mut p, 60, 30);
    let a = render(&mut p, 0.6);
    off(&mut p, 60);
    assert_freq(&a, 0.1, 0.5, 261.63 * 1.0595, 0.015, "tune +100 cents");
    let _ = dir;
}

#[test]
fn knob_cutoff_and_reso() {
    let (_dir, mut p) = saw_player();
    let hf = |a: &[[f32; 2]]| -> f32 {
        // High-frequency energy proxy: RMS of the first difference.
        let mut s = 0.0f64;
        for i in 1..a.len() {
            let d = a[i][0] - a[i - 1][0];
            s += (d * d) as f64;
        }
        (s / a.len() as f64).sqrt() as f32
    };
    on(&mut p, 60, 100);
    let a = render(&mut p, 0.8);
    let open = hf(&a[..]);
    p.set_param_str("cutoff", "10"); // ~168 Hz: harmonics stripped
    let a = render(&mut p, 0.8);
    let closed = hf(&a[..]);
    assert!(closed < open * 0.35, "cutoff must strip harmonics: open {open} closed {closed}");
    // Resonance bump at fc ~= 330 Hz (the saw's 3rd harmonic).
    p.set_param_str("cutoff", "23");
    p.set_param_str("reso", "0");
    let a = render(&mut p, 0.8);
    let flat = rms(&a, 0.2, 0.8);
    p.set_param_str("reso", "100");
    let a = render(&mut p, 0.8);
    let bumped = rms(&a, 0.2, 0.8);
    assert!(bumped > flat * 1.25, "resonance must bump the band: flat {flat} reso {bumped}");
    off(&mut p, 60);
}

#[test]
fn knob_attack_decay_sustain_release() {
    let dir = loop_dir();
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    // Attack: 100 -> ~4 s ramp; the first 40 ms are nearly silent.
    p.set_param_str("attack", "100");
    on(&mut p, 60, 100);
    let a = render(&mut p, 0.3);
    assert!(rms(&a, 0.0, 0.04) < 0.02, "slow attack must start quiet, rms {}", rms(&a, 0.0, 0.04));
    off(&mut p, 60);
    let _ = render(&mut p, 0.2);
    // Decay to zero sustain: the held note dies away.
    p.set_param_str("attack", "2");
    p.set_param_str("decay", "55");
    p.set_param_str("sustain", "0");
    on(&mut p, 60, 100);
    let a = render(&mut p, 1.2);
    assert!(rms(&a, 0.05, 0.2) > 0.05, "note starts");
    assert!(rms(&a, 0.9, 1.2) < 0.01, "decay to sustain 0 must silence the held note, rms {}", rms(&a, 0.9, 1.2));
    off(&mut p, 60);
    // Sustain full: the held note persists; release then governs the tail.
    p.set_param_str("decay", "25");
    p.set_param_str("sustain", "100");
    p.set_param_str("release", "0"); // ~10 ms
    on(&mut p, 60, 100);
    let a = render(&mut p, 0.5);
    assert!(rms(&a, 0.3, 0.5) > 0.05, "sustain 100 holds");
    off(&mut p, 60);
    let a = render(&mut p, 0.4);
    assert!(rms(&a, 0.15, 0.4) < 0.01, "short release must end the note");
    p.set_param_str("release", "90"); // ~4 s
    on(&mut p, 60, 100);
    let _ = render(&mut p, 0.3);
    off(&mut p, 60);
    let a = render(&mut p, 0.5);
    assert!(rms(&a, 0.3, 0.5) > 0.02, "long release must still be tailing at 0.3 s, rms {}", rms(&a, 0.3, 0.5));
    let _ = dir;
}

#[test]
fn velocity_curve_and_polyphony_cap() {
    let dir = layers_dir();
    let mut p = player_in_lab(&dir);
    load_idx(&mut p, 0);
    // Soft curve lifts velocity 64 (~0.50) to ~90: the hard layer speaks.
    p.set_param_str("vel_curve", "0");
    on(&mut p, 60, 64);
    let a = render(&mut p, 0.5);
    off(&mut p, 60);
    assert_freq(&a, 0.05, 0.4, 523.25, 0.03, "soft curve reaches hard layer");
    // Polyphony cap 8: twelve held notes never exceed it.
    let dir2 = loop_dir();
    let mut p2 = player_in_lab(&dir2);
    load_idx(&mut p2, 0);
    p2.set_param_str("polyphony", "0");
    for n in 0..12u8 {
        on(&mut p2, 48 + n, 100);
    }
    let _ = render(&mut p2, 0.3);
    assert!(p2.voices_active() <= 8, "voice cap 8, got {}", p2.voices_active());
    let _ = dir;
}
