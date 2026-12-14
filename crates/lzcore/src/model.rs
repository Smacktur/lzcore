//! Bit-level context-mixing model for line-oriented logs.
//!
//! Every context model maps (context hash, bits of the current byte seen so far) to an adaptive
//! probability. A mixer combines their predictions in the logistic domain, two APM stages refine the
//! result. Besides the usual order-N contexts there are contexts built from the line structure:
//! the column in the line, the field index (fields are split by spaces) and the bytes of the same
//! field in the previous line.

// ---------- squash / stretch (integer, platform independent) ----------

const SQ: [i32; 33] = [
    1, 2, 3, 6, 10, 16, 27, 45, 73, 120, 194, 310, 488, 747, 1101, 1546, 2047, 2549, 2994, 3348,
    3607, 3785, 3901, 3975, 4024, 4050, 4068, 4079, 4085, 4089, 4092, 4093, 4094,
];

#[inline]
pub fn squash(d: i32) -> i32 {
    if d > 2047 { return 4095 }
    if d < -2047 { return 1 }
    let w = d & 127;
    let i = ((d >> 7) + 16) as usize;
    (SQ[i] * (128 - w) + SQ[i + 1] * w + 64) >> 7
}

#[derive(Clone)]
struct Tables {
    stretch: Vec<i16>,
    dt: Vec<i32>,
}

impl Tables {
    fn new() -> Self {
        let mut stretch = vec![0i16; 4096];
        let mut pi = 0usize;
        for x in -2047..=2047 {
            let v = squash(x) as usize;
            for j in pi..=v { stretch[j] = x as i16 }
            pi = v + 1;
        }
        for j in pi..4096 { stretch[j] = 2047 }
        let dt = (0..1024).map(|n| (1 << 17) / (2 * n + 3)).collect();
        Tables { stretch, dt }
    }
}

// ---------- adaptive probability counters ----------
// u32 slot: high 22 bits = P(1), low 10 bits = number of updates (sets the adaptation rate)

const P_INIT: u32 = 1 << 31;

// Context slot: high 16 bits = P(1), then a 12-bit history of the last bits seen in this context
// (a leading 1 marks its length, at most 11 bits), low 4 bits = number of updates (limit < 16).
#[inline]
fn slot_update(s: &mut u32, y: u32, limit: u32, dt: &[i32]) {
    let n = *s & 15;
    let h = (*s >> 4) & 4095;
    let p = (*s >> 16) as i32;
    let target = if y != 0 { 65535 } else { 0 };
    let p = p + (((target - p) as i64 * dt[n as usize] as i64) >> 16) as i32;
    let h = (h.max(1) << 1) | y;
    let h = if h >= 4096 { (h & 2047) | 2048 } else { h };
    *s = ((p as u32) << 16) | (h << 4) | if n < limit.min(15) { n + 1 } else { n };
}

#[inline]
fn counter_update(s: &mut u32, y: u32, limit: u32, dt: &[i32]) {
    let n = *s & 1023;
    let p = (*s >> 10) as i32;
    let target = if y != 0 { (1 << 22) - 1 } else { 0 };
    let p = p + (((target - p) as i64 * dt[n as usize] as i64) >> 16) as i32;
    *s = ((p as u32) << 10) | if n < limit { n + 1 } else { n };
}

// ---------- mixer ----------

// Float weights, fixed summation order (8 lanes, then a fixed tree), no FMA: identical results on any IEEE-754 CPU.
const XN: usize = 64; // max inputs, padded to a multiple of 8

#[derive(Clone)]
struct Mixer {
    w: Vec<[f32; XN]>,
    sel: usize,
    pr: i32,
    lr: f32,
    /// inputs in use, in chunks of 8; the rest are zero and their weights never move
    chunks: usize,
}

#[inline]
fn dot8(x: &[f32; XN], w: &[f32; XN], chunks: usize) -> f32 {
    let mut acc = [0f32; 8];
    for c in 0..chunks {
        for l in 0..8 { acc[l] += x[c * 8 + l] * w[c * 8 + l] }
    }
    ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]))
}

impl Mixer {
    fn new(sets: usize, lr: u32) -> Self {
        Mixer { w: vec![[0.25; XN]; sets], sel: 0, pr: 2048, lr: lr as f32 / 65536.0, chunks: XN / 8 }
    }
    #[inline]
    fn dot(&mut self, x: &[f32; XN], sel: usize) -> i32 {
        self.sel = sel;
        let d = (dot8(x, &self.w[sel], self.chunks) as i32).clamp(-2047, 2047);
        self.pr = squash(d);
        d
    }
    #[inline]
    fn train(&mut self, x: &[f32; XN], y: u32) {
        // weights move in steps of 2^-16 and updates below half a step are dropped: this dead zone keeps
        // weights from growing without bound on well-predicted data (it is worth ~15% on logs)
        let err = ((((y as i32) << 12) - self.pr) as f32) * self.lr;
        // inputs are within +-2048: below this error every step rounds to zero, the update is a no-op
        if err.abs() * 2048.0 < 0.5 { return }
        let w = &mut self.w[self.sel];
        for i in 0..self.chunks * 8 { w[i] += floor_small(x[i] * err + 0.5) * (1.0 / 65536.0) }
    }
}

