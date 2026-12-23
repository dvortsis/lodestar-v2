//! The session a sign-in answered with, for tests that write their
//! requests as text.

/// What follows `Cookie: ` in the next request: the cookie, and the page's
/// own value as a second header line.
pub fn of(response: &str) -> String {
    let cookie = response
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .and_then(|c| c.split(';').next())
        .unwrap_or_else(|| panic!("no session cookie: {response}"));
    let page = response
        .split_once("\"page_value\":\"")
        .and_then(|(_, rest)| rest.split('"').next())
        .unwrap_or_else(|| panic!("no page value: {response}"));
    format!("{cookie}\r\nX-Lodestar-Page: {page}")
}

/// The two secrets in [`of`]'s text: the cookie's value and the page's.
#[allow(dead_code)] // only the log canary looks for them
pub fn secrets(session: &str) -> [String; 2] {
    let (cookie, page) = session.split_once("\r\nX-Lodestar-Page: ").unwrap();
    [cookie.split_once('=').unwrap().1.into(), page.into()]
}
