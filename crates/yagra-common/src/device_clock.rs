// SPDX-License-Identifier: AGPL-3.0-only
//! How far a device's clock is from the poller's (ADR-280).
//!
//! A few devices answer their current time over SNMP. The poller reads it, compares it with its
//! own clock at the moment the answer arrives, and reports the difference as [`METRIC`], so an
//! ordinary threshold rule pages on it. The poller keeps no previous value (ADR-012).
//!
//! The time arrives in one of two shapes, and both are octet strings, which the numeric GET skips.
//! So the poller takes every OID listed in [`SOURCES`] out of that GET and reads it with a raw walk
//! of its parent instead ([`source_for`], [`parent_column`]).
//!
//! Measured 2026-12-03 on a lab deployment's PoC devices and on LibreNMS recordings:
//! - Cisco IOS-XE (Catalyst 3650, 9800) and NX-OS (Nexus 3000) answer `cntpSysClock`, an NTP
//!   timestamp. Classic IOS 15.2 (Catalyst 2960X, 891) does not answer it at all.
//! - Huawei YunShan (CloudEngine S5735-L) implements no NTP MIB and no `hrSystemDate`, but answers
//!   the UTC time as text at `1.3.6.1.4.1.2011.5.25.205.1.2.0`. The OID beside it, `….205.1.1.0`,
//!   answers the local time, and `….19.1.1.1.0` a DateAndTime with no zone, also local: neither
//!   can be compared without knowing the device's zone, so neither is read.
//!
//! Measured 2026-12-04 on the PoC: a Cisco ACE 4710 and NX-OS 5.2 on a Nexus 5000 answer
//! `cntpSysClock` with each 32-bit half **little endian** — the first octet steps once a second.
//! Read big endian, the value jumps by years between polls and its sign follows the low octet.
//! [`device_unix_seconds`] therefore takes the poller's time and accepts the swapped reading when
//! only it lands near that time (see [`SWAPPED_WITHIN_SECONDS`]).
//!
//! ⚠️ The reference is the poller's clock. A poller host whose own clock is wrong makes every
//! device it polls look wrong by the same amount.

/// The computed metric: the device's clock minus the poller's, in seconds. Positive means the
/// device is ahead.
pub const METRIC: &str = "device_clock_offset_seconds";

/// How one source spells the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockFormat {
    /// An NTP timestamp: 32 bits of seconds since 1900-01-01 UTC, then 32 bits of fraction, big
    /// endian (RFC 5905). CISCO-NTP-MIB `NTPTimeStamp`.
    NtpTimestamp,
    /// UTC as text, `year-month-day,hour:minute:second` with no zero padding
    /// (`"2026-12-3,10:18:4"`). Huawei.
    HuaweiUtcText,
}

/// One OID that answers a device's current time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockSource {
    /// The scalar instance OID, ending in `.0`.
    pub oid: &'static str,
    /// How its value is spelled.
    pub format: ClockFormat,
}

/// `cntpSysClock` (CISCO-NTP-MIB).
pub const CISCO_NTP_SYS_CLOCK: &str = "1.3.6.1.4.1.9.9.168.1.1.10.0";
/// Huawei's UTC time as text (measured on YunShan; the MIB module name is not published).
pub const HUAWEI_UTC_TIME: &str = "1.3.6.1.4.1.2011.5.25.205.1.2.0";

/// Every OID the poller reads as a clock. A collection item naming one of these is read raw and
/// reported as [`METRIC`] whatever metric name the item carries.
pub const SOURCES: &[ClockSource] = &[
    ClockSource {
        oid: CISCO_NTP_SYS_CLOCK,
        format: ClockFormat::NtpTimestamp,
    },
    ClockSource {
        oid: HUAWEI_UTC_TIME,
        format: ClockFormat::HuaweiUtcText,
    },
];

/// The clock source an OID names, if it is one.
#[must_use]
pub fn source_for(oid: &str) -> Option<&'static ClockSource> {
    SOURCES.iter().find(|s| s.oid == oid)
}

/// The column a scalar instance OID belongs to: the OID without its trailing `.0`. A raw walk of
/// it returns the one row, `.0`.
#[must_use]
pub fn parent_column(oid: &str) -> Option<&str> {
    oid.strip_suffix(".0")
}