/// floor(v) for |v| < 2^22, equal to f32::floor bit for bit. Only adds, subtracts and a compare, so the
/// mixer update vectorizes on plain x86-64 (SSE2 has no floor instruction; f32::floor there is scalar code,
/// 30% of the run time on x86). Here |v| < 800: inputs within +-2048, err below 4096 * MIXER_LR / 65536.
#[inline(always)]
fn floor_small(v: f32) -> f32 {
    const M: f32 = 12582912.0; // 1.5 * 2^23: v + M lands where the step between floats is 1
    let r = (v + M) - M; // v rounded to the nearest integer
    if r > v { r - 1.0 } else if r == v { v } else { r } // r == v keeps the sign of -0.0
}

// ---------- APM / SSE ----------

#[derive(Clone)]
struct Apm {
    t: Vec<u16>,
    idx: usize,
    rate: i32,
}

impl Apm {
    fn new(n: usize, rate: i32) -> Self {
        let mut t = vec![0u16; n * 33];
        for i in 0..n {
            for j in 0..33 { t[i * 33 + j] = (squash((j as i32 - 16) * 128) * 16) as u16 }
        }
        Apm { t, idx: 0, rate }
    }
    #[inline]
    fn pp(&mut self, pr: i32, st: i32, ctx: usize) -> i32 {
        let s = st + 2048;
        let w = s & 127;
        let lo = (s >> 7) as usize;
        self.idx = ctx * 33 + lo + ((w >> 6) as usize);
        let _ = pr;
        ((self.t[ctx * 33 + lo] as i32 * (128 - w) + self.t[ctx * 33 + lo + 1] as i32 * w) >> 11).clamp(1, 4095)
    }
    #[inline]
    fn update(&mut self, y: u32) {
        let g = ((y << 16) + (y << self.rate) - y - y) as i32;
        let t = &mut self.t[self.idx];
        *t = (*t as i32 + ((g - *t as i32) >> self.rate)) as u16;
    }
}

#[inline(always)]
fn prefetch<T>(p: *const T) {
    #[cfg(target_arch = "aarch64")]
    unsafe { std::arch::asm!("prfm pldl1keep, [{0}]", in(reg) p, options(nostack, readonly, preserves_flags)) }
    #[cfg(target_arch = "x86_64")]
    unsafe { std::arch::x86_64::_mm_prefetch(p as *const i8, std::arch::x86_64::_MM_HINT_T0) }
}

// ---------- hashing ----------

#[inline]
fn hash(a: u32, b: u32) -> u32 {
    let h = (a ^ b.wrapping_mul(0x9E37_79B1)).wrapping_mul(0x85EB_CA6B);
    h ^ (h >> 15)
}

#[inline]
fn hash3(a: u32, b: u32, c: u32) -> u32 { hash(hash(a, b), c) }

// ---------- the predictor ----------

pub const NMODELS: usize = 18;
pub const MODEL_NAMES: [&str; NMODELS] =
    ["o0", "indirect", "o2", "o3", "o4", "o6", "word", "column", "field", "above_field", "field_prev", "tmpl", "shape", "column2", "rec_tpl", "rec_prev", "rec_next", "rec_pair"];
pub const ALL_MODELS: u32 = (1 << NMODELS) - 1;

/// log2 of blocks per model table (one block = 16 counters = one cache line). Stored in the stream header.
/// 16 by default: tables 72 MB instead of 576 MB per thread, archives 0.6-2.7% larger
/// than with 19 (`--max`).
pub const TBITS_DEFAULT: u32 = 16;
pub const TBITS_MAX: u32 = 19;
/// Range of table sizes the writer and the reader accept (22: 4.6 GB of tables per thread).
pub const TBITS_MIN: u32 = 10;
pub const TBITS_LIMIT: u32 = 22;
/// Mixer learning rate and counter adaptation limit, tuned on six Loghub files.
const MIXER_LR: u32 = 6;
const COUNTER_LIMIT: u32 = 20;
/// Bytes that end a field for the field contexts.
const SEPARATORS: &[u8] = b" |,;=:[]()";
const MATCH_BITS: u32 = 22;
const MATCH_MIN: usize = 6;
const LMATCH_BITS: u32 = 18;
const LMATCH_MIN: usize = 12;
/// Bytes offered at once by the match shortcut, and the long match length it needs
const MS_K: usize = 16;
const MS_MIN: usize = 32;
const MS_GATE: u32 = 56000;
const MAXFIELDS: usize = 64;
/// Early-exit lane: counters hashed by (cheap source and its counter index, agreement, partial byte, column).
const LANE_BITS: u32 = 20;
const LANE_N: usize = 1 << LANE_BITS;
/// The lane codes a bit alone when its counter says P >= LANE_THR / 65536 and it has seen LANE_MIN bits.
const LANE_THR: u32 = 65536 - 20;
const LANE_MIN: u32 = 64;

