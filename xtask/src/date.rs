//! Dates without a date crate.

/// Today's UTC date, `YYYY-MM-DD`.
pub fn utc_date() -> String {
    date_of(now_secs())
}

/// The UTC time now, `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_timestamp() -> String {
    let secs = now_secs();
    let day = secs % 86_400;
    format!("{}T{:02}:{:02}:{:02}Z", date_of(secs), day / 3600, day / 60 % 60, day % 60)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The UTC date of `secs` since the epoch: days since the epoch to y-m-d (civil-from-days).
fn date_of(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}
