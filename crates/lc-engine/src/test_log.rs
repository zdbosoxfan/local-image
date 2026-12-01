//! Captures the warnings tests log. `log::set_logger` succeeds once per process, so every
//! test in this binary shares the one logger here; each thread keeps its own records.

use std::cell::RefCell;

thread_local! {
    static WARNINGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

struct WarningLog;

impl log::Log for WarningLog {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Warn
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            WARNINGS.with(|w| w.borrow_mut().push(record.args().to_string()));
        }
    }
    fn flush(&self) {}
}

/// Warnings logged on this thread while `f` runs.
pub(crate) fn warnings_during(f: impl FnOnce()) -> Vec<String> {
    static LOG: WarningLog = WarningLog;
    let _ = log::set_logger(&LOG);
    log::set_max_level(log::LevelFilter::Warn);
    WARNINGS.with(|w| w.borrow_mut().clear());
    f();
    WARNINGS.with(|w| w.take())
}
