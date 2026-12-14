//! Record context for the model: an incremental parser of the template payload (tmpl.rs), fed every
//! coded byte, that knows for each column value which log line it belongs to, that line's template
//! and the coded values of its earlier slots. Encoder and decoder see the same bytes in the same
//! order, so the contexts are identical on both sides. Malformed input only switches the parser off.

use std::collections::HashMap;

#[inline]
fn hash(a: u32, b: u32) -> u32 {
    let h = (a ^ b.wrapping_mul(0x9E37_79B1)).wrapping_mul(0x85EB_CA6B);
    h ^ (h >> 15)
}

fn hash_bytes(b: &[u8]) -> u32 { b.iter().fold(0x1234_5678, |h, &c| hash(h, c as u32)) | 1 }

/// Hash of the first two words and of the last word of a template (letters only).
fn words(t: &[u8]) -> (u32, u32) {
    let ws: Vec<&[u8]> = t.split(|b| !b.is_ascii_alphabetic()).filter(|w| w.len() > 1).collect();
    let h = |w: &[&[u8]]| w.iter().fold(0x77u32, |a, w| hash(a, hash_bytes(w)));
    (h(&ws[..ws.len().min(2)]), h(&ws[ws.len().saturating_sub(1)..]))
}

#[derive(PartialEq, Clone)]
enum Phase { Header, Templates, LeadKind, LeadValues, Ids, Kind, Values, Off }

#[derive(Clone)]
pub struct Schema {
    phase: Phase,
    line: Vec<u8>,
    nlines: usize,
    ntpl: usize,
    cindex: HashMap<crate::tmpl::Key, usize>,
    tcols: Vec<Vec<usize>>,
    /// per template: hash of its first two words and of its last word
    twords: Vec<(u32, u32)>,
    ids: Vec<u32>,
    line_off: Vec<u32>,
    /// hash of the coded value of every slot of every line, 0 while unknown
    slot_vals: Vec<u32>,
    /// column -> (line, slot) of each of its values, in order
    entries: Vec<Vec<(u32, u16)>>,
    col: usize,
    group: Vec<usize>,
    aliases: Vec<(usize, usize)>,
    /// (column, key column) of the value shortcut, and per column its key column
    keys: Vec<(usize, usize)>,
    akey: Vec<Option<usize>>,
    /// candidate A's template key for the value being coded: the template, or (template, key value)
    a_tid: u32,
    /// lead column: its value hash per line (0 = none), and per session the last template + 1
    lead: Option<usize>,
    lead_vals: Vec<u32>,
    sess_last: HashMap<u32, u32>,
    /// lead candidates: the previous line's value, and the value that followed it last time
    lead_prev: Vec<u8>,
    lead_succ: HashMap<u32, Vec<u8>>,
    k: usize,
    /// contexts for the line being coded: (column, template) and (column, previous slot's value)
    pub ctx_tpl: u32,
    pub ctx_prev: u32,
    /// (column, coded value of the next slot of the same line if already known)
    pub ctx_next: u32,
    /// (column, template, template of the previous log line)
    pub ctx_pair: u32,
    /// where in the payload: 0 header and templates, 1 id lines, 2 + column for column sections
    pub sel: u32,
    /// value shortcut, candidate A: per (column, template) the last value and the hit histories of A and B
    last_a: HashMap<(u32, u32), (Vec<u8>, u32, u32)>,
    /// candidate B: per (column, value of the previous slot of the line) the last value
    last_b: HashMap<(u32, u32), Vec<u8>>,
    /// candidates for the value about to be coded, in the order they are offered; `ci` = next to offer
    cands: Vec<Cand>,
    ci: usize,
    /// per candidate: the bytes of the value so far agree with it
    agree: [bool; 2],
    prev: u32,
    ftab: Vec<u32>,
    /// grammar of numeric columns (I, N, T): "0" or a magnitude letter and that many digits, then a newline
    numeric: bool,
    num_left: i32,
    /// forced-bit tables: numbers (first byte, first digit, any digit), newline only; current string column
    t_first: Forced,
    t_digit1: Forced,
    t_digit: Forced,
    t_nl: Forced,
    s_lo: Forced,
    s_mid: Forced,
    s_len: Option<(usize, usize)>,
    /// the current string column holds random ids
    random: bool,
    /// a candidate was offered for the current value (one offer per value)
    offered: bool,
    /// lead values as ranks: recency list of distinct lead values, the rank stage of the current value
    mtf: Vec<Vec<u8>>,
    rank_lead: bool,
    rank_on: bool,
    rank_done: bool,
    rstep: u32,
    rnode: u32,
    rlow: u32,
    rleft: u32,
    rprev: u32,
    rtrue: Option<usize>,
    rcur: usize,
    rtab: Vec<u32>,
    /// the current column holds random ids with repeats; first NOVEL_K bytes of its values seen so far; the
    /// current value's prefix is new
    novel: bool,
    prefixes: std::collections::HashSet<(u32, u64)>,
    is_new: bool,
    /// run shortcut: line length at which a run offer missed (no second offer there); offer in progress
    run_miss: usize,
    run_on: bool,
    /// Template dictionary: template lines may be references into it (tmpl::DICT)
    pub dict: std::sync::Arc<Vec<Vec<u8>>>,
    /// the template id section has been read (the decoder may stop here for template-only queries)
    pub ids_done: bool,
}

