//! People and parts of them: SAM 3 (Meta, the SAM License) asked for a phrase from a fixed table,
//! on ONNX Runtime only. Three files ([`MODEL`]): the image encoder, run once a picture; the
//! decoder, run once a phrase on an encoding; and in place of the language encoder a table of each
//! phrase's two decoder inputs, computed once and downloaded with the model ([`Presets`]). The
//! decoder returns the sixteen best queries whatever their score; those over [`CUT`] are the
//! selection, united.
//!
//! Ported from Greycard's `crates/greycard-ai/src/sam3.rs` (GPL-3.0-or-later, see
//! `docs/PORTS.md`): the phrase table's format, the encoder and decoder contract, the union over
//! the cut, and the picture squashed to the model's square with Pillow's bilinear filter
//! ([`resample`]), so the encoder sees the bytes the export was checked with. The iris, the lips
//! and the teeth are asked by Greycard's crop cascade ([`crops`]), and a part is asked of one
//! person or of everyone on the picture ([`people`]).
//!
//! [`resample`] is Greycard's port of Pillow's `src/libImaging/Resample.c` (`precompute_coeffs`,
//! `normalize_coeffs_8bpc`, `ImagingResampleHorizontal_8bpc` and `ImagingResampleVertical_8bpc`,
//! as of Pillow 12.3). Pillow's notice and license (MIT-CMU):
//!
//! > The Python Imaging Library (PIL) is
//! >
//! > Copyright © 1997-2011 by Secret Labs AB
//! >
//! > Copyright © 1995-2011 by Fredrik Lundh and contributors
//! >
//! > Pillow is the friendly PIL fork. It is
//! >
//! > Copyright © 2010 by Jeffrey 'Alex' Clark and contributors
//! >
//! > Like PIL, Pillow is licensed under the open source MIT-CMU License:
//! >
//! > By obtaining, using, and/or copying this software and/or its
//! > associated documentation, you agree that you have read, understood,
//! > and will comply with the following terms and conditions:
//! >
//! > Permission to use, copy, modify and distribute this software and
//! > its documentation for any purpose and without fee is hereby
//! > granted, provided that the above copyright notice appears in all
//! > copies, and that both that copyright notice and this permission
//! > notice appear in supporting documentation, and that the name of
//! > Secret Labs AB or the author not be used in advertising or
//! > publicity pertaining to distribution of the software without
//! > specific, written prior permission.
//! >
//! > SECRET LABS AB AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD
//! > TO THIS SOFTWARE, INCLUDING ALL IMPLIED WARRANTIES OF
//! > MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL SECRET LABS AB OR THE
//! > AUTHOR BE LIABLE FOR ANY SPECIAL, INDIRECT OR CONSEQUENTIAL DAMAGES
//! > OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR
//! > PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER
//! > TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR
//! > PERFORMANCE OF THIS SOFTWARE.

use std::ffi::CStr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, ensure};

use crate::ort::{self, Data, Output, Session, Tensor};
use crate::{ArtifactIdentity, Companion, Group, ModelSpec, Task, companion_path, installed_bytes, model_path, verified_bytes};
use people::Person;

/// The model's square.
pub const SIDE: usize = 1008;
/// The side of each query's mask.
pub const MASK: usize = 288;
/// A phrase's tokens.
const CONTEXT: usize = 32;
/// The width of a phrase's features.
const WIDTH: usize = 256;
/// SAM 3's own cut: an instance is found when its score is over this.
const CUT: f32 = 0.5;

/// The decoder's four maps of the encoder's six, and their shapes.
const MAPS: [(&CStr, [i64; 4]); 4] = [
    (c"vision_pos_enc_2", [1, 256, 72, 72]),
    (c"backbone_fpn_0", [1, 256, 288, 288]),
    (c"backbone_fpn_1", [1, 256, 144, 144]),
    (c"backbone_fpn_2", [1, 256, 72, 72]),
];

