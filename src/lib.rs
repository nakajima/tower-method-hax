//! Tower middleware for HTML form method overrides.
//!
//! `MethodOverrideLayer` turns `POST` requests with an
//! `application/x-www-form-urlencoded` body containing `_method=DELETE`,
//! `_method=PUT`, or `_method=PATCH` into requests using that HTTP method.
//! The original body bytes are forwarded unchanged.
//!
//! Enable the `axum` feature for an axum-specific adapter that can be used as
//! `router.with_method_override()`.

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

use bytes::Bytes;
use http::{HeaderMap, Method, Request, header::CONTENT_TYPE};
use http_body::Body;
use http_body_util::BodyExt as _;
use tower_layer::Layer;
use tower_service::Service;

/// A Tower layer that applies HTML form method overrides.
#[derive(Clone, Copy, Debug, Default)]
pub struct MethodOverrideLayer;

impl MethodOverrideLayer {
    /// Creates a new method override layer.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl<S> Layer<S> for MethodOverrideLayer {
    type Service = MethodOverride<S>;

    fn layer(&self, inner: S) -> Self::Service {
        MethodOverride::new(inner)
    }
}

/// Tower service produced by [`MethodOverrideLayer`].
#[derive(Clone, Debug)]
pub struct MethodOverride<S> {
    inner: S,
}

impl<S> MethodOverride<S> {
    /// Creates a new method override service around `inner`.
    #[must_use]
    pub const fn new(inner: S) -> Self {
        Self { inner }
    }

    /// Returns a shared reference to the wrapped service.
    #[must_use]
    pub const fn inner(&self) -> &S {
        &self.inner
    }

    /// Returns a mutable reference to the wrapped service.
    #[must_use]
    pub const fn inner_mut(&mut self) -> &mut S {
        &mut self.inner
    }

    /// Consumes this service and returns the wrapped service.
    #[must_use]
    pub fn into_inner(self) -> S {
        self.inner
    }
}

/// Error returned by [`MethodOverride`].
#[derive(Debug)]
pub enum MethodOverrideError<InnerError, BodyError> {
    /// Reading the request body failed.
    Body(BodyError),
    /// The wrapped service returned an error.
    Inner(InnerError),
}

impl<InnerError, BodyError> std::fmt::Display for MethodOverrideError<InnerError, BodyError>
where
    InnerError: std::fmt::Display,
    BodyError: std::fmt::Display,
{
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Body(error) => write!(formatter, "failed to read request body: {error}"),
            Self::Inner(error) => write!(formatter, "inner service failed: {error}"),
        }
    }
}

impl<InnerError, BodyError> std::error::Error for MethodOverrideError<InnerError, BodyError>
where
    InnerError: std::error::Error + 'static,
    BodyError: std::error::Error + 'static,
{
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Body(error) => Some(error),
            Self::Inner(error) => Some(error),
        }
    }
}

impl<S, B> Service<Request<B>> for MethodOverride<S>
where
    S: Service<Request<B>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    B: Body<Data = Bytes> + From<Bytes> + Send + 'static,
    B::Error: Send + 'static,
{
    type Response = S::Response;
    type Error = MethodOverrideError<S::Error, B::Error>;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner
            .poll_ready(cx)
            .map_err(MethodOverrideError::Inner)
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);

        Box::pin(async move {
            let request = apply_method_override(request)
                .await
                .map_err(MethodOverrideError::Body)?;

            inner
                .call(request)
                .await
                .map_err(MethodOverrideError::Inner)
        })
    }
}

async fn apply_method_override<B>(request: Request<B>) -> Result<Request<B>, B::Error>
where
    B: Body<Data = Bytes> + From<Bytes>,
{
    if request.method() != Method::POST || !is_urlencoded_form(request.headers()) {
        return Ok(request);
    }

    let (mut parts, body) = request.into_parts();
    let bytes = body.collect().await?.to_bytes();

    if let Some(method) = method_override_from_form(&bytes) {
        parts.method = method;
    }

    Ok(Request::from_parts(parts, B::from(bytes)))
}