/// Seconds from 1900-01-01 to 1970-01-01.
const NTP_UNIX_OFFSET: i64 = 2_208_988_800;

/// How near the poller's time a byte-swapped NTP timestamp must land to be believed: an hour.
///
/// The window has to be narrow because of what a swap does to an ordinary clock that is simply
/// wrong. Read swapped, the top octet is the device's lowest seconds octet, so as that octet steps
/// through its 256 values the swapped reading sweeps the whole 32-bit range in steps of 2^24
/// seconds (194 days). With a year's window three or four of those steps always landed inside it,
/// and an unset 1993 clock read as months out on about one poll in seventy. With an hour, a step
/// lands inside it only when the other three octets happen to place one there, about one hour in
/// two thousand, and then for one second in 256. The price: a swapping device whose clock is more
/// than an hour out is read the standard way, which is decades out.
pub const SWAPPED_WITHIN_SECONDS: f64 = 3_600.0;

/// The device's time as Unix seconds, from the raw octets its source answered. `None` when the
/// octets are not a time in that format, or name no time at all (an unset NTP clock is all zero).
///
/// `poller_unix_seconds` is the poller's time when it asked. It only decides the byte order of an
/// NTP timestamp: the standard big-endian reading wins unless the swapped one is nearer that time
/// **and** within [`SWAPPED_WITHIN_SECONDS`] of it (ACE 4710, NX-OS 5.2 — see the module doc).
#[must_use]
pub fn device_unix_seconds(
    format: ClockFormat,
    bytes: &[u8],
    poller_unix_seconds: f64,
) -> Option<f64> {
    match format {
        ClockFormat::NtpTimestamp => {
            let standard = ntp_timestamp(bytes, u32::from_be_bytes)?;
            let swapped = ntp_timestamp(bytes, u32::from_le_bytes)?;
            let distance = |t: f64| (t - poller_unix_seconds).abs();
            if distance(swapped) <= SWAPPED_WITHIN_SECONDS && distance(swapped) < distance(standard)
            {
                Some(swapped)
            } else {
                Some(standard)
            }
        }
        ClockFormat::HuaweiUtcText => huawei_utc_text(bytes),
    }
}

/// An NTP timestamp whose two 32-bit halves are read with `word`.
fn ntp_timestamp(bytes: &[u8], word: fn([u8; 4]) -> u32) -> Option<f64> {
    let b: &[u8; 8] = bytes.try_into().ok()?;
    let secs = word([b[0], b[1], b[2], b[3]]);
    let frac = word([b[4], b[5], b[6], b[7]]);
    if secs == 0 && frac == 0 {
        return None;
    }
    // RFC 4330 section 3: a seconds field whose top bit is clear is in the era that starts in
    // 2036, not in 1900-1968, which no running device reports.
    let mut secs = i64::from(secs);
    if secs < 0x8000_0000 {
        secs += 1 << 32;
    }
    Some((secs - NTP_UNIX_OFFSET) as f64 + f64::from(frac) / 4_294_967_296.0)
}

fn huawei_utc_text(bytes: &[u8]) -> Option<f64> {
    let text = std::str::from_utf8(bytes).ok()?.trim();
    let (date, time) = text.split_once(',')?;
    let mut d = date.split('-');
    let year: i64 = number(d.next()?)?;
    let month: u32 = number(d.next()?)?;
    let day: u32 = number(d.next()?)?;
    let mut t = time.split(':');
    let hour: u32 = number(t.next()?)?;
    let minute: u32 = number(t.next()?)?;
    let second: u32 = number(t.next()?)?;
    if d.next().is_some() || t.next().is_some() {
        return None;
    }
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some((days * 86_400 + i64::from(hour * 3_600 + minute * 60 + second)) as f64)
}

