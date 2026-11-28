//! A Hugging Face Whisper fine-tune (safetensors) turned into a whisper.cpp model (ggml, f16) on
//! this computer. Some of the best models for Indian users, like Oriserve's Whisper Hindi2Hinglish
//! (Hindi speech written in Roman letters), are only published in the Hugging Face format, and Flo
//! only downloads from the official repos. The conversion is what whisper.cpp's
//! `convert-h5-to-ggml.py` does, without Python: hyper-parameters, mel filters and vocabulary come
//! from an official ggml file of the same base model (only its first ~0.6 MB is needed), and every
//! tensor is renamed and written as f16 (f32 for biases, norms and positional embeddings).
use anyhow::{anyhow, bail, Context, Result};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

const GGML_MAGIC: u32 = 0x6767_6d6c;

/// Hyper-parameters in a ggml Whisper header, in file order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hparams {
    pub n_vocab: i32,
    pub n_audio_ctx: i32,
    pub n_audio_state: i32,
    pub n_audio_head: i32,
    pub n_audio_layer: i32,
    pub n_text_ctx: i32,
    pub n_text_state: i32,
    pub n_text_head: i32,
    pub n_text_layer: i32,
    pub n_mels: i32,
    pub ftype: i32,
}

impl Hparams {
    /// Tensors a model with these dimensions has (15 per encoder block + 7, 24 per decoder block + 4).
    pub fn tensor_count(&self) -> usize {
        15 * self.n_audio_layer as usize + 7 + 24 * self.n_text_layer as usize + 4
    }
}

