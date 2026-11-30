//! Temporal values: date, time, datetime, local variants, and duration.
//!
//! Comparison semantics follow Neo4j/openCypher:
//! - Zoned types (TIME, DATETIME) compare by UTC instant.
//! - Local types compare by their local fields.
//! - Cross-kind comparisons fall back to a deterministic kind rank so the
//!   type remains totally ordered for canonicalization.

use std::cmp::Ordering;

const NANOS_PER_DAY: i128 = 86_400_000_000_000;

#[derive(Clone, Copy, Debug)]
pub enum Temporal {
    /// Calendar date, no time.
    Date { year: i64, month: u32, day: u32 },
    /// Time of day with a fixed UTC offset.
    Time {
        hour: u32,
        minute: u32,
        second: u32,
        nano: u32,
        offset_secs: i32,
    },
    /// Time of day, no offset.
    LocalTime {
        hour: u32,
        minute: u32,
        second: u32,
        nano: u32,
    },
    /// Date + time, no offset.
    LocalDateTime {
        year: i64,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
        nano: u32,
    },
    /// Date + time with a fixed UTC offset.
    DateTime {
        year: i64,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
        nano: u32,
        offset_secs: i32,
    },
    /// Calendar duration: whole months, whole days, and sub-day nanoseconds.
    Duration { months: i64, days: i64, nanos: i64 },
}

