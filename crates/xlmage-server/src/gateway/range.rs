//! Single-range HTTP byte `Range` parsing and response header helpers.

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeParse {
    None,
    Ignore,
    Unsatisfiable,
    Single { start: u64, end: u64 },
}

pub(crate) fn apply_length_and_range_headers(
    resp: &mut Response,
    content_length: Option<u64>,
    content_range: Option<(u64, u64, u64)>,
) {
    let headers = resp.headers_mut();
    if content_length.is_some() || content_range.is_some() {
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    if let Some(len) = content_length
        && let Ok(val) = HeaderValue::from_str(&len.to_string())
    {
        headers.insert(header::CONTENT_LENGTH, val);
    }
    if let Some((start, end, total)) = content_range
        && let Ok(val) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}"))
    {
        headers.insert(header::CONTENT_RANGE, val);
    }
}

pub(crate) fn range_not_satisfiable_response(total: u64) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total}")) {
        resp.headers_mut().insert(header::CONTENT_RANGE, val);
    }
    resp
}

pub(crate) fn parse_single_byte_range(headers: &HeaderMap, total: u64) -> RangeParse {
    let mut range_headers = headers.get_all(header::RANGE).iter();
    let Some(first) = range_headers.next() else {
        return RangeParse::None;
    };
    if range_headers.next().is_some() {
        return RangeParse::Ignore;
    }
    let Ok(raw) = first.to_str() else {
        return RangeParse::Unsatisfiable;
    };
    let trimmed = raw.trim();
    let Some((unit, spec)) = trimmed.split_once('=') else {
        return RangeParse::Ignore;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return RangeParse::Ignore;
    }
    let spec = spec.trim();
    if spec.contains(',') {
        // Multi-part byte ranges are not required; serve full 200 per RFC 9110.
        return RangeParse::Ignore;
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return RangeParse::Unsatisfiable;
    };
    if total == 0 {
        return RangeParse::Unsatisfiable;
    }
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() {
        let Ok(suffix) = end_s.parse::<u64>() else {
            return RangeParse::Unsatisfiable;
        };
        if suffix == 0 {
            return RangeParse::Unsatisfiable;
        }
        let start = total.saturating_sub(suffix);
        return RangeParse::Single {
            start,
            end: total - 1,
        };
    }
    let Ok(start) = start_s.parse::<u64>() else {
        return RangeParse::Unsatisfiable;
    };
    if start >= total {
        return RangeParse::Unsatisfiable;
    }
    if end_s.is_empty() {
        return RangeParse::Single {
            start,
            end: total - 1,
        };
    }
    let Ok(raw_end) = end_s.parse::<u64>() else {
        return RangeParse::Unsatisfiable;
    };
    if raw_end < start {
        return RangeParse::Unsatisfiable;
    }
    RangeParse::Single {
        start,
        end: raw_end.min(total - 1),
    }
}

#[cfg(test)]
mod tests {
    use super::{RangeParse, parse_single_byte_range};
    use axum::http::{HeaderMap, HeaderValue, header};

    #[test]
    fn parse_single_byte_range_handles_valid_suffix_and_unsatisfiable() {
        let h_none = HeaderMap::new();
        assert_eq!(parse_single_byte_range(&h_none, 100), RangeParse::None);

        let mut h = HeaderMap::new();
        h.insert(header::RANGE, HeaderValue::from_static("bytes=0-9"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 0, end: 9 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=99-99"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 99, end: 99 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=80-999"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 80, end: 99 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=50-"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 50, end: 99 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=-16"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 84, end: 99 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=-9999"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 0, end: 99 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=-0"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Unsatisfiable);

        h.insert(header::RANGE, HeaderValue::from_static("bytes=0-0"));
        assert_eq!(parse_single_byte_range(&h, 0), RangeParse::Unsatisfiable);

        h.insert(header::RANGE, HeaderValue::from_static("bytes=100-105"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Unsatisfiable);

        h.insert(header::RANGE, HeaderValue::from_static("bytes=20-10"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Unsatisfiable);

        h.insert(header::RANGE, HeaderValue::from_static("bytes=0-1, 4-5"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Ignore);

        h.append(header::RANGE, HeaderValue::from_static("bytes=2-3"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Ignore);
    }
}
