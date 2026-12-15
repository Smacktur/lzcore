//! Template transform: records (template + variables per line, from a `Parser`) -> text payload that the
//! context-mixing model predicts well, and back. The log line parser lives in `lzcore-logs`.
//!
//! Variables go into columns keyed by the static text around the slot (12 bytes before, 3 after). Output is
//! plain text, one record per line:
//!
//! ```text
//!   nlines ntemplates [merged columns "a=g,..."]
//!   template lines (variables replaced by 0x11)
//!   template id per line, decimal
//!   per column: "I" (integers, written as decimal deltas), "N" (integers as is), "T <spec>" (numeric composites such as
//!   timestamps, one mixed-radix value per line, written as decimal deltas) or "S" (strings as is),
//!   then one value per line
//! ```
//!
//! Numeric composites: a value made of digit runs and punctuation ("17:41:41,536", "36.263",
//! "2005-06-03-15.42.50.363779") is one number, not text. Runs that never change become literals in the
//! spec, the others are digits of a mixed-radix number (radix 60 for two-digit runs that stay below 60,
//! 10^width otherwise), so "previous + a few ms" is coded as a small delta. Adjacent slots joined by a
//! single ':', ',' or '/' are merged into one slot first when every line of the template has the same
//! shape there.
//!
//! Every count is known from the header and the ids, so the payload needs no other framing.
//! Input that already contains 0x11, 0x12 or 0x13 is not transformed (the caller falls back to raw mode).

use std::collections::HashMap;

/// Placeholder for a variable in a template.
pub const PH: u8 = 0x11;
/// Column key: static text this many bytes before and after the slot. A short right side keeps one
/// field in one column when the text after it varies (",536 - INFO" vs ",536 - WARN"): -3% size.
const CTX_L: usize = 12;
const CTX_R: usize = 3;

/// Bytes of a word token.
#[inline]
pub fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'+' | b'$' | b'#' | b'@' | b'*')
}

/// Canonical integer: 0 or -?[1-9][0-9]{0,17}. Anything else (leading zeros, "-0") stays a string.
fn as_int(t: &[u8]) -> Option<i64> {
    let d = if t.first() == Some(&b'-') { &t[1..] } else { t };
    if d.is_empty() || d.len() > 18 || !d.iter().all(u8::is_ascii_digit) { return None }
    if d[0] == b'0' && (d.len() > 1 || t.len() != d.len()) { return None }
    std::str::from_utf8(t).ok()?.parse().ok()
}

pub(crate) type Key = (Vec<u8>, Vec<u8>);


/// The key window runs over the template text, neighbouring placeholders included, so slots in a run
/// of placeholders separated by spaces get distinct keys.
pub(crate) fn col_keys(tpl: &[u8]) -> Vec<Key> {
    tpl.iter()
        .enumerate()
        .filter(|&(_, &b)| b == PH)
        .map(|(p, _)| (tpl[p.saturating_sub(CTX_L)..p].to_vec(), tpl[p + 1..(p + 1 + CTX_R).min(tpl.len())].to_vec()))
        .collect()
}

// ---------- numeric composites ----------

#[derive(Debug, PartialEq)]
enum Piece {
    Lit(Vec<u8>),
    /// A digit run that is part of the value: zero-padded to w digits, or w = 0 for no padding.
    Var { w: usize, radix: i64 },
}

/// Static bytes between two slots that may be merged into one composite slot.
const JOIN: &[u8] = b":,/";
const LIMIT: i128 = 1 << 62;

/// Splits a value into alternating digit and non-digit segments; None if it has letters or non-ASCII.
fn segments(v: &[u8]) -> Option<Vec<&[u8]>> {
    if v.is_empty() || !v.iter().all(|b| b.is_ascii_digit() || b.is_ascii_punctuation() || *b == b' ') { return None }
    let mut out = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let d = v[i].is_ascii_digit();
        let mut j = i + 1;
        while j < v.len() && v[j].is_ascii_digit() == d { j += 1 }
        out.push(&v[i..j]);
        i = j;
    }
    Some(out)
}

/// The common spec of all values, if they share one: same punctuation, and per digit run either one
/// constant, one width, or canonical numbers (no leading zeros) of any width.
fn shape<'a>(vals: impl Iterator<Item = &'a [u8]> + Clone) -> Option<Vec<Piece>> {
    let mut it = vals.clone();
    let first = segments(it.next()?)?;
    let n = first.len();
    // per segment: constant so far, min width, max width, canonical, max value
    let mut st: Vec<(bool, usize, usize, bool, u64)> = first.iter().map(|s| (true, s.len(), s.len(), true, 0)).collect();
    for v in vals {
        let sg = segments(v)?;
        if sg.len() != n { return None }
        for (k, s) in sg.iter().enumerate() {
            let digit = first[k][0].is_ascii_digit();
            if s[0].is_ascii_digit() != digit { return None }
            if !digit {
                if *s != first[k] { return None }
                continue;
            }
            if s.len() > 18 { return None }
            let e = &mut st[k];
            e.0 &= *s == first[k];
            e.1 = e.1.min(s.len());
            e.2 = e.2.max(s.len());
            e.3 &= s[0] != b'0' || s.len() == 1;
            e.4 = e.4.max(std::str::from_utf8(s).ok()?.parse().ok()?);
        }
    }
    let mut pieces = Vec::with_capacity(n);
    let mut span: i128 = 1;
    let mut seen_var = false;
    for (k, s) in first.iter().enumerate() {
        let (cst, wmin, wmax, canon, max) = st[k];
        if !s[0].is_ascii_digit() || cst {
            pieces.push(Piece::Lit(s.to_vec()));
            continue;
        }
        let radix = if wmax <= 2 && max < 60 { 60 } else { 10i64.pow(wmax as u32) };
        let p = if wmin == wmax {
            Piece::Var { w: wmin, radix }
        } else if canon {
            Piece::Var { w: 0, radix }
        } else {
            return None;
        };
        span = if seen_var {
            match p { Piece::Var { radix, .. } => span * radix as i128, _ => unreachable!() }
        } else {
            max as i128 + 1
        };
        if span >= LIMIT { return None }
        seen_var = true;
        pieces.push(p);
    }
    Some(pieces)
}

/// Total order-0 entropy of a sequence of symbols, in bits.
fn entropy<T: std::hash::Hash + Eq>(xs: impl Iterator<Item = T>) -> f64 {
    let mut c: HashMap<T, u32> = HashMap::new();
    let mut n = 0u32;
    for x in xs { *c.entry(x).or_default() += 1; n += 1 }
    // summed in a fixed order: the result must not depend on hash map iteration
    let mut ks: Vec<u32> = c.into_values().collect();
    ks.sort_unstable();
    ks.iter().map(|&k| k as f64 * (n as f64 / k as f64).log2()).sum()
}

/// A column is a quantity (timestamps, counters) rather than a name drawn from a set (addresses,
/// versions) if its deltas are more predictable than its values. Both sides get "same as the last
/// value" for free (a zero delta), so repeats do not favour deltas.
fn arithmetic(xs: &[i64]) -> bool {
    let vals = xs.windows(2).map(|w| if w[1] == w[0] { None } else { Some(w[1]) });
    entropy(xs.windows(2).map(|w| w[1] - w[0])) < entropy(vals)
}

fn value(spec: &[Piece], v: &[u8]) -> i64 {
    let mut x = 0i64;
    for (p, s) in spec.iter().zip(segments(v).unwrap()) {
        if let Piece::Var { radix, .. } = p {
            let d: i64 = std::str::from_utf8(s).unwrap().parse().unwrap();
            x = x * radix + d;
        }
    }
    x
}