/// A field of one to four ASCII digits; anything else is not a number here.
fn number<T: std::str::FromStr>(s: &str) -> Option<T> {
    if s.is_empty() || s.len() > 4 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The offset to report: the device's time minus the poller's, both as Unix time, in seconds.
///
/// `poller_unix_ms` should be the middle of the request that read the device's time — the device
/// sampled its clock somewhere inside that round trip.
#[must_use]
pub fn offset_seconds(device_unix_seconds: f64, poller_unix_ms: i64) -> f64 {
    device_unix_seconds - poller_unix_ms as f64 / 1_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The poller's time in the tests that do not depend on it: 2026-12-04, when the swapped
    /// readings were measured.
    const NOW: f64 = 1_796_354_869.854;

    /// `cntpSysClock` as recorded on a Catalyst 9800 (LibreNMS recording `iosxe_c9800`):
    /// 2024-09-02 15:32:33 UTC and a fraction.
    #[test]
    fn the_recorded_cisco_clock_reads_as_its_date() {
        let bytes = [0xea, 0x80, 0x59, 0x11, 0x3c, 0x6a, 0x7f, 0xa0];
        let t = device_unix_seconds(ClockFormat::NtpTimestamp, &bytes, NOW).unwrap();
        assert_eq!(t.floor(), 1_725_291_153.0);
        assert!((t - 1_725_291_153.236).abs() < 0.001);
    }

    /// `cntpSysClock` as a Cisco ACE 4710 answered it on 2026-12-04, three polls five seconds
    /// apart, each half little endian: the first octet steps once a second. Read swapped, each one
    /// lands within two seconds of the poller's time.
    #[test]
    fn a_clock_sent_with_its_halves_swapped_reads_as_the_time_it_is() {
        for (bytes, poller) in [
            (
                [0xab, 0xb1, 0xbc, 0xee, 0x76, 0x30, 0x62, 0xbb],
                1_796_354_858.169,
            ),
            (
                [0xb0, 0xb1, 0xbc, 0xee, 0xec, 0x64, 0x70, 0xd8],
                1_796_354_864.746,
            ),
            (
                [0xb7, 0xb1, 0xbc, 0xee, 0x80, 0x61, 0xf9, 0x6b],
                1_796_354_869.854,
            ),
        ] {
            let t = device_unix_seconds(ClockFormat::NtpTimestamp, &bytes, poller).unwrap();
            assert!(
                (t - poller).abs() < 2.0,
                "{bytes:02x?} read as {t}, poller {poller}"
            );
        }
    }

    /// A clock that is wrong by years is reported as wrong, read the standard way: the swapped
    /// reading is believed only when it lands within an hour of the poller's time.
    #[test]
    fn a_clock_years_out_is_read_big_endian_whatever_its_octets() {
        // The 9800 recording: 2024-09-02, two years behind NOW. Swapped, it is 2045.
        let bytes = [0xea, 0x80, 0x59, 0x11, 0x3c, 0x6a, 0x7f, 0xa0];
        let t = device_unix_seconds(ClockFormat::NtpTimestamp, &bytes, NOW).unwrap();
        assert_eq!(t.floor(), 1_725_291_153.0);
        // A clock that was never set (1993-03-01, Cisco's default) stays 1993.
        let unset = 2_939_932_800_u32.to_be_bytes();
        let bytes = [unset[0], unset[1], unset[2], unset[3], 0, 0, 0, 0];
        let t = device_unix_seconds(ClockFormat::NtpTimestamp, &bytes, NOW).unwrap();
        assert_eq!(t, 730_944_000.0);
    }

    /// The same two clocks as they run: every second for two full turns of the lowest seconds
    /// octet. Read swapped, that octet is the top one, so the swapped reading sweeps the whole
    /// range once per turn; with a year's window it landed close enough to be believed at seconds
    /// 109-111 of the 1993 clock and 220-223 of the 2024 one.
    #[test]
    fn a_running_clock_years_out_is_never_read_as_swapped() {
        for start in [2_939_932_800_u32, 3_934_279_953] {
            for tick in 0..512 {
                let secs = start + tick;
                let s = secs.to_be_bytes();
                let bytes = [s[0], s[1], s[2], s[3], 0x3c, 0x6a, 0x7f, 0xa0];
                let t = device_unix_seconds(ClockFormat::NtpTimestamp, &bytes, NOW).unwrap();
                assert_eq!(
                    t.floor(),
                    f64::from(secs) - NTP_UNIX_OFFSET as f64,
                    "{secs} read as {t}"
                );
            }
        }
    }

    #[test]
    fn an_unset_ntp_clock_is_no_time() {
        assert_eq!(
            device_unix_seconds(ClockFormat::NtpTimestamp, &[0; 8], NOW),
            None
        );
    }

    #[test]
    fn an_ntp_timestamp_must_be_eight_bytes() {
        assert_eq!(
            device_unix_seconds(ClockFormat::NtpTimestamp, &[0xea; 7], NOW),
            None
        );
        assert_eq!(
            device_unix_seconds(ClockFormat::NtpTimestamp, &[0xea; 9], NOW),
            None
        );
        assert_eq!(
            device_unix_seconds(ClockFormat::NtpTimestamp, b"", NOW),
            None
        );
    }

    /// After 2036-02-07 the seconds field wraps; a small value is the new era, not 1900.
    #[test]
    fn an_ntp_timestamp_after_the_2036_wrap_reads_forwards() {
        let t = device_unix_seconds(
            ClockFormat::NtpTimestamp,
            &[0, 0, 0, 10, 0, 0, 0, 0],
            2_085_978_506.0,
        )
        .unwrap();
        // 2036-02-07 06:28:16 UTC is Unix 2085978496; ten seconds later.
        assert_eq!(t, 2_085_978_506.0);
    }

    /// The UTC text as answered by a YunShan S5735-L on 2026-12-03 (no zero padding).
    #[test]
    fn the_measured_huawei_text_reads_as_utc() {
        let t = device_unix_seconds(ClockFormat::HuaweiUtcText, b"2026-12-3,10:18:4", NOW).unwrap();
        // 2026-12-03T10:18:04Z
        assert_eq!(t, 1_796_293_084.0);
    }

    #[test]
    fn padded_huawei_text_reads_the_same() {
        assert_eq!(
            device_unix_seconds(ClockFormat::HuaweiUtcText, b"2026-12-03,10:18:04", NOW),
            device_unix_seconds(ClockFormat::HuaweiUtcText, b"2026-12-3,10:18:4", NOW),
        );
    }

    #[test]
    fn huawei_text_on_a_leap_day_and_new_year() {
        assert_eq!(
            device_unix_seconds(ClockFormat::HuaweiUtcText, b"2028-2-29,0:0:0", NOW),
            Some(1_835_395_200.0)
        );
        assert_eq!(
            device_unix_seconds(ClockFormat::HuaweiUtcText, b"1970-1-1,0:0:0", NOW),
            Some(0.0)
        );
    }

    #[test]
    fn text_that_is_not_that_shape_is_no_time() {
        for bad in [
            &b""[..],
            b"2026-12-3",
            b"2026-12-3 10:18:4",
            b"2026-13-3,10:18:4",
            b"2026-2-30,10:18:4",
            b"2027-2-29,10:18:4",
            b"2026-12-3,24:00:00",
            b"2026-12-3,10:60:00",
            b"2026-12-3,10:18:4:1",
            b"2026-12-3-1,10:18:4",
            b"2026-12-3,10:18:+4",
            b"2026-12-3,10:18:4.5",
            b"\xff\xfe",
            b"1969-12-31,23:59:59",
        ] {
            assert_eq!(
                device_unix_seconds(ClockFormat::HuaweiUtcText, bad, NOW),
                None,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn the_offset_is_device_minus_poller() {
        assert_eq!(offset_seconds(1_000.0, 940_000), 60.0);
        assert_eq!(offset_seconds(1_000.0, 1_180_500), -180.5);
    }

    #[test]
    fn every_source_is_a_scalar_with_a_parent_column() {
        for s in SOURCES {
            assert_eq!(source_for(s.oid), Some(s));
            let parent = parent_column(s.oid).unwrap();
            assert_eq!(format!("{parent}.0"), s.oid);
        }
        assert_eq!(source_for("1.3.6.1.2.1.1.3.0"), None);
    }

    /// Every source is collected by some built-in template under [`METRIC`], and every template
    /// item named [`METRIC`] reads a source. A rename on either side would leave the clock read as
    /// a number, which a string never is, so the metric would silently never appear.
    #[test]
    fn every_source_is_collected_under_the_metric_name() {
        let templates = crate::collection::builtin_templates();
        let items: Vec<_> = templates.iter().flat_map(|t| t.items.iter()).collect();
        for s in SOURCES {
            assert!(
                items.iter().any(|i| i.oid == s.oid
                    && i.metric_name == METRIC
                    && i.kind == crate::collection::CollectionKind::Scalar),
                "{} is collected by no built-in template",
                s.oid
            );
        }
        for i in items.iter().filter(|i| i.metric_name == METRIC) {
            assert!(
                source_for(&i.oid).is_some(),
                "{} is not a clock source",
                i.oid
            );
        }
    }
}
