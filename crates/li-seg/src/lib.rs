//! Local segmentation: BiRefNet lite for the subject ([`subject`]), EoMT-S for the sky and the
//! landscape's parts ([`landscape`]), SAM 2.1 for clicked and boxed objects ([`sam`]), LaMa
//! ([`lama`]), Depth Anything V2 Small for depth, or a custom `.onnx` file the user picks for a
//! function. ONNX Runtime, which the packages ship, runs them (on the GPU when it can,
//! `src/ort.rs`). The masking models and LaMa run on it alone and are unavailable, with the
//! reason, when it does not load; depth, Restore and custom models then run on `tract` (pure
//! Rust). Powers Select › Subject and Sky, Remove Background, the Object Selection tool, and the
//! Library's Subject / Sky / Landscape / Background / Depth masks — models that need no AI
//! server. Smart Sort uses a paired CLIP image/text bundle through [`Clip`].
//!
//! Pre-processing uses premultiplied square resize and the model's RGB mean/std. BiRefNet
//! uses x/255 and its logits through a sigmoid; custom IS-Net and U²-Net style
//! models use peak scaling and min–max output, after a sigmoid when they output logits (found
//! when the model is added). Maps are bilinearly resized to the photo.
#![expect(clippy::let_underscore_must_use, clippy::map_err_ignore, reason = "baseline 2026-10-25: unreviewed")]

mod bpe;
pub mod clip;
pub use clip::{Clip, Crops, shared_clip};
mod custom;
pub use custom::{
    Custom, CustomModelError, CustomOptions, RESTORATION_UNSUPPORTED, add_custom, clear_custom, custom, custom_dir, input_size, set_custom_options,
};

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};
use tract_onnx::prelude::*;
use tract_onnx::tract_hir::infer::Factoid;

pub mod denoise;
pub mod estimate;
mod external_data;
pub mod faces;
pub mod lama;
pub mod landscape;
mod ort;
pub use ort::take_provider;
pub mod remove;
pub mod restoration;
pub mod restoration_graph;
pub mod retired;
pub mod sam;
pub mod sam3;
mod sky;
pub mod subject;

/// Another file required by a multi-file model (weights or tokenizer data).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Companion {
    pub file: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

/// A downloadable model: (file name, bytes, sha256, url, input size, label).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub file: &'static str,
    pub companions: &'static [Companion],
    pub bytes: u64,
    pub sha256: &'static str,
    pub url: &'static str,
    pub size: usize,
    pub isnet: bool,
    pub licence: &'static str,
    /// What the model finds.
    pub task: Task,
    /// The function Settings lists it under; `None`: listed on its own.
    pub group: Option<Group>,
    /// Plain-language description: what it does, the speed / quality trade-off.
    pub about: &'static str,
}

/// A function the on-device models serve (Settings › Local AI lists one row per function).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    /// The salient subject: Select Subject, Remove Background, Object Selection.
    Subject,
    /// The sky and the landscape's parts (water, foliage, mountains, buildings).
    Sky,
    /// Click-and-box selection of objects; it also seeds the sky's outline.
    Objects,
    Depth,
    Tagging,
    Faces,
    RawDenoise,
    RgbDenoise,
    Remove,
    /// People and parts of them, by name (the Masking panel's People).
    People,
}

impl Group {
    pub const ALL: [Group; 10] = [
        Group::Subject,
        Group::Sky,
        Group::Objects,
        Group::Depth,
        Group::Tagging,
        Group::Faces,
        Group::RawDenoise,
        Group::RgbDenoise,
        Group::Remove,
        Group::People,
    ];

    /// The functions behind the Masking panel's AI shapes, which Settings offers to download
    /// together.
    pub const MASKING: [Group; 5] = [Group::Subject, Group::Sky, Group::Objects, Group::Depth, Group::People];

    pub fn label(self) -> &'static str {
        match self {
            Group::Subject => "Subject & Background",
            Group::Sky => "Sky",
            Group::Objects => "Objects",
            Group::Depth => "Depth",
            Group::Tagging => "Smart Sort (scenes)",
            Group::Faces => "Faces",
            Group::RawDenoise => "Raw Denoise",
            Group::RgbDenoise => "RGB Denoise",
            Group::Remove => "AI Remove",
            Group::People => "People",
        }
    }

    /// A short stable key (custom-model file names, the custom-model list).
    pub fn key(self) -> &'static str {
        match self {
            Group::Subject => "subject",
            Group::Sky => "sky",
            Group::Objects => "objects",
            Group::Depth => "depth",
            Group::Tagging => "tagging",
            Group::Faces => "faces",
            Group::RawDenoise => "raw-denoise",
            Group::RgbDenoise => "rgb-denoise",
            Group::Remove => "remove",
            Group::People => "people",
        }
    }

    /// Mask, depth and restoration functions support user-picked single ONNX files.
    pub fn supports_custom(self) -> bool {
        matches!(self, Group::Subject | Group::Sky | Group::Depth | Group::RawDenoise | Group::RgbDenoise)
    }

    /// What the function does and where the app uses it.
    pub fn about(self) -> &'static str {
        match self {
            Group::Subject => {
                "Finds the main subject of a photo. Used by Select › Subject, Remove Background, the Object Selection tool's click mode, and the Library's Subject and Background masks."
            }
            Group::Sky => {
                "Finds the sky. Also finds water, foliage, mountains and buildings, and nothing where a photo has none. Used by Select › Sky and the Library's Sky and Landscape masks. Needs ONNX Runtime."
            }
            Group::Objects => {
                "Selects the object you click or drag a box around with the Object Selection tool, and traces the sky's outline for Select › Sky and the Library's Sky masks. Needs ONNX Runtime."
            }
            Group::Tagging => {
                "Recognises what a photo shows (speakers, audience, details…) so Smart Sort can put it in the right folder. Runs on the CPU; photos never leave this computer."
            }
            Group::RawDenoise => {
                "Removes noise from raw photos locally, using RawNIND UtNet2. Includes Bayer demosaic and linear Rec.2020 models. Requires a GPU."
            }
            Group::Remove => {
                "Repairs brushed areas on this computer with Greycard Remove: RORem on a GPU through WebGPU, LaMa elsewhere. No AI server needed; photos stay on this device."
            }
            Group::RgbDenoise => "Removes noise from JPEG, TIFF and edited RGB images locally with NIND UNet.",
            Group::Faces => {
                "Finds faces and recognises the same person across photos. Off until you turn it on in Smart Sort. Face data stays in your library."
            }
            Group::Depth => {
                "Estimates how far away each part of a photo is. Used by the Library's depth masks (e.g. to darken or blur the background, or pick the foreground by distance)."
            }
            Group::People => {
                "Finds people and parts of them, such as skin, hair or clothing, by name. Used by People in the Masking panel. Runs on ONNX Runtime."
            }
        }
    }

    /// The official model of this function.
    pub fn official(self) -> &'static ModelSpec {
        let id = match self {
            Group::Subject => subject::CPU_ID,
            Group::Sky => SCENE_ID,
            Group::Objects => SAM_ID,
            Group::Depth => "depth-anything-v2-small",
            Group::Tagging => "clip-b32-laion",
            Group::Faces => "sface",
            Group::RawDenoise => denoise::DENOISE_ID,
            Group::RgbDenoise => "denoise-nind",
            Group::Remove => lama::MODEL_ID,
            Group::People => sam3::MODEL.id,
        };
        MODELS.iter().find(|m| m.id == id).expect("the official model is in MODELS")
    }

    /// The model the app uses for this function: the custom one when set, else the official one
    /// when it is installed.
    pub fn in_use(self, models_dir: &Path) -> Option<InUse> {
        active(self, models_dir).map(|a| a.in_use)
    }
}

/// Which model serves a function right now.
#[derive(Clone, Debug, PartialEq)]
pub enum InUse {
    Official(&'static ModelSpec),
    Custom(Custom),
}
impl InUse {
    /// The model's name for messages.
    pub fn label(&self) -> String {
        match self {
            Self::Official(spec) => spec.label.to_owned(),
            Self::Custom(custom) => format!("custom “{}”", custom.name),
        }
    }

    pub fn cpu_estimate(&self) -> estimate::Estimate {
        match self {
            Self::Official(spec) => estimate::estimate(spec.id, (spec.size * spec.size) as u64),
            Self::Custom(custom) => estimate::estimate(&format!("custom:{}", custom.file), (custom.size as u64).saturating_mul(custom.size as u64)),
        }
    }
}

/// How a model wants its input normalised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Norm {
    /// IS-Net style: mean 0.5, std 1.
    IsNet,
    /// U²-Net / ImageNet style: ImageNet mean and std (also Depth Anything, MiDaS, SegFormer).
    ImageNet,
    /// DPT style: mean 0.5, std 0.5, the input in -1..1 (DPT, Depth Pro, PaddleSeg exports).
    Half,
}

impl Norm {
    pub const ALL: [Norm; 3] = [Norm::IsNet, Norm::ImageNet, Norm::Half];

    pub fn label(self) -> &'static str {
        match self {
            Norm::IsNet => "IS-Net style",
            Norm::ImageNet => "U²-Net / ImageNet style",
            Norm::Half => "DPT style (-1 to 1)",
        }
    }

    /// What a new custom model of `group` most likely expects: IS-Net style for subject models,
    /// ImageNet style for sky and depth models (as the official ones).
    pub fn default_for(group: Group) -> Norm {
        if group == Group::Subject { Norm::IsNet } else { Norm::ImageNet }
    }

    fn key(self) -> &'static str {
        match self {
            Norm::IsNet => "isnet",
            Norm::ImageNet => "imagenet",
            Norm::Half => "half",
        }
    }

    fn from_key(k: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|n| n.key() == k)
    }

    fn mean_std(self) -> ([f32; 3], [f32; 3]) {
        match self {
            Norm::IsNet => ([0.5; 3], [1.0; 3]),
            Norm::ImageNet => ([0.485, 0.456, 0.406], [0.229, 0.224, 0.225]),
            Norm::Half => ([0.5; 3], [0.5; 3]),
        }
    }
}

