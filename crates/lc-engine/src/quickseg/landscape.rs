//! local-image: the Landscape find, after Greycard's Landscape button
//! (`crates/greycard-ui/src/panel/landscape.rs`, GPL-3.0-or-later; see `docs/PORTS.md`). The
//! scene model (EoMT-S) labels the photo once; the sky and the parts whose gates pass are offered,
//! the largest first; the labelling is kept for the photo's look, so the Sky or Landscape shape
//! chosen from the offer is made from it without a second run.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lightcraft_catalog::PhotoId;

use super::{INPUT_EDGE, Kind, Model, QUICK_LABEL, QUICK_TURN};
use crate::Session;

/// What a find made of a photo, kept for its look ([`Session::look_key`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub(crate) key: u64,
    pub(crate) offers: Vec<li_seg::landscape::Offer>,
    /// The labelling the shapes are made from (`None`: the test masker's).
    pub(crate) labels: Option<Arc<li_seg::landscape::Labels>>,
}

/// What a find offered on a photo, as [`Session::enhance_poll`] reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct Offers {
    pub photo: PhotoId,
    /// The sky and the parts found, the largest share first; empty when nothing was found.
    pub offers: Vec<li_seg::landscape::Offer>,
    /// The execution provider the model ran on, when known.
    pub provider: Option<String>,
    pub secs: Option<f32>,
}

/// A find prepared on the session's thread; [`Find::run`] does the work anywhere.
struct Find {
    key: u64,
    model: Model,
    render: crate::media::RenderJob,
}

impl Find {
    fn run(self, cancel: &AtomicBool) -> Result<Found, String> {
        let model = match &self.model {
            Model::Dir(dir) => li_seg::shared_sky(dir),
            #[cfg(any(test, feature = "test-masker"))]
            Model::Test(masker) => return Ok(Found { key: self.key, offers: masker.landscape()?, labels: None }),
        };
        let model = model.map_err(|e| format!("{e:#}"))?.ok_or_else(not_installed)?;
        let img = self.render.run().rendered?.image;
        let rgba: Vec<u8> = img.data.iter().flatten().copied().collect();
        let labels = model.landscape_labels(&rgba, img.width, img.height, cancel).map_err(|e| format!("{e:#}"))?;
        Ok(Found { key: self.key, offers: labels.offers(), labels: Some(Arc::new(labels)) })
    }
}

fn not_installed() -> String {
    "The Sky model is not installed: download it in Preferences › AI › On-device Tools, or when the Masking panel offers it.".into()
}

impl Session {
    /// What the Landscape menu offers on photo `id`: at once when this look was labelled already
    /// or the session waits for the model (CLI, MCP, tests); `None` in background mode, where
    /// [`Session::enhance_poll`] reports them when the model is done.
    pub(crate) fn landscape_find(&mut self, id: PhotoId) -> Result<Option<Vec<li_seg::landscape::Offer>>, String> {
        let (key, settings) = self.segment_key(id).ok_or("no such photo")?;
        if let Some(found) = self.landscape.as_ref().filter(|f| f.key == key) {
            return Ok(Some(found.offers.clone()));
        }
        let model = self.quick_model(Kind::Sky.group()).ok_or_else(not_installed)?;
        let render = self.preview_job(id, INPUT_EDGE, INPUT_EDGE, false, &settings).ok_or("no such photo")?;
        let find = Find { key, model: model.clone(), render };
        if !self.segmenter.background {
            let found = find.run(&AtomicBool::new(false))?;
            let offers = found.offers.clone();
            self.landscape = Some(Arc::new(found));
            return Ok(Some(offers));
        }
        let work: crate::enhance::Work = Box::new(move |ctl| {
            ctl.report(0.0, "Waiting for the AI model");
            let _turn = QUICK_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            ctl.check()?;
            ctl.report(0.0, "Finding the landscape");
            let started = std::time::Instant::now();
            li_seg::take_provider();
            let found = find.run(ctl.cancel_flag())?;
            let (provider, secs) = model.ran(started);
            Ok(crate::enhance::Outcome::Landscape { found, provider, secs })
        });
        self.enhance.spawn(id, crate::enhance::JobKind::Masks, QUICK_LABEL, false, work);
        Ok(None)
    }

    /// A background find of photo `id` is done: its labelling is kept, and its offer reported,
    /// while the photo still looks as it did.
    pub(crate) fn land_landscape(&mut self, id: PhotoId, found: Found, provider: Option<String>, secs: Option<f32>) -> Option<Offers> {
        if self.segment_key(id).map(|(key, _)| key) != Some(found.key) {
            return None;
        }
        let offers = found.offers.clone();
        self.landscape = Some(Arc::new(found));
        Some(Offers { photo: id, offers, provider, secs })
    }
}