/// Greycard's export (`sam3-fp16-top16-1`): the fp16 image encoder, with the decoder and the phrase
/// table beside it.
pub const MODEL: ModelSpec = ModelSpec {
    id: "sam3-fp16-top16-1",
    label: "SAM 3 · People",
    file: "sam3_image_encoder_fp16.onnx",
    companions: &[
        Companion {
            file: "sam3_decoder.onnx",
            url: "https://huggingface.co/jessolmstead/greycard-sam3/resolve/1e8b05a723c0dfa07b932c6748c75dd77b7cbaa3/sam3_decoder.onnx",
            bytes: 129_854_990,
            sha256: "7c205232b0698d532731fd5fa206cdea694717de69c0d8e88997a14027425564",
        },
        Companion {
            file: "sam3_presets.bin",
            url: "https://huggingface.co/jessolmstead/greycard-sam3/resolve/1e8b05a723c0dfa07b932c6748c75dd77b7cbaa3/sam3_presets.bin",
            bytes: 524_962,
            sha256: "a1c205ef7e4374a6a9072928339d957eb78f78efa01b5cf170fe0f6ff92d6917",
        },
    ],
    bytes: 908_762_234,
    sha256: "dd4733a6882264d0ab00599acd6ece3dd700f9b61b7976369b956ce41d88c23d",
    url: "https://huggingface.co/jessolmstead/greycard-sam3/resolve/1e8b05a723c0dfa07b932c6748c75dd77b7cbaa3/sam3_image_encoder_fp16.onnx",
    size: SIDE,
    isnet: false,
    licence: "SAM License (Meta SAM 3; ONNX export and phrase table by Greycard)",
    task: Task::Phrase,
    group: Some(Group::People),
    about: "Selects people and parts of them by name: face, skin, hair, clothing and more. Needs ONNX Runtime; a few seconds per photo on a GPU, longer on the CPU.",
};

/// The parts offered by name, as the Masking panel lists them: (label, the phrase asked for).
/// Each is a phrase of the downloaded table; [`crops::route`] says how it is asked.
pub const PARTS: [(&str, &str); 15] = [
    ("Whole person", "person"),
    ("Face", "face"),
    ("Facial skin", "facial skin"),
    ("Eyebrows", "eyebrows"),
    ("Eyes", "eyes"),
    ("Iris", "iris of the eye"),
    ("Lips", "lips"),
    ("Teeth", "teeth"),
    ("Skin", "skin"),
    ("Hair", "hair"),
    ("Hands", "hands"),
    ("Top", "upper body clothing"),
    ("Bottoms", "lower body clothing"),
    ("Shoes", "shoes"),
    ("All clothing", "clothing"),
];

/// The label of the part `phrase` names ("hair" → "Hair").
pub fn label_of(phrase: &str) -> Option<&'static str> {
    PARTS.iter().find(|(_, p)| *p == phrase).map(|(label, _)| *label)
}

/// The part `text` names, by its phrase or its label, whatever its case, spacing or leading
/// article ("The Hair", "top"), so a description written before the table keeps working.
pub fn phrase_of(text: &str) -> Option<&'static str> {
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    let words = match words.first().map(String::as_str) {
        Some("the" | "a" | "an") => &words[1..],
        _ => &words[..],
    };
    let text = words.join(" ");
    PARTS.iter().find(|(label, phrase)| *phrase == text || label.to_lowercase() == text).map(|(_, phrase)| *phrase)
}

/// The phrases of a description ("hair, clothing"); `Err` names what is not a part, and the parts.
pub fn phrases(text: &str) -> Result<Vec<&'static str>, String> {
    let asked: Vec<&str> = text.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()).collect();
    if asked.is_empty() {
        return Err("describe what to select".into());
    }
    asked
        .iter()
        .map(|p| {
            phrase_of(p).ok_or_else(|| {
                let known: Vec<&str> = PARTS.iter().map(|(label, _)| *label).collect();
                format!("“{p}” is not a part SAM 3 knows; ask for one of: {}", known.join(", "))
            })
        })
        .collect()
}

