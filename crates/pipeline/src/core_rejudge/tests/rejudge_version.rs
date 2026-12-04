//! A core version upgrade changes no stored torrent the new core judges
//! as the old one did: once a store is judged by today's core, a store
//! marked as judged by the version before has every stored torrent judged
//! again, and each keeps its decision, marks and kept marks. The stores
//! are `toggle.rs`'s, whose names hold no word the core's exceptions read.

use proptest::prelude::*;

use lodestar_filter::CORE_VERSION;

use super::toggle::{build, judge_all, setup, snapshot};

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    /// A store judged by today's core, then marked as judged by the
    /// version before: every torrent is judged again, and every decision,
    /// mark and kept mark is as it was.
    #[test]
    fn a_core_upgrade_changes_no_unrelated_torrent(s in setup()) {
        let mut store = build(&s);
        judge_all(&mut store);
        let before = snapshot(&store);

        store.finish_core_rejudge(CORE_VERSION - 1).unwrap();
        prop_assert!(store.core_rejudge_due(CORE_VERSION).unwrap().is_some());
        let judged = judge_all(&mut store);
        prop_assert_eq!(judged, before.0.len(), "every stored torrent judged again");
        prop_assert_eq!(snapshot(&store), before);
        prop_assert!(store.core_rejudge_due(CORE_VERSION).unwrap().is_none());
    }
}
