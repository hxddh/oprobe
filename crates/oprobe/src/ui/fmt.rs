//! Numbers for the app: compact, unit-carrying, fixed width where it matters (tiles never
//! wrap), and the axis scales of the charts (nice 1/2/5 ticks, log latency axes). Numbers,
//! units and codes are never translated.

/// `812`, `1.23k`, `12.3k`, `123k`, `1.23M`, … (3 significant digits).
pub fn compact(v: f64) -> String {
    if !v.is_finite() {
        return "—".into();
    }
    // The unit by the value as printed: 999.6 is `1.00k`, not `1000`.
    let a = v.abs();
    let (x, suffix) = if a >= 999.5e6 {
        (v / 1e9, "G")
    } else if a >= 999.5e3 {
        (v / 1e6, "M")
    } else if a >= 999.5 {
        (v / 1e3, "k")
    } else {
        (v, "")
    };
    format!("{}{suffix}", sig3(x))
}

/// A difference of two shares in percentage points: `0.005` → `+0.5 pp`.
pub fn points(d: f64) -> String {
    let p = d * 100.0;
    if !p.is_finite() {
        return "—".into();
    }
    if p.abs() < 0.0001 {
        return "±0 pp".into();
    }
    let s = sig3(p.abs());
    if p > 0.0 {
        format!("+{s} pp")
    } else {
        format!("−{s} pp")
    }
}

/// Three significant digits, counted on the value as printed (99.96 is `100`, not `100.0`).
pub fn sig3(x: f64) -> String {
    let a = x.abs();
    if a == 0.0 {
        "0".into()
    } else if a >= 99.95 {
        format!("{x:.0}")
    } else if a >= 9.995 {
        format!("{x:.1}")
    } else if a >= 0.9995 {
        format!("{x:.2}")
    } else {
        let mut decimals = (2 - a.log10().floor() as i32).clamp(3, 9) as usize;
        // Rounded up into the next decade (0.09996 → 0.1000): one decimal fewer.
        if decimals > 3
            && format!("{a:.decimals$}")
                .parse::<f64>()
                .is_ok_and(|r| r >= 10f64.powi(3 - decimals as i32))
        {
            decimals -= 1;
        }
        format!("{x:.decimals$}")
    }
}

/// A duration given in µs: `812 µs`, `1.23 ms`, `123 ms`, `1.23 s`, `2.0 min`.
pub fn dur_us(us: f64) -> String {
    if !us.is_finite() {
        return "—".into();
    }
    let a = us.abs();
    if a == 0.0 {
        "0 µs".into()
    } else if a < 1.0 {
        // Not zero: under the resolution shown (9.10 B10 printed `0 µs`).
        "<1 µs".into()
    } else if a < 999.5 {
        format!("{us:.0} µs")
    } else if a < 999_500.0 {
        format!("{} ms", sig3(us / 1e3))
    } else if a < 120_000_000.0 {
        format!("{} s", sig3(us / 1e6))
    } else {
        format!("{:.1} min", us / 6e7)
    }
}

/// A whole count: `7`, `935`, `8.86k`.
pub fn count(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else {
        compact(n as f64)
    }
}

/// A byte count in binary units: `512 B`, `1.50 KiB`, `62.0 MiB`, `3.20 GiB`.
pub fn bytes(b: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = b as f64;
    let mut i = 0;
    // Picked by the value as printed (three digits: 1023.6 KiB reads `1.00 MiB`).
    while v >= if i == 0 { 1024.0 } else { 1023.5 } && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{} {}", sig3(v), U[i])
    }
}

/// A duration given in ms.
pub fn dur_ms(ms: f64) -> String {
    dur_us(ms * 1000.0)
}

/// A ratio given as 0–1, as a percentage: `12.3%`, `<0.01%`.
pub fn ratio(r: f64) -> String {
    let p = r * 100.0;
    if !p.is_finite() {
        "—".into()
    } else if p == 0.0 {
        "0%".into()
    } else if p.abs() < 0.01 {
        "<0.01%".into()
    } else if (99.95..100.0).contains(&p) {
        // Not all: 99.96 % rounds to 100, which a share below 1 never reads.
        "99.9%".into()
    } else {
        format!("{}%", sig3(p))
    }
}

