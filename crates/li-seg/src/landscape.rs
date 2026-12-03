//! The landscape: the picture's water, foliage, mountains and buildings, from the Sky's own scene
//! labels (EoMT-S, COCO panoptic, [`crate::sky`]), and nothing where the model is not sure of
//! them. The model runs once for the sky and all four.
//!
//! Ported from Greycard's `crates/greycard-ai/src/landscape.rs` (GPL-3.0-or-later, Jess Olmstead;
//! see `docs/PORTS.md`). The stages:
//!
//! 1. **The parts** ([`Part`]): Water is sea, river and water-other; Foliage is tree-merged;
//!    Mountain is mountain-merged; Building is building-other-merged, house and roof.
//! 2. **The gate** ([`Scene::gate`]): the mean winning class probability over the part's
//!    labelled pixels at or above the part's own bar, and a core of a quarter of a percent of the
//!    frame after an erosion of one percent of the long side.
//! 3. **The outline**: the prior's own labels of the part (SAM seeding on a canopy or a hillside
//!    gets one tree or one slope, so it is not used here).
//! 4. **The edge** ([`find`]): the colour-line matte for Water and Foliage, the part standing as
//!    the sky; Foliage then cut by the found sky, which takes the sky between its branches; the
//!    labels feathered for Mountain and Building.
//! 5. **The offer** ([`Labels::offers`]): the sky when the sky's own gate passes and each part
//!    whose gate passes, the largest first, all from one labelling kept for the photo
//!    ([`Labels`]), so a shape chosen from it needs no second run.

use li_matte::RgbImage;
use li_matte::color_line::{FLOWER_CLASS, Hold, Prior, SKY_CLASS, TREE_CLASS, erode, resampled};

use crate::sky::{self, Frame, Labeled, nearest};

/// The gate's core, as the sky's.
const MIN_CORE: f32 = 0.0025;
const CONFIDENT: f32 = 0.8;
const CORE_EROSION: f32 = 0.01;

/// A part of the landscape the scene labels offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    Water,
    Foliage,
    Mountain,
    Building,
}

impl Part {
    pub const ALL: [Part; 4] = [Part::Water, Part::Foliage, Part::Mountain, Part::Building];

    /// Its classes among the model's (detectron2's contiguous COCO panoptic ids).
    pub fn classes(self) -> &'static [u8] {
        match self {
            // river, sea, water-other
            Part::Water => &[99, 103, 113],
            Part::Foliage => &[TREE_CLASS],
            // mountain-merged
            Part::Mountain => &[124],
            // building-other-merged, house, roof
            Part::Building => &[129, 91, 101],
        }
    }

    /// The gate's bar on the mean class probability over its pixels: each sits in the gap
    /// Greycard's 135-frame trial found between its wrong frames and its right ones.
    pub fn bar(self) -> f32 {
        match self {
            Part::Water => 0.85,
            Part::Foliage | Part::Mountain => 0.93,
            Part::Building => 0.90,
        }
    }

    /// Whether the colour-line matte makes its edge (else the labels feathered): its guards were
    /// tuned for a bright sky and spread a mountain over a wooded hillside of nearly its colours.
    fn matted(self) -> bool {
        matches!(self, Part::Water | Part::Foliage)
    }

    /// Its stored name (a mask's `class`).
    pub fn key(self) -> &'static str {
        match self {
            Part::Water => "water",
            Part::Foliage => "foliage",
            Part::Mountain => "mountain",
            Part::Building => "building",
        }
    }

    pub fn of_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.key() == key)
    }

    /// Its name in the menus ("Water").
    pub fn label(self) -> &'static str {
        match self {
            Part::Water => "Water",
            Part::Foliage => "Foliage",
            Part::Mountain => "Mountain",
            Part::Building => "Building",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// What the Landscape menu offers: the sky, or a part of the landscape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Sky,
    Part(Part),
}

