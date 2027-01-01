use std::{borrow::Cow, fmt::Display};

use axum::{
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use ubs_model::xml::{self, ApiStatus, status::StatusItem};

use crate::xml::XML_CONTENT_TYPE;

pub(crate) const ERROR_CODE: HeaderName = HeaderName::from_static("x-opensuse-errorcode");

#[derive(Clone)]
pub(crate) struct ErrorCode(pub(crate) Cow<'static, str>);

/// Current validator available internally, without changing the public error response.
#[derive(Clone, Debug)]
pub(crate) struct CurrentValidator(pub(crate) HeaderValue);

#[derive(Clone, Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    code: Cow<'static, str>,
    summary: Cow<'static, str>,
    headers: HeaderMap,
    private_validator: bool,
}

impl ApiError {
    pub(crate) fn new(
        status: StatusCode,
        code: impl Into<Cow<'static, str>>,
        summary: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            status,
            code: code.into(),
            summary: summary.into(),
            headers: HeaderMap::new(),
            private_validator: false,
        }
    }

    /// Use the HTTP status number when the operation has no named business code.
    pub(crate) fn numeric(status: StatusCode, summary: impl Into<Cow<'static, str>>) -> Self {
        Self::new(status, status.as_u16().to_string(), summary)
    }

    pub(crate) fn authentication_required() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "authentication_required",
            "Authentication Required",
        )
    }

    pub(crate) fn internal(error: impl Display) -> Self {
        tracing::error!(%error, "API request failed");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "uncaught_exception",
            "Internal server error",
        )
    }

    pub(crate) fn header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers.insert(name, value);
        self
    }

    pub(crate) fn with_current_validator(mut self, value: HeaderValue) -> Self {
        self.headers.insert(header::ETAG, value);
        self.private_validator = true;
        self
    }

    pub(crate) fn expose_current_validator(mut self) -> Self {
        self.private_validator = false;
        self
    }

    fn take_current_validator(&mut self) -> Option<CurrentValidator> {
        if self.private_validator {
            self.headers.remove(header::ETAG).map(CurrentValidator)
        } else {
            None
        }
    }

    pub(crate) fn code(&self) -> &str {
        &self.code
    }

    pub(crate) fn status(&self) -> StatusCode {
        self.status
    }

    pub(crate) fn into_problem(mut self) -> Response {
        let current_validator = self.take_current_validator();
        let mut response = crate::ui::problem::response(self.status, self.code, &self.summary);
        response.headers_mut().extend(self.headers);
        if let Some(validator) = current_validator {
            response.extensions_mut().insert(validator);
        }
        response
    }

    pub(crate) fn missing() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Not found")
    }

    pub(crate) fn body_too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            "Request body is too large",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(mut self) -> Response {
        let current_validator = self.take_current_validator();
        let Ok(code) = HeaderValue::from_str(&self.code) else {
            return Self::internal("Invalid OBS error code").into_response();
        };
        self.headers.insert(ERROR_CODE, code);
        let wire = ApiStatus {
            code: self.code.into_owned(),
            origin: None,
            items: vec![StatusItem::Summary(self.summary.into())],
        };
        let body =
            xml::to_string(&wire).expect("scalar status and summary always serialize as XML");
        self.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(XML_CONTENT_TYPE),
        );
        let mut response = (
            self.status,
            self.headers,
            axum::Extension(ErrorCode(wire.code.into())),
            body,
        )
            .into_response();
        if let Some(validator) = current_validator {
            response.extensions_mut().insert(validator);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn error_code_is_shared_by_xml_header_and_audit_extension() {
        let response = ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_parameter",
            "Invalid parameter: <a&b>",
        )
        .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/xml");
        assert_eq!(response.headers()[ERROR_CODE], "invalid_parameter");
        assert_eq!(
            response
                .extensions()
                .get::<ErrorCode>()
                .expect("audit code")
                .0,
            "invalid_parameter"
        );
        let body = to_bytes(response.into_body(), 1024)
            .await
            .expect("status XML");
        assert_eq!(
            body,
            "<status code=\"invalid_parameter\">\n  <summary>Invalid parameter: &lt;a&amp;b&gt;</summary>\n</status>\n"
        );
    }
}