/// A signed relative change given as a ratio (0.31 → `+31.0%`, −0.042 → `−4.20%`).
pub fn delta(r: f64) -> String {
    let p = r * 100.0;
    if !p.is_finite() {
        return "—".into();
    }
    if p.abs() < 0.01 {
        return "±0%".into();
    }
    let s = sig3(p.abs());
    if p > 0.0 {
        format!("+{s}%")
    } else {
        format!("−{s}%")
    }
}

/// Seconds as a timeline position: `0.50 s`, `12.3 s`, `2:05`.
pub fn clock_s(s: f64) -> String {
    if s.abs() < 100.0 {
        format!("{} s", sig3(s))
    } else {
        let t = s.round() as i64;
        format!("{}:{:02}", t / 60, t.rem_euclid(60))
    }
}

/// How wide `s` is in columns: an East Asian wide character takes two.
pub fn columns(s: &str) -> usize {
    s.chars()
        .map(|c| if matches!(c as u32, 0x1100..=0x115f | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xfe30..=0xfe6f | 0xff00..=0xff60 | 0xffe0..=0xffe6) { 2 } else { 1 })
        .sum()
}

/// A run's start in five columns, for a terminal's row: its minute when it is today's, else its
/// month and day.
pub fn brief_time(rfc3339: &str, zone: &str, now: jiff::Timestamp) -> String {
    let Ok(ts) = rfc3339.parse::<jiff::Timestamp>() else {
        return String::new();
    };
    let tz = jiff::tz::TimeZone::get(zone).unwrap_or(jiff::tz::TimeZone::UTC);
    let (t, now) = (ts.to_zoned_datetime(tz.clone()), now.to_zoned_datetime(tz));
    if t.date() == now.date() {
        format!("{:02}:{:02}", t.hour(), t.minute())
    } else {
        format!("{:02}-{:02}", t.month(), t.day())
    }
}

/// The month, day and minute of an RFC 3339 time (`2026-11-20T14:30:05Z` → `11-20 14:30`).
pub fn short_time(rfc3339: &str) -> String {
    let (date, time) = rfc3339.split_once('T').unwrap_or((rfc3339, ""));
    format!(
        "{} {}",
        date.get(5..10).unwrap_or(date),
        time.get(..5).unwrap_or(time)
    )
}

/// A run's start in the viewer's time zone (`zone`, an IANA name; UTC when it names none),
/// written the way the system writes a short date (`pattern`, an ICU pattern such as `M/d/yy`
/// or `y-MM-dd`) without its year, since the sidebar lists recent runs, then the time in 12- or
/// 24-hour form. 11.0 printed the stored UTC time, 8 hours off for a viewer in UTC+8.
/// The 12-hour clock's marker is the UI language's (`4:30 PM`, `下午4:30`; 11.1 N1 wrote
/// `AM`/`PM` in Chinese too).
pub fn local_time(rfc3339: &str, zone: &str, pattern: &str, twelve_hour: bool) -> String {
    local_time_in(rfc3339, zone, pattern, twelve_hour, false)
}

/// [`local_time`] with the year, as the system's short date writes it (`12/16/26 4:30 PM`):
/// where one run's start is shown on its own (Setup), not in a list of recent runs.
pub fn local_date_time(rfc3339: &str, zone: &str, pattern: &str, twelve_hour: bool) -> String {
    local_time_in(rfc3339, zone, pattern, twelve_hour, true)
}