impl Temporal {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Temporal::Date { .. } => "DATE",
            Temporal::Time { .. } => "TIME",
            Temporal::LocalTime { .. } => "LOCAL TIME",
            Temporal::LocalDateTime { .. } => "LOCAL DATE TIME",
            Temporal::DateTime { .. } => "DATETIME",
            Temporal::Duration { .. } => "DURATION",
        }
    }

    /// Rank for cross-kind ordering. Neo4j order:
    /// DATE < TIME < LOCAL TIME < DATETIME < LOCAL DATE TIME < DURATION.
    fn rank(&self) -> u8 {
        match self {
            Temporal::Date { .. } => 0,
            Temporal::Time { .. } => 1,
            Temporal::LocalTime { .. } => 2,
            Temporal::DateTime { .. } => 3,
            Temporal::LocalDateTime { .. } => 4,
            Temporal::Duration { .. } => 5,
        }
    }

    fn ns_of_day(hour: u32, minute: u32, second: u32, nano: u32) -> i128 {
        ((hour as i128 * 60 + minute as i128) * 60 + second as i128) * 1_000_000_000 + nano as i128
    }

    fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
        // Howard Hinnant's days_from_civil; returns days since 1970-01-01.
        let y = if m <= 2 { y - 1 } else { y };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let mp = (m as i64 + 9) % 12;
        let doy = (153 * mp + 2) / 5 + d as i64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146097 + doe - 719468
    }

    fn civil_from_days(z: i64) -> (i64, u32, u32) {
        let z = z + 719468;
        let era = if z >= 0 { z } else { z - 146096 } / 146097;
        let doe = z - era * 146097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        (if m <= 2 { y + 1 } else { y }, m, d)
    }

    /// Nanoseconds since epoch as UTC instant (i128 to be safe).
    fn utc_instant_ns(&self) -> Option<i128> {
        match *self {
            Temporal::Time {
                hour,
                minute,
                second,
                nano,
                offset_secs,
            } => Some(
                Self::ns_of_day(hour, minute, second, nano) - offset_secs as i128 * 1_000_000_000,
            ),
            Temporal::DateTime {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nano,
                offset_secs,
            } => {
                let days = Self::days_from_civil(year, month, day) as i128;
                Some(
                    days * NANOS_PER_DAY + Self::ns_of_day(hour, minute, second, nano)
                        - offset_secs as i128 * 1_000_000_000,
                )
            }
            _ => None,
        }
    }

    /// Sort key for same-kind comparison.
    fn sort_key(&self) -> i128 {
        match *self {
            Temporal::Date { year, month, day } => Self::days_from_civil(year, month, day) as i128,
            Temporal::LocalTime {
                hour,
                minute,
                second,
                nano,
            }
            | Temporal::Time {
                hour,
                minute,
                second,
                nano,
                ..
            } => {
                // Zoned times compare by UTC instant; local times by local fields.
                if matches!(self, Temporal::Time { .. }) {
                    self.utc_instant_ns().unwrap_or(0)
                } else {
                    Self::ns_of_day(hour, minute, second, nano)
                }
            }
            Temporal::LocalDateTime {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nano,
            } => {
                Self::days_from_civil(year, month, day) as i128 * NANOS_PER_DAY
                    + Self::ns_of_day(hour, minute, second, nano)
            }
            Temporal::DateTime { .. } => self.utc_instant_ns().unwrap_or(0),
            Temporal::Duration {
                months,
                days,
                nanos,
            } => {
                // Lexicographic-ish: months dominate, then days, then nanos.
                // Packed into i128 with generous headroom per component.
                (months as i128) * (1i128 << 100) + (days as i128) * (1i128 << 60) + nanos as i128
            }
        }
    }

    /// Total order: same-kind semantic compare; cross-kind by rank.
    fn cmp_impl(&self, other: &Self) -> Ordering {
        match self.rank().cmp(&other.rank()) {
            Ordering::Equal => self.sort_key().cmp(&other.sort_key()),
            o => o,
        }
    }

    /// Neo4j-style string form used in TCK expected cells.
    pub fn display(&self) -> String {
        match *self {
            Temporal::Date { year, month, day } => format!("{year:04}-{month:02}-{day:02}"),
            Temporal::LocalTime {
                hour,
                minute,
                second,
                nano,
            } => format_time(hour, minute, second, nano, ""),
            Temporal::Time {
                hour,
                minute,
                second,
                nano,
                offset_secs,
            } => format_time(hour, minute, second, nano, &format_offset(offset_secs)),
            Temporal::LocalDateTime {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nano,
            } => {
                format!(
                    "{year:04}-{month:02}-{day:02}T{}",
                    format_time(hour, minute, second, nano, "")
                )
            }
            Temporal::DateTime {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nano,
                offset_secs,
            } => {
                format!(
                    "{year:04}-{month:02}-{day:02}T{}",
                    format_time(hour, minute, second, nano, &format_offset(offset_secs))
                )
            }
            Temporal::Duration {
                months,
                days,
                nanos,
            } => {
                // ISO-8601-ish; months cannot be split into years unambiguously
                // so they print as a single M component.
                let mut s = String::from("P");
                if months != 0 {
                    s.push_str(&format!("{months}M"));
                }
                if days != 0 {
                    s.push_str(&format!("{days}D"));
                }
                if nanos != 0 {
                    let (neg, nanos) = if nanos < 0 {
                        ("-", -nanos)
                    } else {
                        ("", nanos)
                    };
                    s.push('T');
                    let secs = nanos / 1_000_000_000;
                    let sub = nanos % 1_000_000_000;
                    let h = secs / 3600;
                    let m = (secs % 3600) / 60;
                    let sec = secs % 60;
                    if h != 0 {
                        s.push_str(&format!("{h}H"));
                    }
                    if m != 0 {
                        s.push_str(&format!("{m}M"));
                    }
                    if sec != 0 || sub != 0 || (h == 0 && m == 0) {
                        if sub == 0 {
                            s.push_str(&format!("{neg}{sec}S"));
                        } else {
                            // up to 9 fractional digits, trailing zeros trimmed
                            let frac = format!("{sub:09}");
                            let frac = frac.trim_end_matches('0');
                            s.push_str(&format!("{neg}{sec}.{frac}S"));
                        }
                    }
                } else if months == 0 && days == 0 {
                    s.push('T');
                    s.push('0');
                    s.push('S');
                }
                if s == "P" {
                    s.push('T');
                    s.push('0');
                    s.push('S');
                }
                s
            }
        }
    }

    /// Cypher literal form our own parser can read back: a function call
    /// with a map argument, e.g. `date({year: 1910, month: 5, day: 6})`.
    pub fn to_cypher(&self) -> String {
        match *self {
            Temporal::Date { year, month, day } => {
                format!("date({{year: {year}, month: {month}, day: {day}}})")
            }
            Temporal::LocalTime {
                hour,
                minute,
                second,
                nano,
            } => {
                format!(
                    "localtime({{hour: {hour}, minute: {minute}, second: {second}, nanosecond: {nano}}})"
                )
            }
            Temporal::Time {
                hour,
                minute,
                second,
                nano,
                offset_secs,
            } => {
                format!(
                    "time({{hour: {hour}, minute: {minute}, second: {second}, nanosecond: {nano}, timezone: '{}'}})",
                    format_offset(offset_secs)
                )
            }
            Temporal::LocalDateTime {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nano,
            } => {
                format!(
                    "localdatetime({{year: {year}, month: {month}, day: {day}, hour: {hour}, minute: {minute}, second: {second}, nanosecond: {nano}}})"
                )
            }
            Temporal::DateTime {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nano,
                offset_secs,
            } => {
                format!(
                    "datetime({{year: {year}, month: {month}, day: {day}, hour: {hour}, minute: {minute}, second: {second}, nanosecond: {nano}, timezone: '{}'}})",
                    format_offset(offset_secs)
                )
            }
            Temporal::Duration {
                months,
                days,
                nanos,
            } => {
                let mut parts = Vec::new();
                if months != 0 {
                    parts.push(format!("months: {months}"));
                }
                if days != 0 {
                    parts.push(format!("days: {days}"));
                }
                if nanos != 0 {
                    let secs = nanos / 1_000_000_000;
                    let sub = nanos % 1_000_000_000;
                    if secs != 0 {
                        parts.push(
                            format!("seconds: {secs}.{:09}", sub.abs())
                                .trim_end_matches('0')
                                .to_string(),
                        );
                    } else if sub != 0 {
                        parts.push(format!("nanoseconds: {sub}"));
                    }
                }
                if parts.is_empty() {
                    parts.push("seconds: 0".to_string());
                }
                format!("duration({{{}}})", parts.join(", "))
            }
        }
    }

    /// `self + duration` (or `duration + self` via [`Temporal::add`]).
    /// Returns Err with a Neo4j-style message on invalid combinations.
    pub fn add(&self, dur: &Temporal) -> Result<Temporal, String> {
        let Temporal::Duration {
            months,
            days,
            nanos,
        } = *dur
        else {
            return Err(format!(
                "Cannot add {} to {}",
                dur.kind_name(),
                self.kind_name()
            ));
        };
        match *self {
            Temporal::Date { year, month, day } => {
                let (y, m, d) = add_months_days(year, month, day, months, days);
                Ok(Temporal::Date {
                    year: y,
                    month: m,
                    day: d,
                })
            }
            Temporal::LocalDateTime {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nano,
            } => {
                let (y, m, d, h, mi, s, ns) = add_full(
                    year, month, day, hour, minute, second, nano, months, days, nanos,
                );
                Ok(Temporal::LocalDateTime {
                    year: y,
                    month: m,
                    day: d,
                    hour: h,
                    minute: mi,
                    second: s,
                    nano: ns,
                })
            }
            Temporal::DateTime {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nano,
                offset_secs,
            } => {
                let (y, m, d, h, mi, s, ns) = add_full(
                    year, month, day, hour, minute, second, nano, months, days, nanos,
                );
                Ok(Temporal::DateTime {
                    year: y,
                    month: m,
                    day: d,
                    hour: h,
                    minute: mi,
                    second: s,
                    nano: ns,
                    offset_secs,
                })
            }
            Temporal::LocalTime {
                hour,
                minute,
                second,
                nano,
            } => {
                if months != 0 || days != 0 {
                    return Err("Cannot add a duration with a date part to a time".into());
                }
                let (h, mi, s, ns) = add_time_of_day(hour, minute, second, nano, nanos);
                Ok(Temporal::LocalTime {
                    hour: h,
                    minute: mi,
                    second: s,
                    nano: ns,
                })
            }
            Temporal::Time {
                hour,
                minute,
                second,
                nano,
                offset_secs,
            } => {
                if months != 0 || days != 0 {
                    return Err("Cannot add a duration with a date part to a time".into());
                }
                let (h, mi, s, ns) = add_time_of_day(hour, minute, second, nano, nanos);
                Ok(Temporal::Time {
                    hour: h,
                    minute: mi,
                    second: s,
                    nano: ns,
                    offset_secs,
                })
            }
            Temporal::Duration { .. } => {
                Err("Cannot add duration to duration via Temporal::add".into())
            }
        }
    }
}