/// What a custom model's output values are, found when it is added ([`add_custom`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    /// Probabilities: the graph ends in a sigmoid or softmax (values 0–1).
    Probability,
    /// Logits: the activation is left to the caller (BiRefNet, RMBG-2.0, class-logit scene
    /// parsers).
    Logits,
}

impl Activation {
    fn key(self) -> &'static str {
        match self {
            Activation::Probability => "probability",
            Activation::Logits => "logits",
        }
    }

    fn from_key(k: &str) -> Option<Self> {
        [Activation::Probability, Activation::Logits].into_iter().find(|a| a.key() == k)
    }

    /// What custom-model lines written before outputs were checked meant: subject maps were used
    /// as they came, sky maps as logits.
    fn legacy(group: Group) -> Self {
        if group == Group::Sky { Activation::Logits } else { Activation::Probability }
    }

    /// Logits when any output value is clearly outside 0–1.
    fn of_outputs(values: impl IntoIterator<Item = f32>) -> Self {
        if values.into_iter().any(|v| v.is_finite() && !(-0.01..=1.01).contains(&v)) { Activation::Logits } else { Activation::Probability }
    }
}

/// What a model finds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Task {
    /// The salient subject: one foreground map.
    Subject,
    /// The sky. `classes` = 1: one map; otherwise ADE20K-style class maps where `class` is the
    /// sky and `margin` how far its logit must lead every other class's.
    Sky {
        classes: usize,
        class: usize,
        margin: f32,
    },
    /// Monocular depth: one map of relative inverse depth (larger = nearer; Depth Anything V2,
    /// ImageNet-normalised input), or of metric depth (larger = farther) for a custom model set so.
    Depth,
    /// Paired image/text embedding models; kept separate from mask inference.
    ImageText,
    FaceDetect,
    FaceEmbed,
    /// RGB restoration and enlargement models; `li_ai::enhance` runs them through ComfyUI.
    Upscale,
    /// Masked RGB reconstruction, through the dedicated LaMa and Greycard Remove APIs.
    Inpaint,
    /// Greycard's learned raw denoise and demosaic, one tier: the Bayer network, and its X-Trans
    /// twin as the companion ([`denoise::greycard`]).
    MosaicDenoise,
    /// EoMT's COCO panoptic scene labels: the sky and the landscape's parts ([`sky`]).
    Scene,
    /// SAM 2.1's encoder and decoder, through [`sam`].
    Objects,
    /// What a phrase from a fixed table names, through the dedicated SAM 3 API.
    Phrase,
    /// A verified ONNX inside an official darktable-ai ZIP package.
    Denoise {
        companion_inners: &'static [&'static str],
        inner: &'static str,
        inner_bytes: u64,
        inner_sha256: &'static str,
    },
}

/// The sky and landscape model, and the object model.
const SCENE_ID: &str = "eomt-s-coco-panoptic-640";
const SAM_ID: &str = "sam2.1-hiera-small";