fn local_time_in(
    rfc3339: &str,
    zone: &str,
    pattern: &str,
    twelve_hour: bool,
    year: bool,
) -> String {
    let Ok(ts) = rfc3339.parse::<jiff::Timestamp>() else {
        return short_time(rfc3339).trim().to_owned();
    };
    let tz = jiff::tz::TimeZone::get(zone).unwrap_or(jiff::tz::TimeZone::UTC);
    let t = ts.to_zoned_datetime(tz);
    let time = if twelve_hour {
        let h = match t.hour() % 12 {
            0 => 12,
            h => h,
        };
        let clock = format!("{h}:{:02}", t.minute());
        let half = if t.hour() < 12 { "time.am" } else { "time.pm" };
        crate::ui::i18n::trf(half, &[&clock])
    } else {
        format!("{:02}:{:02}", t.hour(), t.minute())
    };
    let year = year.then_some(t.year() as i32);
    format!(
        "{} {time}",
        short_date(pattern, year, t.month() as u32, t.day() as u32)
    )
}

/// `month` and `day` by an ICU date pattern, its year and the separator next to it left out
/// (`M/d/yy` → `12/16`, `y-MM-dd` → `12-16`, `dd.MM.yy` → `16.12`, `y/M/d` → `12/16`, `y年M月d日`
/// → `12月16日`). Fields it does not know (eras, weekdays, text months) write the month and
/// day as numbers.
/// With `year`, the year is kept and written as the pattern writes it (`yy`: two digits).
fn short_date(pattern: &str, year: Option<i32>, month: u32, day: u32) -> String {
    #[derive(PartialEq)]
    enum Part {
        Field(char, usize),
        Lit(String),
    }
    let mut parts: Vec<Part> = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            let mut lit = String::new();
            for q in chars.by_ref() {
                if q == '\'' {
                    break;
                }
                lit.push(q);
            }
            parts.push(Part::Lit(lit));
        } else if c.is_ascii_alphabetic() {
            let mut n = 1;
            while chars.peek() == Some(&c) {
                chars.next();
                n += 1;
            }
            parts.push(Part::Field(c, n));
        } else {
            match parts.last_mut() {
                Some(Part::Lit(l)) => l.push(c),
                _ => parts.push(Part::Lit(c.to_string())),
            }
        }
    }
    // The year, with the separator after it when it leads, else the one before it.
    while year.is_none()
        && let Some(i) = parts
            .iter()
            .position(|p| matches!(p, Part::Field('y' | 'Y' | 'u' | 'G', _)))
    {
        parts.remove(i);
        if i == 0 {
            if matches!(parts.first(), Some(Part::Lit(_))) {
                parts.remove(0);
            }
        } else if matches!(parts.get(i - 1), Some(Part::Lit(_))) {
            parts.remove(i - 1);
        }
    }
    let mut out = String::new();
    let mut wrote = false;
    for p in &parts {
        match p {
            Part::Lit(l) => out.push_str(l),
            Part::Field('M' | 'L', n) => {
                wrote = true;
                if *n >= 2 {
                    out.push_str(&format!("{month:02}"));
                } else {
                    out.push_str(&month.to_string());
                }
            }
            Part::Field('d', n) => {
                wrote = true;
                if *n >= 2 {
                    out.push_str(&format!("{day:02}"));
                } else {
                    out.push_str(&day.to_string());
                }
            }
            Part::Field('y' | 'Y' | 'u', n) => {
                if let Some(y) = year {
                    if *n == 2 {
                        out.push_str(&format!("{:02}", y.rem_euclid(100)));
                    } else {
                        out.push_str(&y.to_string());
                    }
                }
            }
            Part::Field(..) => {}
        }
    }
    if wrote {
        out.trim().to_owned()
    } else if let Some(y) = year {
        format!("{y}-{month:02}-{day:02}")
    } else {
        format!("{month:02}-{day:02}")
    }
}

/// A mapping from data values to 0–1 along an axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale {
    pub min: f64,
    pub max: f64,
    pub log: bool,
}

impl Scale {
    /// A linear scale from zero to the data's maximum, widened to a nice bound.
    pub fn zero_based(max: f64) -> Self {
        let max = if max > 0.0 && max.is_finite() {
            max
        } else {
            1.0
        };
        let step = nice_step(max / 5.0);
        Self {
            min: 0.0,
            max: (max / step).ceil() * step,
            log: false,
        }
    }

