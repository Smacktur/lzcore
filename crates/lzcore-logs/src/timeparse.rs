//! Time of a log line, for `lzcore grep --from/--to`: seconds since 1970 (no time zones, UTC as written).
//!
//! Formats, tried in order on the start of the line:
//!
//! ```text
//!   epoch seconds as one of the first three tokens (BGL, Thunderbird: "- 1131523501 2005.11.09 ...")
//!   yyMMdd HHmmss at the start (HDFS: "081109 203518")
//!   yy/MM/dd HH:MM:SS at the start (Spark: "17/06/09 20:10:40")
//!   YYYY-MM-DD[ T]HH:MM[:SS] anywhere in the first 64 bytes (also with '/' or '.' in the date)
//!   [DD/Mon/YYYY:HH:MM:SS (Apache, NASA)
//!   Mon DD HH:MM:SS in the first 64 bytes (syslog; the year comes from the query)
//!   MM-DD HH:MM:SS at the start (Android; the year comes from the query)
//! ```
//!
//! A line that starts with '{' is first searched for a time key anywhere in the line ("_time", "@timestamp",
//! "timestamp", "time", "ts", "timeUnixNano", ...), whose value is an ISO date or epoch seconds, milliseconds,
//! microseconds or nanoseconds (a number or a string of digits).