pub const MODELS: &[ModelSpec] = &[
    lama::MODEL,
    remove::MODEL,
    remove::FAST,
    sam3::MODEL,
    // Subject: BiRefNet lite in fp16, Greycard's `SUBJECT` and `SUBJECT_WEBGPU` (`subject`).
    ModelSpec {
        id: subject::CPU_ID,
        label: "BiRefNet lite",
        file: "birefnet-lite-fp16.onnx",
        companions: &[],
        bytes: 114538221,
        sha256: "d39b897ceb16ae654c1731f3dba0cf9b368d9cae74b5a57459b455cc8bfec402",
        url: "https://huggingface.co/onnx-community/BiRefNet_lite-ONNX/resolve/de15b22ba131738a16dff04aab8bdf8dc32e3ac1/onnx/model_fp16.onnx",
        size: 1024,
        isnet: false,
        licence: "MIT (BiRefNet, ZhengPeng7; ONNX export by onnx-community)",
        task: Task::Subject,
        group: Some(Group::Subject),
        about: "Clean edges around the subject, with hair, fur and fine detail. A few seconds per photo on ONNX Runtime; no AI server needed.",
    },
    ModelSpec {
        id: subject::GPU_ID,
        label: "BiRefNet lite · GPU",
        file: "birefnet-lite-fp16-webgpu.onnx",
        companions: &[],
        bytes: 113778088,
        sha256: "0a019d6ba73c9cedc9a251f8c9390b196ff6399acd281a2872692861abbd78c2",
        url: "https://huggingface.co/jessolmstead/BiRefNet_lite-ONNX-webgpu/resolve/0333e93b8f3f76f89ae7c6942b0d53ac1ed21318/model_fp16_webgpu.onnx",
        size: 1024,
        isnet: false,
        licence: "MIT (BiRefNet, ZhengPeng7; ONNX export by onnx-community, rewritten for the GPU by Greycard)",
        task: Task::Subject,
        group: Some(Group::Subject),
        about: "The same model rewritten so a GPU runs all of it, with the same masks. Offered where ONNX Runtime has a GPU; no AI server needed.",
    },
    // Sky and landscape: EoMT-S (Kerssies et al.), COCO panoptic at a fixed 640, Greycard's ONNX
    // export of the published weights (DINOv2 backbone, Apache-2.0). Values from Greycard's
    // `crates/greycard-ai/src/registry.rs` (`SKY`).
    ModelSpec {
        id: SCENE_ID,
        label: "EoMT-S",
        file: "eomt-s-coco-640.onnx",
        companions: &[],
        bytes: 96_025_182,
        sha256: "805ed0fb363784811a7f3979335c2c64a7d40f91ae943326f79a56ff477f372d",
        url: "https://huggingface.co/jessolmstead/greycard-sky/resolve/c30732066a8e738b971a458906af01ca02174728/eomt-s-coco-640.onnx",
        size: sky::SIZE,
        isnet: false,
        licence: "MIT (EoMT, Mobile Perception Systems Lab at TU/e; DINOv2 backbone Apache-2.0, Meta; ONNX export by Greycard)",
        task: Task::Scene,
        group: Some(Group::Sky),
        about: "Labels everything in a photo to find the sky, water, foliage, mountains and buildings, and makes no mask where the photo has none. With SAM 2.1 installed it traces the sky's outline too. Under a second with a GPU, about two seconds on the CPU.",
    },
    // Objects: SAM 2.1 Hiera small (Meta), the onnx-community export. Values from Greycard's
    // `crates/greycard-ai/src/registry.rs` (`SAM`); the `.onnx_data` files keep the names the
    // graphs refer to.
    ModelSpec {
        id: SAM_ID,
        label: "SAM 2.1 Hiera small",
        file: "vision_encoder.onnx",
        companions: &[
            Companion {
                file: "vision_encoder.onnx_data",
                url: "https://huggingface.co/onnx-community/sam2.1-hiera-small-ONNX/resolve/a7df49d8de14b9d2e4504d1687b0d568f905fd8d/onnx/vision_encoder.onnx_data",
                bytes: 162_476_288,
                sha256: "260fd1f0a34e72a3dc79a739e563b4facc0ba75504818b433a1f808e66637456",
            },
            Companion {
                file: "prompt_encoder_mask_decoder.onnx",
                url: "https://huggingface.co/onnx-community/sam2.1-hiera-small-ONNX/resolve/a7df49d8de14b9d2e4504d1687b0d568f905fd8d/onnx/prompt_encoder_mask_decoder.onnx",
                bytes: 213_114,
                sha256: "079c59b261f723ff5c6a125e69b0170a957b21c58738c28d2b0394ecd0587d7f",
            },
            Companion {
                file: "prompt_encoder_mask_decoder.onnx_data",
                url: "https://huggingface.co/onnx-community/sam2.1-hiera-small-ONNX/resolve/a7df49d8de14b9d2e4504d1687b0d568f905fd8d/onnx/prompt_encoder_mask_decoder.onnx_data",
                bytes: 20_958_208,
                sha256: "f9e59a584ab8ced21fa812c211bc01084204db1c9e92a5ef4fb3a49972b4e864",
            },
        ],
        bytes: 467_440,
        sha256: "aacf1f7137bb6fffcf6bf166abcfabe28f57a76059254f3fb611c4a64a208119",
        url: "https://huggingface.co/onnx-community/sam2.1-hiera-small-ONNX/resolve/a7df49d8de14b9d2e4504d1687b0d568f905fd8d/onnx/vision_encoder.onnx",
        size: sam::SIZE,
        isnet: false,
        licence: "Apache-2.0 (SAM 2.1, Meta; ONNX export by onnx-community)",
        task: Task::Objects,
        group: Some(Group::Objects),
        about: "Selects the object you click, or the one in a box you drag, in a fraction of a second once the photo is analysed. Includes the image encoder and the prompt decoder.",
    },
    // Depth: Depth Anything V2 Small (Yang et al. 2024; the Small weights are Apache-2.0, the
    // larger ones are not), the TorchScript ONNX export of fabio-sim/Depth-Anything-ONNX
    // (Apache-2.0) release v2.0.0 — plain opset-17 operators that tract runs (that release's
    // other export uses ONNX local functions, which it doesn't).
    ModelSpec {
        id: "depth-anything-v2-small",
        label: "Depth Anything V2 Small",
        file: "depth_anything_v2_vits_dynamic.onnx",
        companions: &[],
        bytes: 99092268,
        sha256: "46c4e8eeda3a27f34701831b6a2ec7753d7b38779b215acb5633424703deed8f",
        url: "https://github.com/fabio-sim/Depth-Anything-ONNX/releases/download/v2.0.0/depth_anything_v2_vits_dynamic.onnx",
        size: 518,
        isnet: false,
        licence: "Apache-2.0 (Depth Anything V2 Small, Yang et al. 2024)",
        task: Task::Depth,
        group: Some(Group::Depth),
        about: "Clean edges between near and far, good on most photos. Takes a few seconds per photo.",
    },
    ModelSpec {
        id: "clip-b32-laion",
        label: "CLIP ViT-B-32 LAION",
        file: "clip-vit-b32-laion2b-visual.onnx",
        url: "https://huggingface.co/immich-app/ViT-B-32__laion2b-s34b-b79k/resolve/19a057a0fb927cf239541300e74237cd56c7ffe2/visual/model.onnx",
        companions: &[
            Companion {
                file: "clip-vit-b32-laion2b-textual.onnx",
                url: "https://huggingface.co/immich-app/ViT-B-32__laion2b-s34b-b79k/resolve/19a057a0fb927cf239541300e74237cd56c7ffe2/textual/model.onnx",
                bytes: 254193396,
                sha256: "48c25be37b352398f2533c9426dab6f9340535e14e46f884cc894236a5060722",
            },
            Companion {
                file: "clip-vocab.json",
                url: "https://huggingface.co/immich-app/ViT-B-32__laion2b-s34b-b79k/resolve/19a057a0fb927cf239541300e74237cd56c7ffe2/textual/vocab.json",
                bytes: 862328,
                sha256: "5047b556ce86ccaf6aa22b3ffccfc52d391ea4accdab9c2f2407da5b742d4363",
            },
            Companion {
                file: "clip-merges.txt",
                url: "https://huggingface.co/immich-app/ViT-B-32__laion2b-s34b-b79k/resolve/19a057a0fb927cf239541300e74237cd56c7ffe2/textual/merges.txt",
                bytes: 524619,
                sha256: "9fd691f7c8039210e0fced15865466c65820d09b63988b0174bfe25de299051a",
            },
        ],
        bytes: 351613724,
        sha256: "b9ce24b91a8c62ef8d40ea786051709c93140104cbf2b6b4a2cc270df3838f9c",
        size: 224,
        isnet: false,
        licence: "MIT (LAION CLIP weights; Immich ONNX export; OpenAI tokenizer)",
        task: Task::ImageText,
        group: Some(Group::Tagging),
        about: "Recognises scenes from your descriptions for Smart Sort. A fast local model for speakers, audiences, details and other categories you choose. Downloads include its text model and tokenizer.",
    },
    ModelSpec {
        id: "yunet",
        label: "YuNet",
        file: "face_detection_yunet_2023mar.onnx",
        companions: &[],
        bytes: 232589,
        sha256: "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
        url: "https://huggingface.co/opencv/face_detection_yunet/resolve/3cc26e7f1014a5ee5d74a42acee58bafc9d0a310/face_detection_yunet_2023mar.onnx",
        size: 640,
        isnet: false,
        licence: "MIT (YuNet, Shiqi Yu / OpenCV Zoo)",
        task: Task::FaceDetect,
        group: Some(Group::Faces),
        about: "Finds faces and their landmarks, ready to recognise the same person in other photos. Runs locally on the CPU.",
    },
    ModelSpec {
        id: "sface",
        label: "YuNet + SFace",
        file: "face_recognition_sface_2021dec.onnx",
        companions: &[Companion {
            file: "face_detection_yunet_2023mar.onnx",
            url: "https://huggingface.co/opencv/face_detection_yunet/resolve/3cc26e7f1014a5ee5d74a42acee58bafc9d0a310/face_detection_yunet_2023mar.onnx",
            bytes: 232589,
            sha256: "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
        }],
        bytes: 38696353,
        sha256: "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79",
        url: "https://huggingface.co/opencv/face_recognition_sface/resolve/3d7082438a6e4551e840c9b2bb60b71e8da4b524/face_recognition_sface_2021dec.onnx",
        size: 112,
        isnet: false,
        licence: "Apache-2.0 (SFace, OpenCV Zoo)",
        task: Task::FaceEmbed,
        group: Some(Group::Faces),
        about: "Finds faces and groups photos of the same person for Smart Sort. Includes both face models; runs on the CPU with face data kept in your library.",
    },
    ModelSpec {
        id: "realplksr-2x",
        label: "Faithful · RealPLKSR 2×",
        file: "realplksr-2x.onnx",
        companions: &[],
        bytes: 29627920,
        sha256: "d7abb65092f3808d3aa255ffdab42b1d672883915d90adbdd321204168b9f293",
        url: "https://huggingface.co/darktable-org/upscale-realplksr-onnx/resolve/0bb636eeeed5fffd256571c3cc440d9fdf62467e/onnx/model_x2.onnx",
        size: 512,
        isnet: false,
        licence: "MIT (RealPLKSR, Dongheon Lee et al.; darktable ONNX export)",
        task: Task::Upscale,
        group: None,
        about: "Enlarges clean photos while preserving their detail. Fixed tiles with overlap blending; runs locally on the CPU.",
    },
    ModelSpec {
        id: "realplksr-4x",
        label: "Faithful · RealPLKSR 4×",
        file: "realplksr-4x.onnx",
        companions: &[],
        bytes: 29711010,
        sha256: "8ce692652494e2e5c31e1f7c7ab61eb084e9a450cde727a374f5d6746cfe054b",
        url: "https://huggingface.co/darktable-org/upscale-realplksr-onnx/resolve/0bb636eeeed5fffd256571c3cc440d9fdf62467e/onnx/model_x4.onnx",
        size: 256,
        isnet: false,
        licence: "MIT (RealPLKSR, Dongheon Lee et al.; darktable ONNX export)",
        task: Task::Upscale,
        group: None,
        about: "Enlarges clean photos while preserving their detail. Fixed tiles with overlap blending; runs locally on the CPU.",
    },
    ModelSpec {
        id: "bsrgan-2x",
        label: "Rescue · BSRGAN 2×",
        file: "upscale-bsrgan.dtmodel",
        companions: &[],
        bytes: 124072128,
        sha256: "e90621e12fea12098ad6abd701bf67f50cea6c633bad98a19a4ccebba94404a6",
        url: "https://github.com/darktable-org/darktable-ai/releases/download/release-5.6.0/upscale-bsrgan.dtmodel",
        size: 512,
        isnet: false,
        licence: "Apache-2.0 (BSRGAN, Kai Zhang et al.; darktable ONNX export)",
        task: Task::Upscale,
        group: None,
        about: "Enlarges photos and cleans noise, JPEG artefacts and mild blur. The download includes both scales; runs locally on the CPU.",
    },
    ModelSpec {
        id: "bsrgan-4x",
        label: "Rescue · BSRGAN 4×",
        file: "upscale-bsrgan.dtmodel",
        companions: &[],
        bytes: 124072128,
        sha256: "e90621e12fea12098ad6abd701bf67f50cea6c633bad98a19a4ccebba94404a6",
        url: "https://github.com/darktable-org/darktable-ai/releases/download/release-5.6.0/upscale-bsrgan.dtmodel",
        size: 256,
        isnet: false,
        licence: "Apache-2.0 (BSRGAN, Kai Zhang et al.; darktable ONNX export)",
        task: Task::Upscale,
        group: None,
        about: "Enlarges photos and cleans noise, JPEG artefacts and mild blur. The download includes both scales; runs locally on the CPU.",
    },
    ModelSpec {
        id: denoise::DENOISE_ID,
        label: "RawNIND UtNet2",
        file: "rawdenoise-nind-linear.onnx",
        companions: &[Companion {
            file: "rawdenoise-nind-bayer.onnx",
            url: "https://github.com/darktable-org/darktable-ai/releases/download/release-5.6.0/rawdenoise-nind.dtmodel",
            bytes: 31056425,
            sha256: "da27509dab6a2915da67e988acd86cf71f9d5bbc8d1aa0ed32933578a887b901",
        }],
        bytes: 57700134,
        sha256: "d71b5f1e727c85a359e6f74dca9e2016c9d8fc3e2f7ac3e9b347d80ceca969af",
        url: "https://github.com/darktable-org/darktable-ai/releases/download/release-5.6.0/rawdenoise-nind.dtmodel",
        size: 512,
        isnet: false,
        licence: "GPL-3.0 (RawNIND UtNet2; darktable-ai ONNX export)",
        task: Task::Denoise {
            companion_inners: &["rawdenoise-nind/model_bayer.onnx"],
            inner: "rawdenoise-nind/model_linear.onnx",
            inner_bytes: 31053823,
            inner_sha256: "df957efadcc152c007d5d3b0917bdff9e41c0d4a0efe56584ef30b36393cd181",
        },
        group: Some(Group::RawDenoise),
        about: "Raw denoising and Bayer demosaic require a GPU. Linear Rec.2020 variant for other sensors.",
    },
    ModelSpec {
        id: "denoise-nind",
        label: "NIND UNet",
        file: "denoise-nind.onnx",
        companions: &[],
        bytes: 55008210,
        sha256: "825b3657cbb5193a67432a2f0b44ab86531cc7337f89e8e6c17d93db9665708a",
        url: "https://github.com/darktable-org/darktable-ai/releases/download/release-5.6.0/denoise-nind.dtmodel",
        size: 768,
        isnet: false,
        licence: "GPL-3.0 (NIND UNet; darktable-ai ONNX export)",
        task: Task::Denoise {
            companion_inners: &[],
            inner: "denoise-nind/model.onnx",
            inner_bytes: 59138823,
            inner_sha256: "5d615c5026a3c579455b9082f72b91e109adb54f4125b5b5cde45983bd6776b2",
        },
        group: Some(Group::RgbDenoise),
        about: "Local denoising for JPEG, TIFF and edited RGB images. Requires a GPU.",
    },
    // Greycard's learned raw denoise, one spec per tier: the Bayer network and its X-Trans twin
    // (Greycard's registry.rs, DENOISE_*).
    ModelSpec {
        id: "greycard-denoise-fast-v19",
        label: "Greycard Fast",
        file: "denoise-v19.onnx",
        companions: &[Companion {
            file: "xtrans-fast.onnx",
            url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/39bced6dec9a9d61ff07b888d55c814fa3cc9064/xtrans-fast.onnx",
            bytes: 4959937,
            sha256: "ee4100d7899ee523b73b4c1dcc874455d088969ef04484f3c6f7b3fd34a0138f",
        }],
        bytes: 4932834,
        sha256: "319d024a39d3e31c95e99c91bb5c089691707cbf13f4f077c1c6e49d10235c49",
        url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/0b468a819b7eb3e40280b52d1475713bff3d373b/denoise-v19.onnx",
        size: 1024,
        isnet: false,
        licence: "GPL-3.0-or-later (Greycard denoise, Jess Olmstead)",
        task: Task::MosaicDenoise,
        group: None,
        about: "Greycard's learned raw denoise and demosaic, the speed tier (v19). Bayer and X-Trans raws; runs on ONNX Runtime.",
    },
    ModelSpec {
        id: "greycard-denoise-balanced-v15",
        label: "Greycard Balanced",
        file: "denoise-v15.onnx",
        companions: &[Companion {
            file: "xtrans-balanced.onnx",
            url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/39bced6dec9a9d61ff07b888d55c814fa3cc9064/xtrans-balanced.onnx",
            bytes: 9071315,
            sha256: "4e171a34abda0cfd2db683138e8b459b9ce3227b2ab494a361a4cf10cb271ed5",
        }],
        bytes: 9037296,
        sha256: "f5845119e0b0ee63c57aad38129aed1c8925e60ec9b7838c6b7a0fa23a84a546",
        url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/0b468a819b7eb3e40280b52d1475713bff3d373b/denoise-v15.onnx",
        size: 1024,
        isnet: false,
        licence: "GPL-3.0-or-later (Greycard denoise, Jess Olmstead)",
        task: Task::MosaicDenoise,
        group: None,
        about: "Greycard's learned raw denoise and demosaic, the middle tier (v15). Bayer and X-Trans raws; runs on ONNX Runtime.",
    },
    ModelSpec {
        id: "greycard-denoise-best-v20",
        label: "Greycard Best",
        file: "denoise-v20.onnx",
        companions: &[Companion {
            file: "xtrans-best.onnx",
            url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/39bced6dec9a9d61ff07b888d55c814fa3cc9064/xtrans-best.onnx",
            bytes: 20345043,
            sha256: "3b483e25841561db314c9f864df3c6179271a9c278f18bdf83e25d9ac02654f0",
        }],
        bytes: 20297204,
        sha256: "c20aed71a45b2a984570e09d8456c54ce8eff43a334b54c7ebb480c21518f9be",
        url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/0b468a819b7eb3e40280b52d1475713bff3d373b/denoise-v20.onnx",
        size: 1024,
        isnet: false,
        licence: "GPL-3.0-or-later (Greycard denoise, Jess Olmstead)",
        task: Task::MosaicDenoise,
        group: None,
        about: "Greycard's learned raw denoise and demosaic, the quality tier (v20). Bayer and X-Trans raws; runs on ONNX Runtime.",
    },
];

