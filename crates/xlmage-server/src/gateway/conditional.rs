//! HTTP conditional request validators (`If-None-Match` and RFC 9110 §13.1.5 `If-Range`).

use axum::http::{HeaderMap, header};

pub(crate) use crate::static_assets::matches_if_none_match;

/// Validates RFC 9110 §13.1.5 `If-Range` using strong ETag comparison.
///
/// Returns `true` when no `If-Range` header is present or when its single value is a
/// strong entity-tag equal to `etag`. Weak entity-tags (`W/...`), mismatching ETags,
/// HTTP-dates (no `Last-Modified` validator is emitted for immutable media), and
/// malformed/multiple `If-Range` headers return `false`, instructing the caller to
/// ignore `Range` and return full `200 OK`.
pub(crate) fn matches_if_range(headers: &HeaderMap, etag: &str) -> bool {
    let mut values = headers.get_all(header::IF_RANGE).iter();
    let Some(first) = values.next() else {
        return true;
    };
    if values.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    let candidate = raw.trim();
    let target = etag.trim();
    if !is_strong_etag(candidate) || !is_strong_etag(target) {
        return false;
    }
    candidate == target
}

fn is_strong_etag(value: &str) -> bool {
    value.len() >= 2 && value.starts_with('"') && value.ends_with('"')
}

#[cfg(test)]
mod tests {
    use super::matches_if_range;
    use axum::http::{HeaderMap, HeaderValue, header};

    #[test]
    fn matches_if_range_enforces_strong_etag_comparison() {
        let etag = "\"abc123def456\"";

        let h_absent = HeaderMap::new();
        assert!(matches_if_range(&h_absent, etag));

        let mut h = HeaderMap::new();
        h.insert(header::IF_RANGE, HeaderValue::from_static(r#" "abc123def456" "#));
        assert!(matches_if_range(&h, etag));

        h.insert(header::IF_RANGE, HeaderValue::from_static(r#""other""#));
        assert!(!matches_if_range(&h, etag));

        h.insert(
            header::IF_RANGE,
            HeaderValue::from_static(r#"W/"abc123def456""#),
        );
        assert!(!matches_if_range(&h, etag));

        h.insert(
            header::IF_RANGE,
            HeaderValue::from_static(r#"w/"abc123def456""#),
        );
        assert!(!matches_if_range(&h, etag));

        h.insert(
            header::IF_RANGE,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert!(!matches_if_range(&h, etag));

        h.insert(header::IF_RANGE, HeaderValue::from_static("*"));
        assert!(!matches_if_range(&h, etag));

        h.insert(header::IF_RANGE, HeaderValue::from_static("abc123def456"));
        assert!(!matches_if_range(&h, etag));

        // Weak resource ETag must never match strong comparison.
        h.insert(header::IF_RANGE, HeaderValue::from_static(r#""abc123def456""#));
        assert!(!matches_if_range(&h, r#"W/"abc123def456""#));

        // Multiple If-Range headers are invalid per RFC 9110.
        h.append(header::IF_RANGE, HeaderValue::from_static(r#""abc123def456""#));
        assert!(!matches_if_range(&h, etag));

        // Non-UTF-8 header value fails closed.
        let mut h_bin = HeaderMap::new();
        h_bin.insert(
            header::IF_RANGE,
            HeaderValue::from_bytes(b"\xff\xfe").unwrap(),
        );
        assert!(!matches_if_range(&h_bin, etag));
    }
}