/// Time-of-day fields after adding `nanos` (may be negative), wrapped mod day.
fn add_time_of_day(
    hour: u32,
    minute: u32,
    second: u32,
    nano: u32,
    nanos: i64,
) -> (u32, u32, u32, u32) {
    let base = Temporal::ns_of_day(hour, minute, second, nano);
    let total = (base + nanos as i128).rem_euclid(NANOS_PER_DAY);
    let h = (total / 3_600_000_000_000) as u32;
    let rem = total % 3_600_000_000_000;
    let mi = (rem / 60_000_000_000) as u32;
    let rem = rem % 60_000_000_000;
    let s = (rem / 1_000_000_000) as u32;
    let ns = (rem % 1_000_000_000) as u32;
    (h, mi, s, ns)
}

/// Add months then days to a civil date; returns normalized (y, m, d).
fn add_months_days(year: i64, month: u32, day: u32, months: i64, days: i64) -> (i64, u32, u32) {
    let total = year * 12 + (month as i64 - 1) + months;
    let y = total.div_euclid(12);
    let m = total.rem_euclid(12) as u32 + 1;
    // Clamp day to last day of target month before adding days.
    let dim = days_in_month(y, m);
    let d0 = day.min(dim);
    let z = Temporal::days_from_civil(y, m, d0) as i64 + days;
    let (y2, m2, d2) = Temporal::civil_from_days(z);
    (y2, m2, d2)
}