fn render(spec: &[Piece], mut x: i64) -> Result<Vec<u8>, String> {
    if x < 0 { return Err("negative composite".into()) }
    let radices: Vec<i64> = spec.iter().filter_map(|p| if let Piece::Var { radix, .. } = p { Some(*radix) } else { None }).collect();
    let mut digits = vec![0i64; radices.len()];
    for k in (0..radices.len()).rev() {
        if k == 0 { digits[0] = x } else { digits[k] = x % radices[k]; x /= radices[k] }
    }
    let mut out = Vec::new();
    let mut k = 0;
    for p in spec {
        match p {
            Piece::Lit(b) => out.extend_from_slice(b),
            Piece::Var { w, .. } => {
                let s = format!("{:0w$}", digits[k], w = *w);
                if *w > 0 && s.len() != *w { return Err("composite digit out of range".into()) }
                out.extend_from_slice(s.as_bytes());
                k += 1;
            }
        }
    }
    Ok(out)
}

/// Spec as text: literals as is; a padded run is 'D' per digit (radix 10^w) or 'S' per digit (radix 60),
/// an unpadded run is 's' (radix 60) or 'd' per digit of 10^w. Values never contain letters, so the
/// markers are unambiguous.
fn spec_bytes(spec: &[Piece]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in spec {
        match p {
            Piece::Lit(b) => out.extend_from_slice(b),
            Piece::Var { w: 0, radix: 60 } => out.push(b's'),
            Piece::Var { w: 0, radix } => out.extend(std::iter::repeat_n(b'd', radix.ilog10() as usize)),
            Piece::Var { w, radix: 60 } => out.extend(std::iter::repeat_n(b'S', *w)),
            Piece::Var { w, .. } => out.extend(std::iter::repeat_n(b'D', *w)),
        }
    }
    out
}

fn parse_spec(b: &[u8]) -> Result<Vec<Piece>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let mut j = i + 1;
        if matches!(c, b'D' | b'S' | b'd' | b's') {
            while j < b.len() && b[j] == c { j += 1 }
            let w = j - i;
            let p10 = 10i64.checked_pow(w as u32).ok_or("bad spec")?;
            out.push(match c {
                b'S' => Piece::Var { w, radix: 60 },
                b'D' => Piece::Var { w, radix: p10 },
                b's' => Piece::Var { w: 0, radix: 60 },
                _ => Piece::Var { w: 0, radix: p10 },
            });
        } else {
            while j < b.len() && !matches!(b[j], b'D' | b'S' | b'd' | b's') { j += 1 }
            out.push(Piece::Lit(b[i..j].to_vec()));
        }
        i = j;
    }
    Ok(out)
}

/// Back reference in a template: REF, then 0x30 + index of an earlier slot of the same line.
const REF: u8 = 0x12;
const MAX_REF: usize = 200;
/// Shortest earlier slot value that a composed slot may reference
const COMP_MIN: usize = 4;

#[derive(Clone)]
enum Seg { Ref(usize), Lit(Vec<u8>) }

/// Greedy decomposition of `w` into the longest matching kept slots of the first line and literal bytes.
/// None unless at least one reference is used.
fn compose(w: &[u8], by_pre: &HashMap<&[u8], Vec<usize>>, first: &[&[u8]]) -> Option<Vec<Seg>> {
    let mut out: Vec<Seg> = Vec::new();
    let mut lit: Vec<u8> = Vec::new();
    let mut p = 0;
    let mut any = false;
    while p < w.len() {
        let best = if p + COMP_MIN <= w.len() {
            by_pre.get(&w[p..p + COMP_MIN]).and_then(|c| c.iter().filter(|&&i| w[p..].starts_with(first[i])).max_by_key(|&&i| (first[i].len(), usize::MAX - i)).copied())
        } else { None };
        match best {
            Some(i) => {
                if !lit.is_empty() { out.push(Seg::Lit(std::mem::take(&mut lit))) }
                out.push(Seg::Ref(i));
                p += first[i].len();
                any = true;
            }
            None => { lit.push(w[p]); p += 1 }
        }
    }
    if !lit.is_empty() { out.push(Seg::Lit(lit)) }
    if any { Some(out) } else { None }
}
/// Derived slot in a template: DER, then 0x30 + index of an earlier slot, then 0x30 + function.
const DER: u8 = 0x13;
const NFUNC: u8 = 36;

/// Unit conversion number `f` of an integer: base 1000 or 1024, unit step 1-3 (integer division by the
/// base for each step above the first), truncated or rounded half up, 3 significant digits or 1 or 2
/// decimals. Exact integer arithmetic. `1228 bytes (1.19 KB)`: base 1024, step 1, truncated, 3 digits.
fn derive(x: &[u8], f: u8) -> Option<Vec<u8>> {
    let x = u128::try_from(as_int(x)?).ok()?;
    let base: u128 = if f / 18 == 0 { 1000 } else { 1024 };
    let step = (f / 6 % 3) as u32;
    let round = f / 3 % 2 == 1;
    let y = x / base.pow(step);
    let d = match f % 3 { 0 => match y / base { 0..=9 => 2, 10..=99 => 1, _ => 0 }, 1 => 1, _ => 2 };
    let p = 10u128.pow(d);
    let q = if round { (2 * y * p + base) / (2 * base) } else { y * p / base };
    Some(if d == 0 { q.to_string() } else { format!("{}.{:0w$}", q / p, q % p, w = d as usize) }.into_bytes())
}

/// Lines by template, for the lines whose variables pass `keep`: each distinct template once, with its line numbers.
fn group_by_tpl(parsed: &[(Vec<u8>, Vec<&[u8]>)], keep: impl Fn(&[&[u8]]) -> bool) -> Vec<(Vec<u8>, Vec<usize>)> {
    let mut at: HashMap<&[u8], usize> = HashMap::new();
    let mut out: Vec<(Vec<u8>, Vec<usize>)> = Vec::new();
    for (k, (t, v)) in parsed.iter().enumerate() {
        if !keep(v) { continue }
        match at.get(t.as_slice()) {
            Some(&g) => out[g].1.push(k),
            None => { at.insert(t, out.len()); out.push((t.clone(), vec![k])) }
        }
    }
    out
}