/// One phrase's decoder inputs, as the language encoder gave them.
#[derive(Debug, Clone, PartialEq)]
struct Phrase {
    text: String,
    /// `language_mask`, 1 × `CONTEXT`: true for a padding token.
    mask: Vec<bool>,
    /// `language_features`, `CONTEXT` × 1 × `WIDTH`.
    features: Vec<f32>,
}

/// The phrase table: the only phrases the decoder can be asked.
#[derive(Debug, Clone, PartialEq, Default)]
struct Presets {
    phrases: Vec<Phrase>,
}

impl Presets {
    /// The table as Greycard's `table.py` writes it: little-endian, a u32 count, then per phrase a
    /// u16 byte length and the UTF-8 phrase, `CONTEXT` mask bytes (0 or 1) and `CONTEXT` × `WIDTH`
    /// f32.
    fn parse(bytes: &[u8]) -> Result<Self> {
        let mut at = 0usize;
        let mut take = |n: usize| -> Result<&[u8]> {
            let s = bytes.get(at..at + n).with_context(|| format!("the phrase table's {} bytes end mid-phrase", bytes.len()))?;
            at += n;
            Ok(s)
        };
        let count = u32::from_le_bytes(take(4)?.try_into()?) as usize;
        let mut phrases = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            let n = u16::from_le_bytes(take(2)?.try_into()?) as usize;
            let text = std::str::from_utf8(take(n)?).context("a phrase is not UTF-8")?.to_owned();
            let mask = take(CONTEXT)?;
            ensure!(mask.iter().all(|&b| b <= 1), "{text}: a mask byte is not 0 or 1");
            let mask = mask.iter().map(|&b| b == 1).collect();
            let features: Vec<f32> = take(CONTEXT * WIDTH * 4)?.as_chunks::<4>().0.iter().map(|&c| f32::from_le_bytes(c)).collect();
            ensure!(features.iter().all(|v| v.is_finite()), "{text}: a feature is not finite");
            phrases.push(Phrase { text, mask, features });
        }
        ensure!(at == bytes.len(), "{} bytes after the phrase table's last phrase", bytes.len() - at);
        Ok(Self { phrases })
    }

    fn phrase(&self, text: &str) -> Option<&Phrase> {
        self.phrases.iter().find(|p| p.text == text)
    }
}

/// Pillow's fixed point for 8-bit resampling.
const PRECISION_BITS: u32 = 32 - 8 - 2;

/// Each output pixel's first input pixel and its weights, in Pillow's fixed point.
struct Coefficients {
    bounds: Vec<(usize, usize)>,
    weights: Vec<i32>,
    ksize: usize,
}

/// Pillow's `precompute_coeffs` and `normalize_coeffs_8bpc`: the triangle filter, widened by the
/// scale when shrinking so every input pixel counts, normalized, then rounded to 22-bit fixed point.
fn coefficients(input: usize, output: usize) -> Coefficients {
    let scale = input as f64 / output as f64;
    let support = scale.max(1.0);
    let ksize = support.ceil() as usize * 2 + 1;
    let mut bounds = Vec::with_capacity(output);
    let mut weights = vec![0i32; output * ksize];
    let mut k = vec![0f64; ksize];
    for xx in 0..output {
        let center = (xx as f64 + 0.5) * scale;
        let ss = 1.0 / support;
        // C's (int) truncates toward zero.
        let xmin = ((center - support + 0.5) as i64).max(0) as usize;
        let xmax = ((center + support + 0.5) as i64).min(input as i64) as usize - xmin;
        let mut ww = 0.0;
        for (x, w) in k.iter_mut().enumerate().take(xmax) {
            let t = ((x + xmin) as f64 - center + 0.5) * ss;
            *w = (1.0 - t.abs()).max(0.0);
            ww += *w;
        }
        for x in 0..ksize {
            let w = if x < xmax && ww != 0.0 { k[x] / ww } else { 0.0 };
            let fixed = w * f64::from(1u32 << PRECISION_BITS);
            weights[xx * ksize + x] = if w < 0.0 { (fixed - 0.5) as i32 } else { (fixed + 0.5) as i32 };
        }
        bounds.push((xmin, xmax));
    }
    Coefficients { bounds, weights, ksize }
}