#[derive(Clone)]
pub struct Predictor {
    tb: Tables,
    mask: u32,
    active: Vec<usize>,
    /// slots XOR P_INIT: zero-filled tables are mapped lazily, so a model that sees little input takes little memory
    t: Vec<Vec<u32>>,
    h: [u32; NMODELS],
    blk: [usize; NMODELS],
    pub buf: Vec<u8>,
    c0: u32,
    j: usize,
    bitpos: u32,
    c4: u32,
    c8: u32,
    word: u32,
    word1: u32,
    word2: u32,
    // line structure
    line_start: usize,
    prev_line_start: usize,
    prev_line_len: usize,
    pp_line_start: usize,
    pp_line_len: usize,
    p3_line_start: usize,
    p3_line_len: usize,
    fi: usize,
    fh: u32,
    cur_fields: Vec<usize>,
    prev_fields: Vec<usize>,
    prev_fhash: Vec<u32>,
    cur_fhash: Vec<u32>,
    // match model
    mtab: Vec<u32>,
    mptr: usize,
    mlen: usize,
    sptr: usize,
    smiss: u32,
    msm: Vec<u32>,
    midx: usize,
    // long match model: 12-byte hash, two candidates, template text only
    ltab: Vec<[u32; 2]>,
    lptr: usize,
    llen: usize,
    lsm2: Vec<u32>,
    l2idx: usize,
    // match shortcut: in text sections, the next MS_K bytes of a long match as one decision
    ms_tab: [u32; 8],
    ms_at: usize,
    ms_on: bool,
    ms_last: bool,
    // shadow check of a match that was not offered: (start, pointer, context)
    ms_sh: Option<(usize, usize, usize)>,
    // mixing
    xs: [f32; XN],
    nx: usize,
    m1: Mixer,
    m2: Mixer,
    m3: Mixer,
    mf: Mixer,
    xf: [f32; XN],
    a1: Apm,
    a2: Apm,
    pr: u32,
    sep: [bool; 256],
    tbits: u32,
    limit: u32,
    // run model: slot 0 of each byte-start block keeps (last byte << 8 | run count)
    run_idx: [usize; NMODELS],
    rsm: Vec<u32>,
    rsm_idx: [usize; NMODELS],
    // bit history -> probability, per model
    hsm: Vec<u32>,
    schema: crate::schema::Schema,
    lh: u32,
    // indirect contexts: the two bytes that followed the last 2-byte (3-byte) context
    ind2: Vec<u16>,
    ind3: Vec<u16>,
    hsm_idx: [usize; NMODELS],
    // template match: last position where a line with the same shape (digits collapsed) had a field start
    sh: u32,
    last_digit: bool,
    ttab: Vec<u32>,
    tptr: usize,
    tok: bool,
    tagree: usize,
    tsm: Vec<u32>,
    tidx: usize,
    /// `pr` is out of date (bits were skipped or the model moved on)
    stale: bool,
    /// candidate predictors: counters per (candidate, P(hit) bucket, position, expected bit)
    csm: Vec<u32>,
    cidx: [usize; 2],
    /// cheap inputs of the last prediction: candidates A and B, template match, match model, match bias
    cx: [i32; 7],
    /// early-exit lane: calibrated P(1) of the most confident cheap source, see LANE_N
    lsm: Vec<u32>,
    lidx: usize,
    lane: bool,
    lp: u32,
    pub lane_n: usize,
    pub dec_n: usize,
}

impl Predictor {
    /// `records`: the input is a template payload (tmpl.rs); enables the record contexts.
    pub fn new(mask: u32, tbits: u32, records: bool) -> Self {
        assert!((TBITS_MIN..=TBITS_LIMIT).contains(&tbits), "table size out of range");
        let active: Vec<usize> = (0..NMODELS).filter(|i| mask >> i & 1 != 0).collect();
        assert!(active.len() * 3 + 8 <= XN);
        let t = (0..NMODELS)
            .map(|i| if mask >> i & 1 != 0 { vec![0; (1usize << tbits) * 16] } else { Vec::new() })
            .collect();
        let mut p = Predictor {
            tb: Tables::new(),
            mask,
            active,
            t,
            h: [0; NMODELS],
            blk: [0; NMODELS],
            buf: Vec::new(),
            c0: 1,
            j: 1,
            bitpos: 0,
            c4: 0,
            c8: 0,
            word: 0,
            word1: 0,
            word2: 0,
            line_start: 0,
            prev_line_start: 0,
            prev_line_len: 0,
            pp_line_start: 0,
            pp_line_len: 0,
            p3_line_start: 0,
            p3_line_len: 0,
            fi: 0,
            fh: 0,
            cur_fields: vec![0],
            prev_fields: Vec::new(),
            prev_fhash: Vec::new(),
            cur_fhash: Vec::new(),
            mtab: vec![0; 1 << MATCH_BITS],
            mptr: 0,
            mlen: 0,
            sptr: 0,
            smiss: 0,
            msm: vec![P_INIT; 64 * 2],
            midx: 0,
            ltab: vec![[0; 2]; 1 << LMATCH_BITS],
            lptr: 0,
            llen: 0,
            lsm2: vec![P_INIT; 64 * 2],
            l2idx: usize::MAX,
            ms_tab: [1 << 31; 8],
            ms_at: usize::MAX,
            ms_on: false,
            ms_last: false,
            ms_sh: None,
            xs: [0.0; XN],
            nx: 0,
            m1: Mixer::new(256, MIXER_LR),
            m2: Mixer::new(64 * 8, MIXER_LR),
            m3: Mixer::new(1024, MIXER_LR),
            mf: { let mut m = Mixer::new(1024, 2); for w in m.w.iter_mut() { w[..3].fill(1.0 / 3.0); w[3..].fill(0.0) } m.chunks = 1; m },
            xf: [0.0; XN],
            a1: Apm::new(256, 7),
            a2: Apm::new(1 << 16, 7),
            pr: 2048,
            tbits,
            sh: 0,
            last_digit: false,
            ttab: vec![0; 1 << 20],
            tptr: 0,
            tok: false,
            tagree: 0,
            tsm: vec![P_INIT; 64 * 2],
            tidx: usize::MAX,
            stale: false,
            csm: vec![P_INIT; 2 * 8 * 16 * 2],
            cidx: [usize::MAX; 2],
            cx: [0; 7],
            lsm: vec![P_INIT; LANE_N],
            lidx: usize::MAX,
            lane: false,
            lp: 0,
            lane_n: 0,
            dec_n: 0,
            run_idx: [0; NMODELS],
            rsm: vec![P_INIT; NMODELS * 32 * 2],
            rsm_idx: [usize::MAX; NMODELS],
            hsm: vec![P_INIT; NMODELS * 4096],
            schema: crate::schema::Schema::new(records),
            lh: 0,
            ind2: vec![0; 1 << 16],
            ind3: vec![0; 1 << 20],
            hsm_idx: [0; NMODELS],
            limit: COUNTER_LIMIT,
            sep: {
                let mut t = [false; 256];
                for &b in SEPARATORS { t[b as usize] = true }
                t
            },
        };
        let _ = p.mask;
        p.set_contexts();
        p.select_blocks();
        p.stale = true;
        p
    }

