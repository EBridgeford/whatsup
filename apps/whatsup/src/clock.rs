//! The imperative clock and the jiff-backed local time zone.

use whatsup_core::ical::ZoneResolver;
use whatsup_core::time::{Civil, Offsets};

/// The clock the shell reads. `--now` fixes it; otherwise it is the system clock.
pub struct Clock {
    fixed: Option<i64>,
}

impl Clock {
    pub fn new(fixed: Option<i64>) -> Clock {
        Clock { fixed }
    }

    /// The current instant, epoch seconds UTC.
    pub fn now(&self) -> i64 {
        match self.fixed {
            Some(instant) => instant,
            None => jiff::Timestamp::now().as_second(),
        }
    }
}

/// The system's local time zone, as the offset-at-an-instant interface the core wants.
pub struct LocalZone {
    zone: jiff::tz::TimeZone,
}

impl LocalZone {
    pub fn system() -> Result<LocalZone, String> {
        jiff::tz::TimeZone::try_system()
            .map(|zone| LocalZone { zone })
            .map_err(|error| format!("cannot read the system time zone: {error}"))
    }
}

impl Offsets for LocalZone {
    fn offset_at(&self, epoch: i64) -> i32 {
        match jiff::Timestamp::from_second(epoch) {
            Ok(timestamp) => {
                let offset: jiff::SignedDuration = self.zone.to_offset(timestamp).into();
                i32::try_from(offset.as_secs()).unwrap_or(0)
            }
            Err(_) => 0,
        }
    }
}

/// TZID labels resolved against the system's IANA time zone database.
pub struct Zones;

impl ZoneResolver for Zones {
    fn to_epoch(&self, tzid: &str, civil: &Civil) -> Option<i64> {
        let zone = jiff::tz::TimeZone::get(tzid).ok()?;
        let datetime = jiff::civil::DateTime::new(
            i16::try_from(civil.year).ok()?,
            i8::try_from(civil.month).ok()?,
            i8::try_from(civil.day).ok()?,
            i8::try_from(civil.hour).ok()?,
            i8::try_from(civil.minute).ok()?,
            i8::try_from(civil.second).ok()?,
            0,
        )
        .ok()?;
        let zoned = datetime.to_zoned_datetime(zone).ok()?;
        Some(zoned.timestamp().as_second())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_fixed_clock_reports_the_instant_it_was_given() {
        let clock = Clock::new(Some(1_796_500_000));
        assert_eq!(clock.now(), 1_796_500_000);
    }

    #[test]
    fn the_system_clock_is_after_the_year_2000() {
        assert!(Clock::new(None).now() > 946_684_800);
    }

    #[test]
    fn the_local_zone_answers_every_instant_with_a_sane_offset() {
        let zone = LocalZone::system().unwrap();
        for epoch in [0, 1_796_500_000, -1_000_000_000] {
            let offset = zone.offset_at(epoch);
            assert!(
                (-18 * 3_600..=18 * 3_600).contains(&offset),
                "{epoch}: {offset}"
            );
        }
    }
}