fn clip8(v: i32) -> u8 {
    (v >> PRECISION_BITS).clamp(0, 255) as u8
}

/// `rgb` (`w × h`, three bytes a pixel) resized to `nw × nh` exactly as Pillow's
/// `Image.resize(..., Image.BILINEAR)` does it: a horizontal pass to 8 bits, then a vertical one,
/// each only where the size changes.
fn resample(rgb: &[u8], w: usize, h: usize, nw: usize, nh: usize) -> Vec<u8> {
    let mut cur = rgb.to_vec();
    if nw != w {
        let c = coefficients(w, nw);
        let mut data = vec![0u8; nw * h * 3];
        for y in 0..h {
            let row = &cur[y * w * 3..(y + 1) * w * 3];
            for xx in 0..nw {
                let (xmin, n) = c.bounds[xx];
                let mut ss = [1i32 << (PRECISION_BITS - 1); 3];
                for (x, &wt) in c.weights[xx * c.ksize..xx * c.ksize + n].iter().enumerate() {
                    for (s, &v) in ss.iter_mut().zip(&row[(xmin + x) * 3..(xmin + x) * 3 + 3]) {
                        *s += i32::from(v) * wt;
                    }
                }
                let o = (y * nw + xx) * 3;
                data[o..o + 3].copy_from_slice(&ss.map(clip8));
            }
        }
        cur = data;
    }
    if nh != h {
        let c = coefficients(h, nh);
        let mut data = vec![0u8; nw * nh * 3];
        for yy in 0..nh {
            let (ymin, n) = c.bounds[yy];
            let k = &c.weights[yy * c.ksize..yy * c.ksize + n];
            for x in 0..nw {
                let mut ss = [1i32 << (PRECISION_BITS - 1); 3];
                for (y, &wt) in k.iter().enumerate() {
                    let i = ((ymin + y) * nw + x) * 3;
                    for (s, &v) in ss.iter_mut().zip(&cur[i..i + 3]) {
                        *s += i32::from(v) * wt;
                    }
                }
                let o = (yy * nw + x) * 3;
                data[o..o + 3].copy_from_slice(&ss.map(clip8));
            }
        }
        cur = data;
    }
    cur
}

/// The encoder's input: the picture stretched to `SIDE` square by [`resample`], as uint8 planes.
fn squash(rgb: &[u8], w: usize, h: usize) -> Vec<u8> {
    let sq = resample(rgb, w, h, SIDE, SIDE);
    let n = SIDE * SIDE;
    let mut planes = vec![0u8; 3 * n];
    for (i, p) in sq.as_chunks::<3>().0.iter().enumerate() {
        for c in 0..3 {
            planes[c * n + i] = p[c];
        }
    }
    planes
}

/// One query: SAM 3's score for it (its own times the presence) and its `MASK`² mask over the
/// picture encoded, a sigmoid.
#[derive(Debug, Clone, PartialEq)]
struct Instance {
    score: f32,
    /// Its box in fractions of the picture encoded (x0, y0, x1, y1).
    bbox: [f32; 4],
    mask: Vec<f32>,
}

