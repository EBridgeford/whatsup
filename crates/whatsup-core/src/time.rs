//! Proleptic Gregorian civil-date arithmetic, hand written (no time crates).
//!
//! All instants are `i64` epoch seconds UTC. Dates before 1970 are negative and use
//! floor division. The day algorithms are Howard Hinnant's `days_from_civil` /
//! `civil_from_days`; the arithmetic is done in `i128` so that no input can overflow.

/// A civil (wall clock) timestamp with one-second resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Civil {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// The only error type of this module: a human-readable reason.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid time: {0}")]
pub struct TimeError(pub String);

fn clamp_i64(v: i128) -> i64 {
    if v < i64::MIN as i128 {
        i64::MIN
    } else if v > i64::MAX as i128 {
        i64::MAX
    } else {
        v as i64
    }
}

/// Days since 1970-01-01 for the given proleptic Gregorian date.
///
/// Out-of-range month/day values are treated as offsets from the first of the month
/// (the Hinnant algorithm is linear in them); nothing panics.
pub fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = year as i128 - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i128;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day as i128 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    clamp_i64(era * 146_097 + doe - 719_468)
}

/// The proleptic Gregorian date `days` days after 1970-01-01.
pub fn civil_from_days(days: i64) -> (i32, u8, u8) {
    let z = days as i128 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    let year = if y < i32::MIN as i128 {
        i32::MIN
    } else if y > i32::MAX as i128 {
        i32::MAX
    } else {
        y as i32
    };
    (year, m as u8, d as u8)
}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Whether the date exists in the proleptic Gregorian calendar, years 1..=9999.
pub fn is_valid_date(year: i32, month: u8, day: u8) -> bool {
    (1..=9999).contains(&year)
        && (1..=12).contains(&month)
        && day >= 1
        && day <= days_in_month(year, month)
}

/// Epoch seconds for `c` read as UTC.
pub fn epoch_from_civil(c: &Civil) -> i64 {
    let days = days_from_civil(c.year, c.month, c.day) as i128;
    clamp_i64(days * 86_400 + c.hour as i128 * 3_600 + c.minute as i128 * 60 + c.second as i128)
}

/// The UTC civil timestamp of `epoch`.
pub fn civil_from_epoch(epoch: i64) -> Civil {
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Civil {
        year,
        month,
        day,
        hour: (secs / 3_600) as u8,
        minute: ((secs % 3_600) / 60) as u8,
        second: (secs % 60) as u8,
    }
}

/// Reads exactly `len` ASCII digits at byte offset `at`.
fn number(b: &[u8], at: usize, len: usize) -> Option<i64> {
    let end = at.checked_add(len)?;
    let chunk = b.get(at..end)?;
    let mut v: i64 = 0;
    for &c in chunk {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((c - b'0') as i64)?;
    }
    Some(v)
}

fn rfc3339_error(s: &str) -> TimeError {
    TimeError(format!("not an RFC 3339 instant: {s:?}"))
}