impl Class {
    /// Its stored name: `sky` (a Sky mask), else the Landscape mask's `class`.
    pub fn key(self) -> &'static str {
        match self {
            Class::Sky => "sky",
            Class::Part(p) => p.key(),
        }
    }

    /// The class stored as `key`.
    pub fn of_key(key: &str) -> Option<Self> {
        match key {
            "sky" => Some(Class::Sky),
            _ => Part::of_key(key).map(Class::Part),
        }
    }

    /// Its name in the menus ("Sky", "Water").
    pub fn label(self) -> &'static str {
        match self {
            Class::Sky => "Sky",
            Class::Part(p) => p.label(),
        }
    }
}

/// The name of the class stored as `key` ("sky" → "Sky", "water" → "Water").
pub fn label_of(key: &str) -> Option<&'static str> {
    Class::of_key(key).map(Class::label)
}

/// One thing the Landscape menu offers, and the share of the frame labelled it, which orders the
/// menu.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Offer {
    pub class: Class,
    pub share: f32,
}

/// What the labels say of a part: the share of the frame labelled it, the mean winning class
/// probability over those pixels, and the share of the frame its eroded core covers.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Measure {
    pub area: f32,
    pub mean: f32,
    pub core: f32,
}

/// Why the gate refused a part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Why {
    Absent,
    /// The mean class probability over the part, under its bar.
    Unsure(f32),
    /// The share of the frame its eroded core covered.
    NoCore(f32),
}

/// The gate on a part's measure.
pub(crate) fn gate(part: Part, m: Measure) -> Result<(), Why> {
    if m.area <= 0.0 {
        return Err(Why::Absent);
    }
    if m.mean < part.bar() {
        return Err(Why::Unsure(m.mean));
    }
    if m.core < MIN_CORE {
        return Err(Why::NoCore(m.core));
    }
    Ok(())
}

/// Everything one labelling pass says of a picture: the sky's prior, every part's measure, and
/// the parts' soft maps at the size the labels were made at.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Scene {
    pub prior: Prior,
    work: (usize, usize),
    soft: Vec<Vec<f32>>,
    measures: [Measure; 4],
}

impl Scene {
    pub(crate) fn of(l: Labeled) -> Self {
        let prior = l.prior;
        let (w, h) = (prior.width, prior.height);
        let n = (w * h).max(1) as f32;
        let win = nearest(&l.win, l.work.0, l.work.1, w, h);
        let r = ((CORE_EROSION * w.max(h) as f32).round() as usize).max(1);
        let mut measures = [Measure::default(); 4];
        for g in Part::ALL {
            let classes = g.classes();
            let (count, sum) =
                prior.labels.iter().zip(&win).filter(|(l, _)| classes.contains(l)).fold((0usize, 0.0f64), |(c, s), (_, &p)| (c + 1, s + p as f64));
            if count == 0 {
                continue;
            }
            let soft = bring(&l.parts[g.index()], l.work, (w, h));
            let confident: Vec<bool> = soft.iter().zip(&prior.labels).map(|(&p, l)| p > CONFIDENT && classes.contains(l)).collect();
            let core = erode(&confident, w, h, r).iter().filter(|&&v| v).count() as f32 / n;
            measures[g.index()] = Measure { area: count as f32 / n, mean: (sum / count as f64) as f32, core };
        }
        Self { prior, work: l.work, soft: l.parts, measures }
    }

    pub(crate) fn measure(&self, part: Part) -> Measure {
        self.measures[part.index()]
    }

    pub(crate) fn gate(&self, part: Part) -> Result<(), Why> {
        gate(part, self.measure(part))
    }

    /// The sky when the sky's own gate passes, and each part whose gate passes, the largest
    /// first.
    pub(crate) fn offers(&self) -> Vec<Offer> {
        let mut offers: Vec<Offer> =
            Part::ALL.into_iter().filter(|&p| self.gate(p).is_ok()).map(|p| Offer { class: Class::Part(p), share: self.measure(p).area }).collect();
        if sky::gate(&self.prior).is_ok() {
            offers.push(Offer { class: Class::Sky, share: self.prior.sky_area() });
        }
        offers.sort_by(|a, b| b.share.total_cmp(&a.share));
        offers
    }