const NOVEL_K: usize = 4;

/// A value that ends in RUN equal bytes is offered RUN more of them as one decision
const RUN: usize = 16;

/// Longest recency list of lead values (ranks fit a 4-bit bucket)
const RANK_MAX: usize = 1 << 15;
#[inline]
fn bit_len(r: usize) -> u32 { usize::BITS - r.leading_zeros() }

/// For a partial byte c0 (leading 1, then the bits so far): 0 = both next bits possible, 1 = only 0, 2 = only 1.
type Forced = [u8; 256];

fn forced_table(allowed: impl Fn(u8) -> bool) -> Forced {
    let mut reach = [false; 512];
    for b in 0..=255u8 {
        if allowed(b) {
            let mut n = b as usize | 256;
            while n > 0 { reach[n] = true; n >>= 1 }
        }
    }
    let mut t = [0u8; 256];
    for n in 1..256 { t[n] = match (reach[2 * n], reach[2 * n + 1]) { (true, false) => 1, (false, true) => 2, _ => 0 } }
    t
}

/// A whole-value candidate (with its newline), the slot of its hit model and P(hit) in 16 bits.
#[derive(Clone)]
struct Cand { val: Vec<u8>, fidx: usize, p: u32 }

/// The shortcut is offered only when P(hit) is at least this (16 bits).
const HIT_MIN: u32 = 58982;

const FBITS: u32 = 16;
/// Short values (deltas such as "0") stay with the full model: skipping them saves little time and
/// starves the model of the statistics it needs for the values that are not repeats.
const HIT_MIN_LEN: usize = 4;

impl Schema {
    pub fn new(active: bool) -> Self {
        Schema {
            phase: if active { Phase::Header } else { Phase::Off },
            line: Vec::new(),
            nlines: 0,
            ntpl: 0,
            cindex: HashMap::new(),
            tcols: Vec::new(),
            twords: Vec::new(),
            ids: Vec::new(),
            line_off: Vec::new(),
            slot_vals: Vec::new(),
            entries: Vec::new(),
            col: 0,
            group: Vec::new(),
            aliases: Vec::new(),
            keys: Vec::new(),
            akey: Vec::new(),
            a_tid: 0,
            lead: None,
            lead_vals: Vec::new(),
            sess_last: HashMap::new(),
            lead_prev: Vec::new(),
            lead_succ: HashMap::new(),
            k: 0,
            ctx_tpl: 0,
            ctx_prev: 0,
            ctx_next: 0,
            ctx_pair: 0,
            sel: 0,
            last_a: HashMap::new(),
            last_b: HashMap::new(),
            cands: Vec::new(),
            ci: 0,
            agree: [false; 2],
            prev: 0,
            ftab: vec![1 << 31; 1 << FBITS],
            numeric: false,
            num_left: 0,
            t_first: forced_table(|b| b == b'0' || (b'b'..=b't').contains(&b) || (b'B'..=b'T').contains(&b)),
            t_digit1: forced_table(|b| (b'1'..=b'9').contains(&b)),
            t_digit: forced_table(|b| b.is_ascii_digit()),
            t_nl: forced_table(|b| b == b'\n'),
            s_lo: [0; 256],
            s_mid: [0; 256],
            s_len: None,
            random: false,
            offered: false,
            mtf: Vec::new(),
            rank_lead: false,
            rank_on: false,
            rank_done: false,
            rstep: 0,
            rnode: 1,
            rlow: 0,
            rleft: 0,
            rprev: 16,
            rtrue: None,
            rcur: 0,
            rtab: vec![1 << 31; 1024],
            novel: false,
            prefixes: Default::default(),
            is_new: false,
            run_miss: usize::MAX,
            run_on: false,
            dict: Default::default(),
            ids_done: false,
        }
    }