pub fn spec(id: &str) -> Option<&'static ModelSpec> {
    MODELS.iter().find(|m| m.id == id)
}

/// Runs the model; `stop()` is asked before every graph node and `true` ends the run with
/// [`Cancelled`].
type Runner = dyn Fn(Tensor, &dyn Fn() -> bool) -> TractResult<TVec<TValue>> + Send + Sync;

// A run stopped through its cancel flag ends with the shared job `Cancelled` (see `is_cancelled`).
// The `&AtomicBool` cancel arguments below take a job's `JobCtl::cancel_flag()`.
use lightcraft_sysmem::jobs::Cancelled;

/// Did `e` come from a cancelled run?
pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<Cancelled>())
}

/// Run `plan`, asking `stop()` before each node (model stage): a cancel stops the work within one
/// stage instead of after the whole network. API: tract-core 0.23.8 `SimpleState::run_plan_with_eval`.
fn run_checked(plan: &Arc<TypedRunnableModel>, inputs: TVec<TValue>, stop: &dyn Fn() -> bool) -> TractResult<TVec<TValue>> {
    let mut state = plan.spawn()?;
    cpu_compute(|| {
        state.run_plan_with_eval(inputs, |ctx, op_state, node, input| {
            if stop() {
                return Err(anyhow::Error::new(Cancelled));
            }
            tract_onnx::tract_core::plan::eval(ctx, op_state, node, input)
        })
    })
}

/// `Err(Cancelled)` once `stop()` says so.
fn check(stop: &dyn Fn() -> bool) -> Result<()> {
    if stop() { Err(anyhow::Error::new(Cancelled)) } else { Ok(()) }
}

fn never() -> bool {
    false
}

/// Subject output contract. Custom IS-Net/U²-Net style models use min–max;
/// BiRefNet's map is a probability once through its sigmoid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Post {
    MinMax,
    Probability,
}

/// How to run a model: official or custom.
#[derive(Clone, Debug, PartialEq)]
struct Config {
    id: String,
    size: usize,
    norm: Norm,
    task: Task,
    post: Post,
    activation: Activation,
    /// Depth models: the output is metric depth (larger = farther), not inverse depth.
    metric: bool,
    /// Depth Anything V2: a flexible-input export sees the photo with its own aspect ratio.
    keeps_aspect: bool,
    /// Runs on ONNX Runtime only, on its providers other than Core ML (BiRefNet).
    onnx_only: bool,
}

impl Config {
    fn of_spec(spec: &ModelSpec) -> Self {
        let birefnet = subject::is_birefnet(spec.id);
        Self {
            id: spec.id.to_owned(),
            size: spec.size,
            norm: if spec.isnet { Norm::IsNet } else { Norm::ImageNet },
            task: spec.task,
            post: if birefnet { Post::Probability } else { Post::MinMax },
            activation: if birefnet { Activation::Logits } else { Activation::Probability },
            metric: false,
            keeps_aspect: spec.task == Task::Depth,
            onnx_only: birefnet,
        }
    }
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

/// `model` computing in f32: half-precision exports (`model_fp16.onnx`) then take and return f32
/// like every other model. Models without f16 tensors are left as they are.
fn in_f32(model: TypedModel) -> Result<TypedModel> {
    use tract_onnx::tract_core::transform::{NodeFilter, build_float_translator};
    let half = model.nodes.iter().any(|n| n.outputs.iter().any(|o| o.fact.datum_type == DatumType::F16));
    if !half {
        return Ok(model);
    }
    build_float_translator(DatumType::F16, DatumType::F32, NodeFilter::default()).transform_into(model)
}

/// A loaded model, ready to run (cheap to clone).
#[derive(Clone)]
pub struct Segmenter {
    cfg: Config,
    run: Arc<Runner>,
    /// The model takes any input size and keeps the photo's aspect ratio ([`depth_input`]).
    flexible: bool,
    /// tract's plans of a flexible model, by input size.
    plans: Option<Arc<Plans>>,
    /// A scene model's models folder, where SAM 2.1 is looked for to trace the sky's outline.
    models_dir: Option<PathBuf>,
}

/// Depth Anything V2's patch: its flexible export takes sides that are multiples of it.
const DEPTH_PATCH: usize = 14;

/// The input (height, width) a flexible depth model gets for a `w × h` photo, as the model's
/// reference preprocessing sizes it: the short side at `s`, the long side keeping the aspect ratio
/// (a multiple of the patch, at most twice the short side).
fn depth_input(s: usize, w: usize, h: usize) -> (usize, usize) {
    let aspect = (w.max(h) as f64 / w.min(h).max(1) as f64).min(2.0);
    let long = (((s as f64 * aspect) / DEPTH_PATCH as f64).round() as usize * DEPTH_PATCH).max(s);
    if w >= h { (s, long) } else { (long, s) }
}

/// `model` planned for one `th × tw` input of type `input`.
fn plan_at(model: InferenceModel, input: DatumType, th: usize, tw: usize) -> Result<Arc<TypedRunnableModel>> {
    in_f32(model.with_input_fact(0, InferenceFact::dt_shape(input, tvec!(1, 3, th, tw)))?.into_typed()?)?.into_optimized()?.into_runnable()
}

/// A flexible-input model's plans, built for an input size when it is first needed (the most
/// recently used first, a few at most).
struct Plans {
    model: InferenceModel,
    input: DatumType,
    built: std::sync::Mutex<Vec<((usize, usize), Arc<TypedRunnableModel>)>>,
}

impl Plans {
    /// The plan for a `(height, width)` input. Planning takes seconds and runs outside the lock,
    /// so a run at a size already planned is not held up.
    fn at(&self, size: (usize, usize)) -> Result<Arc<TypedRunnableModel>> {
        let built = || self.built.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        {
            let mut plans = built();
            if let Some(i) = plans.iter().position(|(at, _)| *at == size) {
                let hit = plans.remove(i);
                plans.insert(0, hit.clone());
                return Ok(hit.1);
            }
        }
        let plan = plan_at(self.model.clone(), self.input, size.0, size.1)?;
        let mut plans = built();
        plans.retain(|(at, _)| *at != size);
        plans.insert(0, (size, plan.clone()));
        plans.truncate(3);
        Ok(plan)
    }
}

impl std::fmt::Debug for Segmenter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Segmenter").field("model", &self.cfg.id).finish()
    }
}

/// The map's height and width when it is a single map: `[n, 1, h, w]`, `[n, h, w]` or `[h, w]`.
fn single_map(shape: &[usize]) -> Option<(usize, usize)> {
    match shape {
        [_, 1, h, w] | [_, h, w] | [h, w] => Some((*h, *w)),
        _ => None,
    }
}

impl Segmenter {
    pub fn load(spec: &ModelSpec, path: &Path) -> Result<Self> {
        Self::load_cfg(Config::of_spec(spec), path)
    }

    /// On ONNX Runtime when it is there and opens the model, else on tract; an ONNX-only model
    /// fails with the reason ONNX Runtime is missing.
    fn load_cfg(cfg: Config, path: &Path) -> Result<Self> {
        admit(&cfg)?;
        if cfg.onnx_only {
            let rt = ort::runtime()?;
            let session = ort::Session::open_on(rt, path.to_owned(), &cfg.id, &ort::without_core_ml(rt.providers()))?;
            return Ok(Self::on_ort(cfg, Arc::new(session)));
        }
        if cfg.task == Task::Scene {
            let session = Arc::new(ort::required(path.to_owned(), &cfg.id)?);
            let run = move |t: Tensor, stop: &dyn Fn() -> bool| -> TractResult<TVec<TValue>> {
                let shape: Vec<i64> = t.shape().iter().map(|d| *d as i64).collect();
                let out = session.run_named(
                    &[ort::Tensor { name: sky::INPUT, data: ort::Data::F32(t.try_as_plain_ram()?.as_slice::<f32>()?), shape: &shape }],
                    &sky::OUTPUTS,
                    stop,
                )?;
                out.into_iter().map(|o| Ok(Tensor::from_shape(&o.shape, &o.data)?.into())).collect()
            };
            // `<models>/segmentation/<file>`
            let models_dir = path.parent().and_then(Path::parent).map(Path::to_owned);
            return Ok(Self { cfg, run: Arc::new(run), flexible: false, plans: None, models_dir });
        }
        match ort::session(path.to_owned(), &cfg.id) {
            Some(session) => Ok(Self::on_ort(cfg, Arc::new(session))),
            None => Self::on_tract(cfg, |onnx| onnx.model_for_path(path).with_context(|| format!("Could not read the segmentation model {}", path.display()))),
        }
    }