/// Parses `"2026-12-15T14:00:00-06:00"`, `"2026-12-15T20:00:00Z"` or a `"…Z"` value
/// with a fractional second (truncated). Years 1..=9999 only.
pub fn parse_rfc3339(s: &str) -> Result<i64, TimeError> {
    let b = s.as_bytes();
    let bad = || rfc3339_error(s);

    let year = number(b, 0, 4).ok_or_else(bad)? as i32;
    if b.get(4) != Some(&b'-') {
        return Err(bad());
    }
    let month = number(b, 5, 2).ok_or_else(bad)? as u8;
    if b.get(7) != Some(&b'-') {
        return Err(bad());
    }
    let day = number(b, 8, 2).ok_or_else(bad)? as u8;
    if !matches!(b.get(10), Some(b'T') | Some(b't')) {
        return Err(bad());
    }
    let hour = number(b, 11, 2).ok_or_else(bad)? as u8;
    if b.get(13) != Some(&b':') {
        return Err(bad());
    }
    let minute = number(b, 14, 2).ok_or_else(bad)? as u8;
    if b.get(16) != Some(&b':') {
        return Err(bad());
    }
    let second = number(b, 17, 2).ok_or_else(bad)? as u8;

    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while matches!(b.get(i), Some(c) if c.is_ascii_digit()) {
            i += 1;
        }
        if i == start {
            return Err(bad());
        }
    }

    let offset = match b.get(i) {
        Some(b'Z') | Some(b'z') => {
            i += 1;
            0i64
        }
        Some(&sign) if sign == b'+' || sign == b'-' => {
            let hh = number(b, i + 1, 2).ok_or_else(bad)?;
            let mut j = i + 3;
            if b.get(j) == Some(&b':') {
                j += 1;
            }
            let mm = number(b, j, 2).ok_or_else(bad)?;
            if hh > 23 || mm > 59 {
                return Err(bad());
            }
            i = j + 2;
            let total = hh * 3_600 + mm * 60;
            if sign == b'-' { -total } else { total }
        }
        _ => return Err(bad()),
    };
    if i != b.len() {
        return Err(bad());
    }
    if !is_valid_date(year, month, day) || hour > 23 || minute > 59 || second > 59 {
        return Err(bad());
    }
    let days = days_from_civil(year, month, day) as i128;
    let secs = days * 86_400 + hour as i128 * 3_600 + minute as i128 * 60 + second as i128
        - offset as i128;
    Ok(clamp_i64(secs))
}

/// `"2026-12-15T20:00:00Z"`.
pub fn format_rfc3339_utc(epoch: i64) -> String {
    let c = civil_from_epoch(epoch);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        c.year, c.month, c.day, c.hour, c.minute, c.second
    )
}

/// `"2026-12-24"` -> UTC midnight of that day.
pub fn parse_date(s: &str) -> Result<i64, TimeError> {
    let b = s.as_bytes();
    let bad = || TimeError(format!("not a date: {s:?}"));
    if b.len() != 10 || b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
        return Err(bad());
    }
    let year = number(b, 0, 4).ok_or_else(bad)? as i32;
    let month = number(b, 5, 2).ok_or_else(bad)? as u8;
    let day = number(b, 8, 2).ok_or_else(bad)? as u8;
    if !is_valid_date(year, month, day) {
        return Err(bad());
    }
    Ok(days_from_civil(year, month, day) * 86_400)
}