/// The decoder's `scores`, `boxes` and `masks` as instances, best first as the decoder ranks
/// them; `Err` when they do not fit together or are not finite (a card out of memory answers with
/// nothing rather than an error).
fn instances(scores: &[f32], boxes: &[f32], masks: &[f32]) -> Result<Vec<Instance>> {
    let n = scores.len();
    ensure!(masks.len() == n * MASK * MASK && boxes.len() == 4 * n, "SAM 3 gave {} mask and {} box values for {n} scores", masks.len(), boxes.len());
    ensure!(scores.iter().chain(boxes).all(|s| s.is_finite()), "SAM 3's scores are not finite");
    Ok(scores
        .iter()
        .zip(boxes.as_chunks::<4>().0)
        .zip(masks.as_chunks::<{ MASK * MASK }>().0)
        .map(|((&score, &bbox), m)| Instance { score, bbox, mask: m.to_vec() })
        .collect())
}

/// The instances over `cut` as one `MASK`² map: the most of their sigmoids at each cell, nothing
/// where none is over the cut.
fn union(instances: &[Instance], cut: f32) -> Vec<f32> {
    let mut out = vec![0.0f32; MASK * MASK];
    for i in instances.iter().filter(|i| i.score > cut) {
        for (o, v) in out.iter_mut().zip(&i.mask) {
            *o = o.max(*v);
        }
    }
    out
}

/// A picture encoded: the four maps the decoder takes.
struct Encoding(Vec<Output>);

/// The image encoder and the decoder, open in ONNX Runtime, with the phrase table.
pub struct Sam3 {
    encoder: Session,
    decoder: Session,
    presets: Presets,
}

impl Sam3 {
    /// The model in `models_dir`, open on the first provider that takes each graph (never Core ML,
    /// which Greycard found only adds sessions and warm runs). `Err` says plainly why not: the
    /// model is not installed, or ONNX Runtime is not there.
    pub fn load(models_dir: &Path) -> Result<Self> {
        let rt = runtime_for(models_dir).map_err(anyhow::Error::msg)?;
        let providers = ort::without_core_ml(rt.providers());
        let open = |file: &str, label: &str| Session::open_on(rt, companion_path(models_dir, file), label, &providers);
        let encoder = open(MODEL.file, "SAM 3 image encoder")?;
        let decoder = open(MODEL.companions[0].file, "SAM 3 decoder")?;
        let presets = Presets::parse(&std::fs::read(companion_path(models_dir, MODEL.companions[1].file))?)?;
        Ok(Self { encoder, decoder, presets })
    }

    /// The picture (8-bit RGB, `w × h`) squashed to the square and encoded.
    fn encode(&self, rgb: &[u8], w: usize, h: usize, stop: &dyn Fn() -> bool) -> Result<Encoding> {
        let planes = squash(rgb, w, h);
        let image = Tensor { name: "image", data: Data::U8(&planes), shape: &[3, SIDE as i64, SIDE as i64] };
        let names = MAPS.map(|(name, _)| name);
        let maps = self.encoder.run_named(&[image], &names, stop)?;
        for ((name, dims), map) in MAPS.iter().zip(&maps) {
            ensure!(map.data.len() as i64 == dims.iter().product::<i64>(), "SAM 3's {} is {:?}", name.to_string_lossy(), map.shape);
            ensure!(map.data.iter().all(|v| v.is_finite()), "SAM 3's {} is not finite", name.to_string_lossy());
        }
        Ok(Encoding(maps))
    }

    /// `phrase` on an encoded picture: every query, best first.
    fn decode(&self, encoding: &Encoding, phrase: &Phrase, stop: &dyn Fn() -> bool) -> Result<Vec<Instance>> {
        let names: Vec<String> = MAPS.iter().map(|(name, _)| name.to_string_lossy().into_owned()).collect();
        let mut inputs: Vec<Tensor<'_>> =
            MAPS.iter().zip(&encoding.0).zip(&names).map(|(((_, dims), map), name)| Tensor { name, data: Data::F32(&map.data), shape: dims }).collect();
        // The text alone: a box prompt, masked off.
        inputs.extend([
            Tensor { name: "language_mask", data: Data::Bool(&phrase.mask), shape: &[1, CONTEXT as i64] },
            Tensor { name: "language_features", data: Data::F32(&phrase.features), shape: &[CONTEXT as i64, 1, WIDTH as i64] },
            Tensor { name: "box_coords", data: Data::F32(&[0.0; 4]), shape: &[1, 1, 4] },
            Tensor { name: "box_labels", data: Data::I64(&[1]), shape: &[1, 1] },
            Tensor { name: "box_masks", data: Data::Bool(&[true]), shape: &[1, 1] },
        ]);
        let out = self.decoder.run_named(&inputs, &[c"scores", c"boxes", c"masks"], stop)?;
        instances(&out[0].data, &out[1].data, &out[2].data)
    }