    fn load_cfg_with(cfg: Config, load: impl FnOnce(tract_onnx::Onnx) -> Result<InferenceModel>) -> Result<Self> {
        admit(&cfg)?;
        Self::on_tract(cfg, load)
    }

    fn on_ort(cfg: Config, session: Arc<ort::Session>) -> Self {
        let flexible = cfg.keeps_aspect && session.input_dims(0).get(2..4).is_some_and(|hw| hw.iter().all(|d| *d < 0));
        let run = move |t: Tensor, stop: &dyn Fn() -> bool| -> TractResult<TVec<TValue>> {
            let shape: Vec<i64> = t.shape().iter().map(|d| *d as i64).collect();
            let out = session.run(&[ort::Input { data: t.try_as_plain_ram()?.as_slice::<f32>()?, shape: &shape }], stop)?;
            Ok(tvec!(Tensor::from_shape(&out.shape, &out.data)?.into()))
        };
        Self { cfg, run: Arc::new(run), flexible, plans: None, models_dir: None }
    }

    fn on_tract(cfg: Config, load: impl FnOnce(tract_onnx::Onnx) -> Result<InferenceModel>) -> Result<Self> {
        init_executor();
        let s = cfg.size;
        // the dynamic-shape depth export declares symbolic intermediate shapes that conflict
        // with the fixed input: let tract infer them
        let depth = cfg.task == Task::Depth;
        let model = load(tract_onnx::onnx().with_ignore_value_info(depth).with_ignore_output_shapes(depth || cfg.task == Task::Subject))?;
        let fact = model.input_fact(0)?;
        let input = fact.datum_type.concretize().unwrap_or(DatumType::F32);
        let flexible = cfg.keeps_aspect && [2, 3].iter().all(|i| fact.shape.dim(*i).and_then(|d| d.concretize()).and_then(|d| d.to_i64().ok()).is_none());
        if !flexible {
            let plan = plan_at(model, input, s, s)?;
            return Ok(Self {
                cfg,
                run: Arc::new(move |t: Tensor, stop: &dyn Fn() -> bool| run_checked(&plan, tvec!(t.into()), stop)),
                flexible: false,
                plans: None,
                models_dir: None,
            });
        }
        let plans = Arc::new(Plans { model, input, built: Default::default() });
        let at = plans.clone();
        let run = move |t: Tensor, stop: &dyn Fn() -> bool| {
            let size = (t.shape().get(2).copied().unwrap_or(s), t.shape().get(3).copied().unwrap_or(s));
            run_checked(&at.at(size)?, tvec!(t.into()), stop)
        };
        Ok(Self { cfg, run: Arc::new(run), flexible: true, plans: Some(plans), models_dir: None })
    }

    /// The input (height, width) this model gets for a `w × h` photo.
    fn input_size(&self, w: usize, h: usize) -> (usize, usize) {
        if self.flexible { depth_input(self.cfg.size, w, h) } else { (self.cfg.size, self.cfg.size) }
    }

    /// The model's id (an official id, or `custom:<file>`).
    pub fn id(&self) -> &str {
        &self.cfg.id
    }

    /// The model input for an RGBA8 image: premultiplied resize to the model's square size,
    /// normalised.
    fn input(&self, rgba: &[u8], w: usize, h: usize, peak_scaled: bool) -> Result<tract_ndarray::Array4<f32>> {
        self.input_at(rgba, w, h, peak_scaled, (self.cfg.size, self.cfg.size))
    }

    /// [`Segmenter::input`] at `th × tw`.
    fn input_at(&self, rgba: &[u8], w: usize, h: usize, peak_scaled: bool, (th, tw): (usize, usize)) -> Result<tract_ndarray::Array4<f32>> {
        if rgba.len() != w * h * 4 || w == 0 || h == 0 {
            bail!("image buffer size mismatch");
        }
        let small = resize_premultiplied(rgba, w, h, tw, th);
        let peak = if peak_scaled { small.iter().flat_map(|p| [p[0], p[1], p[2]]).fold(1e-6f32, f32::max) } else { 1.0 };
        let (mean, std) = self.cfg.norm.mean_std();
        Ok(tract_ndarray::Array4::from_shape_fn((1, 3, th, tw), |(_, c, y, x)| (small[y * tw + x][c] / peak - mean[c]) / std[c]))
    }

    /// Foreground probability (0–1) for an RGBA8 image, at the image's size. `None` when the model
    /// sees no clear subject.
    pub fn predict(&self, rgba: &[u8], w: usize, h: usize) -> Result<Option<Vec<f32>>> {
        self.predict_checked(rgba, w, h, &never)
    }

    /// [`Segmenter::predict`] that stops within one model stage once `cancel` is set, with an
    /// error for which [`is_cancelled`] is true.
    pub fn predict_with_cancel(&self, rgba: &[u8], w: usize, h: usize, cancel: &AtomicBool) -> Result<Option<Vec<f32>>> {
        self.predict_checked(rgba, w, h, &|| cancel.load(Ordering::Relaxed))
    }

    fn predict_checked(&self, rgba: &[u8], w: usize, h: usize, stop: &dyn Fn() -> bool) -> Result<Option<Vec<f32>>> {
        check(stop)?;
        let input = self.input(rgba, w, h, self.cfg.post == Post::MinMax)?;
        let out = estimate::run(&self.cfg.id, (self.cfg.size * self.cfg.size) as u64, || (self.run)(input.into(), stop))?;
        check(stop)?;
        let map = out[0].to_plain_array_view::<f32>()?;
        let Some((oh, ow)) = single_map(map.shape()) else { bail!("The model's output {:?} isn't a single map", map.shape()) };
        let mut vals: Vec<f32> = map.iter().copied().collect();
        if vals.len() < oh * ow || oh * ow == 0 {
            bail!("unexpected model output");
        }
        vals.truncate(oh * ow);
        if self.cfg.activation == Activation::Logits {
            vals.iter_mut().for_each(|v| *v = sigmoid(*v));
        }
        let (lo, hi) = vals.iter().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
        if hi < 0.5 {
            return Ok(None);
        }
        let span = (hi - lo).max(1e-6);
        anyhow::ensure!(vals.iter().all(|v| v.is_finite()), "non-finite subject probability");
        let norm: Vec<f32> = vals
            .iter()
            .map(|v| match self.cfg.post {
                Post::MinMax => (v - lo) / span,
                Post::Probability => v.clamp(0.0, 1.0),
            })
            .collect();
        Ok(Some(upscale(&norm, ow, oh, w, h)))
    }

    /// Sky probability (0–1) for an RGBA8 image, at the image's size (a sky model). Raw
    /// probabilities, not stretched: a photo without sky stays near zero.
    pub fn predict_sky(&self, rgba: &[u8], w: usize, h: usize) -> Result<Vec<f32>> {
        self.predict_sky_checked(rgba, w, h, &[], &never)
    }

    /// [`Segmenter::predict_sky`] that stops within one model stage once `cancel` is set (see
    /// [`Segmenter::predict_with_cancel`]).
    pub fn predict_sky_with_cancel(&self, rgba: &[u8], w: usize, h: usize, cancel: &AtomicBool) -> Result<Vec<f32>> {
        self.predict_sky_checked(rgba, w, h, &[], &|| cancel.load(Ordering::Relaxed))
    }

    /// [`Segmenter::predict_sky_with_cancel`] corrected by a person's `picks`: points in image
    /// fractions on sky the model missed (positive) or on what is not sky (see [`sky::outline`]).
    /// Only the official scene model takes picks; a custom sky model ignores them.
    pub fn predict_sky_picked(&self, rgba: &[u8], w: usize, h: usize, picks: &[([f32; 2], bool)], cancel: &AtomicBool) -> Result<Vec<f32>> {
        self.predict_sky_checked(rgba, w, h, picks, &|| cancel.load(Ordering::Relaxed))
    }

    fn predict_sky_checked(&self, rgba: &[u8], w: usize, h: usize, picks: &[([f32; 2], bool)], stop: &dyn Fn() -> bool) -> Result<Vec<f32>> {
        if self.cfg.task == Task::Scene {
            return self.sky_in(&self.labels(rgba, w, h, stop)?, picks, stop);
        }
        let Task::Sky { classes, class, margin } = self.cfg.task else { bail!("not a sky model") };
        anyhow::ensure!(classes > 0 && class < classes, "sky class is outside the model output");
        check(stop)?;
        let input = self.input(rgba, w, h, false)?;
        let out = estimate::run(&self.cfg.id, (self.cfg.size * self.cfg.size) as u64, || (self.run)(input.into(), stop))?;
        check(stop)?;
        let map = out[0].to_plain_array_view::<f32>()?;
        let shape = map.shape().to_vec();
        let (oh, ow) = match shape.as_slice() {
            [_, c, oh, ow] if *c == classes => (*oh, *ow),
            other => bail!("unexpected sky model output {other:?}"),
        };
        let vals: Vec<f32> = map.iter().copied().collect();
        let plane = oh * ow;
        let logits = self.cfg.activation == Activation::Logits;
        let prob: Vec<f32> = if classes == 1 {
            vals[..plane].iter().map(|v| if logits { sigmoid(*v) } else { v.clamp(0.0, 1.0) }).collect()
        } else {
            // class probabilities lead each other by their log ratio, as logits do by their difference
            let logit = |v: f32| if logits { v } else { v.max(1e-6).ln() };
            (0..plane)
                .map(|i| {
                    let sky = logit(vals[class * plane + i]);
                    let other = (0..classes).filter(|c| *c != class).map(|c| logit(vals[c * plane + i])).fold(f32::MIN, f32::max);
                    sigmoid(sky - other - margin)
                })
                .collect()
        };
        Ok(upscale(&prob, ow, oh, w, h))
    }