    /// Template dictionary that the payload's template lines may reference.
    pub fn set_dict(&mut self, dict: std::sync::Arc<Vec<Vec<u8>>>) { self.schema.dict = dict }

    /// The payload up to and including the template ids has been seen.
    pub fn ids_done(&self) -> bool { self.schema.ids_done }

    fn set_contexts(&mut self) {
        let c4 = self.c4;
        let pos = self.buf.len();
        let col = pos - self.line_start;
        let above = if col < self.prev_line_len { self.buf[self.prev_line_start + col] as u32 } else { 256 };
        let fi = self.fi.min(MAXFIELDS - 1) as u32;
        let (a1, a2, pfh) = match self.prev_fields.get(self.fi) {
            Some(&ps) => {
                let off = pos - self.cur_fields[self.fi.min(self.cur_fields.len() - 1)];
                let end = self.prev_line_start + self.prev_line_len;
                let b = |k: usize| if ps + off + k < end { self.buf[ps + off + k] as u32 } else { 256 };
                (b(0), b(1), self.prev_fhash.get(self.fi).copied().unwrap_or(0))
            }
            None => (257, 257, 0),
        };
        self.h = [
            0,
            hash3(1, c4 & 0xffff, self.ind2[(c4 & 0xffff) as usize] as u32 | (self.ind3[(hash(c4 & 0xff_ffff, 3) >> 12) as usize] as u32) << 16),
            hash(2, c4 & 0xffff),
            hash(3, c4 & 0xff_ffff),
            hash(4, c4),
            hash3(6, c4, self.c8 & 0xffff),
            hash3(7, self.word, c4 & 0xff),
            hash3(8, col.min(255) as u32, above),
            hash3(9, fi, self.fh),
            hash3(10, fi << 16 | a1 << 8 ^ a2, c4 & 0xff),
            hash3(11, pfh, (pos - self.cur_fields[self.fi.min(self.cur_fields.len() - 1)]).min(255) as u32),
            hash3(12, self.texp(), self.tagree.min(15) as u32 | (c4 & 0xff) << 8),
            hash(13, self.sh),
            hash3(
                14,
                above | (col.min(63) as u32) << 9,
                if col < self.pp_line_len { self.buf[self.pp_line_start + col] as u32 } else { 256 }
                    | if col < self.p3_line_len { self.buf[self.p3_line_start + col] as u32 } else { 256 } << 9,
            ),
            hash3(15, self.schema.ctx_tpl, self.lh),
            hash3(16, self.schema.ctx_prev, self.lh),
            hash3(17, self.schema.ctx_next, self.lh),
            hash3(18, self.schema.ctx_pair, self.lh),
        ];
        if self.schema.sel == 0 {
            // text sections: the record contexts are constant here, the slots get text contexts
            self.h[14] = hash3(19, self.word1, self.word ^ (c4 & 0xff));
            self.h[15] = hash3(20, self.word2, self.word ^ (c4 & 0xff));
            self.h[16] = hash3(21, hash(self.word2, self.word1), self.word ^ (c4 & 0xff));
            let sb = if self.sptr > 0 { self.buf[self.sptr] as u32 | (self.smiss.min(7) << 8) } else { 0xffff };
            self.h[17] = hash3(22, sb, c4 & 0xff);
        }
    }

    #[inline]
    fn texp(&self) -> u32 { if self.tok { self.buf[self.tptr] as u32 } else { 256 } }