    #[inline]
    pub fn feed(&mut self, c: u8) {
        if self.phase == Phase::Off { return }
        let pos = self.line.len();
        for k in 0..self.cands.len().min(2) { self.agree[k] &= self.cands[k].val.get(pos) == Some(&c) }
        if self.in_number() {
            self.num_left = if !self.line.is_empty() {
                self.num_left - 1
            } else {
                match c { b'a'..=b'z' => (c - b'a') as i32, b'A'..=b'Z' => (c - b'A') as i32, _ => 0 }
            };
        }
        if c != b'\n' {
            self.line.push(c);
            if self.novel && self.line.len() == NOVEL_K && self.phase == Phase::Values {
                let key = (self.col as u32, self.line.iter().fold(0u64, |h, &b| h << 8 | b as u64));
                self.is_new = self.prefixes.insert(key);
            }
            return;
        }
        let line = std::mem::take(&mut self.line);
        if self.end_line(&line).is_none() { self.phase = Phase::Off }
        self.line = line;
        self.line.clear();
        self.set_contexts();
    }

    fn end_line(&mut self, line: &[u8]) -> Option<()> {
        match self.phase {
            Phase::Header => {
                let s = std::str::from_utf8(line).ok()?;
                let mut f = s.split(' ');
                self.nlines = f.next()?.parse().ok()?;
                self.ntpl = f.next()?.parse().ok()?;
                let rest: Vec<&str> = f.collect();
                let (al, ks) = crate::tmpl::header_extra(&rest);
                self.aliases = crate::tmpl::parse_aliases(al).ok()?;
                self.keys = crate::tmpl::parse_keys(ks).ok()?;
                self.lead = crate::tmpl::header_lead(&rest).ok()?;
                self.rank_lead = crate::tmpl::header_lead_ranks(&rest);
                self.phase = Phase::Templates;
                if self.ntpl == 0 { self.start_ids() }
            }
            Phase::Templates => {
                let dict = self.dict.clone();
                let line = crate::tmpl::resolve(line, &dict).ok()?;
                let cs = crate::tmpl::col_keys(line)
                    .into_iter()
                    .map(|k| { let n = self.cindex.len(); *self.cindex.entry(k).or_insert(n) })
                    .collect();
                self.tcols.push(cs);
                self.twords.push(words(line));
                if self.tcols.len() == self.ntpl { self.start_ids() }
            }
            Phase::LeadKind => {
                self.numeric = false;
                self.s_len = None;
                self.phase = Phase::LeadValues;
                if self.nlines == 0 { self.phase = Phase::Ids; self.start_columns_if_done() }
            }
            Phase::LeadValues => {
                self.update_hits(line);
                // recency list: rank of this value, then move it to the front
                match self.mtf.iter().position(|v| v.as_slice() == line) {
                    Some(r) => { self.rprev = bit_len(r); let v = self.mtf.remove(r); self.mtf.insert(0, v) }
                    None => { self.rprev = 16; self.mtf.insert(0, line.to_vec()); self.mtf.truncate(RANK_MAX) }
                }
                let ph = self.lead_vals.last().copied().unwrap_or(0);
                self.lead_succ.insert(ph, line.to_vec());
                self.lead_prev.clear();
                self.lead_prev.extend_from_slice(line);
                self.lead_vals.push(if line.is_empty() { 0 } else { hash_bytes(line) });
                if self.lead_vals.len() == self.nlines { self.phase = Phase::Ids }
            }
            Phase::Ids => {
                let tid = usize::try_from(crate::tmpl::parse_num_text(line).ok()?).ok()?;
                let slots = self.tcols.get(tid)?;
                let off = self.slot_vals.len();
                self.line_off.push(off as u32);
                self.slot_vals.resize(off + slots.len(), 0);
                if let Some(c) = self.lead {
                    let l = self.ids.len();
                    let v = *self.lead_vals.get(l)?;
                    if let Some(s) = slots.iter().position(|&x| x == c) { self.slot_vals[off + s] = v }
                    self.sess_last.insert(v, tid as u32 + 1);
                }
                self.ids.push(tid as u32);
                if self.ids.len() == self.nlines { self.start_columns() }
            }
            Phase::Kind => {
                self.numeric = matches!(line.first(), Some(b'I' | b'N' | b'T'));
                self.s_len = None;
                if let Some((alpha, lo, hi)) = crate::tmpl::parse_s_kind(line) {
                    self.s_lo = forced_table(&alpha);
                    self.s_mid = forced_table(|b| b == b'\n' || alpha(b));
                    self.s_len = Some((lo, hi));
                }
                self.random = self.s_len.is_some() && line.ends_with(b" r");
                self.novel = self.s_len.is_some() && line.ends_with(b" q");
                self.k = 0;
                self.phase = Phase::Values;
                self.skip_empty();
            }
            Phase::Values => {
                let (l, s) = self.entries[self.col][self.k];
                let i = self.line_off[l as usize] as usize + s as usize;
                self.slot_vals[i] = hash_bytes(line);
                let col = self.col as u32;
                let key = (col, self.a_tid);
                let hits = self.update_hits(line);
                let push = |h: &mut u32, hit: bool| { let nh = (*h << 1) | hit as u32; *h = if nh >= 128 { (nh & 63) | 64 } else { nh } };
                let e = self.last_a.entry(key).or_insert_with(|| (Vec::new(), 1, 1));
                // cands[0] is A whenever A exists; B is cands[1], or cands[0] when there is no A
                let (ha, hb) = if e.0.is_empty() { (None, hits[0]) } else { (hits[0], hits[1]) };
                if let Some(h) = ha { push(&mut e.1, h) }
                if let Some(h) = hb { push(&mut e.2, h) }
                e.0.clear();
                e.0.extend_from_slice(line);
                if self.prev != 0 { self.last_b.insert((col, self.prev), line.to_vec()); }
                self.k += 1;
                self.skip_empty();
            }
            Phase::Off => {}
        }
        Some(())
    }