    /// A landscape part's coverage (0–1) for an RGBA8 image, at the image's size (the scene
    /// model): nothing where the photo has none of it. Stops once `cancel` is set (see
    /// [`Segmenter::predict_with_cancel`]).
    pub fn predict_landscape_with_cancel(&self, rgba: &[u8], w: usize, h: usize, part: landscape::Part, cancel: &AtomicBool) -> Result<Vec<f32>> {
        self.landscape_part(&self.landscape_labels(rgba, w, h, cancel)?, part, cancel)
    }

    /// The scene model's labels of an RGBA8 image, kept to make its sky and each of its
    /// landscape's parts without running the model again: what the Landscape menu offers
    /// ([`landscape::Labels::offers`]). Stops once `cancel` is set.
    pub fn landscape_labels(&self, rgba: &[u8], w: usize, h: usize, cancel: &AtomicBool) -> Result<landscape::Labels> {
        self.labels(rgba, w, h, &|| cancel.load(Ordering::Relaxed))
    }

    /// A landscape part's coverage (0–1) at the labelled photo's size, made from its `labels`:
    /// nothing where the photo has none of it. Stops once `cancel` is set.
    pub fn landscape_part(&self, labels: &landscape::Labels, part: landscape::Part, cancel: &AtomicBool) -> Result<Vec<f32>> {
        let stop = || cancel.load(Ordering::Relaxed);
        let (frame, size) = (labels.frame(), labels.size());
        let sky = if part == landscape::Part::Foliage { self.found_sky(&labels.scene, &frame, &[], size, &stop)? } else { None };
        check(&stop)?;
        Ok(landscape::find(&labels.scene, part, &frame, size, sky.as_deref()).unwrap_or_else(|why| {
            log::info!("{}: no {} ({why:?})", self.cfg.id, part.key());
            vec![0.0; size.0 * size.1]
        }))
    }

    /// The sky's coverage (0–1) at the labelled photo's size, made from its `labels` and corrected
    /// by `picks` (see [`Segmenter::predict_sky_picked`]): nothing where the gate finds no sky.
    /// Stops once `cancel` is set.
    pub fn sky_of(&self, labels: &landscape::Labels, picks: &[([f32; 2], bool)], cancel: &AtomicBool) -> Result<Vec<f32>> {
        self.sky_in(labels, picks, &|| cancel.load(Ordering::Relaxed))
    }

    fn sky_in(&self, labels: &landscape::Labels, picks: &[([f32; 2], bool)], stop: &dyn Fn() -> bool) -> Result<Vec<f32>> {
        let (w, h) = labels.size();
        Ok(self.found_sky(&labels.scene, &labels.frame(), picks, (w, h), stop)?.unwrap_or_else(|| vec![0.0; w * h]))
    }

    fn labels(&self, rgba: &[u8], w: usize, h: usize, stop: &dyn Fn() -> bool) -> Result<landscape::Labels> {
        ensure!(self.cfg.task == Task::Scene, "Landscape masks need the official EoMT-S model; a custom sky model finds only the sky");
        let (scene, preview) = self.scene(rgba, w, h, stop)?;
        Ok(landscape::Labels { scene, preview, linear: linear_rgb(rgba, w, h) })
    }

    /// The scene model's labels of an RGBA8 image, made on a preview at most [`SCENE_PREVIEW`]
    /// on its long side, and that preview (0–255).
    fn scene(&self, rgba: &[u8], w: usize, h: usize, stop: &dyn Fn() -> bool) -> Result<(landscape::Scene, Vec<[f32; 3]>)> {
        ensure!(rgba.len() == w * h * 4 && w > 0 && h > 0, "image buffer size mismatch");
        check(stop)?;
        let s = (SCENE_PREVIEW as f64 / w.max(h) as f64).min(1.0);
        let (pw, ph) = (((w as f64 * s).round() as usize).max(1), ((h as f64 * s).round() as usize).max(1));
        let preview: Vec<[f32; 3]> = resize_premultiplied(rgba, w, h, pw, ph).into_iter().map(|p| p.map(|v| v * 255.0)).collect();
        let boxed = sky::letterbox(&preview, pw, ph);
        let input = tract_ndarray::Array4::from_shape_vec((1, 3, sky::SIZE, sky::SIZE), boxed.planes)?;
        let out = estimate::run(&self.cfg.id, (sky::SIZE * sky::SIZE) as u64, || (self.run)(input.into(), stop))?;
        check(stop)?;
        ensure!(out.len() == 2, "the scene model gave {} outputs", out.len());
        let take = |t: &TValue| -> Result<Vec<f32>> { Ok(t.to_plain_array_view::<f32>()?.iter().copied().collect()) };
        let logits = sky::Logits::checked(take(&out[0])?, take(&out[1])?)?;
        Ok((landscape::Scene::of(sky::labeled(&logits, (boxed.width, boxed.height), pw, ph)), preview))
    }

    /// The sky's matte at `size`, traced by SAM 2.1 when it is installed and runs, with `picks`;
    /// `None` when the gate finds no sky.
    fn found_sky(
        &self,
        scene: &landscape::Scene,
        frame: &sky::Frame,
        picks: &[([f32; 2], bool)],
        size: (usize, usize),
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<f32>>> {
        let (pw, ph) = (scene.prior.width, scene.prior.height);
        let sam = match self.models_dir.as_deref().map(sam::shared) {
            Some(Ok(sam)) => sam,
            Some(Err(e)) => {
                log::warn!("Sky: SAM 2.1 is not used ({e:#}); the scene labels are the outline");
                None
            }
            None => None,
        };
        let mut embedding = None;
        let mut decode = |sam: &sam::Sam, prompts: &[sam::Prompt]| -> Result<Vec<f32>> {
            if embedding.is_none() {
                embedding = Some(sam.embed(frame.preview, pw, ph, stop)?);
            }
            let mask = sam.decode(embedding.as_ref().context("embedded above")?, prompts, stop)?;
            Ok(sam::to_image(&mask, pw, ph))
        };
        let mut traced = sam.as_deref().map(|sam| move |prompts: &[sam::Prompt]| decode(sam, prompts));
        let found = sky::find(&scene.prior, frame, picks, traced.as_mut().map(|d| d as &mut sky::Decode), size);
        check(stop)?;
        Ok(found.inspect_err(|why| log::info!("{}: no sky ({why})", self.cfg.id)).ok())
    }

    /// [`Segmenter::predict_depth`] that stops within one model stage once `cancel` is set (see
    /// [`Segmenter::predict_with_cancel`]).
    pub fn predict_depth_with_cancel(&self, rgba: &[u8], w: usize, h: usize, cancel: &AtomicBool) -> Result<Vec<f32>> {
        self.predict_depth_checked(rgba, w, h, &|| cancel.load(Ordering::Relaxed))
    }

    /// Relative nearness (0 = farthest, 1 = nearest in the photo) for an RGBA8 image, at the
    /// image's size (a depth model). A flexible-input model sees the photo in its own aspect ratio,
    /// a fixed one squeezed to its square input; its relative inverse depth (a metric model's
    /// depth inverted first; no depth reads as farthest) is min–max stretched (it has no absolute
    /// scale).
    pub fn predict_depth(&self, rgba: &[u8], w: usize, h: usize) -> Result<Vec<f32>> {
        self.predict_depth_checked(rgba, w, h, &never)
    }

    fn predict_depth_checked(&self, rgba: &[u8], w: usize, h: usize, stop: &dyn Fn() -> bool) -> Result<Vec<f32>> {
        if self.cfg.task != Task::Depth {
            bail!("not a depth model");
        }
        check(stop)?;
        let size = self.input_size(w, h);
        let units = (size.0 * size.1) as u64;
        // planned before the run: the CPU estimate calibrates on inference alone
        if self.flexible {
            estimate::estimate(&self.cfg.id, units).check()?;
            if let Some(plans) = &self.plans {
                plans.at(size)?;
            }
            check(stop)?;
        }
        let input = self.input_at(rgba, w, h, false, size)?;
        let out = estimate::run(&self.cfg.id, units, || (self.run)(input.into(), stop))?;
        check(stop)?;
        let map = out[0].to_plain_array_view::<f32>()?;
        let Some((oh, ow)) = single_map(map.shape()) else { bail!("unexpected depth model output {:?}", map.shape()) };
        let mut vals: Vec<f32> = map.iter().copied().collect();
        if vals.len() < oh * ow || oh * ow == 0 {
            bail!("unexpected depth model output");
        }
        vals.truncate(oh * ow);
        if self.cfg.metric {
            vals.iter_mut().for_each(|v| *v = if v.is_finite() && *v > 0.0 { 1.0 / v.max(1e-6) } else { 0.0 });
        }
        let (lo, hi) = vals.iter().filter(|v| v.is_finite()).fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
        if hi <= lo {
            return Ok(vec![0.5; w * h]);
        }
        let norm: Vec<f32> = vals.iter().map(|v| if v.is_finite() { (v - lo) / (hi - lo) } else { 0.0 }).collect();
        Ok(upscale(&norm, ow, oh, w, h))
    }
}

/// The long side of the preview the scene model, SAM's outline and the matte's trimap work at.
const SCENE_PREVIEW: usize = 2048;

/// An RGBA8 image's linear sRGB values.
fn linear_rgb(rgba: &[u8], w: usize, h: usize) -> li_matte::RgbImage<'static> {
    let px = rgba.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2]].map(li_color::transfer::decode_srgb8)).collect::<Vec<_>>();
    li_matte::RgbImage { w, h, px: std::borrow::Cow::Owned(px) }
}

/// Refuses what [`Segmenter`] does not run, and what would take too long on this CPU.
fn admit(cfg: &Config) -> Result<()> {
    if matches!(
        cfg.task,
        Task::ImageText
            | Task::FaceDetect
            | Task::FaceEmbed
            | Task::Upscale
            | Task::Inpaint
            | Task::Phrase
            | Task::Denoise { .. }
            | Task::MosaicDenoise
            | Task::Objects
    ) {
        bail!("use the dedicated embedding or face inference API");
    }
    estimate::estimate(&cfg.id, (cfg.size as u64).saturating_mul(cfg.size as u64)).check()
}