    /// A linear scale covering `[min, max]` (either may be negative), widened to nice bounds.
    pub fn span(min: f64, max: f64) -> Self {
        let (min, max) = if min.is_finite() && max.is_finite() && max > min {
            (min, max)
        } else {
            (min.min(0.0) - 1.0, max.max(0.0) + 1.0)
        };
        let step = nice_step((max - min) / 5.0);
        Self {
            min: (min / step).floor() * step,
            max: (max / step).ceil() * step,
            log: false,
        }
    }

    /// A log scale covering `[min, max]` (positive), widened to whole decades.
    pub fn log(min: f64, max: f64) -> Self {
        let min = if min > 0.0 { min } else { max.max(1e-3) / 1e3 };
        let max = max.max(min * 10.0);
        Self {
            min: 10f64.powf(min.log10().floor()),
            max: 10f64.powf(max.log10().ceil()),
            log: true,
        }
    }

    /// Where `v` falls, 0 at `min` and 1 at `max` (clamped).
    pub fn norm(&self, v: f64) -> f64 {
        let t = if self.log {
            let v = v.max(self.min);
            (v.log10() - self.min.log10()) / (self.max.log10() - self.min.log10())
        } else {
            (v - self.min) / (self.max - self.min)
        };
        if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// The value at `t` (0–1) along the axis.
    pub fn value(&self, t: f64) -> f64 {
        if self.log {
            10f64.powf(self.min.log10() + t * (self.max.log10() - self.min.log10()))
        } else {
            self.min + t * (self.max - self.min)
        }
    }

    /// Tick values (about `target` of them on a linear axis; decades on a log axis).
    pub fn ticks(&self, target: usize) -> Vec<f64> {
        if self.log {
            let (a, b) = (
                self.min.log10().floor() as i32,
                self.max.log10().ceil() as i32,
            );
            let few = b - a <= 3;
            let mut out = Vec::new();
            for e in a..=b {
                for m in [1.0, 2.0, 5.0] {
                    let v = 10f64.powi(e) * m;
                    if (m == 1.0 || few) && v >= self.min * 0.999 && v <= self.max * 1.001 {
                        out.push(v);
                    }
                }
            }
            out
        } else {
            let step = nice_step((self.max - self.min) / target.max(1) as f64);
            let first = (self.min / step - 1e-9).ceil();
            let last = (self.max / step + 1e-9).floor();
            (first as i64..=last as i64)
                .map(|i| i as f64 * step)
                .collect()
        }
    }
}

/// 1, 2 or 5 × 10ⁿ at or above `raw`.
pub fn nice_step(raw: f64) -> f64 {
    if !(raw.is_finite() && raw > 0.0) {
        return 1.0;
    }
    let mag = 10f64.powf(raw.log10().floor());
    let f = raw / mag;
    let nice = if f <= 1.0 {
        1.0
    } else if f <= 2.0 {
        2.0
    } else if f <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * mag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_keep_their_units() {
        assert_eq!(compact(1234.0), "1.23k");
        // The unit is picked after rounding, and no share below 1 reads 100 % (11.1).
        assert_eq!(sig3(99.96), "100");
        assert_eq!(sig3(9.996), "10.0");
        assert_eq!(sig3(0.09996), "0.100");
        assert_eq!(compact(999.6), "1.00k");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1_048_575), "1.00 MiB");
        assert_eq!(bytes((1 << 30) - 1), "1.00 GiB");
        assert_eq!(bytes(1000 << 10), "1000 KiB");
        assert_eq!(compact(999_600.0), "1.00M");
        assert_eq!(dur_us(999.6), "1.00 ms");
        assert_eq!(dur_us(999_999.0), "1.00 s");
        assert_eq!(ratio(0.9996), "99.9%");
        assert_eq!(ratio(1.0), "100%");
        assert_eq!(dur_ms(0.5), "500 µs");
        assert_eq!(dur_ms(12.34), "12.3 ms");
        // English and Chinese write no space before % (a space is the French or German way).
        assert_eq!(delta(0.31), "+31.0%");
        assert_eq!(delta(-0.042), "−4.20%");
        assert_eq!(ratio(0.0), "0%");
        assert_eq!(ratio(0.123), "12.3%");
        assert_eq!(short_time("2026-11-20T14:30:05Z"), "11-20 14:30");
        // N1 (11.1): the viewer's zone and the system's short date, without the year.
        let at = "2026-12-16T16:30:05Z";
        assert_eq!(
            local_time(at, "Asia/Shanghai", "y/M/d", false),
            "12/17 00:30"
        );
        assert_eq!(local_time(at, "UTC", "M/d/yy", true), "12/16 4:30 PM");
        assert_eq!(
            local_time(at, "Europe/Berlin", "dd.MM.yy", false),
            "16.12 17:30"
        );
        assert_eq!(local_time(at, "UTC", "y-MM-dd", false), "12-16 16:30");
        assert_eq!(local_time(at, "UTC", "y年M月d日", false), "12月16日 16:30");
        assert_eq!(
            local_time(at, "UTC", "d 'de' MMMM 'de' y", false),
            "16 de 12 16:30"
        );
        assert_eq!(
            local_time("2026-12-16T00:05:00Z", "UTC", "M/d/yy", true),
            "12/16 12:05 AM"
        );
        // An unknown zone is UTC; an unparsable time is written as stored.
        assert_eq!(
            local_time(at, "Nowhere/City", "y-MM-dd", false),
            "12-16 16:30"
        );
        assert_eq!(local_time("garbage", "UTC", "y-MM-dd", false), "garbage");
        // The 12-hour marker is the UI language's (11.1 N1: `AM`/`PM` in Chinese too).
        crate::ui::i18n::set(crate::ui::i18n::Lang::Zh);
        let zh = local_time(at, "UTC", "y/M/d", true);
        crate::ui::i18n::set(crate::ui::i18n::Lang::En);
        assert_eq!(zh, "12/16 下午4:30");
        // Setup shows one run's start with its year.
        assert_eq!(
            local_date_time(at, "Asia/Shanghai", "y/M/d", false),
            "2026/12/17 00:30"
        );
        assert_eq!(
            local_date_time(at, "UTC", "M/d/yy", true),
            "12/16/26 4:30 PM"
        );
        assert_eq!(
            local_date_time(at, "UTC", "y年M月d日", false),
            "2026年12月16日 16:30"
        );
        assert_eq!(count(7), "7");
        assert_eq!(count(8863), "8.86k");
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.50 KiB");
        assert_eq!(bytes(65 * 1024 * 1024), "65.0 MiB");
    }

    #[test]
    fn scales_tick_nicely() {
        let s = Scale::zero_based(87.0);
        assert_eq!((s.min, s.max), (0.0, 100.0));
        assert_eq!(s.ticks(5), vec![0.0, 20.0, 40.0, 60.0, 80.0, 100.0]);
        let l = Scale::log(0.7, 340.0);
        assert_eq!((l.min, l.max), (0.1, 1000.0));
        assert_eq!(l.ticks(5), vec![0.1, 1.0, 10.0, 100.0, 1000.0]);
        assert!((s.value(s.norm(25.0)) - 25.0).abs() < 1e-9);
        let c = Scale::span(-0.07, 0.23);
        assert!(
            c.min <= -0.07 && c.min > -0.2 && c.max >= 0.23 && c.max <= 0.3 + 1e-9,
            "{c:?}"
        );
    }

    #[test]
    fn a_narrow_row_says_when_in_five_columns() {
        let now: jiff::Timestamp = "2026-12-16T23:00:00Z".parse().unwrap();
        assert_eq!(brief_time("2026-12-16T09:05:00Z", "UTC", now), "09:05");
        assert_eq!(brief_time("2026-12-15T09:05:00Z", "UTC", now), "12-15");
        assert_eq!(brief_time("then", "UTC", now), "");
        assert_eq!(columns("p99.9"), 5);
        assert_eq!(columns("有效吞吐"), 8);
    }
}
