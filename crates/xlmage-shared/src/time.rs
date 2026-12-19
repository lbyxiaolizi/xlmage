//! UTC millisecond timestamp representation and pure-Rust Gregorian conversion.

/// UTC Unix timestamp in milliseconds, matching `*_at` `BIGINT`/`INTEGER` DB columns.
pub type TimestampMs = i64;

const MILLIS_PER_SECOND: i64 = 1_000;
const SECONDS_PER_DAY: i64 = 86_400;

/// Converts a UTC millisecond timestamp into `(year, month, day)`.
///
/// Uses Howard Hinnant's civil-from-days algorithm with Euclidean division so pre-epoch
/// timestamps also yield accurate calendar dates.
pub fn timestamp_to_ymd(ts_ms: TimestampMs) -> (i32, u8, u8) {
    let secs = ts_ms.div_euclid(MILLIS_PER_SECOND);
    let days = secs.div_euclid(SECONDS_PER_DAY);
    civil_from_days(days)
}

/// Formats a UTC millisecond timestamp as an ISO 8601 / RFC 3339 string (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
pub fn format_timestamp_rfc3339(ts_ms: TimestampMs) -> String {
    let secs = ts_ms.div_euclid(MILLIS_PER_SECOND);
    let millis = ts_ms.rem_euclid(MILLIS_PER_SECOND) as u32;
    let days = secs.div_euclid(SECONDS_PER_DAY);
    let sod = secs.rem_euclid(SECONDS_PER_DAY) as u32;

    let (year, month, day) = civil_from_days(days);
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;

    if year < 0 {
        format!(
            "-{:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z",
            year.unsigned_abs()
        )
    } else {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
    }
}

/// Converts days since 1970-01-01 into proleptic Gregorian `(year, month, day)`.
fn civil_from_days(days_since_epoch: i64) -> (i32, u8, u8) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    if m <= 2 {
        y += 1;
    }
    (y as i32, m as u8, d as u8)
}
