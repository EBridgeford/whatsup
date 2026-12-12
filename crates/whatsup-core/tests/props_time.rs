#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::cmp::Ordering;

use tear_pbt::prelude::*;
use whatsup_core::http::{percent_decode, percent_encode};
use whatsup_core::time::{
    Civil, FixedOffset, IcalTime, Offsets, civil_from_days, civil_from_epoch, days_from_civil,
    epoch_from_civil, format_date, format_ical_utc, format_rfc3339_utc, is_valid_date,
    local_midnight, parse_date, parse_ical_duration, parse_ical_time, parse_rfc3339, parse_span,
};

/// The epoch of "now" for these properties: 2026-12-15T00:00:00Z.
fn anchor() -> i64 {
    days_from_civil(2026, 12, 15) * 86_400
}

/// Roughly ±200 years, in seconds.
const TWO_HUNDRED_YEARS: i64 = 200 * 366 * 86_400;

#[test]
fn civil_from_days_round_trips_valid_dates() {
    property(
        gens::tuple((
            gens::i32_range(1..=9999),
            gens::u8_range(1..=12),
            gens::u8_range(1..=31),
        )),
        |_cx, (year, month, day)| {
            if !is_valid_date(year, month, day) {
                return;
            }
            let days = days_from_civil(year, month, day);
            assert_eq!(civil_from_days(days), (year, month, day));
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn days_from_civil_is_strictly_monotonic() {
    let date = || {
        gens::tuple((
            gens::i32_range(1..=9999),
            gens::u8_range(1..=12),
            gens::u8_range(1..=31),
        ))
    };
    property(gens::tuple((date(), date())), |_cx, (a, b)| {
        if !is_valid_date(a.0, a.1, a.2) || !is_valid_date(b.0, b.1, b.2) {
            return;
        }
        let da = days_from_civil(a.0, a.1, a.2);
        let db = days_from_civil(b.0, b.1, b.2);
        match a.cmp(&b) {
            Ordering::Less => assert!(da < db, "{a:?} -> {da} !< {b:?} -> {db}"),
            Ordering::Greater => assert!(da > db, "{a:?} -> {da} !> {b:?} -> {db}"),
            Ordering::Equal => assert_eq!(da, db),
        }
    })
    .failure_dir("none")
    .check();
}

#[test]
fn civil_from_epoch_round_trips() {
    let from = anchor() - TWO_HUNDRED_YEARS;
    let to = anchor() + TWO_HUNDRED_YEARS;
    property(gens::i64_range(from..=to), |_cx, t| {
        let civil = civil_from_epoch(t);
        assert_eq!(epoch_from_civil(&civil), t);
    })
    .failure_dir("none")
    .check();
}

#[test]
fn rfc3339_round_trips() {
    let from = anchor() - TWO_HUNDRED_YEARS;
    let to = anchor() + TWO_HUNDRED_YEARS;
    property(gens::i64_range(from..=to), |_cx, t| {
        let text = format_rfc3339_utc(t);
        assert_eq!(parse_rfc3339(&text).unwrap(), t, "{text}");
    })
    .failure_dir("none")
    .check();
}

#[test]
fn ical_utc_round_trips() {
    let from = anchor() - TWO_HUNDRED_YEARS;
    let to = anchor() + TWO_HUNDRED_YEARS;
    property(gens::i64_range(from..=to), |_cx, t| {
        let text = format_ical_utc(t);
        assert_eq!(parse_ical_time(&text).unwrap(), IcalTime::Utc(t), "{text}");
    })
    .failure_dir("none")
    .check();
}

#[test]
fn date_round_trips() {
    let first = days_from_civil(1, 1, 1);
    let last = days_from_civil(9999, 12, 31);
    property(gens::i64_range(first..=last), |_cx, day| {
        let epoch = day * 86_400;
        let text = format_date(epoch);
        assert_eq!(parse_date(&text).unwrap(), epoch, "{text}");
    })
    .failure_dir("none")
    .check();
}

#[test]
fn rfc3339_offset_equals_utc_minus_offset() {
    property(
        gens::tuple((
            gens::i32_range(1..=9999),
            gens::u8_range(1..=12),
            gens::u8_range(1..=31),
            gens::u8_range(0..=23),
            gens::u8_range(0..=59),
            gens::u8_range(0..=59),
            gens::i64_range(0..=23 * 60 + 59),
        )),
        |_cx, (year, month, day, hour, minute, second, offset_minutes)| {
            if !is_valid_date(year, month, day) {
                return;
            }
            let (hh, mm) = (offset_minutes / 60, offset_minutes % 60);
            let text = format!(
                "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}+{hh:02}:{mm:02}"
            );
            let wall = Civil {
                year,
                month,
                day,
                hour,
                minute,
                second,
            };
            let expected = epoch_from_civil(&wall) - (hh * 3_600 + mm * 60);
            assert_eq!(parse_rfc3339(&text).unwrap(), expected, "{text}");
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn parsers_never_panic_on_arbitrary_strings() {
    property(gens::string(), |_cx, s| {
        let _results = [
            parse_rfc3339(&s).is_ok(),
            parse_ical_time(&s).is_ok(),
            parse_ical_duration(&s).is_ok(),
            parse_span(&s).is_ok(),
        ];
    })
    .failure_dir("none")
    .check();
}

#[test]
fn percent_encoding_round_trips() {
    property(gens::string(), |_cx, s| {
        assert_eq!(percent_decode(&percent_encode(&s)), s);
    })
    .failure_dir("none")
    .check();
}

#[test]
fn local_midnight_with_fixed_offset() {
    let first = days_from_civil(1, 1, 1);
    let last = days_from_civil(9999, 12, 31);
    property(
        gens::tuple((
            gens::i64_range(first..=last),
            gens::i32_range(-50_400..=50_400),
        )),
        |_cx, (day, offset)| {
            let date_epoch = day * 86_400;
            let fixed = FixedOffset(offset);
            assert_eq!(
                local_midnight(date_epoch, &fixed),
                date_epoch - offset as i64
            );
            assert_eq!(fixed.offset_at(date_epoch), offset);
        },
    )
    .failure_dir("none")
    .check();
}