/// A slot that equals an earlier slot in every line of its template is not coded: the template gets
/// a back reference instead.
fn back_refs(parsed: &mut [(Vec<u8>, Vec<&[u8]>)]) {
    for (tpl, idx) in group_by_tpl(parsed, |v| v.len() > 1) {
        let ns = parsed[idx[0]].1.len();
        // refs[j] = Some(i): slot j copies slot i (i itself is never a reference)
        let mut refs: Vec<Option<usize>> = vec![None; ns];
        // ders[j] = Some((i, f)): slot j is function f of slot i
        let mut ders: Vec<Option<(usize, u8)>> = vec![None; ns];
        // comp[j] = Some(pieces): slot j is earlier slots and constant text in the same order on every line
        let mut comp: Vec<Option<Vec<Seg>>> = vec![None; ns];
        let mut kept = Vec::new(); // slot -> index among kept slots
        let mut nkept = 0;
        let first = &parsed[idx[0]].1;
        // 4-byte prefix of a kept slot value on the first line -> slots
        let mut by_pre: HashMap<&[u8], Vec<usize>> = HashMap::new();
        for j in 0..ns {
            refs[j] = (0..j.min(MAX_REF)).find(|&i| refs[i].is_none() && ders[i].is_none() && comp[i].is_none() && kept[i] < MAX_REF && idx.iter().all(|&k| parsed[k].1[i] == parsed[k].1[j]));
            if refs[j].is_none() && first[j].iter().all(|&b| b.is_ascii_digit() || b == b'.') {
                ders[j] = (0..j.min(MAX_REF)).filter(|&i| refs[i].is_none() && ders[i].is_none() && comp[i].is_none() && kept[i] < MAX_REF).find_map(|i| {
                    (0..NFUNC).find(|&f| idx.iter().all(|&k| derive(parsed[k].1[i], f).as_deref() == Some(parsed[k].1[j]))).map(|f| (i, f))
                });
            }
            if refs[j].is_none() && ders[j].is_none() && first[j].len() > COMP_MIN && !by_pre.is_empty() {
                comp[j] = compose(first[j], &by_pre, first).filter(|pc| {
                    idx.iter().all(|&k| {
                        let v = &parsed[k].1;
                        let mut at = 0;
                        let w = v[j];
                        pc.iter().all(|p| {
                            let s: &[u8] = match p { Seg::Ref(i) => v[*i], Seg::Lit(t) => t };
                            let ok = w[at..].starts_with(s);
                            at += s.len();
                            ok
                        }) && at == w.len()
                    })
                });
            }
            kept.push(nkept);
            if refs[j].is_none() && ders[j].is_none() && comp[j].is_none() {
                nkept += 1;
                if j < MAX_REF && kept[j] < MAX_REF && first[j].len() >= COMP_MIN { by_pre.entry(&first[j][..COMP_MIN]).or_default().push(j) }
            }
        }
        if refs.iter().all(|r| r.is_none()) && ders.iter().all(|d| d.is_none()) && comp.iter().all(|p| p.is_none()) { continue }
        let mut nt = Vec::with_capacity(tpl.len());
        let mut j = 0;
        for &b in &tpl {
            if b == PH {
                match (refs[j], ders[j]) {
                    (Some(i), _) => { nt.push(REF); nt.push(0x30 + kept[i] as u8) }
                    (None, Some((i, f))) => { nt.push(DER); nt.push(0x30 + kept[i] as u8); nt.push(0x30 + f) }
                    _ => match &comp[j] {
                        Some(pc) => {
                            for p in pc {
                                match p {
                                    Seg::Ref(i) => { nt.push(REF); nt.push(0x30 + kept[*i] as u8) }
                                    Seg::Lit(t) => nt.extend_from_slice(t),
                                }
                            }
                        }
                        None => nt.push(PH),
                    },
                }
                j += 1;
            } else {
                nt.push(b);
            }
        }
        for &k in &idx {
            let nv = parsed[k].1.iter().enumerate().filter(|(j, _)| refs[*j].is_none() && ders[*j].is_none() && comp[*j].is_none()).map(|(_, v)| *v).collect();
            parsed[k] = (nt.clone(), nv);
        }
    }
}

/// Templates that differ from at least WORD_GROUP - 1 others in one word only: that word is a variable.
/// Few distinct values (months, levels, components) stay template text.
pub const WORD_GROUP: usize = 16;
const WORD_PASSES: usize = 3;

/// Template split into tokens: PH, word runs, other runs.
fn tpl_tokens(t: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        if t[i] == PH { out.push(&t[i..i + 1]); i += 1; continue }
        let w = is_word(t[i]);
        let mut j = i + 1;
        while j < t.len() && t[j] != PH && is_word(t[j]) == w { j += 1 }
        out.push(&t[i..j]);
        i = j;
    }
    out
}

/// Words without digits are template text, so every new host or path makes a new template. Where
/// WORD_GROUP or more templates are equal except for the word at one position, that word becomes a slot.
/// Repeated: once one word is a slot, the next one may group.
pub fn word_slots<'a>(lines: &[&'a [u8]], mut parsed: Vec<(Vec<u8>, Vec<&'a [u8]>)>) -> Vec<(Vec<u8>, Vec<&'a [u8]>)> {
    let word = |t: &[u8]| t[0] != PH && is_word(t[0]);
    // template with the token at p left out, as (p, hash of the tokens before, hash of the tokens after);
    // a hash collision only merges two groups by mistake, the line is still reproduced exactly
    let hs = |toks: &[&[u8]]| -> (Vec<u64>, Vec<u64>) {
        let step = |h: u64, t: &[u8]| t.iter().fold(h, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3)).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x51;
        let mut pre = vec![0xcbf2_9ce4_8422_2325u64; toks.len() + 1];
        for i in 0..toks.len() { pre[i + 1] = step(pre[i], toks[i]) }
        let mut suf = vec![0x8422_2325_cbf2_9ce4u64; toks.len() + 1];
        for i in (0..toks.len()).rev() { suf[i] = step(suf[i + 1], toks[i]) }
        (pre, suf)
    };
    let key = |h: &(Vec<u64>, Vec<u64>), p: usize| -> (usize, u64, u64) { (p, h.0[p], h.1[p + 1]) };
    for _ in 0..WORD_PASSES {
        let by_tpl = group_by_tpl(&parsed, |_| true);
        let mut groups: HashMap<(usize, u64, u64), usize> = HashMap::new();
        for (tpl, _) in &by_tpl {
            let toks = tpl_tokens(tpl);
            let h = hs(&toks);
            for p in 0..toks.len() {
                if word(toks[p]) { *groups.entry(key(&h, p)).or_default() += 1 }
            }
        }
        let mut changed = false;
        for (tpl, idx) in by_tpl {
            let toks = tpl_tokens(&tpl);
            let h = hs(&toks);
            let var: Vec<bool> = (0..toks.len()).map(|p| word(toks[p]) && groups[&key(&h, p)] >= WORD_GROUP).collect();
            if !var.iter().any(|&v| v) { continue }
            changed = true;
            let mut nt = Vec::with_capacity(tpl.len());
            for (p, t) in toks.iter().enumerate() { if var[p] { nt.push(PH) } else { nt.extend_from_slice(t) } }
            for k in idx {
                let line = lines[k];
                let mut vars = parsed[k].1.iter();
                let mut nv = Vec::new();
                let mut off = 0;
                for (p, t) in toks.iter().enumerate() {
                    if t[0] == PH {
                        let v = vars.next().unwrap();
                        off = v.as_ptr() as usize - line.as_ptr() as usize + v.len();
                        nv.push(*v);
                    } else {
                        if var[p] { nv.push(&line[off..off + t.len()]) }
                        off += t.len();
                    }
                }
                parsed[k] = (nt.clone(), nv);
            }
        }
        if !changed { break }
    }
    parsed
}

