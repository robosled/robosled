//! The helpers every command prints with.

use std::time::Duration;

use robosled_core::spec::{Mib, Untrusted, WallNs, format_mib};
use robosled_core::wire::escape::escape_human;

/// A coarse duration: `12s`, `3m12s`, `1h02m03s`.
pub fn duration_text(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m{:02}s", s / 3600, s % 3600 / 60, s % 60),
    }
}

/// Bytes from outside robosled, such as a path, a label or another program's message, escaped
/// for a person.
pub fn escaped(bytes: impl AsRef<[u8]>) -> String {
    escape_human(&Untrusted::new(bytes.as_ref().to_vec()))
}

/// A label for a person: escaped, or `(no label)` when it is empty.
pub fn label_text(l: &[u8]) -> String {
    match l.is_empty() {
        true => "(no label)".to_owned(),
        false => escaped(l),
    }
}

/// `n` and `one`, or its plural with an s.
pub fn count(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// The UTC date and time of `t`: year, month, day, hour and minute.
pub fn utc(t: WallNs) -> [i64; 5] {
    let s = t.0.div_euclid(1_000_000_000);
    let (days, secs) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    // The proleptic Gregorian calendar from days since 1970-01-01, in eras of 400 years.
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let y = yoe + era * 400 + i64::from(m <= 2);
    [y, m, d, secs / 3600, secs % 3600 / 60]
}

/// `one` when n is 1, else `many`.
pub fn plural(n: usize, one: &str, many: &str) -> String {
    match n {
        1 => one.to_owned(),
        _ => many.to_owned(),
    }
}

/// Two sizes shown side by side, both in MiB when they differ and would print equal.
pub fn format_pair(a: Mib, b: Mib) -> (String, String) {
    let (x, y) = (format_mib(a), format_mib(b));
    if a != b && x == y {
        return (format!("{} MiB", a.0), format!("{} MiB", b.0));
    }
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Two figures that differ and print alike are both shown in MiB; any other pair as each
    // prints alone. Mutation: compare the sizes, not their texts, and the 1.5 and 2.9 GiB row
    // turns red.
    #[test]
    fn format_pair_shows_mib_when_two_figures_print_equal() {
        for (a, b, want) in [
            (4096, 4100, ("4096 MiB", "4100 MiB")),
            (1000, 1001, ("1000 MiB", "1001 MiB")),
            (4096, 4096, ("4 GiB", "4 GiB")),
            (1500, 3000, ("1.5 GiB", "2.9 GiB")),
        ] {
            let got = format_pair(Mib(a), Mib(b));
            assert_eq!((got.0.as_str(), got.1.as_str()), want, "{a} {b}");
        }
    }

    #[test]
    fn durations_labels_plurals() {
        let text = |s| duration_text(Duration::from_secs(s));
        let secs = [0, 12, 59, 60, 192, 3599, 3723, 90000].map(text).join(" ");
        assert_eq!(secs, "0s 12s 59s 1m00s 3m12s 59m59s 1h02m03s 25h00m00s");
        assert_eq!(duration_text(Duration::from_millis(1999)), "1s");
        assert_eq!(
            (label_text(b""), label_text(b"a\x1b[31m\n")),
            ("(no label)".into(), "a\\x1b[31m\\n".into())
        );
        let words = [0, 1, 2].map(|n| plural(n, "entry", "entries"));
        assert_eq!(words, ["entries", "entry", "entries"]);
    }
}