fn is_urlencoded_form(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|content_type| content_type.to_str().ok())
        .and_then(|content_type| content_type.split(';').next())
        .is_some_and(|mime_type| {
            mime_type
                .trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        })
}

fn method_override_from_form(body: &[u8]) -> Option<Method> {
    for field in body.split(|byte| *byte == b'&') {
        let (key, value) = split_form_field(field);
        let Some(key) = decode_form_component(key) else {
            continue;
        };

        if key == b"_method" {
            return decode_form_component(value).and_then(|value| allowed_method(&value));
        }
    }

    None
}

fn split_form_field(field: &[u8]) -> (&[u8], &[u8]) {
    field
        .iter()
        .position(|byte| *byte == b'=')
        .map_or((field, &[][..]), |equals| {
            (&field[..equals], &field[equals + 1..])
        })
}

fn decode_form_component(component: &[u8]) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(component.len());
    let mut index = 0;

    while index < component.len() {
        match component[index] {
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            b'%' => {
                if index + 2 >= component.len() {
                    return None;
                }

                let high = hex_value(component[index + 1])?;
                let low = hex_value(component[index + 2])?;
                decoded.push((high << 4) | low);
                index += 3;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }

    Some(decoded)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn allowed_method(value: &[u8]) -> Option<Method> {
    match trim_ascii(value) {
        value if value.eq_ignore_ascii_case(b"DELETE") => Some(Method::DELETE),
        value if value.eq_ignore_ascii_case(b"PUT") => Some(Method::PUT),
        value if value.eq_ignore_ascii_case(b"PATCH") => Some(Method::PATCH),
        _ => None,
    }
}

fn trim_ascii(mut value: &[u8]) -> &[u8] {
    while let Some((first, rest)) = value.split_first() {
        if !first.is_ascii_whitespace() {
            break;
        }
        value = rest;
    }

    while let Some((last, rest)) = value.split_last() {
        if !last.is_ascii_whitespace() {
            break;
        }
        value = rest;
    }

    value
}

/// axum-specific helpers.
///
/// Enable the crate's `axum` feature to use this module.
///
/// ```ignore
/// # async fn delete_post() {}
/// # async fn run(listener: tokio::net::TcpListener) {
/// use axum::{Router, routing::delete};
/// use tower_method_hax::axum::MethodOverrideExt;
///
/// let app = Router::new()
///     .route("/posts/{id}", delete(delete_post))
///     .with_method_override();
///
/// axum::serve(listener, app).await.unwrap();
/// # }
/// ```
#[cfg(feature = "axum")]
pub mod axum {
    use std::{
        convert::Infallible,
        future::{Future, Ready, ready},
        pin::Pin,
        task::{Context, Poll},
    };

    use ::axum::{
        response::{IntoResponse, Response},
        serve::{IncomingStream, Listener},
    };
    use bytes::Bytes;
    use http::{Request, StatusCode};
    use http_body::Body;
    use tower_service::Service;

    use crate::apply_method_override;

    /// Wraps an axum router or service with method override support.
    #[derive(Clone, Debug)]
    pub struct AxumMethodOverride<S> {
        inner: S,
    }

    impl<S> AxumMethodOverride<S> {
        /// Creates a new axum method override adapter around `inner`.
        #[must_use]
        pub const fn new(inner: S) -> Self {
            Self { inner }
        }

        /// Returns a shared reference to the wrapped router or service.
        #[must_use]
        pub const fn inner(&self) -> &S {
            &self.inner
        }

        /// Returns a mutable reference to the wrapped router or service.
        #[must_use]
        pub const fn inner_mut(&mut self) -> &mut S {
            &mut self.inner
        }

        /// Consumes this adapter and returns the wrapped router or service.
        #[must_use]
        pub fn into_inner(self) -> S {
            self.inner
        }
    }

    /// Wraps an axum router or service with method override support.
    #[must_use]
    pub const fn method_override<S>(inner: S) -> AxumMethodOverride<S> {
        AxumMethodOverride::new(inner)
    }

    /// Extension trait for adding method override support to axum routers.
    pub trait MethodOverrideExt: Sized {
        /// Wraps this router so method overrides run before axum routing.
        fn with_method_override(self) -> AxumMethodOverride<Self>;
    }

    impl<S> MethodOverrideExt for ::axum::Router<S> {
        fn with_method_override(self) -> AxumMethodOverride<Self> {
            method_override(self)
        }
    }

    impl<S, B> Service<Request<B>> for AxumMethodOverride<S>
    where
        S: Service<Request<B>, Error = Infallible> + Clone + Send + 'static,
        S::Response: IntoResponse + 'static,
        S::Future: Send + 'static,
        B: Body<Data = Bytes> + From<Bytes> + Send + 'static,
        B::Error: Send + 'static,
    {
        type Response = Response;
        type Error = Infallible;
        type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

        fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            match self.inner.poll_ready(cx) {
                Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
                Poll::Ready(Err(error)) => match error {},
                Poll::Pending => Poll::Pending,
            }
        }

        fn call(&mut self, request: Request<B>) -> Self::Future {
            let clone = self.inner.clone();
            let mut inner = std::mem::replace(&mut self.inner, clone);

            Box::pin(async move {
                let request = match apply_method_override(request).await {
                    Ok(request) => request,
                    Err(_error) => return Ok(body_read_error_response()),
                };

                let response = match inner.call(request).await {
                    Ok(response) => response.into_response(),
                    Err(error) => match error {},
                };

                Ok(response)
            })
        }
    }

    impl<S, L> Service<IncomingStream<'_, L>> for AxumMethodOverride<S>
    where
        S: Clone,
        L: Listener,
    {
        type Response = Self;
        type Error = Infallible;
        type Future = Ready<Result<Self::Response, Self::Error>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, _target: IncomingStream<'_, L>) -> Self::Future {
            ready(Ok(self.clone()))
        }
    }

    fn body_read_error_response() -> Response {
        (StatusCode::BAD_REQUEST, "failed to read request body").into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{
        sync::Arc,
        task::{Wake, Waker},
    };

    use http_body_util::Full;

    #[derive(Clone)]
    struct EchoRequest;

    impl<B> Service<Request<B>> for EchoRequest
    where
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: Send + 'static,
    {
        type Response = (Method, Bytes);
        type Error = B::Error;
        type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, request: Request<B>) -> Self::Future {
            Box::pin(async move {
                let (parts, body) = request.into_parts();
                let bytes = body.collect().await?.to_bytes();
                Ok((parts.method, bytes))
            })
        }
    }

    #[test]
    fn overrides_post_form_delete() {
        let (method, body) = call_service(post_form("name=example&_method=DELETE"));

        assert_eq!(method, Method::DELETE);
        assert_eq!(body, Bytes::from_static(b"name=example&_method=DELETE"));
    }

    #[test]
    fn overrides_case_insensitive_and_percent_decoded_method() {
        let (method, body) = call_service(post_form("%5Fmethod=patch"));

        assert_eq!(method, Method::PATCH);
        assert_eq!(body, Bytes::from_static(b"%5Fmethod=patch"));
    }

    #[test]
    fn ignores_unsupported_methods() {
        let (method, body) = call_service(post_form("_method=GET"));

        assert_eq!(method, Method::POST);
        assert_eq!(body, Bytes::from_static(b"_method=GET"));
    }

    #[test]
    fn ignores_non_form_posts() {
        let request = Request::builder()
            .method(Method::POST)
            .body(Full::from(Bytes::from_static(b"_method=DELETE")))
            .expect("request should build");

        let (method, body) = call_service(request);

        assert_eq!(method, Method::POST);
        assert_eq!(body, Bytes::from_static(b"_method=DELETE"));
    }

    #[test]
    fn ignores_non_post_requests() {
        let request = Request::builder()
            .method(Method::GET)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Full::from(Bytes::from_static(b"_method=DELETE")))
            .expect("request should build");

        let (method, body) = call_service(request);

        assert_eq!(method, Method::GET);
        assert_eq!(body, Bytes::from_static(b"_method=DELETE"));
    }

    #[cfg(feature = "axum")]
    #[test]
    fn axum_adapter_overrides_before_routing() {
        use crate::axum::MethodOverrideExt as _;
        use http::StatusCode;

        let mut app = ::axum::Router::new()
            .route("/posts/123", ::axum::routing::delete(axum_delete_post))
            .with_method_override();

        let request = Request::builder()
            .method(Method::POST)
            .uri("/posts/123")
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(::axum::body::Body::from("_method=DELETE"))
            .expect("request should build");

        poll_ready_axum(&mut app);
        let response = block_on(app.call(request)).expect("service should not fail");

        assert_eq!(response.status(), StatusCode::OK);

        let body = block_on(response.into_body().collect())
            .expect("body should be readable")
            .to_bytes();
        assert_eq!(body, Bytes::from_static(b"deleted"));
    }

    #[cfg(feature = "axum")]
    async fn axum_delete_post() -> &'static str {
        "deleted"
    }

    #[cfg(feature = "axum")]
    #[allow(dead_code)]
    fn assert_axum_serve_accepts_adapter<L>(listener: L)
    where
        L: ::axum::serve::Listener,
    {
        use crate::axum::MethodOverrideExt as _;

        let app: crate::axum::AxumMethodOverride<::axum::Router> =
            ::axum::Router::new().with_method_override();
        let _server = ::axum::serve(listener, app);
    }

    fn post_form(body: &'static str) -> Request<Full<Bytes>> {
        Request::builder()
            .method(Method::POST)
            .header(
                CONTENT_TYPE,
                "application/x-www-form-urlencoded; charset=UTF-8",
            )
            .body(Full::from(Bytes::from_static(body.as_bytes())))
            .expect("request should build")
    }

    fn call_service(request: Request<Full<Bytes>>) -> (Method, Bytes) {
        let layer = MethodOverrideLayer::new();
        let mut service = layer.layer(EchoRequest);

        poll_ready(&mut service);
        block_on(service.call(request)).expect("service should not fail")
    }

    fn poll_ready(service: &mut MethodOverride<EchoRequest>) {
        with_test_context(|context| {
            match <MethodOverride<EchoRequest> as Service<Request<Full<Bytes>>>>::poll_ready(
                service, context,
            ) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(error)) => panic!("service should be ready: {error:?}"),
                Poll::Pending => panic!("service should be ready"),
            }
        });
    }

    #[cfg(feature = "axum")]
    fn poll_ready_axum(service: &mut crate::axum::AxumMethodOverride<::axum::Router>) {
        with_test_context(|context| {
            match <crate::axum::AxumMethodOverride<::axum::Router> as Service<
                Request<::axum::body::Body>,
            >>::poll_ready(service, context)
            {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(error)) => match error {},
                Poll::Pending => panic!("service should be ready"),
            }
        });
    }

    fn with_test_context<R>(callback: impl FnOnce(&mut Context<'_>) -> R) -> R {
        struct NoopWake;

        impl Wake for NoopWake {
            fn wake(self: Arc<Self>) {}
        }

        let waker = Waker::from(Arc::new(NoopWake));
        let mut context = Context::from_waker(&waker);
        callback(&mut context)
    }

    fn block_on<F>(future: F) -> F::Output
    where
        F: Future,
    {
        struct NoopWake;

        impl Wake for NoopWake {
            fn wake(self: Arc<Self>) {}
        }

        let waker = Waker::from(Arc::new(NoopWake));
        let mut context = Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);

        loop {
            match future.as_mut().poll(&mut context) {
                Poll::Ready(output) => return output,
                Poll::Pending => std::thread::yield_now(),
            }
        }
    }
}
