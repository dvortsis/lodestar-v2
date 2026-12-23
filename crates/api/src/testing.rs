//! For tests, in this workspace only (the `testing` feature, which only
//! dev-dependencies turn on): a router whose requests need just the
//! session cookie, as most tests are about something else. The check
//! itself is tested against [`crate::router`], in `tests/page_value.rs`.

use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::{self, Next};

use crate::ApiState;
use crate::auth::{Auth, PAGE_HEADER};

/// [`crate::router`], for a page that keeps its session's value.
pub fn router(state: ApiState) -> Router {
    let auth = state.auth.clone();
    send_page_value(crate::router(state), auth)
}

/// `app`, with [`add_page_value`] applied to each request.
pub fn send_page_value(app: Router, auth: Arc<Auth>) -> Router {
    app.layer(middleware::from_fn(move |mut req: Request, next: Next| {
        add_page_value(&auth, req.headers_mut());
        next.run(req)
    }))
}

/// Adds [`PAGE_HEADER`] to headers that carry a session cookie and not the
/// header, as the page does.
pub fn add_page_value(auth: &Auth, headers: &mut HeaderMap) {
    let value = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|c| auth.page_for_tests(c));
    if let Some(v) = value
        && !headers.contains_key(PAGE_HEADER)
    {
        headers.insert(PAGE_HEADER, HeaderValue::from_str(&v).expect("hex"));
    }
}
