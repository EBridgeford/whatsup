//! What `remind` announces, and how it stays quiet about what it already said.

use whatsup_core::event::Event;
use whatsup_core::remind as core_remind;
use whatsup_core::remind::RemindPolicy;
use whatsup_core::time::Offsets;
use whatsup_store::{Reader, Store};

use crate::clock::LocalZone;
use crate::notify::Notifier;

/// How far into the past `remind` looks for something still due.
const PAST: i64 = 86_400;

/// How far into the future `remind` looks for something about to start.
const AHEAD: i64 = 2 * 86_400;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The events that are due and not yet announced.
pub fn select(
    store: &Reader,
    now: i64,
    lead: Option<i64>,
    offsets: &dyn Offsets,
) -> Result<Vec<Event>> {
    let events = store.events_between(now.saturating_sub(PAST), now.saturating_add(AHEAD), None)?;
    let notified = store.notified()?;
    let policy = RemindPolicy {
        lead: lead.unwrap_or(RemindPolicy::default().lead),
        ..RemindPolicy::default()
    };
    Ok(core_remind::due(&events, &notified, now, &policy, offsets))
}

/// Runs `remind`: announce what is due, mark it only once the notifier succeeded.
pub fn run(
    store: &mut Store,
    notifier: &Notifier,
    now: i64,
    offsets: &LocalZone,
    lead: Option<i64>,
    dry_run: bool,
) -> Result<u8> {
    let due = select(store.reader(), now, lead, offsets)?;
    let Some(notification) = core_remind::compose(&due, now, offsets) else {
        println!("due=0");
        return Ok(0);
    };
    if dry_run {
        println!("due={}", due.len());
        println!("title={}", notification.title);
        println!("body={}", notification.body);
        return Ok(0);
    }
    notifier.run(&notification.title, &notification.body)?;
    let marked = store.mark_notified(&core_remind::keys(&due), now)?;
    println!("due={} notified={marked}", due.len());
    Ok(0)
}
