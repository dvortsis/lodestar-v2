//! `filters.change_detail` is built only while Filter change details is on
//! and before its deadline (owner's decision §2.11). Its own test binary:
//! it publishes the log runtime's state, which is global.

use lodestar_api::dto::filters::Change;
use lodestar_api::log_events::{change_details_on, log_change};
use lodestar_log::{Kind, KindStatus, Status};

fn publish(outputs: [bool; 4], until: i64) {
    lodestar_log::set_status(Status {
        kinds: vec![KindStatus {
            kind: Kind::FilterChange,
            outputs,
            until,
        }],
        ..Status::default()
    });
}

#[test]
fn change_detail_text_follows_opt_in() {
    const NOW: i64 = 1_000_000;
    let change = Change::AddAllow {
        query: "some term".into(),
    };
    // No runtime has published its state: off, and nothing is built.
    assert!(!change_details_on(NOW));
    assert!(!log_change(&change, 1, NOW));
    let file = [false, true, true, false];
    // On until a deadline ahead, or until turned off.
    publish(file, NOW + 1);
    assert!(change_details_on(NOW));
    assert!(log_change(&change, 1, NOW));
    publish(file, -1);
    assert!(change_details_on(NOW));
    // At or past its deadline, though the runtime hasn't applied that yet.
    publish(file, NOW);
    assert!(!change_details_on(NOW));
    assert!(!log_change(&change, 1, NOW));
    publish(file, NOW - 60);
    assert!(!change_details_on(NOW));
    // Off, or on no output.
    publish(file, 0);
    assert!(!change_details_on(NOW));
    publish([false; 4], -1);
    assert!(!change_details_on(NOW));
}
