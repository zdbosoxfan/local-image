//! The resample test's expected bytes are Greycard's (`crates/greycard-ai/src/sam3.rs`,
//! GPL-3.0-or-later, see `docs/PORTS.md`): Pillow 12.3's `Image.resize(..., BILINEAR)`.

use std::path::PathBuf;

use super::*;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("li-seg-sam3-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn phrase(text: &str, k: f32) -> Phrase {
    Phrase { text: text.into(), mask: (0..CONTEXT).map(|i| i >= 4).collect(), features: (0..CONTEXT * WIDTH).map(|i| i as f32 * k - 1.5).collect() }
}

/// A table as Greycard's `table.py` writes it.
fn table_bytes(phrases: &[Phrase]) -> Vec<u8> {
    let mut out = (phrases.len() as u32).to_le_bytes().to_vec();
    for p in phrases {
        out.extend((p.text.len() as u16).to_le_bytes());
        out.extend(p.text.as_bytes());
        out.extend(p.mask.iter().map(|&m| u8::from(m)));
        out.extend(p.features.iter().flat_map(|v| v.to_le_bytes()));
    }
    out
}

#[test]
fn the_phrase_table_reads_from_a_file_and_refuses_a_damaged_one() {
    let phrases = [phrase("face", 1e-3), phrase("upper body clothing", -2e-4)];
    let bytes = table_bytes(&phrases);
    assert_eq!(bytes.len(), 4 + 2 * (2 + CONTEXT + CONTEXT * WIDTH * 4) + 4 + 19);
    let dir = temp_dir("table");
    let file = dir.join(MODEL.companions[1].file);
    std::fs::write(&file, &bytes).unwrap();
    let table = Presets::parse(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(table.phrases, phrases);
    assert_eq!(table.phrase("upper body clothing").map(|p| p.features[1]), Some(-1.5 - 2e-4));
    assert!(table.phrase("top").is_none(), "the table holds phrases, not labels");
    // cut short, bytes after the last phrase, a mask byte not 0 or 1, a feature not finite
    assert!(Presets::parse(&bytes[..bytes.len() - 1]).is_err());
    assert!(Presets::parse(&[bytes.as_slice(), &[0]].concat()).is_err());
    let mut bad_mask = bytes.clone();
    bad_mask[4 + 2 + 4] = 2;
    assert!(Presets::parse(&bad_mask).is_err());
    let mut bad_feature = bytes.clone();
    let at = 4 + 2 + 4 + CONTEXT;
    bad_feature[at..at + 4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(Presets::parse(&bad_feature).is_err());
    assert!(Presets::parse(&[]).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_resample_is_pillows() {
    let pattern = |w: usize, h: usize| -> Vec<u8> {
        (0..w * h)
            .flat_map(|i| [((i % w * 37 + i / w * 11) % 256) as u8, ((i % w * 5 + i / w * 71 + 3) % 256) as u8, ((767 - i % w * 29 - i / w * 13) % 256) as u8])
            .collect()
    };
    let planar = |rgb: &[u8]| -> Vec<u8> { (0..3).flat_map(|c| rgb.iter().skip(c).step_by(3).copied()).collect() };
    let cases: [((usize, usize), (usize, usize), Vec<u8>); 3] = [
        ((7, 5), (3, 3), vec![37, 116, 195, 54, 133, 212, 71, 150, 177, 37, 48, 59, 149, 160, 171, 114, 125, 136, 224, 162, 100, 204, 142, 80, 184, 122, 60]),
        (
            (2, 3),
            (5, 4),
            vec![
                0, 4, 19, 33, 37, 7, 11, 26, 40, 44, 15, 19, 34, 48, 52, 22, 26, 41, 55, 59, 3, 3, 6, 8, 8, 47, 47, 50, 52, 52, 101, 101, 104, 106, 106, 145,
                145, 148, 150, 150, 255, 252, 241, 229, 226, 247, 244, 233, 221, 218, 237, 234, 223, 211, 208, 229, 226, 215, 203, 200,
            ],
        ),
        (
            (9, 2),
            (4, 6),
            vec![
                31, 106, 172, 61, 31, 106, 172, 61, 35, 110, 176, 65, 38, 113, 179, 68, 42, 117, 183, 72, 42, 117, 183, 72, 7, 17, 29, 39, 7, 17, 29, 39, 31,
                41, 53, 63, 54, 64, 76, 86, 78, 88, 100, 110, 78, 88, 100, 110, 231, 172, 106, 47, 231, 172, 106, 47, 227, 168, 102, 43, 222, 163, 97, 38, 218,
                159, 93, 34, 218, 159, 93, 34,
            ],
        ),
    ];
    for ((w, h), (nw, nh), want) in cases {
        assert_eq!(planar(&resample(&pattern(w, h), w, h, nw, nh)), want, "{w}x{h} to {nw}x{nh}");
    }
    // the same size is the same picture; the encoder gets three planes of the square
    assert_eq!(resample(&pattern(6, 4), 6, 4, 6, 4), pattern(6, 4));
    let planes = squash(&[10, 20, 30, 10, 20, 30], 2, 1);
    assert_eq!(planes.len(), 3 * SIDE * SIDE);
    assert!(planes[..SIDE * SIDE].iter().all(|&v| v == 10) && planes[2 * SIDE * SIDE..].iter().all(|&v| v == 30));
}

#[test]
fn decoder_outputs_become_instances_united_over_the_cut() {
    let side = MASK * MASK;
    let map = |f: &dyn Fn(usize) -> f32| -> Vec<f32> { (0..side).map(|i| f(i % MASK)).collect() };
    let scores = [0.9, 0.7, 0.4];
    let masks: Vec<f32> = [map(&|x| if x < 100 { 0.8 } else { 0.0 }), map(&|x| if (50..150).contains(&x) { 0.6 } else { 0.1 }), map(&|_| 1.0)].concat();
    let found = instances(&scores, &[0.0; 12], &masks).unwrap();
    assert_eq!(found.iter().map(|i| i.score).collect::<Vec<_>>(), scores);
    let u = union(&found, CUT);
    assert_eq!((u[10], u[60], u[120], u[200]), (0.8, 0.8, 0.6, 0.1), "the most of those over the cut; the third is under it");
    assert!(union(&instances(&[0.5], &[0.0; 4], &map(&|_| 1.0)).unwrap(), CUT).iter().all(|&v| v == 0.0), "the cut itself is not over it");
    // outputs that do not fit together, or are not finite, are refused
    assert!(instances(&scores, &[0.0; 12], &masks[..2 * side]).is_err());
    assert!(instances(&[f32::NAN], &[0.0; 4], &map(&|_| 0.5)).is_err());
    assert!(instances(&[], &[], &[]).unwrap().is_empty());
}

/// Descriptions written for the model Describe used before (any phrase) still work when they name a
/// part, in any case or with an article; others say what can be asked.
#[test]
fn old_descriptions_map_to_the_parts() {
    assert_eq!(phrase_of("hair"), Some("hair"));
    assert_eq!(phrase_of("  The   Hair "), Some("hair"));
    assert_eq!(phrase_of("a person"), Some("person"));
    assert_eq!(phrase_of("Top"), Some("upper body clothing"));
    assert_eq!(phrase_of("whole person"), Some("person"));
    assert_eq!(phrase_of("the red car"), None);
    assert_eq!(phrase_of(""), None);
    assert_eq!(phrases("hair, Top; skin"), Ok(vec!["hair", "upper body clothing", "skin"]));
    let e = phrases("hair, the red car").unwrap_err();
    assert!(e.contains("the red car") && e.contains("All clothing"), "{e}");
    assert!(phrases(" , ").is_err());
}

#[test]
fn the_model_is_greycards_export_at_its_pinned_revision() {
    let at = "https://huggingface.co/jessolmstead/greycard-sam3/resolve/1e8b05a723c0dfa07b932c6748c75dd77b7cbaa3/";
    let files: Vec<(&str, String, u64, &str)> = MODEL.files().map(|f| (f.file, f.url.to_owned(), f.bytes, f.sha256)).collect();
    assert_eq!(
        files,
        [
            (
                "sam3_image_encoder_fp16.onnx",
                format!("{at}sam3_image_encoder_fp16.onnx"),
                908_762_234,
                "dd4733a6882264d0ab00599acd6ece3dd700f9b61b7976369b956ce41d88c23d"
            ),
            ("sam3_decoder.onnx", format!("{at}sam3_decoder.onnx"), 129_854_990, "7c205232b0698d532731fd5fa206cdea694717de69c0d8e88997a14027425564"),
            ("sam3_presets.bin", format!("{at}sam3_presets.bin"), 524_962, "a1c205ef7e4374a6a9072928339d957eb78f78efa01b5cf170fe0f6ff92d6917"),
        ]
    );
    assert_eq!(MODEL.download_bytes(), 908_762_234 + 129_854_990 + 524_962);
    assert_eq!(Group::People.official(), &MODEL);
    assert!(!Group::People.supports_custom());
}

/// Without the model nothing loads and the reason is plain; nothing panics.
#[test]
fn without_the_model_describe_says_why() {
    let dir = temp_dir("missing");
    let e = ready(&dir, "hair").unwrap_err();
    assert!(e.contains("not installed") && e.contains("Preferences › AI › On-device Tools"), "{e}");
    assert!(ready(&dir, "the red car").unwrap_err().contains("not a part"));
    let e = Sam3::load(&dir).err().expect("no model").to_string();
    assert!(e.contains("not installed"), "{e}");
    assert!(!crate::available(Group::People, &dir));
    let _ = std::fs::remove_dir_all(dir);
}
