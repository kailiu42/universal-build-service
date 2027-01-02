use std::{convert::Infallible, future::ready};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use tower::{ServiceExt, service_fn};
use tower_http::decompression::Decompression;

pub const CODINGS: [&str; 3] = ["gzip", "br", "zstd"];

pub fn assert_varies_on_encoding(response: &Response) {
    assert!(
        response
            .headers()
            .get_all(header::VARY)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|name| name.trim().eq_ignore_ascii_case("accept-encoding")),
        "{:?}",
        response.headers()
    );
}

pub async fn assert_compressed(response: Response, coding: &str, expected: &[u8]) {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], coding);
    assert!(!response.headers().contains_key(header::CONTENT_LENGTH));
    assert_varies_on_encoding(&response);

    let mut response = Some(response);
    let decoded = Decompression::new(service_fn(move |_: Request<Body>| {
        ready(Ok::<_, Infallible>(response.take().expect("one response")))
    }))
    .oneshot(Request::new(Body::empty()))
    .await
    .expect("decode response");
    assert_eq!(
        to_bytes(Body::new(decoded.into_body()), expected.len())
            .await
            .expect("read decoded body"),
        expected,
        "{coding} round-trip"
    );
}
