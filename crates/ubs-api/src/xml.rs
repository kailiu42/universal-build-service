use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::error::ApiError;

pub(crate) const XML_CONTENT_TYPE: &str = "application/xml";

pub(crate) fn response<T: Serialize>(value: &T) -> Result<Response, ApiError> {
    response_with(value, std::convert::identity)
}

pub(crate) fn response_with<T: Serialize>(
    value: &T,
    rewrite: impl FnOnce(String) -> String,
) -> Result<Response, ApiError> {
    let content = ubs_model::xml::to_string(value).map_err(ApiError::internal)?;
    Ok(([(CONTENT_TYPE, XML_CONTENT_TYPE)], rewrite(content)).into_response())
}

pub(crate) fn list_response<T: Serialize>(value: &T, is_empty: bool) -> Result<Response, ApiError> {
    if !is_empty {
        return response(value);
    }
    response_with(value, |mut content| {
        // XML::Structured keeps a newline inside empty directory and revisionlist roots.
        if let Some(open) = content.strip_suffix("/>\n") {
            let end = open.find(' ').unwrap_or(open.len());
            content.truncate(open.len());
            content.push_str(">\n</");
            content.extend_from_within(1..end);
            content.push_str(">\n");
        }
        content
    })
}

#[cfg(test)]
mod tests {
    use axum::body::to_bytes;
    use ubs_model::xml::directory::{Directory, DirectoryEntry, DirectoryItem};

    use super::*;

    #[tokio::test]
    async fn only_empty_lists_expand_the_root() {
        let mut directory = Directory {
            name: Some("a&b".into()),
            ..Default::default()
        };
        let response = list_response(&directory, true).unwrap();
        assert_eq!(response.headers()[CONTENT_TYPE], "application/xml");
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(body, "<directory name=\"a&amp;b\">\n</directory>\n");

        directory.items.push(DirectoryItem::Entry(DirectoryEntry {
            name: Some("file".into()),
            ..Default::default()
        }));
        let response = list_response(&directory, false).unwrap();
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(body, ubs_model::xml::to_string(&directory).unwrap());
    }
}