/// Area-filtered, premultiplied (transparent reads as black) resize to `tw × th`, values 0–1.
fn resize_premultiplied(rgba: &[u8], w: usize, h: usize, tw: usize, th: usize) -> Vec<[f32; 3]> {
    let mut out = vec![[0.0f32; 3]; tw * th];
    for ty in 0..th {
        let (y0, y1) = (ty * h / th, (((ty + 1) * h).div_ceil(th)).min(h).max(ty * h / th + 1));
        for tx in 0..tw {
            let (x0, x1) = (tx * w / tw, (((tx + 1) * w).div_ceil(tw)).min(w).max(tx * w / tw + 1));
            let mut acc = [0.0f32; 3];
            let mut n = 0.0f32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y * w + x) * 4;
                    let a = rgba[i + 3] as f32 / 255.0;
                    for c in 0..3 {
                        acc[c] += rgba[i + c] as f32 / 255.0 * a;
                    }
                    n += 1.0;
                }
            }
            out[ty * tw + tx] = acc.map(|v| v / n.max(1.0));
        }
    }
    out
}

/// Bilinear upscale of a `sw × sh` map to `w × h`.
pub fn upscale(src: &[f32], sw: usize, sh: usize, w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; w * h];
    for y in 0..h {
        let fy = ((y as f32 + 0.5) * sh as f32 / h as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
        let (y0, ty) = (fy.floor() as usize, fy.fract());
        let y1 = (y0 + 1).min(sh - 1);
        for x in 0..w {
            let fx = ((x as f32 + 0.5) * sw as f32 / w as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let (x0, tx) = (fx.floor() as usize, fx.fract());
            let x1 = (x0 + 1).min(sw - 1);
            let a = src[y0 * sw + x0] * (1.0 - tx) + src[y0 * sw + x1] * tx;
            let b = src[y1 * sw + x0] * (1.0 - tx) + src[y1 * sw + x1] * tx;
            out[y * w + x] = a * (1.0 - ty) + b * ty;
        }
    }
    out
}

/// The object under a click: the 8-connected region of the probability map (≥ 0.5) containing
/// `(cx, cy)`; `None` when the click is on background.
pub fn object_at(prob: &[f32], w: usize, h: usize, cx: usize, cy: usize) -> Option<Vec<f32>> {
    if cx >= w || cy >= h || prob[cy * w + cx] < 0.5 {
        return None;
    }
    let mut keep = vec![false; w * h];
    let mut stack = vec![(cx, cy)];
    keep[cy * w + cx] = true;
    while let Some((x, y)) = stack.pop() {
        for dy in -1i64..=1 {
            for dx in -1i64..=1 {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                    continue;
                }
                let j = ny as usize * w + nx as usize;
                if !keep[j] && prob[j] >= 0.5 {
                    keep[j] = true;
                    stack.push((nx as usize, ny as usize));
                }
            }
        }
    }
    // Keep the soft edge of the region: soft values touching it stay, the rest go.
    Some((0..w * h).map(|i| if keep[i] { prob[i] } else { 0.0 }).collect())
}

/// Where segmentation models live: `<models>/segmentation/<file>`.
pub fn model_path(models_dir: &Path, spec: &ModelSpec) -> std::path::PathBuf {
    companion_path(models_dir, spec.file)
}

pub fn companion_path(models_dir: &Path, file: &str) -> std::path::PathBuf {
    models_dir.join("segmentation").join(file)
}

impl ModelSpec {
    /// Main weights first, then all companion files, in download order.
    pub fn files(&self) -> impl Iterator<Item = Companion> + '_ {
        let (bytes, sha256) = match self.task {
            Task::Denoise { inner_bytes, inner_sha256, .. } => (inner_bytes, inner_sha256),
            _ => (self.bytes, self.sha256),
        };
        std::iter::once(Companion { file: self.file, url: self.url, bytes, sha256 }).chain(self.companions.iter().copied())
    }

    /// The page of the repository the model comes from, which states its licence: the Hugging
    /// Face model or the GitHub repository its `url` is in (`None` for other hosts).
    pub fn page(&self) -> Option<String> {
        let mut parts = self.url.strip_prefix("https://")?.split('/');
        let host = parts.next().filter(|h| matches!(*h, "huggingface.co" | "github.com"))?;
        let (owner, repo) = (parts.next()?, parts.next()?);
        Some(format!("https://{host}/{owner}/{repo}"))
    }

    pub fn download_bytes(&self) -> u64 {
        if matches!(self.task, Task::Denoise { .. }) { self.bytes } else { self.files().map(|f| f.bytes).sum() }
    }
}

// which model runs

#[derive(Clone, Debug, PartialEq, Eq)]
struct ArtifactIdentity {
    path: PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    change: (u64, u64, i64, i64),
}

impl ArtifactIdentity {
    fn read(path: &Path) -> std::io::Result<Self> {
        let path = std::fs::canonicalize(path)?;
        let meta = std::fs::metadata(&path)?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            path,
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            change: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

/// The exact artifact and settings captured when an operation starts. Changing the global
/// model folder cannot redirect an in-flight request or reuse another artifact's probability map.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelSnapshot {
    /// Cache key: changes when the model or its settings do.
    key: String,
    path: PathBuf,
    cfg: Config,
    in_use: InUse,
    artifact: ArtifactIdentity,
}

impl ModelSnapshot {
    fn new(key: String, path: PathBuf, cfg: Config, in_use: InUse) -> Option<Self> {
        let artifact = ArtifactIdentity::read(&path).ok()?;
        Some(Self { key, path: artifact.path.clone(), cfg, in_use, artifact })
    }

    pub fn in_use(&self) -> &InUse {
        &self.in_use
    }

    pub fn is_current(&self) -> bool {
        ArtifactIdentity::read(&self.path).is_ok_and(|identity| identity == self.artifact)
    }

    /// The loaded model. `Ok(None)`: the file changed since the snapshot; `Err`: it failed to
    /// load or would take too long on this CPU.
    pub fn segmenter(&self) -> Result<Option<Segmenter>> {
        let slot = match self.cfg.task {
            Task::Subject => &SUBJECT,
            Task::Sky { .. } | Task::Scene => &SKY,
            Task::Depth => &DEPTH,
            _ => return Ok(None),
        };
        cached(self.clone(), slot)
    }
}

pub fn snapshot(group: Group, models_dir: &Path) -> Option<ModelSnapshot> {
    active(group, models_dir)
}

fn active(group: Group, models_dir: &Path) -> Option<ModelSnapshot> {
    if let Some(c) = custom(models_dir, group) {
        let len = std::fs::metadata(c.path(models_dir)).map(|m| m.len()).unwrap_or(0);
        let key = format!("custom:{}:{}:{}:{}:{}:{}:{len}", c.file, c.size, c.norm.key(), c.classes, c.class, c.activation.key());
        return ModelSnapshot::new(key, c.path(models_dir), c.config(), InUse::Custom(c));
    }
    let spec = if group == Group::Subject { subject::spec_for(models_dir) } else { group.official() };
    let path = model_path(models_dir, spec);
    installed_bytes(models_dir, spec)?;
    ModelSnapshot::new(spec.id.to_owned(), path, Config::of_spec(spec), InUse::Official(spec))
}

/// Whether a model is ready for `group` (a custom one, or the installed official one).
pub fn available(group: Group, models_dir: &Path) -> bool {
    active(group, models_dir).is_some()
}

/// A process-wide cache of the loaded depth model.
/// `Ok(None)`: no depth model is installed; `Err`: the one set failed to load.
pub fn shared_depth(models_dir: &Path) -> Result<Option<Segmenter>> {
    active(Group::Depth, models_dir).map_or(Ok(None), |a| cached(a, &DEPTH))
}

/// A process-wide cache of the loaded subject model (loading takes a moment).
/// `Ok(None)`: no subject model is installed; `Err`: the one set failed to load.
pub fn shared(models_dir: &Path) -> Result<Option<Segmenter>> {
    active(Group::Subject, models_dir).map_or(Ok(None), |a| cached(a, &SUBJECT))
}

/// Why the models that run on ONNX Runtime only (Subject, AI Remove) cannot run on this
/// computer, or `None` when they can.
pub fn onnx_runtime_missing() -> Option<String> {
    ort::runtime().err().map(|why| format!("Needs ONNX Runtime: {why}"))
}

/// A process-wide cache of the loaded sky model. `Ok(None)`: none is installed; `Err`: the one
/// set failed to load.
pub fn shared_sky(models_dir: &Path) -> Result<Option<Segmenter>> {
    active(Group::Sky, models_dir).map_or(Ok(None), |a| cached(a, &SKY))
}

type FileStamp = (std::path::PathBuf, u64, Option<std::time::SystemTime>, &'static str);
static VERIFIED_FILES: std::sync::Mutex<Vec<(FileStamp, bool)>> = std::sync::Mutex::new(Vec::new());

fn verified_file(stamp: FileStamp) -> bool {
    use sha2::{Digest, Sha256};
    let mut cache = VERIFIED_FILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, valid)) = cache.iter().find(|(s, _)| *s == stamp) {
        return *valid;
    }
    let valid = if stamp.3.is_empty() {
        true
    } else {
        std::fs::File::open(&stamp.0).is_ok_and(|mut f| {
            let mut digest = Sha256::new();
            std::io::copy(&mut f, &mut digest).is_ok() && format!("{:x}", digest.finalize()) == stamp.3
        })
    };
    // Only keep the current metadata of each file, avoiding growth after repeated reinstalls.
    cache.retain(|(s, _)| s.0 != stamp.0);
    cache.push((stamp, valid));
    valid
}

/// Verified files from an interrupted bundle download can be retained on retry. Metadata
/// invalidates the checksum cache when a file changes, so Settings need not hash weights per frame.
pub fn file_installed(models_dir: &Path, file: Companion) -> bool {
    let path = companion_path(models_dir, file.file);
    let Ok(m) = std::fs::metadata(&path) else {
        return false;
    };
    m.is_file() && m.len() == file.bytes && verified_file((path, m.len(), m.modified().ok(), file.sha256))
}