/// Date + months + days + nanos; nanos carry into days. Returns full fields.
#[allow(clippy::too_many_arguments)]
fn add_full(
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    nano: u32,
    months: i64,
    days: i64,
    nanos: i64,
) -> (i64, u32, u32, u32, u32, u32, u32) {
    let total = year * 12 + (month as i64 - 1) + months;
    let y = total.div_euclid(12);
    let m = total.rem_euclid(12) as u32 + 1;
    let dim = days_in_month(y, m);
    let d0 = day.min(dim);
    let day_nanos = Temporal::ns_of_day(hour, minute, second, nano)
        + nanos as i128
        + days as i128 * NANOS_PER_DAY;
    let extra_days = day_nanos.div_euclid(NANOS_PER_DAY);
    let rem = day_nanos.rem_euclid(NANOS_PER_DAY);
    let z = Temporal::days_from_civil(y, m, d0) as i128 + extra_days;
    let (y2, m2, d2) = Temporal::civil_from_days(z as i64);
    let h = (rem / 3_600_000_000_000) as u32;
    let r = rem % 3_600_000_000_000;
    let mi = (r / 60_000_000_000) as u32;
    let r = r % 60_000_000_000;
    let s = (r / 1_000_000_000) as u32;
    let ns = (r % 1_000_000_000) as u32;
    (y2, m2, d2, h, mi, s, ns)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 31,
    }
}

fn format_offset(offset_secs: i32) -> String {
    if offset_secs == 0 {
        return "Z".to_string();
    }
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let a = offset_secs.abs();
    format!("{}{:02}:{:02}", sign, a / 3600, (a % 3600) / 60)
}

/// `HH:MM[:SS[.fffffffff]]` - Neo4j omits seconds when zero.
fn format_time(hour: u32, minute: u32, second: u32, nano: u32, suffix: &str) -> String {
    let mut s = format!("{hour:02}:{minute:02}");
    if second != 0 || nano != 0 {
        s.push_str(&format!(":{second:02}"));
        if nano != 0 {
            let frac = format!("{nano:09}");
            let frac = frac.trim_end_matches('0');
            s.push('.');
            s.push_str(frac);
        }
    }
    s.push_str(suffix);
    s
}

impl PartialEq for Temporal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Temporal {}
impl PartialOrd for Temporal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(std::cmp::Ord::cmp(self, other))
    }
}
impl Ord for Temporal {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_impl(other)
    }
}