    /// Adaptive P(hit) of every candidate offered for this value; the hit outcomes.
    fn update_hits(&mut self, line: &[u8]) -> [Option<bool>; 2] {
        let mut hits = [None; 2];
        for (k, c) in self.cands.iter().enumerate().take(2) {
            let hit = c.val[..c.val.len() - 1] == *line;
            // adaptive P(hit) in 22 bits, count in the low 10 bits (rate 1/(n + 1.5), n <= 60)
            let e = &mut self.ftab[c.fidx];
            let (p, n) = ((*e >> 10) as i64, *e & 1023);
            let p = p + (((if hit { (1 << 22) - 1 } else { 0 }) - p) * 2) / (2 * n as i64 + 3);
            *e = ((p as u32) << 10) | (n + 1).min(60);
            hits[k] = Some(hit);
        }
        hits
    }

    fn start_ids(&mut self) {
        if self.lead.is_some() { self.phase = Phase::LeadKind; return }
        self.phase = Phase::Ids;
        self.start_columns_if_done();
    }

    fn start_columns_if_done(&mut self) { if self.nlines == 0 { self.start_columns() } }

    fn start_columns(&mut self) {
        self.ids_done = true;
        let n = self.cindex.len();
        self.group = (0..n).collect();
        for &(a, g) in &self.aliases { if a < n && g < a { self.group[a] = g } }
        self.akey = vec![None; n];
        for &(c, k) in &self.keys { if c < n && k < c { self.akey[c] = Some(k) } }
        self.entries = vec![Vec::new(); n];
        for (l, &t) in self.ids.iter().enumerate() {
            for (s, &c) in self.tcols[t as usize].iter().enumerate() { self.entries[self.group[c]].push((l as u32, s as u16)) }
        }
        if let Some(c) = self.lead { if c < n { self.entries[c].clear() } else { self.phase = Phase::Off; return } }
        self.col = 0;
        self.k = 0;
        self.phase = if n == 0 { Phase::Off } else { Phase::Kind };
        if self.lead == Some(0) { self.skip_empty() }
    }

