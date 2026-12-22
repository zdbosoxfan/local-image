use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::Session;

thread_local! {
    static PANIC_AFTER_COMMAND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Panics in [`Session::after_command`] while a test asks for it, as a bug in the bookkeeping
/// after a command would.
pub(super) fn panic_after_command(id: &str) {
    if PANIC_AFTER_COMMAND.get() {
        panic!("bookkeeping after `{id}` panics");
    }
}

/// A document `w`×`h` with a textured pixel layer (so blurs change every pixel).
fn session(w: u32, h: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": w, "height": h})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.edit("pattern", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        let r = photocraft_geom::Rect::new(0, 0, w as i32, h as i32);
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let v = ((x * 7 + y * 13) % 31) as f32 / 30.0;
                px.extend_from_slice(&[v, 1.0 - v, ((x / 5 + y / 3) % 2) as f32, 1.0]);
            }
        }
        surf.write_region(r, &px);
        Ok(())
    })
    .unwrap();
    s
}

fn pixels(s: &Session) -> Vec<f32> {
    let d = s.active().unwrap();
    let l = d.doc.layer(d.active_layer.unwrap()).unwrap();
    l.surface().unwrap().read_region(d.doc.bounds())
}

/// Poll until job `id` ends (or 60 s pass); returns its event.
fn wait_event(s: &mut Session, id: JobId) -> JobEvent {
    let t = Instant::now();
    loop {
        if let Some(e) = s.poll_jobs().into_iter().find(|e| e.id == id) {
            return e;
        }
        assert!(t.elapsed() < Duration::from_secs(60), "job {id:?} did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn job(r: Started) -> JobId {
    match r {
        Started::Job(id) => id,
        Started::Done(v) => panic!("expected a background job, ran inline: {v}"),
    }
}

#[test]
fn compressed_open_estimate_reserves_decoded_buffers_and_saturates() {
    let mut png = vec![0u8; 33];
    png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    png[8..12].copy_from_slice(&13u32.to_be_bytes());
    png[12..16].copy_from_slice(b"IHDR");
    png[16..20].copy_from_slice(&8000u32.to_be_bytes());
    png[20..24].copy_from_slice(&6000u32.to_be_bytes());
    png[24] = 16;
    png[25] = 2;
    // Dimensions may require more header validity in a particular codec; either estimate
    // covers the declared float working buffers or the full desktop allocation ceiling.
    assert!(open_working_bytes(&png, 33) >= 8000 * 6000 * 64);
    assert!(open_working_bytes(b"PK", 2) >= photocraft_format::LoadOptions::default().max_total_bytes * 2);
    assert_eq!(open_working_bytes(b"", u64::MAX), u64::MAX);
}

#[test]
fn waiting_for_last_queued_open_delivers_earlier_admissions() {
    let document = photocraft_doc::Document::with_background(
        "tiny",
        photocraft_doc::Size::new(2, 2),
        photocraft_doc::ColorMode::Rgb,
        photocraft_doc::SampleType::U8,
        photocraft_doc::Color::WHITE,
    );
    let bytes = Arc::new(photocraft_format::save_to_bytes(&document, &Default::default()).unwrap());
    let mut session = Session::new();
    let count = lightcraft_sysmem::heavy_jobs().max_jobs() + 2;
    let mut last = None;
    for n in 0..count {
        last = Some(job(session.start_open(&format!("{n}.pcraft"), OpenSource::Bytes(bytes.clone())).unwrap()));
    }
    session.wait_job(last.unwrap()).unwrap();
    // Readiness can be out of order; wait for any earlier jobs still completing as well.
    for id in session.jobs().iter().map(|job| job.id).collect::<Vec<_>>() {
        session.wait_job(id).unwrap();
    }
    assert_eq!(session.documents().len(), count);
}

#[test]
fn a_job_applies_as_one_undo_step_and_matches_the_inline_result() {
    let mut inline = session(300, 200);
    inline.execute("filter.blur.gaussianBlur", json!({"radius": 4})).unwrap();

    let mut s = session(300, 200);
    let before = pixels(&s);
    let steps = s.active().unwrap().history.past_len();
    let journal = s.journal.len();
    let id = job(s.start("filter.blur.gaussianBlur", json!({"radius": 4})).unwrap());
    // The canvas shows the pre-job state until the job is applied.
    assert_eq!(pixels(&s), before);
    let e = wait_event(&mut s, id);
    let JobOutcome::Done(v) = &e.outcome else { panic!("{e:?}") };
    assert!(v["filter"].is_object(), "{v}");
    assert_eq!(e.command, "filter.blur.gaussianBlur");
    assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "one undo step");
    assert_eq!(s.journal.len(), journal + 1, "journaled like execute");
    assert_eq!(s.journal.last().unwrap().0, "filter.blur.gaussianBlur");
    assert_eq!(pixels(&s), pixels(&inline), "same pixels as the synchronous command");
    assert!(s.undo());
    assert_eq!(pixels(&s), before);
    assert!(s.jobs().is_empty());
}

#[test]
fn cancel_leaves_the_document_byte_identical() {
    let mut s = session(1600, 1200);
    let doc_before = s.active().unwrap().doc.clone();
    let before = pixels(&s);
    let (rev, steps) = (s.active().unwrap().revision, s.active().unwrap().history.past_len());
    let id = job(s.start("filter.blur.gaussianBlur", json!({"radius": 60})).unwrap());
    assert!(s.cancel_job(id));
    let e = wait_event(&mut s, id);
    assert_eq!(e.outcome, JobOutcome::Cancelled);
    s.join_cancelled_jobs();
    // Nothing arrives later either.
    assert!(s.poll_jobs().is_empty());
    let st = s.active().unwrap();
    assert!(Arc::ptr_eq(&st.doc, &doc_before), "the document snapshot was not replaced");
    assert_eq!((st.revision, st.history.past_len()), (rev, steps));
    assert_eq!(pixels(&s), before);
    assert!(matches!(s.wait_job(id), Err(EngineError::Cancelled)));
}

#[test]
fn a_panic_in_the_worker_becomes_an_error_and_the_document_is_unchanged() {
    let mut s = session(64, 64);
    let doc_before = s.active().unwrap().doc.clone();
    let id = job(s
        .start_job(
            "test.panics",
            json!({}),
            "Panicking job",
            true,
            |_ctx| -> Result<()> {
                let v: Vec<u8> = Vec::new();
                // An out-of-bounds index: a panic inside the worker.
                #[allow(clippy::indexing_slicing)]
                let _ = v[usize::MAX / 2];
                Ok(())
            },
            |_s, ()| Ok(json!(null)),
        )
        .unwrap());
    let e = wait_event(&mut s, id);
    let JobOutcome::Failed(msg) = &e.outcome else { panic!("{e:?}") };
    assert!(msg.contains("internal error"), "{msg}");
    assert!(Arc::ptr_eq(&s.active().unwrap().doc, &doc_before));
    // The session still works.
    s.execute("filter.blur.gaussianBlur", json!({"radius": 1})).unwrap();
}

#[test]
fn a_panic_before_a_command_runs_becomes_an_error_and_the_document_is_unchanged() {
    // The checks `dispatch` makes before `run` (the authorization gate, param checks,
    // preconditions) are inside the last-resort guard too.
    let mut s = session(64, 64);
    let doc_before = s.active().unwrap().doc.clone();
    let (rev, steps) = (s.active().unwrap().revision, s.active().unwrap().history.past_len());
    // A live stroke handed over for this dispatch doesn't outlive it.
    let live = crate::brush_cmds::LiveStroke::begin(&s, &json!({"points": [[16, 16]], "size": 4})).unwrap();
    s.prepare_live_commit(live);
    s.authorize = Some(|_, _| panic!("a check that panics"));
    let msg = s.execute("filter.blur.gaussianBlur", json!({"radius": 1})).unwrap_err().to_string();
    assert!(msg.contains("internal error"), "{msg}");
    assert!(msg.contains("filter.blur.gaussianBlur"), "{msg}");
    assert!(s.live_commit.is_none());
    let st = s.active().unwrap();
    assert!(Arc::ptr_eq(&st.doc, &doc_before), "the document snapshot was not replaced");
    assert_eq!((st.revision, st.history.past_len()), (rev, steps));
    // The session still works.
    s.authorize = None;
    s.execute("filter.blur.gaussianBlur", json!({"radius": 1})).unwrap();
}

#[test]
fn a_panic_after_a_command_ran_still_reports_its_committed_edit() {
    // Once `run` has committed its edit, a panic in the bookkeeping after it doesn't turn the
    // command into an error, which would invite a caller to apply the edit again, and the step is
    // still journaled.
    let mut s = session(64, 64);
    let (rev, journaled) = (s.active().unwrap().revision, s.journal.len());
    PANIC_AFTER_COMMAND.set(true);
    let r = s.execute("filter.blur.gaussianBlur", json!({"radius": 1}));
    PANIC_AFTER_COMMAND.set(false);
    assert!(r.is_ok(), "{r:?}");
    assert_ne!(s.active().unwrap().revision, rev, "the blur was applied");
    // The step is journaled, so an action recorded from the journal replays it.
    assert_eq!(s.journal.len(), journaled + 1);
    assert_eq!(s.journal.last().map(|(id, _)| id.as_str()), Some("filter.blur.gaussianBlur"));
    // The session still works.
    s.execute("filter.blur.gaussianBlur", json!({"radius": 1})).unwrap();
}

#[test]
fn progress_is_monotonic_and_reaches_one() {
    let ctx = JobCtl::new();
    ctx.report(0.5, "half");
    ctx.report(0.3, "");
    assert_eq!(ctx.fraction(), Some(0.5), "progress never goes backwards");
    assert_eq!(ctx.status().message, "half");
    ctx.report(f32::NAN, "");
    ctx.report(7.0, "");
    assert_eq!(ctx.fraction(), Some(1.0));

    let mut s = session(2000, 1500);
    let id = job(s.start("filter.blur.gaussianBlur", json!({"radius": 30})).unwrap());
    let mut seen = Vec::new();
    let e = loop {
        if let Some(j) = s.jobs().into_iter().find(|j| j.id == id) {
            seen.push(j.progress);
            assert_eq!(j.label, "Gaussian Blur");
            assert_eq!(j.state, "running");
        }
        if let Some(e) = s.poll_jobs().into_iter().find(|e| e.id == id) {
            break e;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(matches!(e.outcome, JobOutcome::Done(_)), "{e:?}");
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "monotonic: {seen:?}");
    let info = s.jobs_with_recent().into_iter().find(|j| j.id == id).unwrap();
    assert_eq!((info.state, info.progress), ("done", 1.0));
}

#[test]
fn a_preset_filter_job_is_named_after_the_preset() {
    // #528: the job (progress UI) and its history step say "Blur More", not "Gaussian Blur".
    let mut s = session(300, 200);
    let id = job(s.start("filter.blur.blurMore", json!({})).unwrap());
    let e = wait_event(&mut s, id);
    assert!(matches!(e.outcome, JobOutcome::Done(_)), "{e:?}");
    assert_eq!(e.label, "Blur More");
    assert_eq!(s.active().unwrap().history.undo_label(), Some("Blur More"));
}

/// A fake document job that runs until `gate` opens (or it is cancelled), then inverts nothing
/// but records one undo step named "Gated Job".
pub(super) fn gated_job(s: &mut Session, gate: &Arc<std::sync::atomic::AtomicBool>) -> JobId {
    let gate = gate.clone();
    job(s
        .start_job(
            "test.gated",
            json!({}),
            "Gated Job",
            true,
            move |ctx| {
                while !gate.load(std::sync::atomic::Ordering::Relaxed) {
                    ctx.check()?;
                    ctx.report(0.5, "waiting");
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            },
            |s, ()| {
                s.edit("Gated Job", |_, _| Ok(()))?;
                Ok(json!({"gated": true}))
            },
        )
        .unwrap())
}

#[test]
fn a_running_job_locks_its_document_but_not_others() {
    let mut s = session(64, 64);
    let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let id = gated_job(&mut s, &gate);
    // Edits of the busy document are disabled with a message naming the job.
    let err = s.execute("layer.new.layer", json!({})).unwrap_err();
    assert!(matches!(&err, EngineError::Disabled(_, why) if why.contains("Gated Job")), "{err}");
    assert!(!s.is_enabled("layer.new.layer"));
    assert!(s.disabled_reason("filter.blur.gaussianBlur").unwrap().contains("still running"));
    assert!(!s.undo(), "undo waits for the job");
    // Queries and document-independent commands still run.
    s.execute("jobs.list", json!({})).unwrap();
    // A new document is free to edit while the first one is busy.
    s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    let r = s.execute("jobs.list", json!({})).unwrap();
    assert_eq!(r["jobs"][0]["id"], json!(id.0));
    // The result applies to its own document, and the active document stays the new one.
    gate.store(true, std::sync::atomic::Ordering::Relaxed);
    let e = wait_event(&mut s, id);
    assert!(matches!(e.outcome, JobOutcome::Done(_)), "{e:?}");
    assert_eq!(s.active_index(), Some(1));
    assert_eq!(s.documents()[0].history.past_len(), 3);
}

#[test]
fn closing_the_document_cancels_its_job() {
    let mut s = session(1600, 1200);
    let id = job(s.start("filter.blur.gaussianBlur", json!({"radius": 80})).unwrap());
    s.close(0).unwrap();
    let e = wait_event(&mut s, id);
    assert_eq!(e.outcome, JobOutcome::Cancelled);
}

#[test]
fn jobs_cancel_command_and_bad_params() {
    let mut s = session(1600, 1200);
    let id = job(s.start("filter.blur.gaussianBlur", json!({"radius": 80})).unwrap());
    assert!(s.execute("jobs.cancel", json!({"job": "x"})).is_err());
    assert!(s.execute("jobs.cancel", json!({"job": 999})).is_err());
    s.execute("jobs.cancel", json!({"job": id.0})).unwrap();
    assert_eq!(wait_event(&mut s, id).outcome, JobOutcome::Cancelled);
    assert_eq!(s.execute("jobs.cancel", json!({})).unwrap()["cancelled"], 0);
}

#[test]
fn non_job_commands_still_finish_inline_with_start() {
    let mut s = session(16, 16);
    let r = s.start("layer.new.layer", json!({})).unwrap();
    assert!(matches!(r, Started::Done(_)), "{r:?}");
    // Errors are reported as before.
    assert!(matches!(s.start("no.such.command", json!({})), Err(EngineError::UnknownCommand(_))));
}

#[test]
fn content_aware_fill_and_scale_run_as_jobs() {
    let mut inline = session(160, 120);
    let mut s = session(160, 120);
    for t in [&mut inline, &mut s] {
        t.execute("select.rect", json!({"x": 60, "y": 40, "width": 30, "height": 30})).unwrap();
    }
    inline.execute("edit.contentAwareFill", json!({})).unwrap();
    let id = job(s.start("edit.contentAwareFill", json!({})).unwrap());
    let e = wait_event(&mut s, id);
    assert!(matches!(e.outcome, JobOutcome::Done(_)), "{e:?}");
    assert_eq!(pixels(&s), pixels(&inline), "same fill as the synchronous command");

    s.execute("select.deselect", json!({})).unwrap();
    let id = job(s.start("edit.contentAwareScale", json!({"width": 120})).unwrap());
    let e = wait_event(&mut s, id);
    let JobOutcome::Done(v) = &e.outcome else { panic!("{e:?}") };
    assert_eq!(v["to"][0], 120);
}

#[test]
fn fill_with_content_aware_runs_as_a_job() {
    let mut inline = session(160, 120);
    let mut s = session(160, 120);
    for t in [&mut inline, &mut s] {
        t.execute("select.rect", json!({"x": 60, "y": 40, "width": 30, "height": 30})).unwrap();
    }
    inline.execute("edit.fill", json!({"contents": "contentAware"})).unwrap();
    let steps = s.active().unwrap().history.past_len();
    let id = job(s.start("edit.fill", json!({"contents": "contentAware"})).unwrap());
    let e = wait_event(&mut s, id);
    let JobOutcome::Done(v) = &e.outcome else { panic!("{e:?}") };
    assert_eq!(v["contents"], "contentAware");
    assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "one undo step");
    assert_eq!(pixels(&s), pixels(&inline), "same fill as the synchronous command");
    // Other contents still finish at once.
    assert!(matches!(s.start("edit.fill", json!({"contents": "black"})).unwrap(), Started::Done(_)));
}

#[test]
fn content_aware_move_runs_as_a_job() {
    let mut inline = session(160, 120);
    let mut s = session(160, 120);
    for t in [&mut inline, &mut s] {
        t.execute("select.rect", json!({"x": 20, "y": 40, "width": 30, "height": 30})).unwrap();
    }
    let p = json!({"offset": [90, 10], "structure": 3, "color": 4});
    inline.execute("paint.contentAwareMove", p.clone()).unwrap();
    let before = s.active().unwrap().doc.clone();
    let id = job(s.start("paint.contentAwareMove", p.clone()).unwrap());
    let e = wait_event(&mut s, id);
    let JobOutcome::Done(v) = &e.outcome else { panic!("{e:?}") };
    assert_eq!(v["offset"], json!([90, 10]));
    assert_eq!(pixels(&s), pixels(&inline), "same result as the synchronous command");
    let sel = |s: &Session| s.active().unwrap().doc.selection.as_ref().unwrap().read_region(s.active().unwrap().doc.bounds());
    assert_eq!(sel(&s), sel(&inline), "the selection moved the same way");
    // Cancelled at once: the document stays as it was.
    s.undo();
    let id = job(s.start("paint.contentAwareMove", p).unwrap());
    assert!(s.cancel_job(id));
    s.join_cancelled_jobs();
    assert_eq!(wait_event(&mut s, id).outcome, JobOutcome::Cancelled);
    assert_eq!(pixels(&s), before.layer(s.active().unwrap().active_layer.unwrap()).unwrap().surface().unwrap().read_region(before.bounds()));
}

/// The document as rendered, channel by channel.
fn rendered(s: &Session) -> Vec<f32> {
    photocraft_compose::flatten(&s.active().unwrap().doc).px.into_iter().flatten().collect()
}

fn max_diff(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

#[test]
fn camera_raw_and_lens_filters_run_as_jobs_with_the_inline_result() {
    // Develops use the GPU when they can, and other tests in this process take it away for a
    // while; the two backends differ by up to 3 LSB (`lightcraft_engine::media::develop`).
    const BACKEND_TOLERANCE: f32 = 3.5 / 255.0;
    let untimed = |v: &Value| {
        let mut v = v.clone();
        let fields = v.as_object_mut().unwrap();
        fields.remove("ms");
        // Layer ids are unique across sessions.
        fields.remove("layer");
        v
    };
    let bright = json!({"light": {"exposure": 1.0}});
    let converted = json!({"light": {"exposure": 1.0}, "convert": true});
    let wide = json!({"model": "fisheye", "focalLength": 10, "constraints": [{"a": [10, 24], "b": [150, 24], "orientation": "horizontal"}]});
    let cases = [
        (None, "filter.develop", "Camera Raw Filter", bright.clone()),
        (None, "filter.develop", "Camera Raw Filter", converted.clone()),
        // Edits the smart filter that the conversion added.
        (Some(converted), "filter.develop", "Camera Raw Filter", json!({"light": {"exposure": -1.0}, "index": 0})),
        (None, "develop.composite", "Develop Composite", bright),
        (None, "filter.lensCorrection", "Lens Correction", json!({"distortion": -40, "vignetteAmount": -50})),
        (None, "filter.adaptiveWideAngle", "Adaptive Wide Angle", wide),
        (None, "filter.cameraRaw", "Camera Raw Filter", json!({"exposure": 1.0})),
    ];
    for (first, cmd, label, p) in cases {
        let (mut inline, mut s) = (session(160, 120), session(160, 120));
        if let Some(first) = first {
            for t in [&mut inline, &mut s] {
                t.execute("filter.develop", first.clone()).unwrap();
            }
        }
        let expected = inline.execute(cmd, p.clone()).unwrap();
        let before = rendered(&s);
        let steps = s.active().unwrap().history.past_len();
        let id = job(s.start(cmd, p.clone()).unwrap());
        assert_eq!(rendered(&s), before, "{cmd} {p}: unchanged until the job is applied");
        let e = wait_event(&mut s, id);
        let JobOutcome::Done(v) = &e.outcome else { panic!("{cmd} {p}: {e:?}") };
        assert_eq!(untimed(v), untimed(&expected), "{cmd} {p}");
        assert_eq!(v["layer"], json!(s.active().unwrap().active_layer.unwrap().0), "{cmd} {p}: {v}");
        assert_eq!(e.label, label);
        assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "{cmd} {p}: one undo step");
        assert_eq!(s.active().unwrap().history.undo_label(), Some(label));
        let after = rendered(&s);
        assert!(max_diff(&after, &before) > 0.05, "{cmd} {p}: the filter changes the picture");
        assert!(max_diff(&after, &rendered(&inline)) <= BACKEND_TOLERANCE, "{cmd} {p}: same pixels as the synchronous command");
        assert!(s.undo());
        assert_eq!(rendered(&s), before, "{cmd} {p}: undo");
    }
}

#[test]
fn camera_raw_and_lens_filters_refuse_a_locked_layer_before_a_job_starts() {
    let mut s = session(64, 64);
    s.edit("lock", |doc, active| {
        doc.layer_mut(active.unwrap()).unwrap().locks.pixels = true;
        Ok(())
    })
    .unwrap();
    let steps = s.active().unwrap().history.past_len();
    for cmd in ["filter.develop", "filter.lensCorrection", "filter.adaptiveWideAngle", "filter.cameraRaw"] {
        let e = s.start(cmd, json!({})).unwrap_err().to_string();
        assert!(e.contains("is locked"), "{cmd}: {e}");
        assert!(!s.has_jobs(), "{cmd}");
    }
    assert_eq!(s.active().unwrap().history.past_len(), steps);
}

#[test]
fn open_runs_as_a_job_and_cancel_adds_nothing() {
    let mut src = session(40, 30);
    let doc = (*src.active().unwrap().doc).clone();
    let bytes = photocraft_io::export(&doc, "x.psd", &Default::default()).unwrap().bytes;
    src.close(0).unwrap();
    let mut s = Session::new();
    let id = job(s.start_open("x.psd", OpenSource::Bytes(Arc::new(bytes.clone()))).unwrap());
    let e = wait_event(&mut s, id);
    let JobOutcome::Done(v) = &e.outcome else { panic!("{e:?}") };
    assert_eq!(e.command, OPEN_JOB);
    assert_eq!(v["document"], 0);
    assert_eq!(v["documentId"], s.documents()[0].doc.id.0);
    assert_eq!(s.documents().len(), 1);
    assert_eq!(s.documents()[0].doc.size.width, 40);

    let id = job(s.start_open("y.psd", OpenSource::Bytes(Arc::new(bytes))).unwrap());
    s.cancel_job(id);
    assert_eq!(wait_event(&mut s, id).outcome, JobOutcome::Cancelled);
    assert_eq!(s.documents().len(), 1, "a cancelled open adds no document");

    let id = job(s.start_open("missing.psd", OpenSource::Path("/no/such/file.psd".into())).unwrap());
    assert!(matches!(wait_event(&mut s, id).outcome, JobOutcome::Failed(_)));
}

#[test]
fn wait_job_blocks_until_applied() {
    let mut s = session(400, 300);
    let id = job(s.start("filter.blur.gaussianBlur", json!({"radius": 3})).unwrap());
    let v = s.wait_job(id).unwrap();
    assert!(v["filter"].is_object());
    assert_eq!(s.active().unwrap().history.past_len(), 3);
    // Waiting again reports the recorded result.
    assert_eq!(s.wait_job(id).unwrap(), v);
    assert!(s.wait_job(JobId(12345)).is_err());
}

#[test]
fn params_that_are_not_an_object_are_rejected_before_running() {
    let mut s = session(40, 30);
    let before = s.active().unwrap().history.past_len();
    for id in ["image.adjustments.invert", "filter.blur.gaussianBlur", "layer.new.layer"] {
        for p in [json!([3]), json!("x"), json!(5), json!(true)] {
            let e = s.execute(id, p.clone()).unwrap_err().to_string();
            assert!(e.contains(id) && e.contains("must be a JSON object"), "{id} {p}: {e}");
            assert!(s.start(id, p).is_err(), "{id}: background start must reject too");
        }
    }
    assert_eq!(s.active().unwrap().history.past_len(), before, "nothing ran");
    s.execute("image.adjustments.invert", json!({})).unwrap();
    s.execute("image.adjustments.invert", Value::Null).unwrap();
    assert_eq!(s.active().unwrap().history.past_len(), before + 2);
}

/// Cancel latency on a 24 MP document (6000×4000): from `cancel_job` until the worker thread
/// has exited. Release only: debug builds are ~20× slower per tile.
#[test]
// Wall-clock timing depends on machine load (the release corpus job runs every test), so it is
// opt-in; perf_scenarios tracks the same numbers as P25/P49.
#[ignore = "timing: cargo test --release -p photocraft-engine --lib cancel_takes -- --ignored"]
fn cancel_takes_effect_within_200_ms_on_24_mp() {
    for (cmd, params, select) in [("filter.blur.gaussianBlur", json!({"radius": 50}), false), ("edit.contentAwareFill", json!({}), true)] {
        let mut s = session(6000, 4000);
        if select {
            s.execute("select.rect", json!({"x": 2000, "y": 1500, "width": 1200, "height": 900})).unwrap();
        }
        let doc_before = s.active().unwrap().doc.clone();
        // Cancel at several points of the run (early, middle, late stages).
        let mut worst: f64 = 0.0;
        for after_ms in [20, 150, 400, 600, 800, 1000, 1300] {
            let id = job(s.start(cmd, params.clone()).unwrap());
            std::thread::sleep(Duration::from_millis(after_ms));
            if s.jobs().iter().all(|j| j.id != id) || s.jobs().iter().any(|j| j.id == id && j.progress >= 1.0) {
                let _ = wait_event(&mut s, id);
                s.undo();
                continue;
            }
            let at = s.jobs().iter().find(|j| j.id == id).map(|j| j.progress).unwrap_or(0.0);
            let t = Instant::now();
            assert!(s.cancel_job(id));
            s.join_cancelled_jobs();
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            eprintln!("{cmd}: cancelled after {after_ms} ms (at {:.0} %), latency {ms:.1} ms", at * 100.0);
            worst = worst.max(ms);
            assert_eq!(wait_event(&mut s, id).outcome, JobOutcome::Cancelled);
            assert!(Arc::ptr_eq(&s.active().unwrap().doc, &doc_before));
        }
        eprintln!("{cmd}: worst cancel latency {worst:.1} ms");
        assert!(worst < 200.0, "{cmd}: cancel took {worst:.1} ms");
    }
}

fn view_job_session() -> (Session, LayerId, LayerId) {
    let mut s = session(32, 32);
    let inner = LayerId(s.execute("layer.groupLayers", json!({"name": "inner"})).unwrap()["layer"].as_u64().unwrap());
    let outer = LayerId(s.execute("layer.groupLayers", json!({"layer": inner.0, "name": "outer"})).unwrap()["layer"].as_u64().unwrap());
    let st = s.active_mut().unwrap();
    st.saved_revision = st.revision;
    (s, inner, outer)
}

fn view_group_expanded(doc: &Document, id: LayerId) -> bool {
    matches!(&doc.layer(id).unwrap().content, photocraft_doc::LayerContent::Group(g) if g.expanded)
}

fn start_view_job(s: &mut Session, target: LayerId) -> (JobId, std::sync::mpsc::Sender<()>) {
    let base = s.active().unwrap().doc.clone();
    let (release, wait) = std::sync::mpsc::channel();
    let (ready, started) = std::sync::mpsc::channel();
    let id = job(s
        .start_job(
            "test.groupView",
            json!({}),
            "Group view job",
            true,
            move |ctx| {
                ready.send(()).map_err(|e| EngineError::Other(e.to_string()))?;
                wait.recv_timeout(Duration::from_secs(10)).map_err(|e| EngineError::Other(e.to_string()))?;
                ctx.check()?;
                let mut doc = (*base).clone();
                doc.layer_mut(target).unwrap().name = "processed".into();
                Ok(doc)
            },
            |s, doc| {
                s.edit("Group view job", move |current, _| {
                    *current = doc;
                    Ok(())
                })?;
                Ok(json!({"processed": true}))
            },
        )
        .unwrap());
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    (id, release)
}

#[test]
fn group_view_changes_preserve_a_running_job_result() {
    let (mut s, inner, outer) = view_job_session();
    let original = s.active().unwrap().doc.id;
    let steps = s.active().unwrap().history.past_len();
    let revision = s.active().unwrap().revision;
    let (id, release) = start_view_job(&mut s, outer);
    s.execute("layer.setExpanded", json!({"all": true, "expanded": false})).unwrap();
    s.execute("layer.setExpanded", json!({"layer": outer.0, "expanded": true})).unwrap();
    assert_eq!(s.active().unwrap().revision, revision, "disclosure remains a view-only change");
    assert_eq!(s.active().unwrap().history.past_len(), steps);
    s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    let viewing = s.active().unwrap().doc.id;
    release.send(()).unwrap();
    let event = wait_event(&mut s, id);
    assert!(matches!(event.outcome, JobOutcome::Done(_)), "{event:?}");
    assert_eq!(s.active().unwrap().doc.id, viewing, "job must not switch the user's active document");
    let target = s.documents().iter().find(|st| st.doc.id == original).unwrap();
    assert_eq!(target.doc.layer(outer).unwrap().name, "processed");
    assert!(view_group_expanded(&target.doc, outer));
    assert!(!view_group_expanded(&target.doc, inner), "result must retain current disclosure state");
    assert_eq!(target.history.past_len(), steps + 1);
}

#[test]
fn group_view_changes_do_not_whitelist_a_real_document_change() {
    let (mut s, inner, outer) = view_job_session();
    let (id, release) = start_view_job(&mut s, outer);
    s.execute("layer.setExpanded", json!({"layer": inner.0, "expanded": false})).unwrap();
    // Simulate an unexpected non-journal content mutation: the job snapshot guard must still catch it.
    Arc::make_mut(&mut s.active_mut().unwrap().doc).layer_mut(outer).unwrap().name = "real edit".into();
    s.execute("layer.setExpanded", json!({"layer": outer.0, "expanded": false})).unwrap();
    release.send(()).unwrap();
    let event = wait_event(&mut s, id);
    assert!(matches!(&event.outcome, JobOutcome::Failed(message) if message.contains("document changed")), "{event:?}");
    assert_eq!(s.active().unwrap().doc.layer(outer).unwrap().name, "real edit");
}

#[test]
fn group_view_changes_preserve_cancellation_and_clean_state() {
    let (mut s, inner, outer) = view_job_session();
    let revision = s.active().unwrap().revision;
    let (id, release) = start_view_job(&mut s, outer);
    s.execute("layer.setExpanded", json!({"layer": inner.0, "expanded": false})).unwrap();
    assert!(s.cancel_job(id));
    release.send(()).unwrap();
    let event = wait_event(&mut s, id);
    assert_eq!(event.outcome, JobOutcome::Cancelled);
    s.join_cancelled_jobs();
    assert!(!view_group_expanded(&s.active().unwrap().doc, inner));
    assert_eq!(s.active().unwrap().doc.layer(outer).unwrap().name, "outer");
    assert_eq!(s.active().unwrap().revision, revision);
    assert_eq!(s.active().unwrap().saved_revision, revision);
}

#[test]
fn completed_open_results_keep_admission_ids_when_tabs_change_before_poll() {
    let mut s = session(4, 4);
    let bytes = photocraft_io::export(&s.active().unwrap().doc, "seed.psd", &Default::default()).unwrap().bytes;
    let b_job = job(s.start_open("B.psd", OpenSource::Bytes(Arc::new(bytes.clone()))).unwrap());
    let b_result = s.wait_job(b_job).unwrap();
    let b = s.active().unwrap().doc.id;
    let c_job = job(s.start_open("C.psd", OpenSource::Bytes(Arc::new(bytes))).unwrap());
    let c_result = s.wait_job(c_job).unwrap();
    let c = s.active().unwrap().doc.id;
    // wait_job admits and queues completion events; commands can run before the UI polls.
    s.move_document(2, 0).unwrap();
    assert_ne!(s.documents()[b_result["document"].as_u64().unwrap() as usize].doc.id, b);
    assert_ne!(s.documents()[c_result["document"].as_u64().unwrap() as usize].doc.id, c);
    let events = s.poll_jobs();
    for (job, document) in [(b_job, b), (c_job, c)] {
        let event = events.iter().find(|event| event.id == job).unwrap();
        let JobOutcome::Done(result) = &event.outcome else { panic!("{event:?}") };
        assert_eq!(result["documentId"], document.0);
        assert!(s.documents().iter().any(|st| st.doc.id.0 == result["documentId"].as_u64().unwrap()));
    }
}

#[test]
fn distortions_run_as_jobs_with_the_inline_result() {
    let cage = [[60, 40], [240, 40], [240, 160], [60, 160]];
    for (cmd, label, p) in [
        ("filter.liquify", "Liquify", json!({"strokes": [{"tool": "forwardWarp", "size": 80, "points": [[120, 100], [160, 100]]}]})),
        ("edit.puppetWarp", "Puppet Warp", json!({"pins": [{"src": [60, 100], "dst": [60, 100]}, {"src": [240, 100], "dst": [240, 70]}]})),
        (
            "edit.perspectiveWarp",
            "Perspective Warp",
            json!({"planes": [{
                "src": [[30, 20], [270, 20], [270, 180], [30, 180]],
                "dst": [[50, 20], [250, 20], [270, 180], [30, 180]],
            }]}),
        ),
        ("edit.transform.cage", "Cage", json!({"cage": cage, "target": [[80, 40], [260, 50], [240, 160], [60, 160]]})),
    ] {
        let mut inline = session(300, 200);
        let expected = inline.execute(cmd, p.clone()).unwrap();
        assert_eq!(expected["changed"], true, "{cmd}: {expected}");

        let mut s = session(300, 200);
        let before = pixels(&s);
        let steps = s.active().unwrap().history.past_len();
        let id = job(s.start(cmd, p).unwrap());
        // The canvas shows the pre-job state until the job is applied.
        assert_eq!(pixels(&s), before, "{cmd}");
        let e = wait_event(&mut s, id);
        let JobOutcome::Done(v) = &e.outcome else { panic!("{cmd}: {e:?}") };
        assert_eq!(v["changed"], true, "{cmd}: {v}");
        assert_eq!(e.label, label);
        assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "{cmd}: one undo step");
        assert_eq!(pixels(&s), pixels(&inline), "{cmd}: same pixels as the synchronous command");
        assert!(s.undo());
        assert_eq!(pixels(&s), before, "{cmd}: undo");
    }
}

#[test]
fn a_cancelled_liquify_leaves_the_document_unchanged() {
    let mut s = session(1600, 1200);
    let doc_before = s.active().unwrap().doc.clone();
    let steps = s.active().unwrap().history.past_len();
    let stroke = json!({"strokes": [{"tool": "bloat", "size": 600, "points": [[800, 600], [820, 600], [840, 600]]}]});
    let id = job(s.start("filter.liquify", stroke).unwrap());
    assert!(s.cancel_job(id));
    assert_eq!(wait_event(&mut s, id).outcome, JobOutcome::Cancelled);
    s.join_cancelled_jobs();
    assert!(s.poll_jobs().is_empty(), "nothing arrives later");
    let st = s.active().unwrap();
    assert!(Arc::ptr_eq(&st.doc, &doc_before), "the document snapshot was not replaced");
    assert_eq!(st.history.past_len(), steps);
}