/// `"2026-12-24"` (the UTC date of `epoch`).
pub fn format_date(epoch: i64) -> String {
    let (year, month, day) = civil_from_days(epoch.div_euclid(86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

/// An iCalendar DATE-TIME or DATE value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IcalTime {
    /// `"20261215T200000Z"`: an absolute instant.
    Utc(i64),
    /// `"20261215T140000"`: local to some zone we do not know.
    Floating(Civil),
    /// `"20261224"`: a floating date, as UTC midnight.
    Date(i64),
}

/// Parses `"20261215T200000Z"`, `"20261215T140000"` or `"20261224"`.
pub fn parse_ical_time(s: &str) -> Result<IcalTime, TimeError> {
    let b = s.as_bytes();
    let bad = || TimeError(format!("not an iCalendar time: {s:?}"));
    let year = number(b, 0, 4).ok_or_else(bad)? as i32;
    let month = number(b, 4, 2).ok_or_else(bad)? as u8;
    let day = number(b, 6, 2).ok_or_else(bad)? as u8;
    if !is_valid_date(year, month, day) {
        return Err(bad());
    }
    match b.len() {
        8 => Ok(IcalTime::Date(days_from_civil(year, month, day) * 86_400)),
        15 | 16 => {
            if !matches!(b.get(8), Some(b'T') | Some(b't')) {
                return Err(bad());
            }
            let hour = number(b, 9, 2).ok_or_else(bad)? as u8;
            let minute = number(b, 11, 2).ok_or_else(bad)? as u8;
            let second = number(b, 13, 2).ok_or_else(bad)? as u8;
            if hour > 23 || minute > 59 || second > 59 {
                return Err(bad());
            }
            let civil = Civil {
                year,
                month,
                day,
                hour,
                minute,
                second,
            };
            if b.len() == 16 {
                if !matches!(b.get(15), Some(b'Z') | Some(b'z')) {
                    return Err(bad());
                }
                Ok(IcalTime::Utc(epoch_from_civil(&civil)))
            } else {
                Ok(IcalTime::Floating(civil))
            }
        }
        _ => Err(bad()),
    }
}

/// `"20261215T200000Z"`.
pub fn format_ical_utc(epoch: i64) -> String {
    let c = civil_from_epoch(epoch);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        c.year, c.month, c.day, c.hour, c.minute, c.second
    )
}

/// Parses an RFC 5545 duration: `"PT1H"`, `"P1D"`, `"-PT15M"`, `"P1W"`, `"P1DT2H30M"`.
pub fn parse_ical_duration(s: &str) -> Result<i64, TimeError> {
    let b = s.as_bytes();
    let bad = |why: &str| TimeError(format!("invalid iCalendar duration {s:?}: {why}"));

    let mut i = 0;
    let mut sign = 1i64;
    match b.get(i) {
        Some(b'+') => i += 1,
        Some(b'-') => {
            sign = -1;
            i += 1;
        }
        _ => {}
    }
    if b.get(i) != Some(&b'P') {
        return Err(bad("expected P"));
    }
    i += 1;

    let mut total: i64 = 0;
    let mut in_time = false;
    let mut components = 0usize;
    let mut time_components = 0usize;
    loop {
        match b.get(i) {
            None => break,
            Some(b'T') => {
                if in_time {
                    return Err(bad("second T"));
                }
                in_time = true;
                i += 1;
                continue;
            }
            Some(_) => {}
        }
        let mut n: i64 = 0;
        let start = i;
        while let Some(&c) = b.get(i) {
            if !c.is_ascii_digit() {
                break;
            }
            n = n
                .checked_mul(10)
                .and_then(|v| v.checked_add((c - b'0') as i64))
                .ok_or_else(|| bad("number too large"))?;
            i += 1;
        }
        if i == start {
            return Err(bad("expected a number"));
        }
        let unit = *b.get(i).ok_or_else(|| bad("missing unit"))?;
        i += 1;
        let scale: i64 = match (in_time, unit) {
            (false, b'W') => 604_800,
            (false, b'D') => 86_400,
            (true, b'H') => 3_600,
            (true, b'M') => 60,
            (true, b'S') => 1,
            _ => return Err(bad("unknown unit")),
        };
        total = n
            .checked_mul(scale)
            .and_then(|v| total.checked_add(v))
            .ok_or_else(|| bad("duration too large"))?;
        components += 1;
        if in_time {
            time_components += 1;
        }
    }
    if components == 0 {
        return Err(bad("no components"));
    }
    if in_time && time_components == 0 {
        return Err(bad("T without a time component"));
    }
    Ok(sign * total)
}

/// Parses a CLI span: `"45s"`, `"90m"`, `"2h"`, `"7d"` -> positive seconds.
pub fn parse_span(s: &str) -> Result<i64, TimeError> {
    let bad = || TimeError(format!("invalid span {s:?} (try 45s, 90m, 2h or 7d)"));
    let b = s.as_bytes();
    let unit = *b.last().ok_or_else(bad)?;
    let scale: i64 = match unit {
        b's' => 1,
        b'm' => 60,
        b'h' => 3_600,
        b'd' => 86_400,
        _ => return Err(bad()),
    };
    let end = b.len() - 1;
    let digits = b.get(..end).ok_or_else(bad)?;
    if digits.is_empty() {
        return Err(bad());
    }
    let mut n: i64 = 0;
    for &c in digits {
        if !c.is_ascii_digit() {
            return Err(bad());
        }
        n = n
            .checked_mul(10)
            .and_then(|v| v.checked_add((c - b'0') as i64))
            .ok_or_else(bad)?;
    }
    let secs = n.checked_mul(scale).ok_or_else(bad)?;
    if secs <= 0 {
        return Err(bad());
    }
    Ok(secs)
}

/// Local UTC offset in seconds at an instant.
pub trait Offsets {
    fn offset_at(&self, epoch: i64) -> i32;
}

/// A constant offset (e.g. `FixedOffset(-6 * 3600)` for US Central Standard Time).
pub struct FixedOffset(pub i32);

impl Offsets for FixedOffset {
    fn offset_at(&self, _epoch: i64) -> i32 {
        self.0
    }
}

/// `"2026-12-15 14:00"` in the offset's local time.
pub fn format_local(epoch: i64, offsets: &dyn Offsets) -> String {
    let c = civil_from_epoch(epoch + offsets.offset_at(epoch) as i64);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        c.year, c.month, c.day, c.hour, c.minute
    )
}