    #[inline]
    fn select_blocks(&mut self) {
        let nib = if self.bitpos == 0 { 0 } else { 16 | (self.c0 & 15) };
        for &i in &self.active {
            self.blk[i] = ((hash(self.h[i], nib) >> (32 - self.tbits)) as usize) * 16;
            prefetch(self.t[i].as_ptr().wrapping_add(self.blk[i]));
        }
        if self.bitpos == 0 {
            for &i in &self.active { self.run_idx[i] = self.blk[i] }
        }
    }

    /// Random ids: one counter per (column, position, partial byte), coded like a lane bit.
    #[inline]
    fn random_lane(&mut self) -> bool {
        let Some((col, pos)) = self.schema.rand_pos() else { return false };
        self.midx = usize::MAX;
        self.tidx = usize::MAX;
        self.cidx = [usize::MAX; 2];
        self.l2idx = usize::MAX;
        self.lidx = (hash3(0x5eed, (col * 64 + pos.min(63)) as u32, self.c0) >> (32 - LANE_BITS)) as usize;
        self.lane = true;
        self.lp = (self.lsm[self.lidx] >> 16).clamp(1, 65535);
        true
    }

    /// The cheap predictors (match model, template match, value candidates) and the lane choice.
    #[inline]
    fn predict_cheap(&mut self) {
        let st = &self.tb.stretch;
        // match model
        let (mv, mb) = if self.mlen > 0 {
            let pb = self.buf[self.mptr] as u32 | 256;
            if (pb >> (8 - self.bitpos)) == self.c0 {
                let bit = (pb >> (7 - self.bitpos)) & 1;
                self.midx = (self.mlen.min(31) * 2 + bit as usize) * 2;
                let p = st[(self.msm[self.midx] >> 20) as usize] as i32;
                (p, if bit != 0 { (self.mlen.min(32) as i32) * 64 } else { -(self.mlen.min(32) as i32) * 64 })
            } else {
                self.midx = usize::MAX;
                (0, 0)
            }
        } else {
            self.midx = usize::MAX;
            (0, 0)
        };
        let tv = if self.tok {
            let pb = self.buf[self.tptr] as u32 | 256;
            if (pb >> (8 - self.bitpos)) == self.c0 {
                let bit = (pb >> (7 - self.bitpos)) & 1;
                self.tidx = (self.tagree.min(31) * 2 + bit as usize) * 2;
                st[(self.tsm[self.tidx] >> 20) as usize] as i32
            } else { self.tidx = usize::MAX; 0 }
        } else { self.tidx = usize::MAX; 0 };
        // value candidates as predictors: their next byte while the value agrees with them
        let mut cv = [0i32; 2];
        for k in 0..2 {
            cv[k] = match self.schema.expected(k) {
                Some((eb, pb, pos)) if ((eb as u32 | 256) >> (8 - self.bitpos)) == self.c0 => {
                    let bit = (eb >> (7 - self.bitpos)) & 1;
                    let i = (((k * 8 + pb) * 16 + pos.min(15)) * 2) + bit as usize;
                    self.cidx[k] = i;
                    st[(self.csm[i] >> 20) as usize] as i32
                }
                _ => { self.cidx[k] = usize::MAX; 0 }
            };
        }
        let (lv, lb) = if self.llen > 0 {
            let pb = self.buf[self.lptr] as u32 | 256;
            if (pb >> (8 - self.bitpos)) == self.c0 {
                let bit = (pb >> (7 - self.bitpos)) & 1;
                self.l2idx = ((self.llen - LMATCH_MIN).min(31) * 2 + bit as usize) * 2;
                let p = st[(self.lsm2[self.l2idx] >> 20) as usize] as i32;
                (p, if bit != 0 { 1024 } else { -1024 })
            } else { self.l2idx = usize::MAX; (0, 0) }
        } else { self.l2idx = usize::MAX; (0, 0) };
        self.cx = [cv[0], cv[1], tv, mv, mb, lv, lb];
        // lane: the most confident cheap source; its counter index carries the expected bit in bit 1 (m, t)
        // or bit 0 (candidate A)
        let srcs = [(self.midx, 0usize, 1u32), (self.tidx, 1, 1), (self.cidx[0], 2, 0)];
        let (mut best, mut bc, mut ones, mut zeros) = (usize::MAX, -1i32, 0, 0);
        for &(ix, s, sh) in &srcs {
            if ix == usize::MAX { continue }
            let b = (ix >> sh) & 1;
            if b != 0 { ones += 1 } else { zeros += 1 }
            let v = [mv, tv, cv[0]][s].abs();
            if v > bc { bc = v; best = s * 256 + ix }
        }
        self.lidx = usize::MAX;
        self.lane = false;
        if best != usize::MAX {
            let agree = if ones + zeros == 1 { 0 } else if ones == 0 || zeros == 0 { 1 } else { 2 };
            self.lidx = (hash3(best as u32 * 3 + agree, self.c0, self.schema.sel) >> (32 - LANE_BITS)) as usize;
            let c = self.lsm[self.lidx];
            let lp = c >> 16;
            if c & 1023 >= LANE_MIN && (lp >= LANE_THR || lp <= 65536 - LANE_THR) {
                self.lane = true;
                self.lp = lp.clamp(1, 65535);
            }
        }
    }

