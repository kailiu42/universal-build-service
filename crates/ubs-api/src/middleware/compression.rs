use axum::http::{Extensions, HeaderMap, StatusCode, Version, header};
use tower_http::compression::{
    CompressionLayer,
    predicate::{DefaultPredicate, Predicate},
};

/// Keep log follow chunks and byte-offset reads in their original framing.
#[derive(Clone)]
pub(crate) struct NoCompression;

pub(crate) fn layer() -> CompressionLayer<impl Predicate> {
    CompressionLayer::new().compress_when(DefaultPredicate::new().and(eligible))
}

fn eligible(status: StatusCode, _: Version, headers: &HeaderMap, extensions: &Extensions) -> bool {
    // Compressing removes Accept-Ranges. In particular, metadata read from
    // storage can be XML and still support byte ranges.
    if status == StatusCode::PARTIAL_CONTENT
        || headers.contains_key(header::ACCEPT_RANGES)
        || extensions.get::<NoCompression>().is_some()
    {
        return false;
    }

    // Opt in to textual media types rather than guessing which downloads are
    // already compressed. Finite build logs use their existing text/plain
    // type even when their original bytes aren't valid UTF-8.
    let Some((family, subtype)) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .and_then(|value| value.trim().split_once('/'))
    else {
        return false;
    };
    if family.eq_ignore_ascii_case("text") {
        return !subtype.eq_ignore_ascii_case("event-stream");
    }
    let format = subtype
        .rsplit_once('+')
        .map_or(subtype, |(_, suffix)| suffix);
    family.eq_ignore_ascii_case("application")
        && (format.eq_ignore_ascii_case("json") || format.eq_ignore_ascii_case("xml"))
}