    /// After a kind line or a value: move to the next column when this one has no values left.
    fn skip_empty(&mut self) {
        if self.k < self.entries[self.col].len() { return }
        self.col += 1;
        while self.col < self.entries.len() && (self.group[self.col] != self.col || self.lead == Some(self.col)) { self.col += 1 }
        self.k = 0;
        self.phase = if self.col < self.entries.len() { Phase::Kind } else { Phase::Off };
    }

    fn set_contexts(&mut self) {
        self.sel = match self.phase {
            Phase::Header | Phase::Templates | Phase::Off => 0,
            Phase::Ids => 1,
            Phase::Kind | Phase::Values => 2 + self.col as u32,
            Phase::LeadKind | Phase::LeadValues => 2 + self.lead.unwrap_or(0) as u32,
        };
        self.cands.clear();
        self.ci = 0;
        self.offered = false;
        self.is_new = false;
        self.run_miss = usize::MAX;
        self.run_on = false;
        self.rank_on = false;
        self.rank_done = false;
        if self.phase == Phase::Ids {
            // the id about to be coded: the previous ids, and words of the previous template's text,
            // which generalise across templates that share them
            let n = self.ids.len();
            let p1 = if n > 0 { self.ids[n - 1] + 1 } else { 0 };
            let p2 = if n > 1 { self.ids[n - 2] + 1 } else { 0 };
            let (w1, w2) = if n > 0 { self.twords[self.ids[n - 1] as usize] } else { (0, 0) };
            self.ctx_tpl = hash(p1, 11);
            self.ctx_prev = hash(hash(p1, p2), 12);
            self.ctx_next = hash(w1, 13);
            self.ctx_pair = hash(w2, 14);
            if self.lead.is_some() {
                // the last template of this line's session
                let v = self.lead_vals.get(n).copied().unwrap_or(0);
                let s1 = self.sess_last.get(&v).copied().unwrap_or(0);
                self.ctx_next = hash(hash(s1, p1), 15);
                self.ctx_pair = hash(s1, 16);
            }
            return;
        }
        if self.phase == Phase::LeadValues {
            let col = self.lead.unwrap_or(0) as u32;
            let prev = self.lead_vals.last().copied().unwrap_or(0);
            self.ctx_tpl = hash(col, 21);
            self.ctx_prev = hash(hash(col, prev), 22);
            self.ctx_next = 0;
            self.ctx_pair = 0;
            let mut cs = Vec::new();
            if !self.lead_prev.is_empty() { cs.push((self.lead_prev.clone(), 1u32)) }
            if let Some(v) = self.lead_succ.get(&prev) { if *v != self.lead_prev { cs.push((v.clone(), 2)) } }
            for (mut val, k) in cs {
                let fidx = (hash(hash(col, 0x7fff_fff1), k) >> (32 - FBITS)) as usize;
                val.push(b'\n');
                self.cands.push(Cand { val, fidx, p: (self.ftab[fidx] >> 16).clamp(1, 65535) });
            }
            self.agree = [true; 2];
            return;
        }
        if self.phase != Phase::Values {
            self.ctx_tpl = 0;
            self.ctx_prev = 0;
            self.ctx_next = 0;
            self.ctx_pair = 0;
            return;
        }
        let (l, s) = self.entries[self.col][self.k];
        let off = self.line_off[l as usize] as usize;
        let tid = self.ids[l as usize];
        let col = self.col as u32;
        self.ctx_tpl = hash(hash(col, tid), 1);
        // the event before this one in the log: a gap or a value often depends on the pair
        let ptid = if l > 0 { self.ids[l as usize - 1] + 1 } else { 0 };
        self.ctx_pair = hash(hash(hash(col, tid), ptid), 4);
        let prev = if s > 0 { self.slot_vals[off + s as usize - 1] } else { 0 };
        self.ctx_prev = hash(hash(col, prev), 2);
        let n = self.tcols[tid as usize].len();
        let next = if (s as usize) + 1 < n { self.slot_vals[off + s as usize + 1] } else { 0 };
        self.ctx_next = hash(hash(col, next), 3);
        self.prev = prev;
        self.a_tid = tid;
        if let Some(kc) = self.akey[self.col] {
            let slots = &self.tcols[tid as usize];
            if let Some(s2) = (0..slots.len()).find(|&s2| self.group[slots[s2]] == kc) {
                self.a_tid = hash(hash(tid, self.slot_vals[off + s2]), 71) | 1 << 31;
            }
        }
        let a = self.last_a.get(&(col, self.a_tid));
        let b = if prev != 0 { self.last_b.get(&(col, prev)) } else { None };
        let rel = match (a, b) { (_, None) => 0, (Some(a), Some(b)) if a.0 == *b => 1, _ => 2 };
        let mut add = |v: &[u8], ctx: u32| {
            let fidx = (hash(hash(col, tid), ctx) >> (32 - FBITS)) as usize;
            let mut val = v.to_vec();
            val.push(b'\n');
            self.cands.push(Cand { val, fidx, p: (self.ftab[fidx] >> 16).clamp(1, 65535) });
        };
        if let Some(a) = a { add(&a.0, a.1 | rel << 8) }
        if let (Some(v), true) = (b, rel != 1) { add(v, a.map_or(1, |a| a.2) | 3 << 8) }
        self.agree = [true; 2];
    }