    /// The part's labels, one or nothing, at the picture's size: its outline.
    pub(crate) fn labeled(&self, part: Part) -> Vec<f32> {
        let classes = part.classes();
        self.prior.labels.iter().map(|l| if classes.contains(l) { 1.0 } else { 0.0 }).collect()
    }

    /// The prior as the matte reads one for `part`: the part's soft map as the sky's, its classes
    /// labelled sky, the real sky, tree and flower moved to stuff ids nothing treats specially.
    pub(crate) fn as_sky(&self, part: Part) -> Prior {
        let classes = part.classes();
        let soft = bring(&self.soft[part.index()], self.work, (self.prior.width, self.prior.height));
        let labels = self
            .prior
            .labels
            .iter()
            .map(|&c| match c {
                c if classes.contains(&c) => SKY_CLASS,
                SKY_CLASS => 202,
                TREE_CLASS => 200,
                FLOWER_CLASS => 201,
                c => c,
            })
            .collect();
        Prior { width: self.prior.width, height: self.prior.height, sky: soft.clone(), sky_kept: soft, labels, sure: self.measure(part).mean }
    }
}

/// One labelling of a photo by the scene model, kept so its sky and each of its parts are made
/// from it without running the model again ([`crate::Segmenter::landscape_labels`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Labels {
    pub(crate) scene: Scene,
    /// The preview the model saw (sRGB, 0–255).
    pub(crate) preview: Vec<[f32; 3]>,
    /// The photo's own linear picture, at the size the shapes are made at.
    pub(crate) linear: RgbImage<'static>,
}

impl Labels {
    /// What the Landscape menu offers on the photo.
    pub fn offers(&self) -> Vec<Offer> {
        self.scene.offers()
    }

    /// The size (width, height) the shapes made from these labels have: the labelled photo's.
    pub fn size(&self) -> (usize, usize) {
        (self.linear.w, self.linear.h)
    }

    pub(crate) fn frame(&self) -> Frame<'_> {
        Frame { preview: &self.preview, linear: &self.linear }
    }
}

fn bring(map: &[f32], from: (usize, usize), to: (usize, usize)) -> Vec<f32> {
    if from == to { map.to_vec() } else { resampled(map, from.0, from.1, to.0, to.1) }
}

/// Where the sky's share reaches `SKY_CUT.0` the cut starts, and by `SKY_CUT.1` nothing of the
/// part is left.
const SKY_CUT: (f32, f32) = (0.2, 0.55);

/// `matte` cut by `sky` (the same size): at most one minus the sky's share brought up by the ramp
/// `SKY_CUT`.
pub(crate) fn cap(matte: &mut [f32], sky: &[f32]) {
    assert_eq!(matte.len(), sky.len());
    let (a, b) = SKY_CUT;
    for (m, &s) in matte.iter_mut().zip(sky) {
        *m = m.min(1.0 - ((s - a) / (b - a)).clamp(0.0, 1.0).max(s));
    }
}

/// The gate, then the edge from the labels, as a matte of `size`; Foliage cut by `sky` (the found
/// sky at the same size) when there is one. `Err(why)` when the part is not there.
pub(crate) fn find(scene: &Scene, part: Part, frame: &Frame, size: (usize, usize), sky: Option<&[f32]>) -> Result<Vec<f32>, Why> {
    scene.gate(part)?;
    let outline = scene.labeled(part);
    let mut matte = if part.matted() {
        sky::refine(&outline, &scene.as_sky(part), frame, &[], Hold::None, size)
    } else {
        resampled(&sky::feathered(&outline, &scene.prior, frame), scene.prior.width, scene.prior.height, size.0, size.1)
    };
    if part == Part::Foliage
        && let Some(sky) = sky
    {
        cap(&mut matte, sky);
    }
    Ok(matte)
}

#[cfg(test)]
mod tests;