fn i32_at(b: &[u8], off: usize) -> Result<i32> {
    b.get(off..off + 4).map(|s| i32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or_else(|| anyhow!("template header cut short"))
}

/// Where the header of a ggml file (magic, hparams, mel filters, vocabulary) ends, and its eleven
/// hyper-parameters in file order. `bytes` needs only the start of the file.
fn header_span(bytes: &[u8]) -> Result<(usize, [i32; 11])> {
    if i32_at(bytes, 0)? as u32 != GGML_MAGIC {
        bail!("not a whisper.cpp model");
    }
    let mut v = [0i32; 11];
    for (k, x) in v.iter_mut().enumerate() {
        *x = i32_at(bytes, 4 + 4 * k)?;
    }
    let mut off = 48;
    let (n_mel, n_fft) = (i32_at(bytes, off)?, i32_at(bytes, off + 4)?);
    off += 8 + 4 * (n_mel.max(0) as usize) * (n_fft.max(0) as usize);
    let n_words = i32_at(bytes, off)?;
    off += 4;
    for _ in 0..n_words {
        off += 4 + i32_at(bytes, off)?.max(0) as usize;
    }
    if off > bytes.len() {
        bail!("template header cut short");
    }
    Ok((off, v))
}

/// The header of an official ggml file (magic, hparams, mel filters, vocabulary), with its file
/// type set to f16 for the converted model. `bytes` needs only the start of the file.
pub fn template_header(bytes: &[u8]) -> Result<(Vec<u8>, Hparams)> {
    let (off, v) = header_span(bytes)?;
    let mut header = bytes[..off].to_vec();
    header[44..48].copy_from_slice(&1i32.to_le_bytes()); // ftype: f16
    let hp = Hparams { n_vocab: v[0], n_audio_ctx: v[1], n_audio_state: v[2], n_audio_head: v[3], n_audio_layer: v[4], n_text_ctx: v[5], n_text_state: v[6], n_text_head: v[7], n_text_layer: v[8], n_mels: v[9], ftype: 1 };
    Ok((header, hp))
}

/// The fine-tune's config.json must describe the same network as the template.
pub fn check_config(config_json: &str, hp: &Hparams) -> Result<()> {
    let c: serde_json::Value = serde_json::from_str(config_json)?;
    let g = |k: &str| c[k].as_i64().unwrap_or(-1) as i32;
    let ok = g("vocab_size") == hp.n_vocab
        && g("max_source_positions") == hp.n_audio_ctx
        && g("d_model") == hp.n_audio_state
        && g("encoder_attention_heads") == hp.n_audio_head
        && g("encoder_layers") == hp.n_audio_layer
        && g("max_target_positions") == hp.n_text_ctx
        && g("decoder_attention_heads") == hp.n_text_head
        && g("decoder_layers") == hp.n_text_layer
        && g("num_mel_bins") == hp.n_mels;
    if !ok {
        bail!("the downloaded model isn't the Whisper size Flo expected");
    }
    Ok(())
}

/// Hugging Face tensor name → whisper.cpp (OpenAI) name; None for tensors whisper.cpp doesn't
/// keep (`proj_out.weight`, tied to the token embedding).
pub fn ggml_name(hf: &str) -> Option<String> {
    let fixed = match hf {
        "model.encoder.embed_positions.weight" => Some("encoder.positional_embedding"),
        "model.decoder.embed_positions.weight" => Some("decoder.positional_embedding"),
        "model.decoder.embed_tokens.weight" => Some("decoder.token_embedding.weight"),
        "model.encoder.layer_norm.weight" => Some("encoder.ln_post.weight"),
        "model.encoder.layer_norm.bias" => Some("encoder.ln_post.bias"),
        "model.decoder.layer_norm.weight" => Some("decoder.ln.weight"),
        "model.decoder.layer_norm.bias" => Some("decoder.ln.bias"),
        _ => None,
    };
    if let Some(f) = fixed {
        return Some(f.into());
    }
    let rest = hf.strip_prefix("model.")?;
    let (side, rest) = rest.split_once('.')?;
    if side != "encoder" && side != "decoder" {
        return None;
    }
    if let Some(conv) = rest.strip_prefix("conv") {
        return Some(format!("{side}.conv{conv}"));
    }
    let rest = rest.strip_prefix("layers.")?;
    let (i, part) = rest.split_once('.')?;
    i.parse::<u32>().ok()?;
    const MAP: &[(&str, &str)] = &[
        ("encoder_attn_layer_norm", "cross_attn_ln"),
        ("self_attn_layer_norm", "attn_ln"),
        ("final_layer_norm", "mlp_ln"),
        ("encoder_attn.q_proj", "cross_attn.query"),
        ("encoder_attn.k_proj", "cross_attn.key"),
        ("encoder_attn.v_proj", "cross_attn.value"),
        ("encoder_attn.out_proj", "cross_attn.out"),
        ("self_attn.q_proj", "attn.query"),
        ("self_attn.k_proj", "attn.key"),
        ("self_attn.v_proj", "attn.value"),
        ("self_attn.out_proj", "attn.out"),
        ("fc1", "mlp.0"),
        ("fc2", "mlp.2"),
    ];
    for (a, b) in MAP {
        if let Some(suffix) = part.strip_prefix(a).filter(|s| s.starts_with('.')) {
            return Some(format!("{side}.blocks.{i}.{b}{suffix}"));
        }
    }
    None
}

/// whisper.cpp keeps 1-D tensors, the conv biases and the positional embeddings in f32.
pub fn keeps_f32(name: &str, n_dims: usize) -> bool {
    n_dims < 2 || matches!(name, "encoder.conv1.bias" | "encoder.conv2.bias" | "encoder.positional_embedding" | "decoder.positional_embedding")
}

/// ggml dimensions for a tensor of Hugging Face `shape` (innermost first; conv biases are [1, n]).
pub fn ggml_dims(name: &str, shape: &[usize]) -> Vec<usize> {
    if name.ends_with("conv1.bias") || name.ends_with("conv2.bias") {
        return vec![1, shape.iter().product()];
    }
    shape.iter().rev().copied().collect()
}

/// IEEE half from single, round to nearest even (what numpy's astype(float16) does).
pub fn f32_to_f16(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xff) as i32;
    let man = b & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = man | 0x80_0000;
        let shift = (14 - e) as u32;
        let half = 1u32 << (shift - 1);
        let rest = m & ((1u32 << shift) - 1);
        let mut h = m >> shift;
        if rest > half || (rest == half && (h & 1) == 1) {
            h += 1;
        }
        return sign | h as u16;
    }
    let mut h = ((e as u32) << 10) | (man >> 13);
    let rest = man & 0x1fff;
    if rest > 0x1000 || (rest == 0x1000 && (h & 1) == 1) {
        h += 1; // may carry into the exponent, which is still the right rounding
    }
    sign | h as u16
}

fn to_f32(dtype: &str, raw: &[u8]) -> Result<Vec<f32>> {
    Ok(match dtype {
        "F32" => raw.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect(),
        "BF16" => raw.chunks_exact(2).map(|c| f32::from_bits((u16::from_le_bytes([c[0], c[1]]) as u32) << 16)).collect(),
        "F16" => raw.chunks_exact(2).map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]]))).collect(),
        d => bail!("unsupported tensor type {d}"),
    })
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let man = (h & 0x3ff) as u32;
    let bits = match exp {
        0 if man == 0 => sign,
        0 => {
            // subnormal: normalize
            let mut e = 127 - 15 + 1;
            let mut m = man;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3ff) << 13)
        }
        0x1f => sign | 0x7f80_0000 | (man << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (man << 13),
    };
    f32::from_bits(bits)
}