/// Parses every line and merges runs of slots joined by one JOIN byte into one slot, per template,
/// when the merged values of all lines of that template share a composite shape. Longest run first.
pub fn merge_composites<'a>(lines: &[&'a [u8]], mut parsed: Vec<(Vec<u8>, Vec<&'a [u8]>)>) -> Vec<(Vec<u8>, Vec<&'a [u8]>)> {
    for (tpl, idx) in group_by_tpl(&parsed, |_| true) {
        let parts: Vec<&[u8]> = tpl.split(|&b| b == PH).collect();
        let ns = parts.len() - 1;
        let joinable = |k: usize| parts[k].len() == 1 && JOIN.contains(&parts[k][0]); // between slot k-1 and k
        let joined = |parsed: &[(Vec<u8>, Vec<&'a [u8]>)], line: usize, a: usize, b: usize| -> &'a [u8] {
            let (l, v) = (lines[line], &parsed[line].1);
            let s = v[a].as_ptr() as usize - l.as_ptr() as usize;
            let e = v[b].as_ptr() as usize - l.as_ptr() as usize + v[b].len();
            &l[s..e]
        };
        let mut runs = Vec::new(); // (first slot, last slot)
        let mut a = 0;
        while a < ns {
            let mut e = a;
            while e + 1 < ns && joinable(e + 1) { e += 1 }
            // longest valid sub-run starting at a; if none, move on
            let mut found = None;
            for b in (a + 1..=e).rev() {
                if shape(idx.iter().map(|&k| joined(&parsed, k, a, b))).is_some() { found = Some(b); break }
            }
            match found {
                Some(b) => { runs.push((a, b)); a = b + 1 }
                None => a += 1,
            }
        }
        if runs.is_empty() { continue }
        let mut nt = Vec::with_capacity(tpl.len());
        let mut r = runs.iter().peekable();
        let mut k = 0;
        nt.extend_from_slice(parts[0]);
        while k < ns {
            nt.push(PH);
            if let Some(&&(a, b)) = r.peek() {
                if a == k { r.next(); k = b }
            }
            nt.extend_from_slice(parts[k + 1]);
            k += 1;
        }
        for &line in &idx {
            let v = &parsed[line].1;
            let mut nv = Vec::with_capacity(v.len());
            let mut r = runs.iter().peekable();
            let mut k = 0;
            while k < ns {
                match r.peek() {
                    Some(&&(a, b)) if a == k => { nv.push(joined(&parsed, line, a, b)); r.next(); k = b + 1 }
                    _ => { nv.push(v[k]); k += 1 }
                }
            }
            parsed[line] = (nt.clone(), nv);
        }
    }
    parsed
}

/// Splits lines into records: per line, its template (static text with PH for every variable) and the variables, in
/// order. Every variable is a subslice of its own line, and the line is exactly the template with the variables put
/// back into the PH bytes. `word_slots` and `merge_composites` are building blocks a parser may apply to its records.
pub trait Parser: Sync {
    fn parse<'a>(&self, lines: &[&'a [u8]]) -> Vec<(Vec<u8>, Vec<&'a [u8]>)>;

    /// What the index keeps of a block's first or last line, at most `max` bytes: by default the start of the line.
    /// A parser may keep other parts of a long line instead, such as its time, so that a search can read it.
    fn excerpt(&self, line: &[u8], max: usize) -> Vec<u8> { line[..line.len().min(max)].to_vec() }
}

pub fn encode(data: &[u8], parser: &dyn Parser) -> Option<Vec<u8>> { encode_sections(data, parser).map(|(p, _)| p) }

/// Template dictionary: a template line of the payload may be DICT + index into it, magnitude first.
pub const DICT: u8 = 0x14;

/// Templates of all blocks so far, in order of first appearance.
#[derive(Default)]
pub struct Dict {
    pub list: Vec<Vec<u8>>,
    index: HashMap<Vec<u8>, usize>,
}

/// Template text of a payload template line: the line itself, or the dictionary entry it references.
pub fn resolve<'a>(line: &'a [u8], dict: &'a [Vec<u8>]) -> Result<&'a [u8], String> {
    match line.split_first() {
        Some((&DICT, n)) => {
            let k = usize::try_from(parse_num_text(n)?).map_err(|_| "bad dictionary reference")?;
            dict.get(k).map(|t| t.as_slice()).ok_or_else(|| "bad dictionary reference".into())
        }
        _ => Ok(line),
    }
}

/// Like `encode`, plus (offset, label) of every part of the payload, for cost profiles.
pub fn encode_sections(data: &[u8], parser: &dyn Parser) -> Option<(Vec<u8>, Vec<(usize, String)>)> { encode_sections_dict(data, parser, None) }

/// With a dictionary: every template of the block is added to it (if new) and written as a reference.
pub fn encode_sections_dict(data: &[u8], parser: &dyn Parser, mut dict: Option<&mut Dict>) -> Option<(Vec<u8>, Vec<(usize, String)>)> {
    // template text cannot hold the marker bytes: such input is coded raw
    if data.iter().any(|&b| b == PH || b == REF || b == DER || b == DICT) { return None }
    let lines: Vec<&[u8]> = data.split(|&b| b == b'\n').collect();
    let mut parsed = parser.parse(&lines);
    back_refs(&mut parsed);
    let mut templates: Vec<Vec<u8>> = Vec::new();
    let mut tindex: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut tcols: Vec<Vec<usize>> = Vec::new(); // template -> column numbers of its slots
    let mut cindex: HashMap<Key, usize> = HashMap::new();
    let mut cols: Vec<Vec<&[u8]>> = Vec::new();
    let mut ids = Vec::with_capacity(lines.len());
    for (tpl, vars) in parsed {
        let tid = match tindex.get(&tpl) {
            Some(&t) => t,
            None => {
                let cs = col_keys(&tpl)
                    .into_iter()
                    .map(|k| {
                        let n = cindex.len();
                        *cindex.entry(k).or_insert_with(|| { cols.push(Vec::new()); n })
                    })
                    .collect();
                tcols.push(cs);
                tindex.insert(tpl.clone(), templates.len());
                templates.push(tpl);
                templates.len() - 1
            }
        };
        ids.push(tid);
        for (&c, v) in tcols[tid].iter().zip(vars) { cols[c].push(v) }
    }
    let alias = one_clock(&mut cols, &ids, &tcols);
    let mut coded: Vec<(Vec<u8>, Vals)> = cols.iter().map(|c| code_column(c)).collect();
    shared_not_random(&cols, &mut coded);
    let ak: Vec<String> = key_columns(&ids, &tcols, &alias, &coded).into_iter().enumerate().filter_map(|(c, k)| k.map(|k| format!("{c}:{k}"))).collect();
    let lead = lead_column(&ids, &tcols, &alias, &coded, data.len());
    // the payload size, nearly: values and template ids with their line ends, templates (or references to them)
    let size = coded.iter().map(|(k, v)| k.len() + 1 + v.buf.len() + v.len()).sum::<usize>()
        + ids.len() * 8
        + if dict.is_some() { templates.len() * 8 } else { templates.iter().map(|t| t.len() + 1).sum() };
    let mut out = Vec::with_capacity(size);
    let mut sec = vec![(0, "header".to_string())];
    out.extend_from_slice(format!("{} {}", lines.len(), templates.len()).as_bytes());
    let al: Vec<String> = alias.iter().enumerate().filter_map(|(a, g)| g.map(|g| format!("{a}={g}"))).collect();
    if !al.is_empty() { out.push(b' '); out.extend_from_slice(al.join(",").as_bytes()) }
    if !ak.is_empty() { out.extend_from_slice(b" K"); out.extend_from_slice(ak.join(",").as_bytes()) }
    if let Some(c) = lead { out.extend_from_slice(format!(" L{c}").as_bytes()) }
    out.push(b'\n');
    sec.push((out.len(), "templates".into()));
    for t in &templates {
        match dict.as_deref_mut() {
            Some(d) => {
                let k = match d.index.get(t) {
                    Some(&k) => k,
                    None => { d.index.insert(t.clone(), d.list.len()); d.list.push(t.clone()); d.list.len() - 1 }
                };
                out.push(DICT);
                out.extend_from_slice(&num_text(k as i64));
            }
            None => out.extend_from_slice(t),
        }
        out.push(b'\n')
    }
    if let Some(c) = lead {
        sec.push((out.len(), format!("lead col {c}")));
        out.extend_from_slice(&coded[c].0);
        out.push(b'\n');
        let mut it = coded[c].1.iter();
        for &t in &ids {
            if tcols[t].contains(&c) { out.extend_from_slice(it.next().unwrap()) }
            out.push(b'\n');
        }
    }
    sec.push((out.len(), "template ids".into()));
    // magnitude first like the numeric columns, so the model knows where an id ends
    for &id in &ids { out.extend_from_slice(&num_text(id as i64)); out.push(b'\n') }
    let mut keys: Vec<(&Key, &usize)> = cindex.iter().collect();
    keys.sort_by_key(|&(_, &c)| c);
    for (ci, (kind, vals)) in coded.iter().enumerate() {
        if alias[ci].is_some() || lead == Some(ci) { continue }
        let (l, r) = keys[ci].0;
        let label = format!("col {ci} [{}|{}] n={}", String::from_utf8_lossy(l).replace('\n', " "), String::from_utf8_lossy(r), vals.len());
        sec.push((out.len(), label));
        out.extend_from_slice(kind);
        out.push(b'\n');
        for v in vals.iter() { out.extend_from_slice(v); out.push(b'\n') }
    }
    // the block waits for a worker with its payload: no spare capacity
    out.shrink_to_fit();
    Some((out, sec))
}

/// One clock: columns whose values share one composite spec (timestamps split into several columns
/// by the word after them) are merged into the first of them, in line order. Returns, per column,
/// the column it was merged into.
fn one_clock(cols: &mut [Vec<&[u8]>], ids: &[usize], tcols: &[Vec<usize>]) -> Vec<Option<usize>> {
    let n = cols.len();
    let mut alias = vec![None; n];
    // candidates: composite columns with at least one varying run, grouped by spec
    let mut by_spec: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
    let mut specs: Vec<Option<Vec<Piece>>> = (0..n).map(|_| None).collect();
    for c in 0..n {
        if cols[c].is_empty() || cols[c].iter().all(|v| as_int(v).is_some()) { continue }
        let Some(sp) = shape(cols[c].iter().copied()) else { continue };
        if !sp.iter().any(|p| matches!(p, Piece::Var { .. })) { continue }
        by_spec.entry(spec_bytes(&sp)).or_default().push(c);
        specs[c] = Some(sp);
    }
    // line order of every value: (line, slot) per column
    let mut at: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for (l, &id) in ids.iter().enumerate() { for (s, &c) in tcols[id].iter().enumerate() { at[c].push((l, s)) } }
    // a clock does not go back: at most 1% of the deltas may be negative
    let monotonic = |xs: &[(usize, usize, i64)]| -> bool { 100 * xs.windows(2).filter(|w| w[1].2 < w[0].2).count() <= xs.len() };
    let mut groups: Vec<Vec<usize>> = by_spec.into_values().filter(|g| g.len() > 1).collect();
    groups.sort();
    for g in groups {
        let sp = specs[g[0]].as_ref().unwrap();
        let vals = |c: usize| -> Vec<(usize, usize, i64)> { at[c].iter().zip(&cols[c]).map(|(&(l, s), v)| (l, s, value(sp, v))).collect() };
        // grow the clock from the first column; a column joins if the merged values stay monotonic
        let mut clock = vals(g[0]);
        if !monotonic(&clock) { continue }
        for &c in &g[1..] {
            let part = vals(c);
            let mut m = clock.clone();
            m.extend_from_slice(&part);
            m.sort_unstable_by_key(|x| (x.0, x.1));
            if monotonic(&m) {
                clock = m;
                alias[c] = Some(g[0]);
            }
        }
    }
    if alias.iter().all(|a| a.is_none()) { return alias }
    let group: Vec<usize> = (0..n).map(|c| alias[c].unwrap_or(c)).collect();
    let mut merged: Vec<Vec<&[u8]>> = vec![Vec::new(); n];
    let mut next = vec![0usize; n];
    for &id in ids {
        for &c in &tcols[id] {
            merged[group[c]].push(cols[c][next[c]]);
            next[c] += 1;
        }
    }
    for c in 0..n { cols[c] = if group[c] == c { std::mem::take(&mut merged[c]) } else { Vec::new() } }
    alias
}

/// "a=g,a=g" from the header.
/// Header fields after the two counts: aliases ("a=g,..") and key columns ("Kc:k,.."), both optional.
pub(crate) fn header_extra<'a>(rest: &[&'a str]) -> (Option<&'a str>, Option<&'a str>) {
    let mut al = None;
    let mut ks = None;
    for f in rest {
        if let Some(k) = f.strip_prefix('K') { ks = Some(k) } else if !f.starts_with('L') { al = Some(*f) }
    }
    (al, ks)
}

