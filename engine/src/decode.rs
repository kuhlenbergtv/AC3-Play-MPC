//! Sample decoding for AC3 Play: WAV (via hound, mirroring sampler-core's
//! own decoder) and AIFF/AIFC (hand-written: big-endian PCM int, 'sowt'
//! little-endian, 'fl32'/'fl64' float in AIFC). Everything decodes to
//! sampler-core's `SampleData` (f32 stereo at the file's own rate).

use sampler_core::SampleData;
use std::path::Path;
use std::sync::Arc;

pub fn decode_file(path: &Path) -> Result<SampleData, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "aif" | "aiff" | "aifc" => decode_aiff(path),
        _ => decode_wav(path),
    }
}

/// Header-only facts for browser preflight: (frames, sample_rate).
pub fn file_frames(path: &Path) -> Result<(usize, f32), String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "aif" | "aiff" | "aifc" => aiff_header(path).map(|(frames, rate, _, _, _)| (frames, rate)),
        _ => {
            let r = hound::WavReader::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let spec = r.spec();
            Ok((r.duration() as usize, spec.sample_rate as f32))
        }
    }
}

fn decode_wav(path: &Path) -> Result<SampleData, String> {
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

// ------------------------------------------------------------------ AIFF

fn be_u32(b: &[u8]) -> u32 { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) }
fn be_u16(b: &[u8]) -> u16 { u16::from_be_bytes([b[0], b[1]]) }

/// IEEE 754 80-bit extended float (AIFF sample rate) -> f64.
fn extended_to_f64(b: &[u8]) -> f64 {
    if b.len() < 10 { return 0.0; }
    let sign = if b[0] & 0x80 != 0 { -1.0 } else { 1.0 };
    let exp = (((b[0] & 0x7f) as u32) << 8 | b[1] as u32) as i32 - 16383;
    let mut mant = 0u64;
    for i in 0..8 { mant = (mant << 8) | b[2 + i] as u64; }
    if exp == -16383 && mant == 0 { return 0.0; }
    sign * (mant as f64 / (1u64 << 63) as f64) * 2f64.powi(exp + 1)
}

/// (frames, rate, channels, bits) + compression tag for AIFC.
fn aiff_header(path: &Path) -> Result<(usize, f32, usize, usize, [u8; 4]), String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    aiff_header_mem(&data)
}

fn aiff_header_mem(data: &[u8]) -> Result<(usize, f32, usize, usize, [u8; 4]), String> {
    if data.len() < 12 || (&data[0..4] != b"FORM" && &data[0..4] != b"form") {
        return Err("not an AIFF file".into());
    }
    let form_type = [data[8], data[9], data[10], data[11]];
    let mut pos = 12usize;
    let (mut frames, mut rate, mut ch, mut bits) = (0usize, 0f32, 0usize, 0usize);
    let mut comp = *b"NONE";
    while pos + 8 <= data.len() {
        let id = [data[pos], data[pos + 1], data[pos + 2], data[pos + 3]];
        let size = be_u32(&data[pos + 4..pos + 8]) as usize;
        let body = pos + 8;
        match &id {
            b"COMM" => {
                if body + 18 <= data.len() {
                    ch = be_u16(&data[body..body + 2]) as usize;
                    frames = be_u32(&data[body + 2..body + 6]) as usize;
                    bits = be_u16(&data[body + 6..body + 8]) as usize;
                    rate = extended_to_f64(&data[body + 8..body + 18]) as f32;
                    if form_type == *b"AIFC" && body + 22 <= data.len() {
                        comp = [data[body + 18], data[body + 19], data[body + 20], data[body + 21]];
                    }
                }
            }
            _ => {}
        }
        pos = body + size + (size & 1);
    }
    if ch == 0 || bits == 0 { return Err("AIFF COMM chunk missing".into()); }
    Ok((frames, rate, ch, bits, comp))
}

fn decode_aiff(path: &Path) -> Result<SampleData, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (frames_want, rate, ch, bits, comp) = aiff_header_mem(&data)?;
    // Find SSND.
    let mut pos = 12usize;
    let mut pcm: Option<(usize, usize)> = None; // (offset into file, bytes)
    while pos + 8 <= data.len() {
        let id = [data[pos], data[pos + 1], data[pos + 2], data[pos + 3]];
        let size = be_u32(&data[pos + 4..pos + 8]) as usize;
        let body = pos + 8;
        if &id == b"SSND" && body + 8 <= data.len() {
            let offset = be_u32(&data[body..body + 4]) as usize;
            pcm = Some((body + 8 + offset, size - 8 - offset.min(size - 8)));
            break;
        }
        pos = body + size + (size & 1);
    }
    let (start, avail) = pcm.ok_or("AIFF SSND chunk missing")?;
    let is_float = &comp == b"fl32" || &comp == b"fl64";
    let little = &comp == b"sowt";
    let bytes_per = if is_float { if &comp == b"fl64" { 8 } else { 4 } } else { (bits + 7) / 8 };
    let frame_bytes = bytes_per * ch.max(1);
    let n_frames = (avail / frame_bytes.max(1)).min(frames_want);
    let mut out = Vec::with_capacity(n_frames);
    let read_one = |i: usize, c: usize| -> f32 {
        let o = start + (i * ch.max(1) + c) * bytes_per;
        if o + bytes_per > data.len() { return 0.0; }
        let b = &data[o..o + bytes_per];
        if is_float {
            if bytes_per == 8 {
                let mut a = [0u8; 8];
                if little { a.copy_from_slice(b) } else { for k in 0..8 { a[k] = b[7 - k]; } }
                f64::from_le_bytes(a) as f32
            } else {
                let mut a = [0u8; 4];
                if little { a.copy_from_slice(b) } else { for k in 0..4 { a[k] = b[3 - k]; } }
                f32::from_le_bytes(a)
            }
        } else {
            let mut v: i64 = 0;
            if little {
                for k in 0..bytes_per { v |= (b[k] as i64) << (8 * k); }
                // sign-extend
                let shift = 64 - bits as i64;
                ((v << shift) >> shift) as f32 / (1i64 << (bits - 1)) as f32
            } else {
                for k in 0..bytes_per { v = (v << 8) | b[k] as i64; }
                let shift = 64 - bits as i64;
                ((v << shift) >> shift) as f32 / (1i64 << (bits - 1)) as f32
            }
        }
    };
    for i in 0..n_frames {
        let l = read_one(i, 0);
        let r = if ch >= 2 { read_one(i, 1) } else { l };
        out.push([l, r]);
    }
    Ok(SampleData { sample_rate: rate, frames: Arc::new(out) })
}
