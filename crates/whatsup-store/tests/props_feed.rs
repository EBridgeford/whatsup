//! Fold property against the real store: replaying the whole feed over an empty state must give
//! back exactly the events the store holds, for every sequence of syncs, failures and removals.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TempProfile, account, all_rows, state};
use tear_pbt::prelude::*;
use whatsup_core::event::{Calendar, Event, EventKey, Fetched, Response, Status, Window};
use whatsup_core::feed;
use whatsup_core::sync;
use whatsup_store::Store;

/// One fetched event, generated small enough that keys collide often.
#[derive(Clone, Debug, Arbitrary)]
struct GenEvent {
    /// Which calendar the event belongs to.
    #[arbitrary(with = gens::constant_from([0u8, 1u8]))]
    calendar: u8,
    /// Which event id it is.
    #[arbitrary(with = gens::constant_from([0u8, 1u8, 2u8]))]
    id: u8,
    #[arbitrary(with = gens::i64_range(0..=20))]
    start: i64,
    #[arbitrary(with = gens::i64_range(0..=10))]
    length: i64,
    #[arbitrary(with = gens::constant_from([0u8, 1u8]))]
    all_day: u8,
    #[arbitrary(with = gens::constant_from([0u8, 1u8, 2u8]))]
    status: u8,
}

impl GenEvent {
    /// The event this describes for `name`.
    fn event(&self, name: &str) -> Event {
        let id = format!("e{}", self.id + 1);
        Event {
            key: EventKey {
                account: name.to_owned(),
                calendar: format!("c{}", self.calendar + 1),
                id: id.clone(),
            },
            uid: id.clone(),
            title: id,
            location: String::new(),
            description: String::new(),
            start: self.start,
            end: self.start + self.length,
            all_day: self.all_day == 1,
            status: match self.status {
                0 => Status::Confirmed,
                1 => Status::Tentative,
                _ => Status::Cancelled,
            },
            response: Response::Accepted,
            busy: true,
            url: String::new(),
        }
    }
}

/// One thing the property does to the store.
#[derive(Clone, Debug, Arbitrary)]
struct Step {
    /// Which account the step is about: `a` or `b`.
    #[arbitrary(with = gens::constant_from([0u8, 1u8]))]
    account: u8,
    /// 0 syncs, 1 records a failed sync, 2 removes the account.
    #[arbitrary(with = gens::constant_from([0u8, 0u8, 0u8, 1u8, 1u8, 2u8]))]
    action: u8,
    #[arbitrary(with = gens::vec(<GenEvent as Arbitrary>::arbitrary(), 0..=4))]
    events: Vec<GenEvent>,
    /// Calendar indexes the server lists.
    #[arbitrary(with = gens::vec(gens::constant_from([0u8, 1u8]), 0..=2))]
    listed: Vec<u8>,
    /// Calendar indexes whose event fetch was partial.
    #[arbitrary(with = gens::vec(gens::constant_from([0u8, 1u8]), 0..=1))]
    incomplete: Vec<u8>,
    /// The synced window's start.
    #[arbitrary(with = gens::i64_range(-5..=25))]
    from: i64,
    /// The synced window's length.
    #[arbitrary(with = gens::i64_range(0..=15))]
    span: i64,
}

#[test]
fn the_feed_replays_into_the_stored_events() {
    property(
        gens::vec(<Step as Arbitrary>::arbitrary(), 0..=8),
        |_cx, steps| {
            let tmp = TempProfile::new("props-feed");
            let mut store = Store::open(tmp.path()).unwrap();
            store.put_account(&account("a")).unwrap();
            store.put_account(&account("b")).unwrap();
            let mut at = 0i64;

            for step in steps {
                let name = if step.account == 0 { "a" } else { "b" };
                at += 1;
                match step.action {
                    2 => {
                        store.remove_account(name, at).unwrap();
                    }
                    1 => {
                        store
                            .record_sync(&state(name, at, false, "the server is down", 0))
                            .unwrap();
                    }
                    _ => {
                        let calendars = step
                            .listed
                            .iter()
                            .map(|index| Calendar {
                                id: format!("c{}", index + 1),
                                name: format!("C{}", index + 1),
                            })
                            .collect::<Vec<_>>();
                        let incomplete = step
                            .incomplete
                            .iter()
                            .map(|index| format!("c{}", index + 1))
                            .collect::<Vec<_>>();
                        let fetched = Fetched {
                            calendars: calendars.clone(),
                            incomplete,
                            events: step.events.iter().map(|raw| raw.event(name)).collect(),
                            warnings: Vec::new(),
                        };
                        let window = Window {
                            start: step.from,
                            end: step.from + step.span,
                        };
                        let plan =
                            sync::reconcile(&store.all_events().unwrap(), &fetched, name, window);
                        store
                            .apply_sync(
                                name,
                                &fetched.calendars,
                                &plan,
                                &state(name, at, true, "", plan.upsert.len() as i64),
                            )
                            .unwrap();
                    }
                }

                let rows = all_rows(&store);
                let changes = rows
                    .iter()
                    .map(|row| row.change.clone())
                    .collect::<Vec<_>>();
                assert_eq!(
                    feed::fold(&[], &changes),
                    store.all_events().unwrap(),
                    "the feed no longer describes the stored events after step {at}"
                );
                let seqs = rows.iter().map(|row| row.seq).collect::<Vec<_>>();
                assert_eq!(
                    seqs,
                    (1..=seqs.len() as i64).collect::<Vec<_>>(),
                    "sequence numbers are not 1..=n after step {at}"
                );
            }
        },
    )
    .runs(30)
    .failure_dir("none")
    .check();
}