/// Lead column: "L<col>" in the header, "L<col>r" when its values are coded as ranks.
pub(crate) fn header_lead(rest: &[&str]) -> Result<Option<usize>, String> {
    match rest.iter().find_map(|f| f.strip_prefix('L')) {
        Some(x) => Ok(Some(x.strip_suffix('r').unwrap_or(x).parse().map_err(|_| "bad lead")?)),
        None => Ok(None),
    }
}

pub(crate) fn header_lead_ranks(rest: &[&str]) -> bool { rest.iter().any(|f| f.starts_with('L') && f.ends_with('r')) }

/// Lead column: a string column that names the session of a line (client host, user, thread) is
/// coded before the template ids, one value per line (empty when the line has none), so that the id of
/// a line can be predicted from the last template of the same session. Chosen when an adaptive order-1
/// estimate of the ids with the session's last template as context is clearly below the one with the
/// previous line's template.
/// Adaptive order-1 cost in bits of a symbol sequence with escape to order 0 (a PPM-style estimate).
fn order1_cost(ctx: &[u64], sym: &[u64]) -> f64 {
    let mut c1: HashMap<(u64, u64), u32> = HashMap::new();
    let mut t1: HashMap<u64, (u32, u32)> = HashMap::new();
    let mut c0: HashMap<u64, u32> = HashMap::new();
    let (mut n0, mut bits) = (0u32, 0f64);
    for (&x, &id) in ctx.iter().zip(sym) {
        let (tn, td) = t1.get(&x).copied().unwrap_or((0, 0));
        let k = c1.get(&(x, id)).copied().unwrap_or(0);
        if k > 0 { bits -= (k as f64 / (tn + td) as f64).log2() } else {
            if tn > 0 { bits -= (td as f64 / (tn + td) as f64).log2() }
            let k0 = c0.get(&id).copied().unwrap_or(0);
            bits -= if k0 > 0 { ((k0 as f64 + 0.5) / (n0 as f64 + 0.5 * (c0.len() as f64 + 1.0))).log2() } else { (1.0 / (n0 as f64 + 1.0)).log2() - 12.0 };
        }
        *c1.entry((x, id)).or_default() += 1;
        let e = t1.entry(x).or_default();
        e.0 += 1;
        if k == 0 { e.1 += 1 }
        *c0.entry(id).or_default() += 1;
        n0 += 1;
    }
    bits
}

fn lead_column(ids: &[usize], tcols: &[Vec<usize>], alias: &[Option<usize>], coded: &[(Vec<u8>, Vals)], input: usize) -> Option<usize> {
    let n = coded.len();
    let mut merged = vec![false; n];
    for a in alias.iter().flatten() { merged[*a] = true }
    let once = |c: usize| tcols.iter().all(|t| t.iter().filter(|&&x| x == c).count() <= 1);
    let global_ctx: Vec<u64> = (0..ids.len()).map(|l| if l > 0 { ids[l - 1] as u64 + 1 } else { 0 }).collect();
    let id_sym: Vec<u64> = ids.iter().map(|&t| t as u64).collect();
    let global = order1_cost(&global_ctx, &id_sym);
    let mut best: Option<(f64, usize)> = None;
    for c in 0..n {
        if merged[c] || alias[c].is_some() || !coded[c].0.starts_with(b"S") || 2 * coded[c].1.len() < ids.len() || !once(c) { continue }
        // the session of every line: the value of c, or none
        let mut it = coded[c].1.iter();
        let mut sess: HashMap<&[u8], u64> = HashMap::new();
        let ses: Vec<u64> = ids.iter().map(|&t| if tcols[t].contains(&c) { let v = it.next().unwrap(); let k = sess.len() as u64 + 1; *sess.entry(v).or_insert(k) } else { 0 }).collect();
        if sess.len() < 64 { continue }
        let mut last: HashMap<u64, u64> = HashMap::new();
        let ctx: Vec<u64> = ses.iter().zip(ids).map(|(&s, &t)| { let x = last.get(&s).copied().unwrap_or(0); last.insert(s, t as u64 + 1); x }).collect();
        let ids_lead = order1_cost(&ctx, &id_sym);
        // the column itself: after the template (now) or after the previous line's value (as lead)
        let tid_ctx: Vec<u64> = ids.iter().map(|&t| t as u64).collect();
        let prev_ctx: Vec<u64> = (0..ses.len()).map(|l| if l > 0 { ses[l - 1] } else { u64::MAX }).collect();
        let col_now = order1_cost(&tid_ctx, &ses);
        let col_lead = order1_cost(&prev_ctx, &ses);
        let gain = (global - ids_lead) - (col_lead - col_now);
        // the net saving must be at least 1 byte per 2000 bytes of input
        if gain / 8.0 >= input as f64 / 2000.0 && best.is_none_or(|(g, _)| gain > g) { best = Some((gain, c)) }
    }
    best.map(|(_, c)| c)
}

