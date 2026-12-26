//! The packed tables against standard ones, with enough entries that
//! searches run into each other and the heaps are several levels deep.

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::time::Duration;

use proptest::prelude::*;
use tokio::time::Instant;

use super::super::CoolingReason;
use super::table::{Counts, Order, Table};
use super::{State, forget_of};

/// `(when, token)` of one record: few enough of each that they tie.
fn state(start: Instant) -> impl Strategy<Value = State> {
    let at = move |s: u16| start + Duration::from_secs(u64::from(s) + 10);
    // Longer than a streak outlasts its short cooldown, so the two mix.
    let when = 0..60_000u16;
    let token = 0..4u64;
    prop_oneof![
        4 => (when.clone(), token.clone(), any::<bool>()).prop_map(move |(s, token, first)| {
            State::Cooling {
                until: at(s),
                token,
                struck: first,
                reason: if first {
                    CoolingReason::FirstFailure
                } else {
                    CoolingReason::Timeout
                },
            }
        }),
        1 => (when.clone(), token.clone())
            .prop_map(move |(s, token)| State::Struck { forget: at(s), token }),
        1 => (proptest::option::of(when), token).prop_map(move |(s, token)| State::InFlight {
            token,
            streak: s.map(at),
        }),
    ]
}

fn addr(i: u16) -> SocketAddr {
    if i.is_multiple_of(2) {
        ([93, 184, 216, 34], i).into()
    } else {
        SocketAddr::from(([0x2a01, 0, 0, 0, 0, 0, 0, i / 8], i))
    }
}

type Ends = BTreeSet<(Instant, u64, SocketAddr)>;

/// The records of `model` in each order.
fn orders(model: &HashMap<SocketAddr, State>) -> [Ends; 3] {
    let mut orders: [Ends; 3] = Default::default();
    for (&a, &s) in model {
        match s {
            State::Cooling {
                until,
                token,
                struck: false,
                ..
            } => {
                orders[Order::Ends as usize].insert((until, token, a));
            }
            State::Cooling { until, token, .. } => {
                orders[Order::Short as usize].insert((until, token, a));
                orders[Order::Streaks as usize].insert((forget_of(until), token, a));
            }
            State::Struck { forget, token } => {
                orders[Order::Streaks as usize].insert((forget, token, a));
            }
            State::InFlight { .. } => {}
        }
    }
    orders
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    /// More records than it was made for, too: it grows, and stays right.
    #[test]
    fn the_table_is_a_map_with_orders(
        ops in Just(Instant::now()).prop_flat_map(|start| {
            proptest::collection::vec((1..400u16, proptest::option::weighted(0.6, state(start))), 1..1500)
        }),
        room in 20..500usize,
    ) {
        let mut t = Table::new(room);
        let mut model = HashMap::new();
        for (n, (i, s)) in ops.into_iter().enumerate() {
            let a = addr(i);
            match s {
                Some(s) => prop_assert_eq!(debug(t.put(a, s)), debug(model.insert(a, s))),
                None => prop_assert_eq!(debug(t.take(&a)), debug(model.remove(&a))),
            }
            prop_assert_eq!(t.len(), model.len());
            prop_assert_eq!(debug(t.get(&a)), debug(model.get(&a).copied()));
            // The whole of it now and then: it costs far more than an op.
            if n % 16 == 0 {
                for i in 1..400 {
                    let a = addr(i);
                    prop_assert_eq!(debug(t.get(&a)), debug(model.get(&a).copied()));
                }
                let mut all: Vec<_> = t.iter().map(|(a, _)| a).collect();
                all.sort_unstable();
                let mut want: Vec<_> = model.keys().copied().collect();
                want.sort_unstable();
                prop_assert_eq!(all, want);
            }
            let want = orders(&model);
            for order in [Order::Ends, Order::Short, Order::Streaks] {
                let want = &want[order as usize];
                prop_assert_eq!(t.count(order), want.len());
                prop_assert_eq!(t.first(order), want.first().copied());
                if n % 16 == 0 {
                    prop_assert!(t.soonest(order, usize::MAX).iter().eq(want));
                }
                prop_assert!(t.soonest(order, 5).iter().eq(want.iter().take(5)));
            }
        }
    }

    #[test]
    fn counts_are_a_map_of_numbers(
        ops in proptest::collection::vec((0..300u32, any::<bool>()), 1..2000),
        room in 20..400usize,
    ) {
        let mut c = Counts::<u32>::new(room);
        let mut model: HashMap<u32, u32> = HashMap::new();
        for (key, add) in ops {
            if add {
                c.add(key);
                *model.entry(key).or_default() += 1;
            } else if let Some(n) = model.get_mut(&key) {
                c.sub(&key);
                *n -= 1;
                if *n == 0 {
                    model.remove(&key);
                }
            }
            prop_assert_eq!(c.get(&key), model.get(&key).copied().unwrap_or(0));
        }
        prop_assert_eq!(c.iter().collect::<HashMap<_, _>>(), model);
    }
}

fn debug(s: Option<State>) -> String {
    format!("{s:?}")
}