    #[inline]
    fn predict(&mut self) {
        let st = &self.tb.stretch;
        for &i in &self.active {
            let s = self.t[i][self.blk[i] + self.j] ^ P_INIT;
            let v = st[(s >> 20) as usize] as i32;
            self.xs[self.nx] = v as f32;
            let hk = i * 4096 + ((s >> 4) & 4095) as usize;
            self.hsm_idx[i] = hk;
            self.xs[self.nx + 2] = st[(self.hsm[hk] >> 20) as usize] as f32;
            let r = self.t[i][self.run_idx[i]] ^ P_INIT;
            let (rb, rc) = ((r >> 8) & 255, r & 255);
            let rv = if rc > 0 && ((rb | 256) >> (8 - self.bitpos)) == self.c0 {
                let bit = (rb >> (7 - self.bitpos)) & 1;
                let k = ((i * 32 + (rc as usize).min(31)) * 2) + bit as usize;
                self.rsm_idx[i] = k;
                st[(self.rsm[k] >> 20) as usize] as i32
            } else {
                self.rsm_idx[i] = usize::MAX;
                0
            };
            self.xs[self.nx + 1] = rv as f32;
            self.nx += 3;
        }
        let [c0v, c1v, tv, mv, mb, lv, lb] = self.cx;
        for v in [c0v, c1v] { self.xs[self.nx] = v as f32; self.nx += 1 }
        for v in [tv, mv, mb, 256, lv, lb] { self.xs[self.nx] = v as f32; self.nx += 1 }
        self.nx = 0;
        let mlb = match self.mlen { 0 => 0, 1..=15 => 1, 16..=31 => 2, _ => 3 };
        let d1 = self.m1.dot(&self.xs, self.c0 as usize);
        let ca = (self.cidx[0] != usize::MAX) as usize;
        let d2 = self.m2.dot(&self.xs, self.fi.min(63) * 8 + ca * 4 + mlb);
        let sel = (self.schema.sel as usize).min(1023);
        let d3 = self.m3.dot(&self.xs, sel);
        self.xf[0] = d1 as f32;
        self.xf[1] = d2 as f32;
        self.xf[2] = d3 as f32;
        let d = self.mf.dot(&self.xf, sel);
        let p = squash(d);
        let p1 = self.a1.pp(p, d, self.c0 as usize);
        // inside a value that still agrees with candidate A, A's next byte is the better expectation
        let ex = match self.schema.expected(0) { Some((eb, _, _)) => eb as u32 | 512, None => self.texp() };
        let p2 = self.a2.pp(p, d, (hash(self.c0, ex << 8 | (self.c4 & 0xff)) >> 16) as usize);
        self.pr = ((p + p1 + 2 * p2 + 2) >> 2).clamp(1, 4095) as u32;
    }

    /// Value shortcut: at the start of a column value whose candidate (the last value of the same
    /// template in this column) is likely, P(value == candidate) in 16 bits. The caller codes that
    /// decision and calls `hit_done`.
    #[inline]
    pub fn hit_offer(&mut self) -> Option<u32> {
        if self.bitpos != 0 { return None }
        if let Some(q) = self.schema.offer() { return Some(q) }
        let pos = self.buf.len();
        if let Some((s, ptr, cx)) = self.ms_sh {
            if pos >= s + MS_K {
                let hit = self.buf[s..s + MS_K] == self.buf[ptr..ptr + MS_K];
                self.ms_learn(cx, hit);
                self.ms_sh = None;
            }
        }
        if self.schema.sel == 0 && self.llen >= MS_MIN && self.ms_at != pos && self.lptr + MS_K <= pos {
            self.ms_at = pos;
            let cx = self.ms_ctx();
            let q = self.ms_tab[cx] >> 16;
            if q >= MS_GATE {
                self.ms_on = true;
                return Some(q.clamp(1, 65535));
            }
            if self.ms_sh.is_none() { self.ms_sh = Some((pos, self.lptr, cx)) }
        }
        None
    }

    #[inline]
    fn ms_ctx(&self) -> usize { (((self.llen - MS_MIN) / 32).min(3) << 1) | self.ms_last as usize }

    fn ms_learn(&mut self, cx: usize, hit: bool) {
        let e = &mut self.ms_tab[cx];
        if hit { *e += (u32::MAX - *e) >> 5 } else { *e -= *e >> 5 }
        self.ms_last = hit;
    }

    /// After the shortcut decision: on a hit the candidate bytes join the history without being coded.
    pub fn hit_done(&mut self, hit: bool) -> Option<Vec<u8>> {
        let c = if self.ms_on {
            self.ms_on = false;
            self.ms_learn(self.ms_ctx(), hit);
            if !hit { return None }
            self.buf[self.lptr..self.lptr + MS_K].to_vec()
        } else {
            self.schema.take(hit)?
        };
        for &b in &c { self.byte_done(b) }
        self.set_contexts();
        self.select_blocks();
        self.stale = true;
        Some(c)
    }

    /// Encoder: the bit of the current offer (candidate hit, or a lead-rank decision) for the value at `rest`.
    pub fn offer_bit(&mut self, rest: &[u8]) -> bool {
        if self.ms_on { return rest.len() >= MS_K && rest[..MS_K] == self.buf[self.lptr..self.lptr + MS_K] }
        self.schema.offer_bit(rest)
    }

