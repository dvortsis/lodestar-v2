# X-sec-SD-01 decisions: the page's own value (PR pending)

The runner made the calls by message (2026-12-22Z) and flags them to the owner under §2.19. Follows `2026-12-22-X-sec-SD-01.md`; changes architecture §12's "Sessions".

- **A session needs the cookie and the page's own value.** Every session route, `/api/status`, `GET /auth` and the two live streams' repeated checks ask the same function. A request without both gets `401 login_required`. API keys, feed tokens, webhook tokens and a trusted proxy's sign-in are as they were.
- **Everyone signs in once more after the update.**
- **A page that was open before the update is told so.** Its sign-in gets `409 reload_page`, before the password is looked at and without spending an attempt. The log says what to do, at most once a minute (`auth.sign_in_old_page`): reload the page, then sign in.
  - Measured with 0.6.0's own web UI: a page left open shows **Something went wrong**, and its **Try again** reloads it, asks for the password and returns to the same address. A sign-in form left open says to check Lodestar's log, which has the line above.
- **An address opened by itself in a tab gets a short page that leads back,** not JSON: any API address (**Open Lodestar**), and a download link opened with a middle click or a modifier key (**Go back to Lodestar**). A plain click downloads. If asking for the ticket fails, the click opens the same page. A link saved from the browser's menu (**Save link as**) has no ticket, so the browser reports a failed download.
- **A script that signs in with the password** keeps `page_value` from the answer and sends it as `X-Lodestar-Page`, beside the cookie. API keys need nothing new.
- **Tests that hold only a cookie use `lodestar_api::testing::router`** (the `testing` feature, turned on by dev-dependencies only). `crates/api/tests/page_value.rs` walks every session route on the real router.
- **Size limits** (§2.26): the `auth` event names go from 1,630 to 1,728 B (measured 1,715 B), for the new log event. Insights overview goes from 51,072 to 51,136 B (measured 51,083 B), because a refused download now opens as a page.