    /// At the first byte of a column value: P(hit) of the next candidate worth offering.
    pub fn offer(&mut self) -> Option<u32> {
        let n = self.line.len();
        if n >= RUN && n != self.run_miss && !self.numeric && matches!(self.phase, Phase::Values | Phase::LeadValues) {
            let c = self.line[n - 1];
            if self.line[n - RUN..].iter().all(|&b| b == c) {
                self.run_on = true;
                let fidx = (hash(0x0092_0092, self.col as u32) >> (32 - FBITS)) as usize;
                return Some((self.ftab[fidx] >> 16).clamp(1, 65535));
            }
        }
        if !matches!(self.phase, Phase::Values | Phase::LeadValues) || !self.line.is_empty() { return None }
        if !self.offered && !self.rank_on {
            while let Some(c) = self.cands.get(self.ci) {
                if c.val.len() >= HIT_MIN_LEN && c.p >= HIT_MIN { self.offered = true; return Some(c.p) }
                self.ci += 1;
            }
            self.offered = true;
        }
        if self.phase != Phase::LeadValues || !self.rank_lead || self.rank_done || self.mtf.is_empty() { return None }
        if !self.rank_on { self.rank_on = true; self.rstep = 0; self.rnode = 1; self.rtrue = None }
        // contexts: the previous value's rank bucket; the bucket tree node; the low bit position
        self.rcur = match self.rstep {
            0 => self.rprev as usize,
            1..=4 => 32 + (self.rprev as usize) * 16 + self.rnode as usize,
            _ => 320 + ((self.rnode - 16) as usize) * 16 + self.rleft.min(15) as usize,
        };
        Some((self.rtab[self.rcur] >> 16).clamp(1, 65535))
    }

    /// Encoder: the bit of the current offer for a value that starts at `rest`.
    pub fn offer_bit(&mut self, rest: &[u8]) -> bool {
        if self.run_on {
            let c = self.line[self.line.len() - 1];
            return rest.len() >= RUN && rest[..RUN].iter().all(|&b| b == c);
        }
        if !self.rank_on { return rest.starts_with(self.cand()) }
        if self.rstep == 0 {
            let end = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
            self.rtrue = self.mtf.iter().position(|v| v.as_slice() == &rest[..end]);
            return self.rtrue.is_some();
        }
        let r = self.rtrue.unwrap_or(0);
        if self.rstep <= 4 { (bit_len(r) >> (4 - self.rstep)) & 1 != 0 } else { (r >> (self.rleft - 1)) & 1 != 0 }
    }

