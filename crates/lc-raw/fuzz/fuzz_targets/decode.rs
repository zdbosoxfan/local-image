#![no_main]
//! Full raw decode of arbitrary bytes under a bounded TIFF pixel-buffer allowance (the app passes
//! its shared hardware budget via `decode_with_memory_budget`); anything that decodes must pass
//! its own validation and match what the headers-only `probe_info` reports for the same bytes.

use libfuzzer_sys::fuzz_target;
use std::sync::Once;

static QUIET: Once = Once::new();

fuzz_target!(|data: &[u8]| {
    // rawler's decoder contains its own panics and turns them into errors (rawler_adapter.rs);
    // libfuzzer-sys' default hook aborts on any panic, even a contained one. Silence the hook so
    // only panics that escape the crate (which libfuzzer-sys still aborts on) are reported.
    QUIET.call_once(|| std::panic::set_hook(Box::new(|_| {})));
    if let Ok(img) = lightcraft_raw::decode_with_memory_budget(data, 256 << 20) {
        if let Err(e) = img.validate() {
            fail(&format!("decoded image fails its own validation: {e}"));
        }
        let info = img.info();
        let probed = lightcraft_raw::probe_info(data);
        if probed.as_ref() != Ok(&info) {
            fail(&format!("probe_info differs from the decoded image's info:\n{probed:#?}\n{info:#?}"));
        }
    }
});

/// The panic hook is silent, so a failed check prints its reason and aborts (a crash to libFuzzer).
fn fail(reason: &str) -> ! {
    eprintln!("{reason}");
    std::process::abort()
}
