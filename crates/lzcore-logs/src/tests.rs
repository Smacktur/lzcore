//! Tests that need the log parser: payload, archive and grep on log-like text.
use std::collections::HashSet;
use std::io::Read;
use lzcore::container::{compress, compress_stream, crc32c, decompress, decompress_stream, read_index, TAIL_LEN};
use lzcore::tmpl::{decode, encode};
use lzcore::{model, Parser};
use crate::grep::{grep, Query};
use crate::parse::{parse_line, tsv_fields};
use crate::{timeparse, LogParser};

const L: Option<&dyn Parser> = Some(&LogParser);

// ---------- payload ----------

fn rt(d: &[u8]) {
    let p = encode(d, &LogParser).expect("transformable");
    assert_eq!(decode(&p).unwrap(), d, "input {:?}", String::from_utf8_lossy(d));
}

#[test]
fn roundtrips() {
    for d in [
        &b""[..], b"\n", b"a", b"a1", b"x 1\n", b"x 1\nx 2\nx -3\n", b"-0 007 0 00 -12 +5 1.2.3",
        b"id=99999999999999999999 v=-999999999999999999 w=999999999999999999",
        b"2015-07-29 17:41:41,536 - INFO  [main:QuorumPeerConfig@101] - Reading\n\n\nend",
        b"a\tb  c\r\nd 12\r\n", b"\xff\xfe 12 \x80", b"only words here\nand here\n",
    ] {
        rt(d)
    }
}


#[test]
fn composites_roundtrip() {
    for d in [
        &b"2015-07-29 17:41:41,536 - x\n2015-07-29 17:41:59,999 - x\n2015-07-29 17:42:00,000 - x\n"[..],
        b"[10.30 16:49:06] a\n[10.30 16:49:07] b\n[10.31 00:00:00] a\n",
        b"t 9:5 x\nt 10:05 x\nt 1:00 x\n",
        b"20171223-22:15:29:606|a\n20171223-22:5:9:6|a\n20171224-0:0:0:0|a\n20171223-9:59:59:999|a\n",
        b"v 1.2.3 x\nv 10.20.30 x\nv 01.2.3 x\n",
        b"a 0005-07 b\na 0004-08 b\na 9999-99 b\n",
        b"z 12/31/2017 1:2:3\nz 01/01/2018 1:2:4\n",
        b"[10:00:01] a x\n[10:00:02] b y\n[10:00:02] a x 10:00:03 b\n[10:00:04] b\n",
        b"p 999999999999999999:59:59 q\np 0:0:0 q\n",
        b"- 1117838570 2005-06-03-15.42.50.363779 R\n- 1117838571 2005-06-03-15.42.51.000001 R\n",
    ] {
        rt(d)
    }
}


#[test]
fn derived_fields() {
    for d in [
        &b"c, 1228 bytes (1.19 KB) sent\nc, 34151 bytes (33.3 KB) sent\nc, 1036 bytes (1.01 KB) sent\n"[..],
        b"x 5 5 1228 (1.19) 1228\nx 6 6 2048 (2.00) 2048\n",
        b"y 1228 (1.19) (1.19)\ny 1000 (0.97) (0.97)\n",
    ] {
        rt(d)
    }
    assert!(encode(b"z 1228 (1.19 \x13\n", &LogParser).is_none() && encode(b"a 1 \x12 1\n", &LogParser).is_none());
}