pub(crate) fn parse_keys(f: Option<&str>) -> Result<Vec<(usize, usize)>, String> {
    let Some(f) = f else { return Ok(Vec::new()) };
    f.split(',')
        .map(|x| {
            let (a, g) = x.split_once(':').ok_or("bad key")?;
            Ok((a.parse().map_err(|_| "bad key")?, g.parse().map_err(|_| "bad key")?))
        })
        .collect()
}

/// Key column of the value shortcut: candidate A of a column is the last value of the same template
/// in that column; with a key column k it is the last value of the same template and the same value of
/// k in the line (`200 6245` after the same URL). k is an earlier coded column of the same lines, chosen
/// when it turns clearly more values into exact repeats of their candidate.
fn key_columns(ids: &[usize], tcols: &[Vec<usize>], alias: &[Option<usize>], coded: &[(Vec<u8>, Vals)]) -> Vec<Option<usize>> {
    let n = coded.len();
    let lead = |c: usize| alias[c].unwrap_or(c);
    let h = |v: &[u8]| v.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    // coded value of every slot of every line, in the order the decoder sees them
    let mut off = Vec::with_capacity(ids.len() + 1);
    let mut tot = 0;
    for &t in ids { off.push(tot); tot += tcols[t].len() }
    let mut sv = vec![0u64; tot];
    // (line, slot) of every value of a column; u32: a block is at most 4 GiB, so it has fewer than 2^32 lines
    let mut entries: Vec<Vec<(u32, u32)>> = vec![Vec::new(); n];
    for (l, &t) in ids.iter().enumerate() { for (s, &c) in tcols[t].iter().enumerate() { entries[lead(c)].push((l as u32, s as u32)) } }
    for c in 0..n { for (k, &(l, s)) in entries[c].iter().enumerate() { if let Some(v) = coded[c].1.get(k) { sv[off[l as usize] + s as usize] = h(v) } } }
    let mut out = vec![None; n];
    for c in 0..n {
        let e = &entries[c];
        if e.len() < 64 || alias[c].is_some() { continue }
        let mut base: HashMap<usize, u64> = HashMap::new();
        let mut last: HashMap<(usize, usize, u64), u64> = HashMap::new();
        let mut hits: HashMap<usize, usize> = HashMap::new();
        let mut b0 = 0;
        for &(l, s) in e {
            let (l, s) = (l as usize, s as usize);
            let t = ids[l];
            let v = sv[off[l] + s];
            if base.insert(t, v) == Some(v) { b0 += 1 }
            let mut seen = Vec::new();
            for (s2, &c2) in tcols[t].iter().enumerate() {
                let k = lead(c2);
                if k >= c || seen.contains(&k) { continue }
                seen.push(k);
                if last.insert((k, t, sv[off[l] + s2]), v) == Some(v) { *hits.entry(k).or_default() += 1 }
            }
        }
        if let Some((&k, &hk)) = hits.iter().max_by_key(|&(&k, &h)| (h, std::cmp::Reverse(k))) {
            if hk > b0 + (b0 / 16).max(16) { out[c] = Some(k) }
        }
    }
    out
}

pub(crate) fn parse_aliases(f: Option<&str>) -> Result<Vec<(usize, usize)>, String> {
    let Some(f) = f else { return Ok(Vec::new()) };
    f.split(',')
        .map(|x| {
            let (a, g) = x.split_once('=').ok_or("bad alias")?;
            Ok((a.parse().map_err(|_| "bad alias")?, g.parse().map_err(|_| "bad alias")?))
        })
        .collect()
}

/// Coded values of a column in one buffer: a block has millions of them, one allocation each would cost more
/// memory than the values themselves.
#[derive(Default)]
struct Vals { buf: Vec<u8>, ends: Vec<usize> }

impl Vals {
    fn with_capacity(n: usize) -> Self { Vals { buf: Vec::new(), ends: Vec::with_capacity(n) } }
    fn push(&mut self, v: &[u8]) { self.buf.extend_from_slice(v); self.ends.push(self.buf.len()) }
    fn push_num(&mut self, d: i64) { num_text_into(d, &mut self.buf); self.ends.push(self.buf.len()) }
    fn len(&self) -> usize { self.ends.len() }
    fn get(&self, k: usize) -> Option<&[u8]> {
        let e = *self.ends.get(k)?;
        Some(&self.buf[if k == 0 { 0 } else { self.ends[k - 1] }..e])
    }
    fn iter(&self) -> impl Iterator<Item = &[u8]> { (0..self.len()).map(|k| self.get(k).unwrap()) }
}

/// Column kind line and one coded value per entry.
fn code_column(col: &[&[u8]]) -> (Vec<u8>, Vals) {
    let mut vals = Vals::with_capacity(col.len());
    if let Some(xs) = col.iter().map(|v| as_int(v)).collect::<Option<Vec<i64>>>() {
        if arithmetic(&xs) {
            let mut prev = 0i64;
            for &x in &xs { vals.push_num(x.wrapping_sub(prev)); prev = x }
            return (b"I".to_vec(), vals);
        }
        // integers that are names (ports, sizes): as is, magnitude first
        for &x in &xs { vals.push_num(x) }
        return (b"N".to_vec(), vals);
    }
    if let Some(spec) = shape(col.iter().copied()).filter(|sp| arithmetic(&col.iter().map(|v| value(sp, v)).collect::<Vec<_>>())) {
        let mut prev = 0i64;
        for v in col { let x = value(&spec, v); vals.push_num(x - prev); prev = x }
        let mut kind = b"T ".to_vec();
        kind.extend_from_slice(&spec_bytes(&spec));
        return (kind, vals);
    }
    vals.buf.reserve_exact(col.iter().map(|v| v.len()).sum());
    for v in col { vals.push(v) }
    (s_kind(col), vals)
}

/// Byte classes for the alphabet of a string column.
const CLASSES: [&[u8]; 12] = [
    b"0123456789", b"abcdef", b"ghijklmnopqrstuvwxyz", b"ABCDEF", b"GHIJKLMNOPQRSTUVWXYZ",
    b".", b"-", b"_", b":", b",", b"/", b"+$#@*",
];
/// Columns shorter than this keep the plain kind: the declaration would cost more than it saves.
const S_DECLARE_MIN: usize = 8;

/// "S <class mask> <min length> <max length>": every value uses only bytes of those classes and has a
/// length in that range, so the model need not code bits that these facts fix. Plain "S" otherwise.
fn s_kind(col: &[&[u8]]) -> Vec<u8> {
    if col.len() < S_DECLARE_MIN { return b"S".to_vec() }
    let mut used = [false; 256];
    for v in col { for &b in *v { used[b as usize] = true } }
    let mut mask = 0u32;
    let mut covered = [false; 256];
    for (k, c) in CLASSES.iter().enumerate() {
        if c.iter().any(|&b| used[b as usize]) { mask |= 1 << k; for &b in *c { covered[b as usize] = true } }
    }
    if (0..256).any(|b| used[b] && !covered[b]) { return b"S".to_vec() }
    let lo = col.iter().map(|v| v.len()).min().unwrap_or(0);
    let hi = col.iter().map(|v| v.len()).max().unwrap_or(0);
    let r = if random_ids(col, lo, hi) { " r" } else if novel_random(col, lo, hi) { " q" } else { "" };
    format!("S {mask} {lo} {hi}{r}").into_bytes()
}