    pub fn update(&mut self, y: u32) {
        if self.lidx != usize::MAX { counter_update(&mut self.lsm[self.lidx], y, 1023, &self.tb.dt) }
        if self.lane {
            if self.tidx != usize::MAX { counter_update(&mut self.tsm[self.tidx], y, 1023, &self.tb.dt) }
            for k in 0..2 { if self.cidx[k] != usize::MAX { counter_update(&mut self.csm[self.cidx[k]], y, 1023, &self.tb.dt) } }
            if self.midx != usize::MAX { counter_update(&mut self.msm[self.midx], y, 1023, &self.tb.dt) }
            if self.l2idx != usize::MAX { counter_update(&mut self.lsm2[self.l2idx], y, 1023, &self.tb.dt) }
            self.advance(y);
            return;
        }
        let limit = self.limit;
        for &i in &self.active {
            let k = self.blk[i] + self.j;
            let mut s = self.t[i][k] ^ P_INIT;
            slot_update(&mut s, y, limit, &self.tb.dt);
            self.t[i][k] = s ^ P_INIT;
            counter_update(&mut self.hsm[self.hsm_idx[i]], y, 1023, &self.tb.dt);
        }
        for &i in &self.active {
            let k = self.rsm_idx[i];
            if k != usize::MAX { counter_update(&mut self.rsm[k], y, 1023, &self.tb.dt) }
        }
        if self.tidx != usize::MAX { counter_update(&mut self.tsm[self.tidx], y, 1023, &self.tb.dt) }
        for k in 0..2 { if self.cidx[k] != usize::MAX { counter_update(&mut self.csm[self.cidx[k]], y, 1023, &self.tb.dt) } }
        if self.midx != usize::MAX {
            counter_update(&mut self.msm[self.midx], y, 1023, &self.tb.dt);
        }
        if self.l2idx != usize::MAX { counter_update(&mut self.lsm2[self.l2idx], y, 1023, &self.tb.dt) }
        self.m1.train(&self.xs, y);
        self.m2.train(&self.xs, y);
        self.m3.train(&self.xs, y);
        self.mf.train(&self.xf, y);
        self.a1.update(y);
        self.a2.update(y);
        self.advance(y);
    }

    /// The last `p()` came from the early-exit lane: code it with 16-bit precision (the full model's is 12-bit).
    #[inline]
    pub fn lane16(&self) -> bool { self.lane }

    /// A bit the payload grammar forces: the model moves on without coding or learning it.
    pub fn skip_bit(&mut self, y: u32) { self.advance(y) }

    /// Some(bit) if the parser knows the next bit.
    #[inline]
    pub fn forced_bit(&self) -> Option<u32> { self.schema.forced(self.c0) }

    /// P(next bit = 1), 16 bits; the prediction is computed only for bits that are coded.
    #[inline]
    pub fn p(&mut self) -> u32 {
        if self.stale && self.random_lane() {
            self.stale = false;
        } else if self.stale {
            self.predict_cheap();
            if !self.lane { self.predict() }
            self.stale = false;
        }
        self.dec_n += 1;
        self.lane_n += self.lane as usize;
        if self.lane { self.lp } else { self.pr << 4 }
    }

    fn advance(&mut self, y: u32) {
        self.c0 = (self.c0 << 1) | y;
        self.j = self.j * 2 + y as usize;
        self.bitpos += 1;
        if self.bitpos == 8 {
            let c = (self.c0 & 255) as u8;
            for &i in &self.active {
                let s = &mut self.t[i][self.run_idx[i]];
                let (rb, rc) = (((*s ^ P_INIT) >> 8) & 255, (*s ^ P_INIT) & 255);
                *s = P_INIT ^ if rc > 0 && rb == c as u32 { (rb << 8) | (rc + 1).min(255) } else { ((c as u32) << 8) | 1 };
            }
            self.byte_done(c);
            self.c0 = 1;
            self.bitpos = 0;
            self.j = 1;
            self.set_contexts();
            self.select_blocks();
        } else if self.bitpos == 4 {
            self.j = 1;
            self.select_blocks();
        }
        self.stale = true;
    }

    /// Long match model: only in text sections (header, templates, raw mode).
    fn long_match(&mut self, c: u8, pos: usize) {
        if self.llen > 0 {
            if self.buf[self.lptr] == c && self.lptr + 1 < pos { self.llen += 1; self.lptr += 1 } else { self.llen = 0 }
        }
        if pos < LMATCH_MIN { self.llen = 0; return }
        let mut hh = 0u32;
        for &b in &self.buf[pos - LMATCH_MIN..pos] { hh = hash(hh, b as u32) }
        let slot = (hh >> (32 - LMATCH_BITS)) as usize;
        if self.llen == 0 {
            let mut best = (0usize, 0usize);
            for &cand in &self.ltab[slot] {
                let cand = cand as usize;
                if cand == 0 { continue }
                let mut l = 0;
                while l < 48 && l < cand && self.buf[cand - 1 - l] == self.buf[pos - 1 - l] { l += 1 }
                if l > best.1 { best = (cand, l) }
            }
            if best.1 >= LMATCH_MIN { self.lptr = best.0; self.llen = best.1 }
        }
        let e = &mut self.ltab[slot];
        if e[0] as usize != pos { e[1] = e[0]; e[0] = pos as u32 }
    }