/// Convert `safetensors` into a ggml model at `out` with `header` (from `template_header`).
/// Writes to `<out>.tmp` and renames, so `out` only ever exists complete. Returns the tensor count.
pub fn convert(safetensors: &Path, header: &[u8], hp: &Hparams, out: &Path) -> Result<usize> {
    let mut f = std::fs::File::open(safetensors).context("open safetensors")?;
    let mut n8 = [0u8; 8];
    f.read_exact(&mut n8)?;
    let n = u64::from_le_bytes(n8) as usize;
    if n > 64 << 20 {
        bail!("safetensors header too large");
    }
    let mut hb = vec![0u8; n];
    f.read_exact(&mut hb)?;
    let meta: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&hb)?;
    let base = 8 + n as u64;
    let tmp = out.with_extension("bin.tmp");
    let mut w = BufWriter::with_capacity(8 << 20, std::fs::File::create(&tmp)?);
    w.write_all(header)?;
    let mut written = std::collections::HashSet::new();
    let mut entries: Vec<(&String, &serde_json::Value)> = meta.iter().filter(|(k, _)| k.as_str() != "__metadata__").collect();
    entries.sort_by_key(|(_, v)| v["data_offsets"][0].as_u64().unwrap_or(0));
    for (hf, v) in entries {
        let Some(name) = ggml_name(hf) else {
            if hf == "proj_out.weight" {
                continue;
            }
            bail!("unexpected tensor {hf}");
        };
        let shape: Vec<usize> = v["shape"].as_array().ok_or_else(|| anyhow!("no shape for {hf}"))?.iter().filter_map(|d| d.as_u64().map(|d| d as usize)).collect();
        let (a, b) = (v["data_offsets"][0].as_u64().unwrap_or(0), v["data_offsets"][1].as_u64().unwrap_or(0));
        let mut raw = vec![0u8; (b - a) as usize];
        f.seek(SeekFrom::Start(base + a))?;
        f.read_exact(&mut raw)?;
        let vals = to_f32(v["dtype"].as_str().unwrap_or(""), &raw)?;
        drop(raw);
        let count: usize = shape.iter().product();
        if vals.len() != count {
            bail!("tensor {hf} has the wrong size");
        }
        let dims = ggml_dims(&name, &shape);
        let f32_out = keeps_f32(&name, shape.len());
        w.write_all(&(dims.len() as i32).to_le_bytes())?;
        w.write_all(&(name.len() as i32).to_le_bytes())?;
        w.write_all(&(if f32_out { 0i32 } else { 1 }).to_le_bytes())?;
        for d in &dims {
            w.write_all(&(*d as i32).to_le_bytes())?;
        }
        w.write_all(name.as_bytes())?;
        let mut buf = Vec::with_capacity(vals.len() * if f32_out { 4 } else { 2 });
        for x in vals {
            if f32_out {
                buf.extend_from_slice(&x.to_le_bytes());
            } else {
                buf.extend_from_slice(&f32_to_f16(x).to_le_bytes());
            }
        }
        w.write_all(&buf)?;
        written.insert(name);
    }
    w.flush()?;
    drop(w);
    if written.len() != hp.tensor_count() {
        let _ = std::fs::remove_file(&tmp);
        bail!("converted {} tensors, expected {}", written.len(), hp.tensor_count());
    }
    std::fs::rename(&tmp, out)?;
    Ok(written.len())
}

// ── A compact copy of a full-precision model (ggml Q5_0) ────────────────────
//
// whisper.cpp's `quantize` tool, without the tool: every 2-D weight matrix of an f16 model is
// rewritten in 5-bit blocks; biases, norms, conv kernels and positional embeddings stay as they
// are. Measured on an M4 Pro with Large v3 Turbo: the same decode time and word error rate as
// f16, 0.8 GB of memory instead of 1.7 GB, and a cold load of 0.4 s instead of 2-6 s.

/// ggml's file type for a model that is mostly Q5_0 (quantization version 2), and its tensor types.
pub const FTYPE_Q5_0: i32 = 2008;
const TYPE_F32: i32 = 0;
const TYPE_F16: i32 = 1;
const TYPE_Q5_0: i32 = 6;