/// A random-id column whose values also occur in another column (a hash repeated as a parent, a uid as a
/// reference) keeps the context mixer: its match model codes those repeats.
fn shared_not_random(cols: &[Vec<&[u8]>], coded: &mut [(Vec<u8>, Vals)]) {
    for c in 0..coded.len() {
        if !coded[c].0.ends_with(b" r") && !coded[c].0.ends_with(b" q") { continue }
        let own: std::collections::HashSet<&[u8]> = cols[c].iter().copied().collect();
        let shared = cols.iter().enumerate().filter(|&(c2, _)| c2 != c).flat_map(|(_, v)| v.iter()).filter(|v| own.contains(*v)).count();
        if shared * 50 > cols[c].len() { let n = coded[c].0.len(); coded[c].0.truncate(n - 2) }
    }
}

/// Random ids: fixed length, nearly all distinct, high entropy per position (hashes, UUIDs, Zeek uids).
/// The model codes them with one counter per (column, position, partial byte), outside the context mixer.
fn random_ids(col: &[&[u8]], lo: usize, hi: usize) -> bool {
    if col.len() < 1000 || lo < 8 || hi > lo + 8 { return false }
    let distinct: std::collections::HashSet<&[u8]> = col.iter().copied().collect();
    if (distinct.len() as f64) < 0.98 * col.len() as f64 { return false }
    let n = col.len() as f64;
    let mut h = 0.0;
    for p in 0..lo {
        let mut cnt = [0u32; 256];
        for v in col { cnt[v[p] as usize] += 1 }
        h -= cnt.iter().filter(|&&c| c > 0).map(|&c| { let q = c as f64 / n; q * q.log2() }).sum::<f64>();
    }
    h / lo as f64 >= 3.0
}

/// Random ids with repeats (a Zeek uid per request, several requests per connection): the distinct values pass
/// the random-id test. The model codes a value through the random lane once its first NOVEL_K bytes are new to the column.
fn novel_random(col: &[&[u8]], lo: usize, hi: usize) -> bool {
    if col.len() < 1000 || lo < 8 || hi > lo + 8 { return false }
    let mut seen = std::collections::HashSet::new();
    let distinct: Vec<&[u8]> = col.iter().copied().filter(|v| seen.insert(*v)).collect();
    if distinct.len() * 2 < col.len() { return false }
    random_ids(&distinct, lo, hi)
}

/// The alphabet and length range of a declared string kind line.
pub(crate) fn parse_s_kind(k: &[u8]) -> Option<(impl Fn(u8) -> bool, usize, usize)> {
    let s = std::str::from_utf8(k.strip_prefix(b"S ")?).ok()?;
    let mut f = s.split(' ');
    let mask: u32 = f.next()?.parse().ok()?;
    let lo: usize = f.next()?.parse().ok()?;
    let hi: usize = f.next()?.parse().ok()?;
    if lo == 0 || lo > hi || mask >= 1 << CLASSES.len() { return None }
    let mut ok = [false; 256];
    for (k, c) in CLASSES.iter().enumerate() { if mask >> k & 1 != 0 { for &b in *c { ok[b as usize] = true } } }
    Some((move |b: u8| ok[b as usize], lo, hi))
}

/// A delta as text, magnitude first: "0", or one letter for sign and digit count ('a' + n for
/// positive, 'A' + n for negative) followed by the digits. The model then knows the order of
/// magnitude before it predicts the first digit.
fn num_text(d: i64) -> Vec<u8> {
    let mut out = Vec::new();
    num_text_into(d, &mut out);
    out
}

/// `num_text` appended to `out`.
fn num_text_into(d: i64, out: &mut Vec<u8>) {
    if d == 0 { out.push(b'0'); return }
    let mut m = d.unsigned_abs();
    let mut digits = [0u8; 20];
    let mut k = digits.len();
    while m > 0 { k -= 1; digits[k] = b'0' + (m % 10) as u8; m /= 10 }
    out.push(if d > 0 { b'a' } else { b'A' } + (digits.len() - k) as u8);
    out.extend_from_slice(&digits[k..]);
}

pub(crate) fn parse_num_text(b: &[u8]) -> Result<i64, String> {
    if b == b"0" { return Ok(0) }
    let (&c, digits) = b.split_first().ok_or("empty number")?;
    let (neg, n) = match c { b'a'..=b'z' => (false, c - b'a'), b'A'..=b'Z' => (true, c - b'A'), _ => return Err("bad number".into()) };
    if digits.len() != n as usize || digits.is_empty() || digits[0] == b'0' { return Err("bad number".into()) }
    let m: u64 = std::str::from_utf8(digits).map_err(|e| e.to_string())?.parse().map_err(|e: std::num::ParseIntError| e.to_string())?;
    Ok(if neg { (m as i64).wrapping_neg() } else { m as i64 })
}

/// Inverse of `code_column`.
fn decode_column<'a>(kind: &[u8], coded: impl Iterator<Item = Result<&'a [u8], String>>) -> Result<Vals, String> {
    use std::io::Write;
    let num = parse_num_text;
    let mut vals = Vals::default();
    let mut prev = 0i64;
    let int = |vals: &mut Vals, x: i64| { write!(vals.buf, "{x}").unwrap(); vals.ends.push(vals.buf.len()) };
    match kind {
        b"I" => for v in coded { prev = prev.wrapping_add(num(v?)?); int(&mut vals, prev) },
        k if k == b"S" || k.starts_with(b"S ") => for v in coded { vals.push(v?) },
        b"N" => for v in coded { int(&mut vals, num(v?)?) },
        k if k.starts_with(b"T ") => {
            let spec = parse_spec(&k[2..])?;
            for v in coded {
                prev = prev.checked_add(num(v?)?).ok_or("composite overflow")?;
                vals.push(&render(&spec, prev)?);
            }
        }
        _ => return Err("bad column kind".into()),
    }
    Ok(vals)
}

pub fn decode(p: &[u8]) -> Result<Vec<u8>, String> { decode_dict(p, &[]) }

/// From a payload prefix that reaches the end of the template ids: the block's templates and lines per template.
pub fn template_counts(p: &[u8], dict: &[Vec<u8>]) -> Result<(Vec<Vec<u8>>, Vec<u64>), String> {
    let mut it = p.split(|&b| b == b'\n').skip(1);
    let counts = line_counts(p)?;
    let templates = (0..counts.len()).map(|_| resolve(it.next().ok_or("payload prefix ends early")?, dict).map(|t| t.to_vec())).collect::<Result<_, _>>()?;
    Ok((templates, counts))
}

/// Lines per template of a payload prefix (up to the template ids), in template order; templates are not resolved.
pub fn line_counts(p: &[u8]) -> Result<Vec<u64>, String> {
    let mut it = p.split(|&b| b == b'\n');
    let mut next = || it.next().ok_or_else(|| "payload prefix ends early".to_string());
    let hdr = String::from_utf8_lossy(next()?).into_owned();
    let mut h = hdr.split(' ').map(|x| x.parse::<usize>().map_err(|e| e.to_string()));
    let (nlines, ntpl) = (h.next().ok_or("bad header")??, h.next().ok_or("bad header")??);
    let rest: Vec<&str> = hdr.split(' ').skip(2).collect();
    for _ in 0..ntpl { next()?; }
    if header_lead(&rest)?.is_some() { for _ in 0..=nlines { next()?; } }
    let mut counts = vec![0u64; ntpl];
    for _ in 0..nlines {
        let id = usize::try_from(parse_num_text(next()?)?).map_err(|_| "template id out of range")?;
        *counts.get_mut(id).ok_or("template id out of range")? += 1;
    }
    Ok(counts)
}

/// The static text of a template: the parts between slots and references.
pub fn static_parts(t: &[u8]) -> Vec<&[u8]> {
    let (mut out, mut s, mut i) = (Vec::new(), 0, 0);
    while i < t.len() {
        let skip = match t[i] { PH => 1, REF => 2, DER => 3, _ => { i += 1; continue } };
        out.push(&t[s..i]);
        i += skip;
        s = i.min(t.len());
    }
    out.push(&t[s.min(t.len())..]);
    out
}