const MONTHS: [&[u8; 3]; 12] = [b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct", b"Nov", b"Dec"];

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn secs(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<i64> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 { return None }
    Some(days(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s)
}

fn num(b: &[u8], i: usize, n: usize) -> Option<i64> {
    let s = b.get(i..i + n)?;
    if !s.iter().all(u8::is_ascii_digit) { return None }
    Some(s.iter().fold(0i64, |a, &c| a * 10 + (c - b'0') as i64))
}

fn month(b: &[u8], i: usize) -> Option<i64> { let s = b.get(i..i + 3)?; MONTHS.iter().position(|m| &m[..] == s).map(|k| k as i64 + 1) }

/// HH:MM[:SS] at i; seconds default to 0.
fn hms(b: &[u8], i: usize) -> Option<(i64, i64, i64)> {
    let (h, m) = (num(b, i, 2)?, num(b, i + 3, 2)?);
    if b.get(i + 2) != Some(&b':') { return None }
    let s = if b.get(i + 5) == Some(&b':') { num(b, i + 6, 2).unwrap_or(0) } else { 0 };
    Some((h, m, s))
}

/// JSON keys that hold the time of a record, most specific first.
const JSON_KEYS: [&[u8]; 10] = [
    b"\"_time\"", b"\"@timestamp\"", b"\"timestamp\"", b"\"time\"", b"\"timeUnixNano\"", b"\"observedTimeUnixNano\"",
    b"\"ts\"", b"\"datetime\"", b"\"date\"", b"\"t\"",
];

/// YYYY-MM-DD[ T]HH:MM[:SS] at i (also with '/' or '.' in the date, and BGL's 2005-06-03-15.42.50).
fn iso_at(b: &[u8], i: usize) -> Option<i64> {
    let sep = *b.get(i + 4)?;
    if !matches!(sep, b'-' | b'/' | b'.') || *b.get(i + 7)? != sep || !matches!(b.get(i + 10)?, b' ' | b'T' | b'-') { return None }
    let (y, m, d) = (num(b, i, 4)?, num(b, i + 5, 2)?, num(b, i + 8, 2)?);
    let (h, mi, s) = hms(b, i + 11).or_else(|| {
        let (h, mi, s) = (num(b, i + 11, 2)?, num(b, i + 14, 2)?, num(b, i + 17, 2)?);
        (b.get(i + 13) == Some(&b'.')).then_some((h, mi, s))
    })?;
    secs(y, m, d, h, mi, s)
}

/// Epoch time from the integer digits of a number: 10 digits are seconds, 13 milliseconds, 16 microseconds,
/// 19 nanoseconds.
fn epoch(digits: &[u8]) -> Option<i64> {
    let v = num(digits, 0, digits.len().min(10))?;
    (matches!(digits.len(), 10 | 13 | 16 | 19) && (900_000_000..2_100_000_000).contains(&v)).then_some(v)
}

/// The time of a JSON record: the value of the first key of `JSON_KEYS` found in the line.
fn json_time(line: &[u8]) -> Option<i64> { json_time_span(line).map(|(v, _)| v) }

/// The time of a JSON record and the bytes of its key and value in the line (from the key's opening quote to the
/// end of the value).
pub fn json_time_span(line: &[u8]) -> Option<(i64, std::ops::Range<usize>)> {
    for k in JSON_KEYS {
        let mut from = 0;
        while let Some(p) = line[from..].windows(k.len()).position(|w| w == k) {
            let start = from + p;
            let mut i = from + p + k.len();
            from = i;
            while line.get(i).is_some_and(|c| c.is_ascii_whitespace()) { i += 1 }
            if line.get(i) != Some(&b':') { continue }
            i += 1;
            while line.get(i).is_some_and(|c| c.is_ascii_whitespace()) { i += 1 }
            let quoted = line.get(i) == Some(&b'"');
            if quoted { i += 1 }
            let n = line[i..].iter().take_while(|c| c.is_ascii_digit()).count();
            let v = if quoted && n == 4 { iso_at(line, i) } else { epoch(&line[i..i + n]) };
            if let Some(v) = v {
                let end = if quoted {
                    line[i..].iter().position(|&c| c == b'"').map_or(line.len(), |q| i + q + 1)
                } else {
                    i + line[i..].iter().take_while(|c| c.is_ascii_digit() || **c == b'.').count()
                };
                return Some((v, start..end));
            }
        }
    }
    None
}

pub fn line_time(line: &[u8], year: i64) -> Option<i64> {
    if line.trim_ascii_start().first() == Some(&b'{') {
        if let Some(v) = json_time(line) { return Some(v) }
    }
    let head = &line[..line.len().min(64)];
    // epoch seconds as one of the first three tokens
    for t in head.split(|&c| c == b' ').take(3) {
        if t.len() == 10 && t.iter().all(u8::is_ascii_digit) {
            let v = num(t, 0, 10)?;
            if (900_000_000..2_100_000_000).contains(&v) { return Some(v) }
        }
    }
    // yyMMdd HHmmss
    if head.get(6) == Some(&b' ') {
        if let (Some(d), Some(t)) = (num(head, 0, 6), num(head, 7, 6)) {
            if head.get(13).is_none_or(|c| !c.is_ascii_digit()) {
                if let Some(v) = secs(2000 + d / 10_000, d / 100 % 100, d % 100, t / 10_000, t / 100 % 100, t % 100) { return Some(v) }
            }
        }
    }
    // yy/MM/dd HH:MM:SS
    if head.get(2) == Some(&b'/') && head.get(5) == Some(&b'/') && head.get(8) == Some(&b' ') {
        if let (Some(y), Some(m), Some(d), Some((h, mi, s))) = (num(head, 0, 2), num(head, 3, 2), num(head, 6, 2), hms(head, 9)) {
            if let Some(v) = secs(2000 + y, m, d, h, mi, s) { return Some(v) }
        }
    }
    // YYYY-MM-DD[ T]HH:MM[:SS]
    for i in 0..head.len().saturating_sub(15) {
        if i > 0 && head[i - 1].is_ascii_digit() { continue }
        if let Some(v) = iso_at(head, i) { return Some(v) }
    }
    // [DD/Mon/YYYY:HH:MM:SS
    if let Some(i) = head.iter().position(|&c| c == b'[') {
        if let (Some(d), Some(m), Some(y), Some((h, mi, s))) = (num(head, i + 1, 2), month(head, i + 4), num(head, i + 8, 4), hms(head, i + 13)) {
            if head[i + 3] == b'/' && head[i + 7] == b'/' { if let Some(v) = secs(y, m, d, h, mi, s) { return Some(v) } }
        }
    }
    // Mon DD HH:MM:SS (day may be space-padded)
    for i in 0..head.len().saturating_sub(14) {
        if let Some(m) = month(head, i) {
            if head[i + 3] != b' ' || (i > 0 && head[i - 1].is_ascii_alphabetic()) { continue }
            let d = num(head, i + 4, 2).or_else(|| (head[i + 4] == b' ').then(|| num(head, i + 5, 1)).flatten());
            if let (Some(d), Some((h, mi, s))) = (d, hms(head, i + 7)) { if let Some(v) = secs(year, m, d, h, mi, s) { return Some(v) } }
        }
    }
    // MM-DD HH:MM:SS
    if head.get(2) == Some(&b'-') && head.get(5) == Some(&b' ') {
        if let (Some(m), Some(d), Some((h, mi, s))) = (num(head, 0, 2), num(head, 3, 2), hms(head, 6)) {
            if let Some(v) = secs(year, m, d, h, mi, s) { return Some(v) }
        }
    }
    None
}

/// A query time: `YYYY-MM-DD[ HH:MM[:SS]]` or epoch seconds. Returns (seconds, year).
pub fn query_time(s: &str) -> Option<(i64, i64)> {
    let b = s.trim().as_bytes();
    if b.iter().all(u8::is_ascii_digit) && b.len() >= 9 { let v: i64 = s.trim().parse().ok()?; return Some((v, 1970 + v / 31_556_952)) }
    let (y, m, d) = (num(b, 0, 4)?, num(b, 5, 2)?, num(b, 8, 2)?);
    let (h, mi, sec) = if b.len() > 10 { hms(b, 11)? } else { (0, 0, 0) };
    Some((secs(y, m, d, h, mi, sec)?, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let t = |l: &str| line_time(l.as_bytes(), 2005);
        let base = query_time("2008-11-09 20:35:18").unwrap().0;
        assert_eq!(t("081109 203518 143 INFO dfs.DataNode"), Some(base));
        assert_eq!(t("- 1131523501 2005.11.09 aadmin1 Nov 10 00:05:01 src@aadmin1"), Some(1_131_523_501));
        assert_eq!(t("2015-07-29 17:41:41,536 - INFO"), query_time("2015-07-29 17:41:41").map(|x| x.0));
        assert_eq!(t("17/06/09 20:10:40 INFO executor"), query_time("2017-06-09 20:10:40").map(|x| x.0));
        assert_eq!(t("host - - [01/Jul/1995:00:00:01 -0400] \"GET"), query_time("1995-07-01 00:00:01").map(|x| x.0));
        assert_eq!(t("Jun  9 06:06:20 combo syslogd"), query_time("2005-06-09 06:06:20").map(|x| x.0));
        assert_eq!(t("12-17 19:31:36.263  1795  1825 I PowerManager"), query_time("2005-12-17 19:31:36").map(|x| x.0));
        assert_eq!(t("no time here"), None);
        // JSON: a time key anywhere in the line, ISO or epoch in s, ms, us or ns
        let iso = query_time("2026-12-14 10:00:05").unwrap().0;
        let long = format!("{{\"_msg\":\"{}\",\"_stream\":\"{{}}\",\"_time\":\"2026-12-14T10:00:05.123456789Z\"}}", "x".repeat(500));
        assert_eq!(t(&long), Some(iso));
        assert_eq!(t("{\"log\":\"started 2001-01-01 00:00:00\",\"stream\":\"stdout\",\"time\":\"2026-12-14T10:00:05Z\"}"), Some(iso));
        assert_eq!(t("{\"msg\":\"a\", \"timestamp\" : 1797242405123}"), Some(iso));
        assert_eq!(t("{\"timeUnixNano\":\"1797242405000000000\",\"body\":\"b\"}"), Some(iso));
        assert_eq!(t("{\"level\":\"info\",\"ts\":1797242405.25}"), Some(iso));
        assert_eq!(t("{\"time\":\"later\",\"ts\":1797242405}"), Some(iso));
        assert_eq!(t("{\"msg\":\"time\",\"n\":12}"), None);
        assert_eq!(query_time("1970-01-02").unwrap().0, 86_400);
    }
}