    /// The picture (8-bit RGBA, `w × h`) encoded once, for [`Sam3::people`] and [`Sam3::find`].
    /// `cancel` stops the model at once.
    pub fn see(&self, rgba: &[u8], w: usize, h: usize, cancel: &AtomicBool) -> Result<Seen> {
        ensure!(w > 0 && h > 0 && rgba.len() == w * h * 4, "a {w} × {h} picture of {} bytes", rgba.len());
        let rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        let encoding = self.encode(&rgb, w, h, &|| cancel.load(Ordering::Relaxed))?;
        Ok(Seen { encoding, rgb, size: (w, h) })
    }

    /// The people on a picture seen, best face first ([`people::people`]).
    pub fn people(&self, seen: &Seen, cancel: &AtomicBool) -> Result<Everyone> {
        let stop = || cancel.load(Ordering::Relaxed);
        let ask = |text: &str| self.presets.phrase(text).with_context(|| format!("“{text}” is not in SAM 3's phrase table"));
        let faces = crops::distinct(self.decode(&seen.encoding, ask(people::FACE)?, &stop)?.into_iter().filter(|i| i.score > CUT).collect());
        let bodies: Vec<Instance> = self.decode(&seen.encoding, ask(people::PERSON)?, &stop)?.into_iter().filter(|i| i.score > CUT).collect();
        let people = people::people(&faces, &bodies.iter().collect::<Vec<_>>(), &seen.rgb, seen.size);
        Ok(Everyone { people, faces, bodies })
    }

    /// Everything `phrases` name on a picture seen, united, of the person `who` (one of
    /// [`Sam3::people`]'s, by index) alone ([`people::kept`]) or of everyone: a `MASK`² map of
    /// probabilities over the picture stretched to the square, or `None` when nothing is found.
    pub fn find(&self, seen: &Seen, phrases: &[&str], who: Option<(&Everyone, usize)>, cancel: &AtomicBool) -> Result<Option<Vec<f32>>> {
        let asked: Vec<&Phrase> =
            phrases.iter().map(|p| self.presets.phrase(p).with_context(|| format!("“{p}” is not in SAM 3's phrase table"))).collect::<Result<_>>()?;
        let stop = || cancel.load(Ordering::Relaxed);
        let mut found = Vec::new();
        for phrase in asked {
            found.push((phrase.text.as_str(), self.decode(&seen.encoding, phrase, &stop)?));
        }
        let Some((all, i)) = who else {
            let found: Vec<Instance> = found.into_iter().flat_map(|(_, f)| f).collect();
            return Ok(found.iter().any(|i| i.score > CUT).then(|| union(&found, CUT)));
        };
        let who = all.people.get(i).context("no such person on the picture")?;
        let bodies: Vec<&Instance> = all.bodies.iter().collect();
        let mut out = vec![0.0f32; MASK * MASK];
        for (text, f) in &found {
            let mask = people::kept(text, f, &all.faces, &bodies, &all.people, who);
            out.iter_mut().zip(mask).for_each(|(o, v)| *o = o.max(v));
        }
        Ok(out.iter().any(|&v| v > CUT).then_some(out))
    }

