//! The clock and the system time zone: the only impure time sources of this binary.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use whatsup_core::time::Offsets;

/// The system time zone, exposed to the core as one offset per instant.
#[derive(Debug)]
pub struct LocalTime {
    zone: TimeZone,
}

impl LocalTime {
    /// The system time zone. jiff honours `TZ` and the platform's zone database.
    pub fn system() -> Self {
        Self {
            zone: TimeZone::system(),
        }
    }

    /// The current instant in epoch seconds.
    pub fn now(&self) -> i64 {
        Timestamp::now().as_second()
    }
}

impl Offsets for LocalTime {
    fn offset_at(&self, epoch: i64) -> i32 {
        // jiff cannot represent instants outside the proleptic years ±9999; a read of
        // such a (never stored) instant falls back to UTC instead of failing.
        match Timestamp::from_second(epoch) {
            Ok(timestamp) => self.zone.to_offset(timestamp).seconds(),
            Err(_) => 0,
        }
    }
}