/// The instant of local 00:00 on the floating date `date_epoch` (which is UTC midnight
/// of that date).
pub fn local_midnight(date_epoch: i64, offsets: &dyn Offsets) -> i64 {
    let day_start = date_epoch.div_euclid(86_400) * 86_400;
    day_start - offsets.offset_at(date_epoch) as i64
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn epoch(y: i32, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> i64 {
        epoch_from_civil(&Civil {
            year: y,
            month: mo,
            day: d,
            hour: h,
            minute: mi,
            second: s,
        })
    }

    #[test]
    fn epoch_day_is_zero() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(1969, 12, 31), -1);
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn leap_years() {
        assert!(is_valid_date(2000, 2, 29));
        assert!(!is_valid_date(1900, 2, 29));
        assert!(is_valid_date(2024, 2, 29));
        assert!(!is_valid_date(2023, 2, 29));
        assert!(!is_valid_date(2026, 4, 31));
        assert!(!is_valid_date(0, 1, 1));
        assert!(!is_valid_date(10_000, 1, 1));
    }

    #[test]
    fn known_dates() {
        assert_eq!(days_from_civil(2000, 1, 1), 10_957);
        assert_eq!(days_from_civil(2026, 12, 15), 20_802);
        assert_eq!(civil_from_days(20_802), (2026, 12, 15));
    }

    #[test]
    fn rfc3339_offsets_are_equivalent() {
        assert_eq!(
            parse_rfc3339("2026-12-15T14:00:00-06:00").unwrap(),
            parse_rfc3339("2026-12-15T20:00:00Z").unwrap()
        );
        assert_eq!(
            parse_rfc3339("2026-12-15T14:00:00-06:00").unwrap(),
            epoch(2026, 12, 15, 20, 0, 0)
        );
        assert_eq!(
            parse_rfc3339("2026-12-16T01:30:00+05:30").unwrap(),
            epoch(2026, 12, 15, 20, 0, 0)
        );
    }

    #[test]
    fn rfc3339_fractions_are_truncated() {
        assert_eq!(
            parse_rfc3339("2026-12-15T20:00:00.987654Z").unwrap(),
            epoch(2026, 12, 15, 20, 0, 0)
        );
    }

    #[test]
    fn rfc3339_rejects_malformed() {
        for s in [
            "",
            "2026-12-15",
            "2026-12-15T20:00:00",
            "2026-02-30T00:00:00Z",
            "2026-12-15T24:00:00Z",
            "2026-12-15T20:00:00.Z",
            "2026-12-15T20:00:00+24:00",
            "2026-13-01T00:00:00Z",
            "2026-12-15T20:00:00Zjunk",
            "not a time",
            "2026-12-15 20:00:00Z",
        ] {
            assert!(parse_rfc3339(s).is_err(), "{s:?} should be rejected");
        }
    }

    #[test]
    fn formats_round_trip() {
        let t = epoch(2026, 12, 15, 20, 0, 0);
        assert_eq!(format_rfc3339_utc(t), "2026-12-15T20:00:00Z");
        assert_eq!(parse_rfc3339(&format_rfc3339_utc(t)).unwrap(), t);
        assert_eq!(format_ical_utc(t), "20261215T200000Z");
        assert_eq!(
            parse_ical_time(&format_ical_utc(t)).unwrap(),
            IcalTime::Utc(t)
        );
        assert_eq!(format_date(t), "2026-12-15");
        assert_eq!(
            parse_date("2026-12-15").unwrap(),
            epoch(2026, 12, 15, 0, 0, 0)
        );
        assert_eq!(format_rfc3339_utc(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn dates_parse_and_reject() {
        assert_eq!(
            parse_date("2026-12-24").unwrap(),
            epoch(2026, 12, 24, 0, 0, 0)
        );
        assert_eq!(
            parse_date("2000-02-29").unwrap(),
            epoch(2000, 2, 29, 0, 0, 0)
        );
        for s in [
            "1900-02-29",
            "2026-2-24",
            "2026-12-24T00:00:00",
            "",
            "20x6-12-24",
        ] {
            assert!(parse_date(s).is_err(), "{s:?} should be rejected");
        }
    }

    #[test]
    fn ical_times_parse_all_forms() {
        let utc = epoch(2026, 12, 15, 20, 0, 0);
        assert_eq!(
            parse_ical_time("20261215T200000Z").unwrap(),
            IcalTime::Utc(utc)
        );
        assert_eq!(
            parse_ical_time("20261215T140000").unwrap(),
            IcalTime::Floating(Civil {
                year: 2026,
                month: 12,
                day: 15,
                hour: 14,
                minute: 0,
                second: 0
            })
        );
        assert_eq!(
            parse_ical_time("20261224").unwrap(),
            IcalTime::Date(epoch(2026, 12, 24, 0, 0, 0))
        );
        for s in ["20260230", "20261215T20000Z", "20261215T250000Z", ""] {
            assert!(parse_ical_time(s).is_err(), "{s:?} should be rejected");
        }
    }

    #[test]
    fn ical_durations() {
        assert_eq!(parse_ical_duration("P1DT2H30M").unwrap(), 95_400);
        assert_eq!(parse_ical_duration("PT1H").unwrap(), 3_600);
        assert_eq!(parse_ical_duration("P1D").unwrap(), 86_400);
        assert_eq!(parse_ical_duration("-PT15M").unwrap(), -900);
        assert_eq!(parse_ical_duration("P1W").unwrap(), 604_800);
        assert_eq!(parse_ical_duration("P2W").unwrap(), 1_209_600);
        for s in [
            "", "P", "PT", "1H", "P1H", "PT1D", "P1X", "P1DT", "PT1H2", "--P1D",
        ] {
            assert!(parse_ical_duration(s).is_err(), "{s:?} should be rejected");
        }
    }

    #[test]
    fn spans() {
        assert_eq!(parse_span("45s").unwrap(), 45);
        assert_eq!(parse_span("90m").unwrap(), 5_400);
        assert_eq!(parse_span("2h").unwrap(), 7_200);
        assert_eq!(parse_span("7d").unwrap(), 604_800);
        for s in [
            "",
            "s",
            "0s",
            "-5m",
            "5",
            "5x",
            "1.5h",
            " 5m",
            "99999999999999999999d",
        ] {
            assert!(parse_span(s).is_err(), "{s:?} should be rejected");
        }
    }

    #[test]
    fn local_formatting_and_midnight() {
        let t = epoch(2026, 12, 15, 20, 0, 0);
        let central = FixedOffset(-6 * 3_600);
        assert_eq!(format_local(t, &central), "2026-12-15 14:00");
        let date = epoch(2026, 12, 24, 0, 0, 0);
        assert_eq!(local_midnight(date, &central), date + 6 * 3_600);
        assert_eq!(local_midnight(date, &FixedOffset(0)), date);
    }

    #[test]
    fn negative_epochs() {
        assert_eq!(
            civil_from_epoch(-1),
            Civil {
                year: 1969,
                month: 12,
                day: 31,
                hour: 23,
                minute: 59,
                second: 59
            }
        );
        assert_eq!(format_rfc3339_utc(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn extreme_inputs_do_not_panic() {
        let _min = civil_from_days(i64::MIN);
        let _max = civil_from_days(i64::MAX);
        let _early = days_from_civil(i32::MIN, 0, 0);
        let _late = days_from_civil(i32::MAX, 255, 255);
        let _epoch_min = civil_from_epoch(i64::MIN);
        let _epoch_max = civil_from_epoch(i64::MAX);
        let _fmt = format_rfc3339_utc(i64::MAX);
    }
}