    /// `phrase`, a small part ([`crops::route`] not `Whole`), on the person `who` or on everyone in
    /// the picture (8-bit RGBA, `w × h`, as large as the caller can render it): each crop's mask
    /// with its place. Empty when nothing is found. `cancel` stops the model at once.
    pub fn find_small(&self, rgba: &[u8], w: usize, h: usize, phrase: &str, who: Option<&Person>, cancel: &AtomicBool) -> Result<Vec<crops::Piece>> {
        ensure!(w > 0 && h > 0 && rgba.len() == w * h * 4, "a {w} × {h} picture of {} bytes", rgba.len());
        let rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        let asking = Asking { sam: self, stop: &|| cancel.load(Ordering::Relaxed) };
        crops::find(&asking, &crops::Picture { rgb: &rgb, size: (w, h) }, crops::route(phrase), phrase, who.map(|p| p.face))
    }
}

/// A picture encoded, with its pixels for the people's signatures.
pub struct Seen {
    encoding: Encoding,
    rgb: Vec<u8>,
    size: (usize, usize),
}

/// The people on a picture, with the faces and the bodies they were made of, which a part asked
/// of one of them is kept to.
pub struct Everyone {
    pub people: Vec<Person>,
    faces: Vec<Instance>,
    bodies: Vec<Instance>,
}

/// SAM 3 asked through the crop routes, stopping when `stop()` says so.
struct Asking<'a> {
    sam: &'a Sam3,
    stop: &'a dyn Fn() -> bool,
}

impl crops::Segment for Asking<'_> {
    type Encoding = Encoding;
    fn encode(&self, rgb: &[u8], w: usize, h: usize) -> Result<Encoding> {
        self.sam.encode(rgb, w, h, self.stop)
    }
    fn decode(&self, encoding: &Encoding, phrase: &str) -> Result<Vec<Instance>> {
        let phrase = self.sam.presets.phrase(phrase).with_context(|| format!("“{phrase}” is not in SAM 3's phrase table"))?;
        self.sam.decode(encoding, phrase, self.stop)
    }
}

static CACHE: Mutex<Option<(ArtifactIdentity, Arc<Sam3>)>> = Mutex::new(None);

/// The model in `models_dir`, loaded once and kept (loading opens two large graphs) until its
/// file changes. Its files are hashed here, on the worker, before it is first loaded.
pub fn shared(models_dir: &Path) -> Result<Arc<Sam3>> {
    runtime_for(models_dir).map_err(anyhow::Error::msg)?;
    let identity = ArtifactIdentity::read(&model_path(models_dir, &MODEL))?;
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((id, model)) = cache.as_ref()
        && *id == identity
    {
        return Ok(model.clone());
    }
    ensure!(verified_bytes(models_dir, &MODEL).is_some(), "The SAM 3 people model failed verification: download it again in Settings › AI › On-device Tools");
    let model = Arc::new(Sam3::load(models_dir)?);
    *cache = Some((identity, model.clone()));
    Ok(model)
}

/// Drops the loaded model (after it is removed). A run in flight keeps its own.
pub(crate) fn forget() {
    *CACHE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// ONNX Runtime for the model in `models_dir`, or why it cannot run, in words for the user: the
/// model is not installed, or ONNX Runtime is not there.
fn runtime_for(models_dir: &Path) -> Result<&'static ort::Runtime, String> {
    if installed_bytes(models_dir, &MODEL).is_none() {
        return Err("The SAM 3 people model is not installed: download it in Settings › AI › On-device Tools".into());
    }
    ort::runtime().map_err(|why| format!("SAM 3 runs on ONNX Runtime, which is not available: {why}"))
}

/// Whether Describe can run for `text` with the model in `models_dir`: its phrases, or why not
/// (not a part, the model not installed, no ONNX Runtime), in words for the user.
pub fn ready(models_dir: &Path, text: &str) -> Result<Vec<&'static str>, String> {
    let asked = phrases(text)?;
    runtime_for(models_dir)?;
    Ok(asked)
}

pub mod crops;
pub mod people;
#[cfg(test)]
mod tests;