pub fn decode_dict(p: &[u8], dict: &[Vec<u8>]) -> Result<Vec<u8>, String> { decode_sized(p, dict, p.len() * 2) }

/// `decode_dict` into a buffer of `size` bytes, the length of the block when it is known.
pub(crate) fn decode_sized(p: &[u8], dict: &[Vec<u8>], size: usize) -> Result<Vec<u8>, String> {
    let mut it = p.split(|&b| b == b'\n');
    let mut next = || it.next().ok_or_else(|| "payload ends early".to_string());
    let hdr = String::from_utf8_lossy(next()?).into_owned();
    let mut h = hdr.split(' ').map(|x| x.parse::<usize>().map_err(|e| e.to_string()));
    let (nlines, ntpl) = (h.next().ok_or("bad header")??, h.next().ok_or("bad header")??);
    let rest: Vec<&str> = hdr.split(' ').skip(2).collect();
    let aliases = parse_aliases(header_extra(&rest).0)?;
    parse_keys(header_extra(&rest).1)?;
    let mut templates = Vec::with_capacity(ntpl);
    for _ in 0..ntpl { templates.push(resolve(next()?, dict)?.to_vec()) }
    // column numbering is a pure function of the templates, in order of first appearance
    let mut cindex: HashMap<Key, usize> = HashMap::new();
    let tcols: Vec<Vec<usize>> = templates
        .iter()
        .map(|t| col_keys(t).into_iter().map(|k| { let n = cindex.len(); *cindex.entry(k).or_insert(n) }).collect())
        .collect();
    let lead = header_lead(&rest)?;
    let mut lead_vals = Vals::default();
    let mut lead_kind = Vec::new();
    if let Some(c) = lead {
        if c >= cindex.len() { return Err("bad lead".into()) }
        lead_kind = next()?.to_vec();
        for _ in 0..nlines { let v = next()?; if !v.is_empty() { lead_vals.push(v) } }
    }
    let mut ids = Vec::with_capacity(nlines);
    for _ in 0..nlines {
        let id = usize::try_from(parse_num_text(next()?)?).map_err(|_| "template id out of range")?;
        if id >= ntpl { return Err("template id out of range".into()) }
        ids.push(id);
    }
    let mut counts = vec![0usize; cindex.len()];
    for &id in &ids { for &c in &tcols[id] { counts[c] += 1 } }
    let mut group: Vec<usize> = (0..counts.len()).collect();
    for &(a, g) in &aliases {
        if a >= counts.len() || g >= a { return Err("bad alias".into()) }
        group[a] = g;
    }
    let mut total = vec![0usize; counts.len()];
    for c in 0..counts.len() { total[group[c]] += counts[c] }
    // decoded values of every column group with the position of the next one to use
    let mut decoded: Vec<(Vals, usize)> = (0..counts.len()).map(|_| (Vals::default(), 0)).collect();
    for c in 0..counts.len() {
        if group[c] != c { continue }
        if lead == Some(c) {
            if total[c] != lead_vals.len() { return Err("bad lead".into()) }
            decoded[c].0 = decode_column(&lead_kind, lead_vals.iter().map(Ok))?;
            continue;
        }
        let kind = next()?.to_vec();
        decoded[c].0 = decode_column(&kind, (0..total[c]).map(|_| next()))?;
    }
    for c in 0..counts.len() { if group[c] == c && decoded[c].0.len() != total[c] { return Err("column ends early".into()) } }
    drop(lead_vals);
    // values of merged columns are in line order in the first column of the group, the order the lines use them in
    let mut out = Vec::with_capacity(size);
    for (k, &id) in ids.iter().enumerate() {
        if k > 0 { out.push(b'\n') }
        let mut slot = tcols[id].iter();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        let t = &templates[id];
        let mut i = 0;
        while i < t.len() {
            match t[i] {
                PH => {
                    let c = *slot.next().ok_or("slot mismatch")?;
                    let s = out.len();
                    let (vals, k) = &mut decoded[group[c]];
                    out.extend_from_slice(vals.get(*k).ok_or("column ends early")?);
                    *k += 1;
                    spans.push((s, out.len()));
                }
                REF => {
                    i += 1;
                    let r = *t.get(i).ok_or("bad reference")? as usize;
                    let &(s, e) = spans.get(r.wrapping_sub(0x30)).ok_or("bad reference")?;
                    out.extend_from_within(s..e);
                }
                DER => {
                    let (r, f) = (*t.get(i + 1).ok_or("bad derived slot")? as usize, *t.get(i + 2).ok_or("bad derived slot")?);
                    i += 2;
                    let &(s, e) = spans.get(r.wrapping_sub(0x30)).ok_or("bad derived slot")?;
                    if !(0x30..0x30 + NFUNC).contains(&f) { return Err("bad derived slot".into()) }
                    let v = derive(&out[s..e], f - 0x30).ok_or("bad derived slot")?;
                    out.extend_from_slice(&v);
                }
                b => out.push(b),
            }
            i += 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No variables: every line is its own template.
    struct Whole;
    impl Parser for Whole {
        fn parse<'a>(&self, lines: &[&'a [u8]]) -> Vec<(Vec<u8>, Vec<&'a [u8]>)> { lines.iter().map(|l| (l.to_vec(), Vec::new())).collect() }
    }

    /// Every second space-separated field is a variable.
    struct Odd;
    impl Parser for Odd {
        fn parse<'a>(&self, lines: &[&'a [u8]]) -> Vec<(Vec<u8>, Vec<&'a [u8]>)> {
            lines.iter().map(|l| {
                let (mut t, mut v) = (Vec::new(), Vec::new());
                for (k, f) in l.split(|&b| b == b' ').enumerate() {
                    if k > 0 { t.push(b' ') }
                    if k % 2 == 1 { t.push(PH); v.push(f) } else { t.extend_from_slice(f) }
                }
                (t, v)
            }).collect()
        }
    }

    #[test]
    fn any_parser_roundtrips() {
        for d in [&b""[..], b"\n", b"a", b"x 1 y 2\nx 3 y 4\nx 5\n", b"a b c d e\n\n f g", b"t 17:41:41,536 u\nt 17:41:42,001 u\n"] {
            for p in [&Whole as &dyn Parser, &Odd] {
                let e = encode(d, p).expect("transformable");
                assert_eq!(decode(&e).unwrap(), d, "input {:?}", String::from_utf8_lossy(d));
            }
        }
        assert!(encode(b"a\x11b", &Whole).is_none());
    }

    #[test]
    fn derived_values() {
        // base 1024, step 1, truncated, 3 significant digits = function 18
        assert_eq!(derive(b"1228", 18).unwrap(), b"1.19");
        assert_eq!(derive(b"34151", 18).unwrap(), b"33.3");
        assert_eq!(derive(b"2820740", 24).unwrap(), b"2.68");
        assert_eq!(derive(b"1500", 3).unwrap(), b"1.50");
        assert!(derive(b"-5", 0).is_none());
    }

    #[test]
    fn composite_spec() {
        let s = shape([&b"17:41:41,536"[..], b"17:42:00,001"].into_iter()).unwrap();
        assert_eq!(spec_bytes(&s), b"17:SS:SS,DDD");
        assert_eq!(spec_bytes(&parse_spec(&spec_bytes(&s)).unwrap()), spec_bytes(&s));
        assert_eq!(value(&s, b"17:42:00,001") - value(&s, b"17:41:41,536"), 18465);
        assert!(shape([&b"1.2"[..], b"1.2.3"].into_iter()).is_none());
        assert!(shape([&b"1a"[..]].into_iter()).is_none());
    }

    #[test]
    fn ints_are_canonical_only() {
        assert_eq!(as_int(b"0"), Some(0));
        assert_eq!(as_int(b"-12"), Some(-12));
        for s in [&b"-0"[..], b"007", b"", b"-", b"1234567890123456789", b"1a"] { assert_eq!(as_int(s), None) }
    }
}