/// The file type in a ggml header (1 = f16, 2000 and up = quantized), from the start of the file.
pub fn file_type(model: &Path) -> Option<i32> {
    let mut head = [0u8; 48];
    std::fs::File::open(model).ok()?.read_exact(&mut head).ok()?;
    (i32_at(&head, 0).ok()? as u32 == GGML_MAGIC).then(|| i32_at(&head, 44).ok()).flatten()
}

/// 32 weights as one ggml Q5_0 block (22 bytes): the scale as f16, the 32 high bits, then the low
/// nibbles of weight j and weight j + 16 in byte j. Bit for bit what ggml's
/// `quantize_row_q5_0_ref` writes.
pub fn q5_0_block(x: &[f32]) -> [u8; 22] {
    let mut out = [0u8; 22];
    // the weight furthest from zero, sign kept: it lands on level 0
    let mut max = 0.0f32;
    for v in x.iter().take(32) {
        if v.abs() > max.abs() {
            max = *v;
        }
    }
    let d = max / -16.0;
    let id = if d != 0.0 { 1.0 / d } else { 0.0 };
    out[..2].copy_from_slice(&f32_to_f16(d).to_le_bytes());
    let level = |v: f32| ((v * id + 16.5) as i8).clamp(0, 31) as u8;
    let mut qh = 0u32;
    for j in 0..16 {
        let (a, b) = (level(x.get(j).copied().unwrap_or(0.0)), level(x.get(j + 16).copied().unwrap_or(0.0)));
        out[6 + j] = (a & 0x0f) | ((b & 0x0f) << 4);
        qh |= u32::from(a >> 4) << j;
        qh |= u32::from(b >> 4) << (j + 16);
    }
    out[2..6].copy_from_slice(&qh.to_le_bytes());
    out
}

/// Does whisper.cpp's quantizer rewrite this tensor? 2-D weight matrices only (the conv biases
/// and positional embeddings are 2-D in the file and stay as they are).
pub fn quantized(name: &str, n_dims: usize) -> bool {
    n_dims == 2 && !keeps_f32(name, n_dims)
}