#[test]
fn json_roundtrip() {
    for d in [
        &br#"{"a":"x y","b":12,"c":{"d":["p","q 1",null,true]},"e":"","f":"a\"b\\"}"#[..],
        br#"{"a":"x y","b":13,"c":{"d":["r","q 2",null,false]},"e":"z","f":"c\"d\\"}"#,
        br#"{"a":"unterminated}"#, b"{\"a\":[1,2}", b"{}", b"{\"k\":\"v\"}\r\n{\"k\":\"w\"} x\n",
    ] {
        rt(d)
    }
    let (t, v) = parse_line(br#"{"type":"PushEvent","n":"r 12","t":"2015-01-01T15:00:00Z","x":[1,"a b"]}"#, &HashSet::new());
    assert_eq!(t, b"{\"type\":\"\x11\",\"n\":\"\x11\",\"t\":\"\x11:\x11:\x11\",\"x\":[\x11,\"\x11\"]}");
    assert_eq!(v, [&b"PushEvent"[..], b"r 12", b"2015-01-01T15", b"00", b"00Z", b"1", b"a b"]);
}


#[test]
fn tsv_roundtrip() {
    let mut d = Vec::new();
    for k in 0..40 { d.extend_from_slice(format!("{k}.5\tC{k}x\t-\ttcp\t/path/w{}\t\t-\t(empty)\tGET\tMozilla agent {}\n", "abcdefghijklmnopqrstuvwxyz".as_bytes()[k % 26] as char, k % 3).as_bytes()) }
    rt(&d);
    assert!(tsv_fields(&d.split(|&b| b == b'\n').collect::<Vec<_>>()).contains(&(9, 4)));
}


#[test]
fn placeholder_is_refused() { assert!(encode(b"a\x11b", &LogParser).is_none()) }


// ---------- archive and grep ----------

fn logs(n: usize) -> Vec<u8> {
    let mut s = 0x2545_F491_4F6C_DD1Du64;
    let mut out = Vec::new();
    for i in 0..n {
        s ^= s << 13; s ^= s >> 7; s ^= s << 17;
        let line = match s % 4 {
            0 => format!("2025-01-01 10:{:02}:{:02} INFO conn from 10.0.{}.{} port {}\n", i / 60 % 60, i % 60, s % 7, s % 250, 1000 + s % 9000),
            1 => format!("2025-01-01 10:{:02}:{:02} WARN slow request id={:x} took {}ms\n", i / 60 % 60, i % 60, s, s % 5000),
            2 => format!("2025-01-01 10:{:02}:{:02} kind{} event number {}\n", i / 60 % 60, i % 60, i / 300, s % 97),
            _ => format!("2025-01-01 10:{:02}:{:02} ERROR disk {} full\n", i / 60 % 60, i % 60, s % 3),
        };
        out.extend_from_slice(line.as_bytes());
    }
    out
}

const M: u32 = model::ALL_MODELS;

#[test]
fn multi_block_roundtrip_and_index() {
    let d = logs(3000);
    let c = compress(&d, M, 16, 3, 16 << 10, L);
    assert_eq!(decompress(&c, 2).unwrap(), d);
    let (h, total, bs) = read_index(&c).unwrap();
    assert!(h.dict && total == d.len() && bs.len() > 4);
    assert_eq!(bs.iter().map(|b| b.len).sum::<usize>(), d.len());
    assert_eq!(bs.iter().map(|b| b.lines).sum::<u64>(), 3000);
    assert!(bs.iter().all(|b| !b.templates.is_empty() && b.first.starts_with(b"2025-")));
    // the line counts in the index cover every line of every block, plus the empty piece after the last line end
    assert!(h.counts && bs.iter().all(|b| b.counts.len() == b.templates.len() && b.counts.iter().sum::<u64>() == b.lines + 1));
    assert!(bs.windows(2).all(|w| w[0].offset < w[1].offset));
}

#[test]
fn same_archive_for_any_thread_count() {
    let d = logs(2000);
    assert_eq!(compress(&d, M, 16, 1, 8 << 10, L), compress(&d, M, 16, 5, 8 << 10, L));
}

#[test]
fn edge_cases() {
    for d in [&b""[..], b"x", b"no newline at end", b"\n\n\n", b"a\x11b\nc\x14d\n"] {
        for bl in [1, 4, 1 << 20] {
            let c = compress(d, M, 16, 2, bl, L);
            assert_eq!(decompress(&c, 2).unwrap(), d);
            assert_eq!(read_index(&c).unwrap().1, d.len());
        }
    }
    let d = logs(500);
    assert_eq!(decompress(&compress(&d, M, 16, 2, 4 << 10, None), 2).unwrap(), d);
    assert_eq!(decompress(&compress(&d, M, 16, 2, 1 << 20, L), 2).unwrap(), d);
}

#[test]
fn grep_matches_a_plain_scan() {
    let d = logs(4000);
    let c = compress(&d, M, 16, 3, 16 << 10, L);
    let scan = |p: &[u8], lo: i64, hi: i64| -> Vec<u8> {
        let mut o = Vec::new();
        for l in d.strip_suffix(b"\n").unwrap().split(|&b| b == b'\n') {
            let t = timeparse::line_time(l, 2025).unwrap();
            if (p.is_empty() || l.windows(p.len()).any(|w| w == p)) && t >= lo && t <= hi { o.extend_from_slice(l); o.push(b'\n') }
        }
        o
    };
    let t0 = timeparse::query_time("2025-01-01 10:20:00").unwrap().0;
    for (p, from, to) in [(&b"WARN"[..], None, None), (b"disk 2", Some(t0), Some(t0 + 600)), (b"", Some(t0), None), (b"absent", None, None)] {
        let q = Query { pattern: p, from, to, year: 2025, count: false, estimate: false, fast_count: false };
        let mut o = Vec::new();
        grep(&c, &q, 2, &mut o).unwrap();
        assert_eq!(o, scan(p, from.unwrap_or(i64::MIN), to.unwrap_or(i64::MAX)));
        let mut n = Vec::new();
        grep(&c, &Query { count: true, ..q }, 2, &mut n).unwrap();
        assert_eq!(String::from_utf8(n).unwrap().trim(), o.iter().filter(|&&b| b == b'\n').count().to_string());
    }
    // WARN and ERROR are template text in these logs: the fast count is exact
    for p in [&b"WARN"[..], b"ERROR disk", b"absent"] {
        let mut n = Vec::new();
        grep(&c, &Query { pattern: p, from: None, to: None, year: 2025, count: false, estimate: false, fast_count: true }, 2, &mut n).unwrap();
        assert_eq!(String::from_utf8(n).unwrap(), format!("{}\n", scan(p, i64::MIN, i64::MAX).iter().filter(|&&b| b == b'\n').count()));
    }
}

/// `--fast-count` reads template text only: a pattern inside a variable value (a token with a digit, a JSON value)
/// is not counted, so the result is a lower bound of `--count`. Lines with the pattern as template text are exact.
#[test]
fn fast_count_is_a_lower_bound() {
    let mut d = Vec::new();
    for i in 0..3000 {
        let line = match i % 10 {
            0 => format!("2025-01-01 10:00:{:02} ERROR [w-{}] request failed", i % 60, i % 7),
            1 => format!("2025-01-01 10:00:{:02} INFO [w-{}] code=ERROR_{} retried", i % 60, i % 7, i),
            2 => format!("{{\"time\":\"2025-01-01T10:00:{:02}Z\",\"level\":\"ERROR\",\"n\":{i}}}", i % 60),
            _ => format!("2025-01-01 10:00:{:02} INFO [w-{}] ok {i}", i % 60, i % 7),
        };
        d.extend_from_slice(line.as_bytes());
        d.push(b'\n');
    }
    let c = compress(&d, M, 16, 2, 16 << 10, L);
    let run = |fast_count: bool| -> u64 {
        let mut n = Vec::new();
        let q = Query { pattern: b"ERROR", from: None, to: None, year: 2025, count: !fast_count, estimate: false, fast_count };
        grep(&c, &q, 2, &mut n).unwrap();
        String::from_utf8(n).unwrap().trim().parse().unwrap()
    };
    assert_eq!(run(false), 900);
    assert_eq!(run(true), 300);
}

/// Long JSON records with the time key past the index's line limit (VictoriaLogs export): the index keeps the
/// time of every block's edge lines, and a windowed grep still matches a plain scan.
#[test]
fn long_json_lines_keep_their_time_in_the_index() {
    let mut d = Vec::new();
    for i in 0..4000 {
        let msg = format!("request {i} handled {}", "payload ".repeat(60 + i % 40));
        let (h, m, s) = (i / 600, i / 10 % 60, i % 10 * 6);
        let lvl = if i % 7 == 0 { "error" } else { "info" };
        d.extend_from_slice(format!("{{\"_msg\":\"{msg}\",\"_stream\":\"{{}}\",\"_time\":\"2025-01-01T{h:02}:{m:02}:{s:02}.5Z\",\"level\":\"{lvl}\"}}\n").as_bytes());
    }
    let c = compress(&d, M, 16, 2, 64 << 10, L);
    let (_, _, infos) = read_index(&c).unwrap();
    assert!(infos.len() > 10);
    for b in &infos {
        assert!(b.first.len() <= 512 && b.last.len() <= 512);
        assert!(timeparse::line_time(&b.first, 2025).is_some() && timeparse::line_time(&b.last, 2025).is_some());
    }
    let (lo, hi) = (timeparse::query_time("2025-01-01 02:00").unwrap().0, timeparse::query_time("2025-01-01 03:00").unwrap().0);
    let p = &b"\"level\":\"err"[..];
    let want = d.split(|&b| b == b'\n').filter(|l| {
        l.windows(p.len()).any(|w| w == p)
            && timeparse::line_time(l, 2025).is_some_and(|t| t >= lo && t <= hi)
    }).count();
    let mut n = Vec::new();
    let q = Query { pattern: p, from: Some(lo), to: Some(hi), year: 2025, count: true, estimate: false, fast_count: false };
    grep(&c, &q, 2, &mut n).unwrap();
    assert!(want > 0);
    assert_eq!(String::from_utf8(n).unwrap().trim(), want.to_string());
}

#[test]
fn corruption_is_detected() {
    let d = logs(1500);
    let c = compress(&d, M, 16, 2, 8 << 10, L);
    let (_, _, bs) = read_index(&c).unwrap();
    // flip a byte inside the coded part of block 1, and one inside the index
    let mut bad = c.clone();
    bad[bs[1].offset + 40] ^= 0x55;
    let r = std::panic::catch_unwind(|| decompress(&bad, 1));
    assert!(!matches!(r, Ok(Ok(ref x)) if *x == d));
    let mut bad = c.clone();
    let n = bad.len();
    bad[n - TAIL_LEN - 3] ^= 1;
    assert!(read_index(&bad).is_err());
    assert!(decompress(&c[..c.len() / 2], 1).is_err());
}

/// Archive sizes and checksums are pinned: a failure here means the archive bytes changed.
#[test]
fn archive_bytes_are_pinned() {
    let d = logs(3000);
    for (bl, raw, len, crc) in [(16usize << 10, false, 16044, 0x4a14a59eu32), (8 << 10, true, 20353, 0x919f175b), (1 << 20, false, 11740, 0xe8b77c51), (5000, false, 22786, 0x0c57a133)] {
        let c = compress(&d, M, 16, 3, bl, if raw { None } else { L });
        assert_eq!((c.len(), crc32c(&c)), (len, crc), "block {bl} raw {raw}");
    }
}

/// Hands out at most a few bytes per read, like a pipe.
struct Trickle<'a>(&'a [u8], usize);
impl Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.1 = self.1 % 7 + 1;
        let n = self.1.min(buf.len()).min(self.0.len());
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

#[test]
fn streams_through_pipes() {
    let d = logs(2500);
    for bl in [4 << 10, 1 << 20] {
        let mut c = Vec::new();
        assert_eq!(compress_stream(Trickle(&d, 0), &mut c, M, 16, 3, bl, L).unwrap(), d.len() as u64);
        assert_eq!(c, compress(&d, M, 16, 1, bl, L));
        let mut back = Vec::new();
        assert_eq!(decompress_stream(Trickle(&c, 0), &mut back, 3).unwrap(), d.len() as u64);
        assert_eq!(back, d);
        // a cut tail is an error
        assert!(decompress_stream(&c[..c.len() - 1], &mut Vec::new(), 2).is_err());
    }
}