/// Size of the installed copy of `spec`, when it is installed. Settings paints with it, so the
/// large bundles (restoration, LaMa, SAM 2.1, SAM 3) are only measured here; their loaders hash
/// them with [`verified_bytes`].
pub fn installed_bytes(models_dir: &Path, spec: &ModelSpec) -> Option<u64> {
    bundle_bytes(models_dir, spec, !matches!(spec.task, Task::Denoise { .. } | Task::MosaicDenoise | Task::Inpaint | Task::Objects | Task::Phrase))
}
/// [`installed_bytes`] with every file's hash checked: on the inference or download worker, never
/// the Settings paint thread.
pub fn verified_bytes(models_dir: &Path, spec: &ModelSpec) -> Option<u64> {
    bundle_bytes(models_dir, spec, true)
}
fn bundle_bytes(models_dir: &Path, spec: &ModelSpec, verify: bool) -> Option<u64> {
    let mut total = 0;
    let mut stamp = Vec::new();
    for file in spec.files() {
        let path = companion_path(models_dir, file.file);
        let m = std::fs::metadata(&path).ok()?;
        if !m.is_file() || ((!spec.companions.is_empty() || matches!(spec.task, Task::Upscale | Task::Inpaint | Task::Denoise { .. })) && m.len() != file.bytes)
        {
            return None;
        }
        total += m.len();
        stamp.push((path, m.len(), m.modified().ok(), file.sha256));
    }
    if verify
        && (!spec.companions.is_empty() || matches!(spec.task, Task::Upscale | Task::Inpaint | Task::Denoise { .. }))
        && !stamp.into_iter().all(verified_file)
    {
        return None;
    }
    Some(total)
}

/// Removes an installed model, deleting its file. See [`remove_with`].
pub fn remove(models_dir: &Path, spec: &ModelSpec) -> Result<u64> {
    remove_with(models_dir, spec, &|p| std::fs::remove_file(p))
}

/// Removes an installed model: `dispose` gets its file (to move it to the Trash, or delete it),
/// and the loaded copy is forgotten so nothing keeps using it. Returns the bytes freed (0 when it
/// wasn't installed).
pub fn remove_with(models_dir: &Path, spec: &ModelSpec, dispose: &dyn Fn(&Path) -> std::io::Result<()>) -> Result<u64> {
    let shared = shared_models(spec);
    if shared.iter().any(|other| {
        other.id != spec.id && other.files().any(|file| spec.files().any(|own| own.file == file.file) && companion_path(models_dir, file.file).is_file())
    }) {
        anyhow::bail!("This model shares files with another installed model; remove the shared bundle instead.");
    }
    remove_bundle_with(models_dir, spec, dispose)
}

/// Independent models backed by the same physical files (for example both BSRGAN scales).
/// Components of one grouped function, such as SFace/YuNet, are already a single bundle.
pub fn shared_models(spec: &ModelSpec) -> Vec<&'static ModelSpec> {
    MODELS
        .iter()
        .filter(|other| {
            (other.id == spec.id || spec.group.is_none() || spec.group != other.group) && other.files().any(|a| spec.files().any(|b| a.file == b.file))
        })
        .collect()
}

/// Explicitly remove the whole shared bundle, after showing all affected models to the user.
pub fn remove_bundle_with(models_dir: &Path, spec: &ModelSpec, dispose: &dyn Fn(&Path) -> std::io::Result<()>) -> Result<u64> {
    for other in shared_models(spec) {
        forget(other);
    }
    forget(spec);
    let mut bytes = 0;
    // Also remove a partially installed bundle, so failed downloads can be cleaned up.
    for file in spec.files() {
        let path = companion_path(models_dir, file.file);
        match std::fs::metadata(&path) {
            Ok(m) if m.is_file() => {
                dispose(&path).with_context(|| format!("Could not remove {}", path.display()))?;
                bytes += m.len();
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(bytes)
}

/// Drops the process-wide loaded copy of `spec` (after it is removed).
fn forget(spec: &ModelSpec) {
    if spec.task == Task::Inpaint {
        lama::forget();
    }
    if matches!(spec.task, Task::ImageText) {
        clip::forget();
    }
    if spec.task == Task::Objects {
        sam::forget();
    }
    if spec.task == Task::Phrase {
        sam3::forget();
    }
    if spec.task == Task::MosaicDenoise {
        denoise::greycard::forget();
    }
    for slot in [&SUBJECT, &SKY, &DEPTH] {
        let mut g = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.as_ref().is_some_and(|(key, _)| key.model == spec.id) {
            *g = None;
        }
    }
}

/// Drops the loaded copy of whatever serves `group`.
fn forget_group(group: Group) {
    if group == Group::Tagging {
        clip::forget();
        return;
    }
    if group == Group::Objects {
        sam::forget();
        return;
    }
    let Some(slot) = slot(group) else { return };
    let mut g = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = None;
}

/// Configure tract once, before the first model runs (every loader calls this; the app also calls
/// it at start-up). tract's matrix kernels run on rayon: on whichever pool the calling thread belongs
/// to, i.e. the app's one sized compute pool (`lightcraft_sysmem::init`), or the background pool for
/// indexing. Tile-level `par_iter`s and tract's own parallelism then share one set of threads
/// instead of multiplying (never `Executor::multithread`, which adds a second
/// pool). `LOCAL_IMAGE_SEG_THREADS` is for measurement only: `1` runs tract single-threaded, `n > 1`
/// on a private `n`-thread pool.
/// API: tract-linalg 0.23.8 src/multithread.rs (Executor and set_default_executor).
pub fn init_executor() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use tract_linalg::multithread::{Executor, set_default_executor};
            let measured = std::env::var("LOCAL_IMAGE_SEG_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok());
            let executor = match measured {
                Some(1) => Executor::SingleThread,
                Some(n) if n > 1 => Executor::multithread(n.min(256)),
                _ => Executor::RayonGlobal,
            };
            log::info!(
                "tract executor: {}",
                match measured {
                    Some(1) => "single thread (LOCAL_IMAGE_SEG_THREADS=1)".to_string(),
                    Some(n) if n > 1 => format!("private {n}-thread pool (LOCAL_IMAGE_SEG_THREADS, measurement only)"),
                    _ => format!("shared rayon pool ({} threads)", rayon::current_num_threads()),
                }
            );
            set_default_executor(executor);
        }
    });
}

/// The verified, cached official subject model of the single and batch cutout paths.
/// `Ok(None)`: it is not installed; `Err`: it is installed but failed to load.
pub fn shared_subject(models_dir: &Path) -> Result<Option<Segmenter>> {
    let spec = subject::spec_for(models_dir);
    if !spec.files().all(|file| file_installed(models_dir, file)) {
        return Ok(None);
    }
    let Some(snapshot) = ModelSnapshot::new(spec.id.into(), model_path(models_dir, spec), Config::of_spec(spec), InUse::Official(spec)) else {
        return Ok(None);
    };
    cached(snapshot, &SUBJECT)
}

#[derive(Clone, PartialEq, Eq)]
struct CacheKey {
    model: String,
    artifact: ArtifactIdentity,
}
type Slot = std::sync::Mutex<Option<(CacheKey, Segmenter)>>;
static SUBJECT: Slot = std::sync::Mutex::new(None);
static SKY: Slot = std::sync::Mutex::new(None);
static DEPTH: Slot = std::sync::Mutex::new(None);

fn slot(group: Group) -> Option<&'static Slot> {
    match group {
        Group::Subject => Some(&SUBJECT),
        Group::Sky => Some(&SKY),
        Group::Depth => Some(&DEPTH),
        Group::Objects | Group::Tagging | Group::Faces | Group::RawDenoise | Group::RgbDenoise | Group::Remove | Group::People => None,
    }
}

fn cached(a: ModelSnapshot, slot: &Slot) -> Result<Option<Segmenter>> {
    if !a.is_current() {
        return Ok(None);
    }
    let identity = CacheKey { model: a.key.clone(), artifact: a.artifact.clone() };
    let mut g = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((key, s)) = g.as_ref()
        && *key == identity
    {
        return Ok(Some(s.clone()));
    }
    let s = Segmenter::load_cfg(a.cfg.clone(), &a.path).with_context(|| format!("The {} model failed to load", a.in_use.label()))?;
    if !a.is_current() {
        return Ok(None);
    }
    *g = Some((identity, s.clone()));
    Ok(Some(s))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn ds2_shared_model_removal_requires_explicit_bundle() {
    let dir = std::env::temp_dir().join(format!("ds2-shared-model-{}", std::process::id()));
    let spec = spec("bsrgan-2x").unwrap();
    let path = model_path(&dir, spec);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"shared weights").unwrap();
    assert!(remove(&dir, spec).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"shared weights");
    assert_eq!(shared_models(spec).iter().map(|s| s.id).collect::<Vec<_>>(), ["bsrgan-2x", "bsrgan-4x"]);
    assert_eq!(remove_bundle_with(&dir, spec, &|p| std::fs::remove_file(p)).unwrap(), 14);
    assert!(!path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Lower the tract matmul budget on battery without changing its process-wide executor.
/// The override is scoped to this inference; foreground/global settings stay intact.
pub(crate) fn cpu_compute<R>(f: impl FnOnce() -> R) -> R {
    cpu_compute_policy(lightcraft_sysmem::power::conserving(), f)
}
fn cpu_compute_policy<R>(saving: bool, f: impl FnOnce() -> R) -> R {
    if !saving {
        return f();
    }
    // tract's scoped executor restores TLS only on normal return. Catch within the scope,
    // restore it, then propagate a panic to the existing job guard; never leave a shared
    // worker permanently in battery mode after one failed model.
    let result = tract_linalg::multithread::multithread_tract_scope(tract_linalg::multithread::Executor::SingleThread, || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
    });
    match result {
        Ok(value) => value,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

#[cfg(test)]
mod battery_executor_tests {
    #[test]
    fn battery_executor_override_restores_after_model_panic() {
        use tract_linalg::multithread::{Executor, current_tract_executor, multithread_tract_scope};
        multithread_tract_scope(Executor::RayonGlobal, || {
            let result = std::panic::catch_unwind(|| {
                super::cpu_compute_policy(true, || {
                    assert!(matches!(current_tract_executor(), Executor::SingleThread));
                    panic!("injected model panic");
                })
            });
            assert!(result.is_err());
            assert!(matches!(current_tract_executor(), Executor::RayonGlobal));
        });
    }
}