    fn byte_done(&mut self, c: u8) {
        // match model: verify / extend before the history grows
        // sticky pointer: follows the last match through mismatches
        if self.sptr > 0 {
            if self.buf[self.sptr] == c { self.smiss = self.smiss.saturating_sub(1).min(3) } else { self.smiss += 1 }
            self.sptr += 1;
            if self.smiss > 8 { self.sptr = 0 }
        }
        if self.mlen > 0 && self.buf[self.mptr] == c {
            self.mlen += 1;
            self.mptr += 1;
        } else {
            self.mlen = 0;
        }
        self.buf.push(c);
        self.schema.feed(c);
        self.lh = if c == b'\n' { 0 } else { hash(self.lh, c as u32) };
        let pos = self.buf.len();
        let i2 = (self.c4 & 0xffff) as usize;
        self.ind2[i2] = self.ind2[i2] << 8 | c as u16;
        let i3 = (hash(self.c4 & 0xff_ffff, 3) >> 12) as usize;
        self.ind3[i3] = self.ind3[i3] << 8 | c as u16;
        self.c8 = (self.c8 << 8) | (self.c4 >> 24);
        self.c4 = (self.c4 << 8) | c as u32;
        if c.is_ascii_alphanumeric() { self.word = hash(self.word, c as u32) } else if self.word != 0 { self.word2 = self.word1; self.word1 = self.word; self.word = 0 }

        if pos >= MATCH_MIN {
            let mut hh = 0u32;
            for &b in &self.buf[pos - MATCH_MIN..pos] { hh = hash(hh, b as u32) }
            let slot = (hh >> (32 - MATCH_BITS)) as usize;
            if self.mlen == 0 {
                let cand = self.mtab[slot] as usize;
                if cand > 0 {
                    let mut l = 0;
                    while l < 64 && l < cand && self.buf[cand - 1 - l] == self.buf[pos - 1 - l] { l += 1 }
                    if l >= MATCH_MIN { self.mlen = l; self.mptr = cand }
                }
            }
            self.mtab[slot] = pos as u32;
        }
        if self.mlen > 0 && self.mptr >= pos { self.mlen = 0 }
        self.long_match(c, pos);
        if self.mlen > 0 { self.sptr = self.mptr; self.smiss = 0 }
        if self.sptr >= pos { self.sptr = 0 }

        // template match: follow the pointer while bytes agree
        if self.tok {
            if self.buf[self.tptr] == c && self.tptr + 1 < pos { self.tptr += 1; self.tagree += 1 } else { self.tok = false; self.tagree = 0 }
        }
        let digit = c.is_ascii_digit();
        if !(digit && self.last_digit) { self.sh = hash(self.sh, if digit { 1 } else { c as u32 + 2 }) }
        self.last_digit = digit;
        let boundary = c == b'\n' || self.sep[c as usize];
        if c == b'\n' { self.sh = 0; self.last_digit = false }
        if boundary {
            let slot = (self.sh >> 12) as usize;
            let cand = self.ttab[slot] as usize;
            if cand > 0 && cand < pos { self.tptr = cand; self.tok = true; self.tagree = 0 } else { self.tok = false }
            self.ttab[slot] = pos as u32;
        }
        // line structure
        if c == b'\n' {
            self.cur_fhash.push(self.fh);
            self.p3_line_start = self.pp_line_start;
            self.p3_line_len = self.pp_line_len;
            self.pp_line_start = self.prev_line_start;
            self.pp_line_len = self.prev_line_len;
            self.prev_line_start = self.line_start;
            self.prev_line_len = pos - self.line_start;
            self.line_start = pos;
            std::mem::swap(&mut self.prev_fields, &mut self.cur_fields);
            std::mem::swap(&mut self.prev_fhash, &mut self.cur_fhash);
            self.cur_fields.clear();
            self.cur_fields.push(pos);
            self.cur_fhash.clear();
            self.fi = 0;
            self.fh = 0;
        } else if self.sep[c as usize] {
            self.cur_fhash.push(self.fh);
            if self.cur_fields.len() < MAXFIELDS { self.cur_fields.push(pos) }
            self.fi += 1;
            self.fh = 0;
        } else {
            self.fh = hash(self.fh, c as u32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::floor_small;

    #[test]
    fn floor_small_matches_floor() {
        // every third float below 2^22 in magnitude, both signs, plus the integers and halves around zero
        let lim = 4194304.0f32.to_bits();
        for b in (0..lim).step_by(3).chain(0..1 << 20) {
            for v in [f32::from_bits(b), -f32::from_bits(b)] {
                assert_eq!(floor_small(v).to_bits(), v.floor().to_bits(), "{v}");
            }
        }
        for i in -5000..5000 {
            for v in [i as f32, i as f32 + 0.5, i as f32 - 0.5] {
                assert_eq!(floor_small(v).to_bits(), v.floor().to_bits(), "{v}");
            }
        }
    }
}