/// Write a Q5_0 copy of the f16 (or f32) ggml model `src` at `out`: `<out>.tmp` first, renamed
/// when complete. Returns the number of tensors rewritten in 5-bit blocks.
pub fn quantize_q5_0(src: &Path, out: &Path) -> Result<usize> {
    let mut name = out.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let tmp = out.with_file_name(name);
    let r = quantize_into(src, &tmp);
    match r {
        Ok(n) => {
            std::fs::rename(&tmp, out)?;
            Ok(n)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn quantize_into(src: &Path, tmp: &Path) -> Result<usize> {
    let mut f = std::io::BufReader::with_capacity(8 << 20, std::fs::File::open(src).context("open model")?);
    // the header is under 1 MB for every Whisper size; read what there is of the first 4 MB
    let mut head = vec![];
    f.by_ref().take(4 << 20).read_to_end(&mut head)?;
    let (hlen, v) = header_span(&head)?;
    if v[10] != TYPE_F16 && v[10] != TYPE_F32 {
        bail!("the model is already compact");
    }
    let hp = Hparams { n_vocab: v[0], n_audio_ctx: v[1], n_audio_state: v[2], n_audio_head: v[3], n_audio_layer: v[4], n_text_ctx: v[5], n_text_state: v[6], n_text_head: v[7], n_text_layer: v[8], n_mels: v[9], ftype: v[10] };
    f.seek(SeekFrom::Start(hlen as u64))?;
    let mut w = BufWriter::with_capacity(8 << 20, std::fs::File::create(tmp)?);
    w.write_all(&head[..44])?;
    w.write_all(&FTYPE_Q5_0.to_le_bytes())?;
    w.write_all(&head[48..hlen])?;
    drop(head);
    let (mut tensors, mut rewritten) = (0usize, 0usize);
    loop {
        let mut h = [0u8; 12];
        match f.read_exact(&mut h[..4]) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        }
        f.read_exact(&mut h[4..])?;
        let (n_dims, name_len, ttype) = (i32_at(&h, 0)?, i32_at(&h, 4)?, i32_at(&h, 8)?);
        if !(1..=4).contains(&n_dims) || !(1..=256).contains(&name_len) {
            bail!("the model file is damaged");
        }
        let mut dims = vec![0u8; 4 * n_dims as usize];
        f.read_exact(&mut dims)?;
        let mut count = 1usize;
        for k in 0..n_dims as usize {
            count = count.checked_mul(i32_at(&dims, 4 * k)?.max(0) as usize).ok_or_else(|| anyhow!("the model file is damaged"))?;
        }
        let mut name = vec![0u8; name_len as usize];
        f.read_exact(&mut name)?;
        let name_s = String::from_utf8_lossy(&name).to_string();
        let width = match ttype {
            TYPE_F32 => 4,
            TYPE_F16 => 2,
            t => bail!("unsupported tensor type {t}"),
        };
        if count > 1 << 30 {
            bail!("the model file is damaged");
        }
        let mut raw = vec![0u8; count * width];
        f.read_exact(&mut raw).context("the model file is cut short")?;
        let pack = quantized(&name_s, n_dims as usize) && count % 32 == 0;
        w.write_all(&h[..8])?;
        w.write_all(&(if pack { TYPE_Q5_0 } else { ttype }).to_le_bytes())?;
        w.write_all(&dims)?;
        w.write_all(&name)?;
        if pack {
            let vals = to_f32(if ttype == TYPE_F16 { "F16" } else { "F32" }, &raw)?;
            drop(raw);
            let mut buf = Vec::with_capacity(count / 32 * 22);
            for block in vals.chunks_exact(32) {
                buf.extend_from_slice(&q5_0_block(block));
            }
            w.write_all(&buf)?;
            rewritten += 1;
        } else {
            w.write_all(&raw)?;
        }
        tensors += 1;
    }
    w.flush()?;
    w.get_ref().sync_all()?;
    drop(w);
    if tensors != hp.tensor_count() {
        bail!("read {tensors} tensors, expected {}", hp.tensor_count());
    }
    Ok(rewritten)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_map_like_whisper_cpps_converter() {
        assert_eq!(ggml_name("model.encoder.layers.3.self_attn.k_proj.weight").unwrap(), "encoder.blocks.3.attn.key.weight");
        assert_eq!(ggml_name("model.decoder.layers.0.encoder_attn.q_proj.bias").unwrap(), "decoder.blocks.0.cross_attn.query.bias");
        assert_eq!(ggml_name("model.decoder.layers.1.encoder_attn_layer_norm.weight").unwrap(), "decoder.blocks.1.cross_attn_ln.weight");
        assert_eq!(ggml_name("model.decoder.layers.1.self_attn_layer_norm.bias").unwrap(), "decoder.blocks.1.attn_ln.bias");
        assert_eq!(ggml_name("model.encoder.layers.31.fc2.weight").unwrap(), "encoder.blocks.31.mlp.2.weight");
        assert_eq!(ggml_name("model.encoder.layers.31.final_layer_norm.bias").unwrap(), "encoder.blocks.31.mlp_ln.bias");
        assert_eq!(ggml_name("model.encoder.conv2.bias").unwrap(), "encoder.conv2.bias");
        assert_eq!(ggml_name("model.encoder.embed_positions.weight").unwrap(), "encoder.positional_embedding");
        assert_eq!(ggml_name("model.decoder.embed_tokens.weight").unwrap(), "decoder.token_embedding.weight");
        assert_eq!(ggml_name("proj_out.weight"), None);
        assert_eq!(ggml_name("model.encoder.layers.x.fc1.weight"), None);
    }

    #[test]
    fn layout_follows_whisper_cpp() {
        assert_eq!(ggml_dims("encoder.conv1.bias", &[1280]), vec![1, 1280]);
        assert_eq!(ggml_dims("encoder.conv1.weight", &[1280, 128, 3]), vec![3, 128, 1280]);
        assert_eq!(ggml_dims("encoder.positional_embedding", &[1500, 1280]), vec![1280, 1500]);
        assert!(keeps_f32("encoder.positional_embedding", 2) && keeps_f32("encoder.conv1.bias", 1) && keeps_f32("decoder.ln.weight", 1));
        assert!(!keeps_f32("decoder.token_embedding.weight", 2) && !keeps_f32("encoder.conv1.weight", 3));
        let hp = Hparams { n_vocab: 51866, n_audio_ctx: 1500, n_audio_state: 1280, n_audio_head: 20, n_audio_layer: 32, n_text_ctx: 448, n_text_state: 1280, n_text_head: 20, n_text_layer: 4, n_mels: 128, ftype: 1 };
        assert_eq!(hp.tensor_count(), 587); // large-v3-turbo
    }

    #[test]
    fn half_precision_rounds_like_numpy() {
        for (x, h) in [(0.0f32, 0x0000u16), (1.0, 0x3c00), (-2.0, 0xc000), (65504.0, 0x7bff), (1e6, 0x7c00), (6.0e-8, 0x0001), (1.0e-9, 0x0000), (0.1, 0x2e66), (f32::INFINITY, 0x7c00)] {
            assert_eq!(f32_to_f16(x), h, "{x}");
        }
        // ties go to even
        assert_eq!(f32_to_f16(f32::from_bits(0x3f80_1000)), 0x3c00);
        assert_eq!(f32_to_f16(f32::from_bits(0x3f80_3000)), 0x3c02);
        for h in [0x3c00u16, 0x2e66, 0x0001, 0xc000, 0x7bff] {
            assert_eq!(f32_to_f16(f16_to_f32(h)), h);
        }
    }

    #[test]
    fn template_header_is_copied_with_an_f16_file_type() {
        let mut b = vec![];
        b.extend_from_slice(&GGML_MAGIC.to_le_bytes());
        for v in [51866, 1500, 1280, 20, 32, 448, 1280, 20, 4, 128, 2008] {
            b.extend_from_slice(&(v as i32).to_le_bytes());
        }
        b.extend_from_slice(&2i32.to_le_bytes()); // 2 x 3 mel filters
        b.extend_from_slice(&3i32.to_le_bytes());
        b.extend(std::iter::repeat_n(0u8, 24));
        b.extend_from_slice(&2i32.to_le_bytes()); // two words
        for w in ["hi", "there"] {
            b.extend_from_slice(&(w.len() as i32).to_le_bytes());
            b.extend_from_slice(w.as_bytes());
        }
        let len = b.len();
        b.extend_from_slice(b"tensors follow");
        let (h, hp) = template_header(&b).unwrap();
        assert_eq!(h.len(), len);
        assert_eq!(i32_at(&h, 44).unwrap(), 1);
        assert_eq!((hp.n_audio_layer, hp.n_text_layer, hp.n_mels), (32, 4, 128));
        assert!(template_header(&b[..60]).is_err());
        let cfg = r#"{"vocab_size":51866,"max_source_positions":1500,"d_model":1280,"encoder_attention_heads":20,"encoder_layers":32,"max_target_positions":448,"decoder_attention_heads":20,"decoder_layers":4,"num_mel_bins":128}"#;
        check_config(cfg, &hp).unwrap();
        assert!(check_config(&cfg.replace("\"decoder_layers\":4", "\"decoder_layers\":32"), &hp).is_err());
    }

    /// The real thing: FLO_HF_SAFETENSORS=…/model.safetensors FLO_GGML_TEMPLATE=…/ggml-large-v3-turbo-q5_0.bin
    /// FLO_GGML_OUT=/tmp/x.bin cargo test --release --lib convert_real -- --ignored --nocapture
    #[test]
    #[ignore]
    fn convert_real() {
        let (Ok(st), Ok(tpl), Ok(out)) = (std::env::var("FLO_HF_SAFETENSORS"), std::env::var("FLO_GGML_TEMPLATE"), std::env::var("FLO_GGML_OUT")) else { return };
        let mut head = vec![0u8; 1 << 20];
        let n = std::fs::File::open(&tpl).unwrap().read(&mut head).unwrap();
        let (h, hp) = template_header(&head[..n]).unwrap();
        let t = std::time::Instant::now();
        let k = convert(Path::new(&st), &h, &hp, Path::new(&out)).unwrap();
        println!("{k} tensors in {} ms", t.elapsed().as_millis());
    }
    /// A tiny model file: the header of a network without blocks (11 tensors), every kind of
    /// tensor whisper.cpp writes.
    #[allow(clippy::type_complexity)]
    fn tiny_model(ftype: i32) -> (Vec<u8>, Vec<(String, Vec<i32>, i32, Vec<u8>)>) {
        let mut b = vec![];
        b.extend_from_slice(&GGML_MAGIC.to_le_bytes());
        for v in [7, 4, 32, 1, 0, 4, 32, 1, 0, 2, ftype] {
            b.extend_from_slice(&(v as i32).to_le_bytes());
        }
        b.extend_from_slice(&1i32.to_le_bytes());
        b.extend_from_slice(&1i32.to_le_bytes());
        b.extend_from_slice(&1.0f32.to_le_bytes());
        b.extend_from_slice(&1i32.to_le_bytes());
        b.extend_from_slice(&2i32.to_le_bytes());
        b.extend_from_slice(b"hi");
        let f16s = |n: usize, k: f32| -> Vec<u8> { (0..n).flat_map(|i| f32_to_f16(((i % 13) as f32 - 6.0) * k).to_le_bytes()).collect() };
        let f32s = |n: usize| -> Vec<u8> { (0..n).flat_map(|i| (i as f32 * 0.5).to_le_bytes()).collect() };
        let tensors: Vec<(String, Vec<i32>, i32, Vec<u8>)> = vec![
            ("encoder.conv1.weight".into(), vec![3, 2, 32], 1, f16s(192, 0.01)),
            ("encoder.conv1.bias".into(), vec![1, 32], 0, f32s(32)),
            ("encoder.conv2.weight".into(), vec![3, 32, 32], 1, f16s(3072, 0.02)),
            ("encoder.conv2.bias".into(), vec![1, 32], 0, f32s(32)),
            ("encoder.positional_embedding".into(), vec![32, 4], 0, f32s(128)),
            ("encoder.ln_post.weight".into(), vec![32], 0, f32s(32)),
            ("encoder.ln_post.bias".into(), vec![32], 0, f32s(32)),
            ("decoder.positional_embedding".into(), vec![32, 4], 0, f32s(128)),
            ("decoder.token_embedding.weight".into(), vec![32, 7], 1, f16s(224, 0.03)),
            ("decoder.ln.weight".into(), vec![32], 0, f32s(32)),
            ("decoder.ln.bias".into(), vec![32], 0, f32s(32)),
        ];
        for (name, dims, ttype, data) in &tensors {
            b.extend_from_slice(&(dims.len() as i32).to_le_bytes());
            b.extend_from_slice(&(name.len() as i32).to_le_bytes());
            b.extend_from_slice(&ttype.to_le_bytes());
            for d in dims {
                b.extend_from_slice(&d.to_le_bytes());
            }
            b.extend_from_slice(name.as_bytes());
            b.extend_from_slice(data);
        }
        (b, tensors)
    }

    #[test]
    fn a_block_of_weights_is_packed_like_ggml_q5_0() {
        // the largest weight (-1.6) sets the scale: d = 0.1, so a weight w is stored as w / 0.1 + 16
        let mut x = [0.0f32; 32];
        (x[0], x[2], x[3], x[16]) = (-1.6, 1.5, 1.6, -0.8);
        let b = q5_0_block(&x);
        assert_eq!(u16::from_le_bytes([b[0], b[1]]), 0x2e66, "the scale 0.1 as f16");
        // levels: x[0] = 0, x[16] = 8, x[2] = 31, x[3] = 32 capped to 31, every 0.0 = 16
        assert_eq!(u32::from_le_bytes([b[2], b[3], b[4], b[5]]), 0xfffe_fffe, "the fifth bit of each level");
        assert_eq!(&b[6..10], &[0x80, 0x00, 0x0f, 0x0f], "low nibbles of weights j and j + 16");
        assert!(b[10..].iter().all(|v| *v == 0));
        // all zeros: scale 0, every level 16
        let z = q5_0_block(&[0.0; 32]);
        assert_eq!(f16_to_f32(u16::from_le_bytes([z[0], z[1]])), 0.0);
        assert_eq!(&z[2..6], &[0xffu8; 4]);
        assert!(z[6..].iter().all(|v| *v == 0));
        // every weight comes back within half a step (a full one at the capped end of the range)
        let w: Vec<f32> = (0..32).map(|i| ((i * 7 % 32) as f32 - 15.5) * 0.013).collect();
        let b = q5_0_block(&w);
        let d = f16_to_f32(u16::from_le_bytes([b[0], b[1]]));
        let qh = u32::from_le_bytes([b[2], b[3], b[4], b[5]]);
        for (i, want) in w.iter().enumerate() {
            let nib = if i < 16 { b[6 + i] & 0x0f } else { b[6 + i - 16] >> 4 };
            let level = (nib | ((((qh >> i) & 1) as u8) << 4)) as f32 - 16.0;
            assert!((level * d - want).abs() <= d.abs() * if level == 15.0 { 1.01 } else { 0.51 }, "weight {i}: {} vs {want}", level * d);
        }
    }

    #[test]
    fn only_weight_matrices_are_rewritten() {
        assert!(quantized("decoder.token_embedding.weight", 2) && quantized("encoder.blocks.3.attn.key.weight", 2) && quantized("decoder.blocks.0.mlp.2.weight", 2));
        for (name, n) in [("encoder.conv1.weight", 3), ("encoder.conv1.bias", 2), ("encoder.conv2.bias", 2), ("encoder.positional_embedding", 2), ("decoder.positional_embedding", 2), ("encoder.blocks.3.attn.key.bias", 1), ("decoder.ln.weight", 1)] {
            assert!(!quantized(name, n), "{name}");
        }
    }

    #[test]
    fn a_compact_copy_keeps_everything_but_the_weight_matrices() {
        let dir = std::env::temp_dir().join(format!("flo-q5-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, out) = (dir.join("m.bin"), dir.join("m-q5_0.bin"));
        let (bytes, tensors) = tiny_model(1);
        std::fs::write(&src, &bytes).unwrap();
        assert_eq!(file_type(&src), Some(1));
        assert_eq!(quantize_q5_0(&src, &out).unwrap(), 1, "one weight matrix in the tiny model");
        assert!(!dir.join("m-q5_0.bin.tmp").exists());
        assert_eq!(file_type(&out), Some(FTYPE_Q5_0));
        let got = std::fs::read(&out).unwrap();
        let (hlen, _) = header_span(&bytes).unwrap();
        assert_eq!(got[..44], bytes[..44]);
        assert_eq!(got[48..hlen], bytes[48..hlen], "mel filters and vocabulary are copied");
        let mut off = hlen;
        for (name, dims, ttype, data) in &tensors {
            let head = 12 + 4 * dims.len() + name.len();
            assert_eq!(got[off..off + 8], [(dims.len() as i32).to_le_bytes(), (name.len() as i32).to_le_bytes()].concat(), "{name}");
            assert_eq!(&got[off + 12..off + head], [dims.iter().flat_map(|d| d.to_le_bytes()).collect::<Vec<u8>>(), name.as_bytes().to_vec()].concat(), "{name}");
            let got_type = i32_at(&got, off + 8).unwrap();
            off += head;
            if name == "decoder.token_embedding.weight" {
                assert_eq!(got_type, 6, "Q5_0");
                let vals: Vec<f32> = data.chunks_exact(2).map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]]))).collect();
                let want: Vec<u8> = vals.chunks(32).flat_map(q5_0_block).collect();
                assert_eq!(want.len(), 224 / 32 * 22);
                assert_eq!(got[off..off + want.len()], want[..]);
                off += want.len();
            } else {
                assert_eq!(got_type, *ttype, "{name}");
                assert_eq!(got[off..off + data.len()], data[..], "{name} is copied as it is");
                off += data.len();
            }
        }
        assert_eq!(off, got.len());
        // a model that is already compact, a cut-off file and something else are refused, and leave nothing behind
        let again = dir.join("again.bin");
        assert!(quantize_q5_0(&out, &again).is_err());
        std::fs::write(&src, &bytes[..bytes.len() - 40]).unwrap();
        assert!(quantize_q5_0(&src, &again).is_err());
        std::fs::write(&src, b"not a model").unwrap();
        assert!(quantize_q5_0(&src, &again).is_err());
        assert_eq!(file_type(&src), None);
        assert!(!again.exists() && !dir.join("again.bin.tmp").exists());
        std::fs::remove_dir_all(dir).ok();
    }

    /// The real thing, against whisper.cpp's own Q5_0 file of the same model:
    /// FLO_Q_SRC=…/ggml-large-v3-turbo.bin FLO_Q_OUT=/tmp/x.bin [FLO_Q_REF=…/ggml-large-v3-turbo-q5_0.bin]
    /// cargo test --release --lib quantize_real -- --ignored --nocapture
    #[test]
    #[ignore]
    fn quantize_real() {
        let (Ok(src), Ok(out)) = (std::env::var("FLO_Q_SRC"), std::env::var("FLO_Q_OUT")) else { return };
        let t = std::time::Instant::now();
        let k = quantize_q5_0(Path::new(&src), Path::new(&out)).unwrap();
        println!("{k} tensors rewritten in {} ms, {} MB", t.elapsed().as_millis(), std::fs::metadata(&out).unwrap().len() >> 20);
        if let Ok(r) = std::env::var("FLO_Q_REF") {
            let (a, b) = (std::fs::read(&out).unwrap(), std::fs::read(&r).unwrap());
            let differing = a.iter().zip(&b).filter(|(x, y)| x != y).count();
            println!("against the reference: {} vs {} bytes, {differing} differ", a.len(), b.len());
            assert_eq!(a.len(), b.len());
            assert_eq!(differing, 0);
        }
    }
}
