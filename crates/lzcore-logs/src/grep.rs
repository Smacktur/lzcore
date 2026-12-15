//! `lzcore grep`: lines of an archive that contain a fixed string, optionally inside a time window.
use lzcore::container::{read_index, Archive, BlockInfo};
use lzcore::engine::par_map;
use lzcore::tmpl;
use lzcore::Error;
use crate::timeparse::line_time;

/// Decode speed used for the cost estimate, bytes per second per thread when several blocks decode at once
/// (measured on HDFS: about 2 MB/s on one core, 8 threads about 5x faster).
const DEC_BPS: f64 = 1.5e6;

pub struct Query<'a> { pub pattern: &'a [u8], pub from: Option<i64>, pub to: Option<i64>, pub year: i64, pub count: bool, pub estimate: bool, pub fast_count: bool }

/// `lzcore grep`: lines containing `pattern` (a fixed string; empty = every line), optionally inside a time window.
/// Blocks are chosen by the times of their first and last lines (from the index); only those are decoded. Lines
/// without a readable time are kept (stack traces, continuations).
pub fn grep(blob: &[u8], q: &Query, threads: usize, out: &mut impl std::io::Write) -> Result<(), Error> {
    let (_, total, infos) = read_index(blob)?;
    let a = Archive::open(blob)?;
    if a.blocks() != infos.len() { return Err("index does not match the blocks".into()) }
    let (lo, hi) = (q.from.unwrap_or(i64::MIN), q.to.unwrap_or(i64::MAX));
    let pick: Vec<usize> = (0..infos.len())
        .filter(|&k| {
            let b = &infos[k];
            match (line_time(&b.first, q.year), line_time(&b.last, q.year)) {
                (Some(a), Some(z)) => a.min(z) <= hi && a.max(z) >= lo,
                _ => true,
            }
        })
        .collect();
    if q.fast_count && !q.estimate { return fast_count(&a, &infos, &pick, q.pattern, threads, out) }
    let bytes: usize = pick.iter().map(|&k| infos[k].len).sum();
    // blocks decode in waves of `threads`, each wave as long as one block
    let t = threads.max(1).min(pick.len().max(1));
    let secs = pick.len().div_ceil(t) as f64 * bytes as f64 / pick.len().max(1) as f64 / DEC_BPS;
    eprintln!(
        "lzcore grep: {} of {} blocks, {:.0} MB of {:.0} MB to decode, about {secs:.0} s on {t} threads",
        pick.len(), infos.len(), bytes as f64 / 1e6, total as f64 / 1e6
    );
    if q.estimate { return Ok(()) }
    let windowed = q.from.is_some() || q.to.is_some();
    let p = q.pattern;
    let res = par_map(&pick, threads, |&k| -> Result<(usize, Vec<u8>), Error> {
        let raw = a.decode(k)?;
        let (mut n, mut hits) = (0usize, Vec::new());
        for line in raw.strip_suffix(b"\n").unwrap_or(&raw).split(|&c| c == b'\n') {
            if !p.is_empty() && !line.windows(p.len()).any(|w| w == p) { continue }
            if windowed { if let Some(t) = line_time(line, q.year) { if t < lo || t > hi { continue } } }
            n += 1;
            if !q.count { hits.extend_from_slice(line); hits.push(b'\n') }
        }
        Ok((n, hits))
    });
    let mut n = 0;
    for r in res {
        let (c, hits) = r?;
        n += c;
        out.write_all(&hits)?;
    }
    if q.count { writeln!(out, "{n}")? }
    Ok(())
}

/// `--fast-count`: lines whose template text contains the pattern, from the start of each block only (header,
/// templates, lead column, template ids). A pattern that sits inside variable values is not counted; raw blocks are
/// decoded and counted exactly, so the result is a lower bound of `--count`. Prints the total on `out` and the
/// matching templates on stderr.
fn fast_count(a: &Archive, infos: &[BlockInfo], pick: &[usize], p: &[u8], threads: usize, out: &mut impl std::io::Write) -> Result<(), Error> {
    if p.is_empty() { return Err("--fast-count needs a pattern".into()) }
    let res = par_map(pick, threads, |&k| -> Result<Vec<(Vec<u8>, u64)>, Error> {
        let (m, d) = (a.mode(k), &a.dict);
        // template blocks of a dictionary archive: the counts are in the index, nothing is decoded
        if m == 1 && a.header.counts {
            let b = &infos[k];
            return b.templates.iter().zip(&b.counts)
                .filter(|&(_, &n)| n > 0)
                .map(|(&t, &n)| Ok((d.get(t as usize).ok_or("bad template id in the index")?.clone(), n)))
                .filter(|r| r.as_ref().map_or(true, |(t, _)| tmpl::static_parts(t).iter().any(|s| s.windows(p.len()).any(|w| w == p))))
                .collect();
        }
        if m != 1 {
            let raw = a.decode(k)?;
            let n = raw.split(|&b| b == b'\n').filter(|l| l.windows(p.len()).any(|w| w == p)).count() as u64;
            return Ok(if n > 0 { vec![(b"(raw block)".to_vec(), n)] } else { Vec::new() });
        }
        let (ts, counts) = a.template_counts(k).map_err(|e| format!("template prefix: {e}"))?;
        Ok(ts.into_iter().zip(counts)
            .filter(|(t, n)| *n > 0 && tmpl::static_parts(t).iter().any(|s| s.windows(p.len()).any(|w| w == p)))
            .collect())
    });
    let mut by: std::collections::HashMap<Vec<u8>, u64> = Default::default();
    for r in res { for (t, n) in r? { *by.entry(t).or_default() += n } }
    let total: u64 = by.values().sum();
    let mut v: Vec<(Vec<u8>, u64)> = by.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    writeln!(out, "{total}").map_err(|e| e.to_string())?;
    eprintln!(
        "lzcore grep: at least {total} lines. Counted by template text: lines where the pattern is inside a variable \
         value (an id, a number, a JSON value) are not counted. --count is exact."
    );
    for (t, n) in v.iter().take(20) {
        let shown: Vec<u8> = tmpl::static_parts(t).join(&b"<*>"[..]);
        eprintln!("{n}\t{}", String::from_utf8_lossy(&shown).replace(|c: char| c.is_control(), " "));
    }
    Ok(())
}