    /// The next bit when the payload grammar leaves one choice: in a number the magnitude letter,
    /// digits and the newline after exactly that many digits; in a string column the alphabet and length
    /// range its kind line declares.
    #[inline]
    fn in_number(&self) -> bool { self.phase == Phase::Ids || (self.numeric && self.phase == Phase::Values) }

    /// Inside a value of a random-id column: (column, position in the value).
    #[inline]
    pub fn rand_pos(&self) -> Option<(usize, usize)> {
        ((self.random || (self.novel && self.is_new && self.line.len() >= NOVEL_K)) && self.phase == Phase::Values)
            .then_some((self.col, self.line.len()))
    }

    #[inline]
    pub fn forced(&self, c0: u32) -> Option<u32> {
        if self.phase != Phase::Values && self.phase != Phase::Ids { return None }
        let pos = self.line.len();
        let t = if self.in_number() {
            if pos == 0 { &self.t_first } else if self.num_left == 0 { &self.t_nl } else if pos == 1 { &self.t_digit1 } else { &self.t_digit }
        } else {
            let (lo, hi) = self.s_len?;
            if pos < lo { &self.s_lo } else if pos < hi { &self.s_mid } else { &self.t_nl }
        };
        match t[c0 as usize] { 1 => Some(0), 2 => Some(1), _ => None }
    }

    /// Candidate k's next byte while the value so far agrees with it, with its P(hit) bucket (0..7).
    #[inline]
    pub fn expected(&self, k: usize) -> Option<(u8, usize, usize)> {
        if !matches!(self.phase, Phase::Values | Phase::LeadValues) || k >= self.cands.len() || !self.agree[k] { return None }
        let c = &self.cands[k];
        let pos = self.line.len();
        c.val.get(pos).map(|&b| (b, (c.p >> 13) as usize, pos))
    }

    pub fn cand(&self) -> &[u8] { self.cands.get(self.ci).map_or(&[], |c| &c.val) }

    /// Outcome of the offered candidate: its bytes on a hit (no more offers for this value).
    pub fn take(&mut self, hit: bool) -> Option<Vec<u8>> {
        if self.run_on {
            self.run_on = false;
            let fidx = (hash(0x0092_0092, self.col as u32) >> (32 - FBITS)) as usize;
            let e = &mut self.ftab[fidx];
            let (p, n) = ((*e >> 10) as i64, *e & 1023);
            let p = p + (((if hit { (1 << 22) - 1 } else { 0 }) - p) * 2) / (2 * n as i64 + 3);
            *e = ((p as u32) << 10) | (n + 1).min(60);
            if !hit { self.run_miss = self.line.len(); return None }
            return Some(vec![self.line[self.line.len() - 1]; RUN]);
        }
        if self.rank_on {
            let e = &mut self.rtab[self.rcur];
            let (p, n) = ((*e >> 10) as i64, *e & 1023);
            let p = p + (((if hit { (1 << 22) - 1 } else { 0 }) - p) * 2) / (2 * n as i64 + 3);
            *e = ((p as u32) << 10) | (n + 1).min(255);
            let done = match self.rstep {
                0 => { if !hit { self.rank_on = false; self.rank_done = true; return None } false }
                1..=4 => {
                    self.rnode = self.rnode * 2 + hit as u32;
                    if self.rstep == 4 { let b = self.rnode - 16; self.rlow = (b > 0) as u32; self.rleft = b.saturating_sub(1); self.rleft == 0 } else { false }
                }
                _ => { self.rlow = self.rlow * 2 + hit as u32; self.rleft -= 1; self.rleft == 0 }
            };
            self.rstep += 1;
            if !done { return None }
            self.rank_on = false;
            self.rank_done = true;
            let mut v = self.mtf.get(self.rlow as usize)?.clone();
            v.push(b'\n');
            return Some(v);
        }
        let v = if hit { self.cands.get(self.ci).map(|c| c.val.clone()) } else { None };
        self.ci = if hit { self.cands.len() } else { self.ci + 1 };
        v
    }


}
