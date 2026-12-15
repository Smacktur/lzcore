//! Archive format: independent blocks, one template dictionary for the whole archive, an index at
//! the end for search.
//!
//!   header   "LZC4", version 4, flags (bit 0: template dictionary, bit 1: line counts per template in the index),
//!            model mask u32, tbits u8, block size u64
//!   frames   kind u8, body length u64, body; in file order:
//!            1 dictionary increment: entries u32, text length u64, coded text (templates added by the next block)
//!            2 block: mode u8 (0 raw, 1 template payload), input length u64, payload length u64, crc32c u32 of the
//!              input, coded payload
//!            3 index (once, last)
//!   tail     index offset u64, index length u64, input length u64, crc32c u32 of the (coded) index body, "LZ4T"
//!
//! Block boundaries depend only on the input and the block size, so the archive is the same for any thread count.
//! A block is decoded with its own bytes plus the dictionary; dictionary increments are coded as one stream (one
//! model across increments, the coder restarted per increment) and read in full before any block.
//! A single-block archive keeps its templates inline (no dictionary): the separate stream would cost 0.4-0.8%.
//!
//! Index body (raw length u64, then coded with the model at tbits <= 16): block count u32, then per block: frame offset u64, input length u64, line count u64, template count
//! u32 and the sorted dictionary ids as varint gaps, with flag bit 1 the line count of each of those templates (varints,
//! same order), first and last line of the block (length u32, bytes; at most
//! LINE_MAX bytes each, the start of the line or another excerpt chosen by the parser; empty in a single-block archive).

use std::io::{Read, Write};
use std::sync::Arc;

use crate::engine::{code_into, compress_seg, compress_seg_dict, decode_from, decode_until, decompress_seg, decompress_seg_dict, lead_ranks_by_trial, pipeline};
use crate::tmpl::{self, Parser};
use crate::{coder, model, Error};

pub const MAGIC: &[u8; 4] = b"LZC4";
const TAIL: &[u8; 4] = b"LZ4T";
pub const TAIL_LEN: usize = 8 + 8 + 8 + 4 + 4;
pub const DEFAULT_BLOCK: usize = 32 << 20;
/// Largest block size a reader accepts.
pub const MAX_BLOCK: usize = 1 << 32;
const LINE_MAX: usize = 512;
const K_DICT: u8 = 1;
const K_BLOCK: u8 = 2;
const K_INDEX: u8 = 3;

/// CRC-32C (Castagnoli), table-driven.
pub fn crc32c(data: &[u8]) -> u32 {
    static T: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = T.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 { c = if c & 1 != 0 { (c >> 1) ^ 0x82F6_3B78 } else { c >> 1 } }
            *e = c;
        }
        t
    });
    !data.iter().fold(!0u32, |c, &b| t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8))
}

/// Cut points at line ends: blocks of `block` bytes or a little less (the reference for `BlockReader`).
#[cfg(test)]
fn blocks(data: &[u8], block: usize) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut s = 0;
    while s < data.len() {
        let e = (s + block.max(1)).min(data.len());
        let e = if e == data.len() { e } else { data[s..e].iter().rposition(|&b| b == b'\n').map_or(e, |k| s + k + 1) };
        out.push(&data[s..e]);
        s = e;
    }
    out
}

fn put_varint(out: &mut Vec<u8>, mut x: u64) {
    while x >= 0x80 { out.push(x as u8 | 0x80); x >>= 7 }
    out.push(x as u8);
}

fn join(ts: &[Vec<u8>]) -> Vec<u8> { ts.iter().flat_map(|t| t.iter().copied().chain(*b"\n")).collect() }

/// Dictionary ids referenced by a template payload with the number of lines of each, sorted by id.
fn payload_ids(p: &[u8]) -> Vec<(u32, u64)> {
    let mut it = p.split(|&b| b == b'\n');
    let h = it.next().unwrap_or_default();
    let nt = h.split(|&b| b == b' ').nth(1).and_then(|x| std::str::from_utf8(x).ok()?.parse::<usize>().ok()).unwrap_or(0);
    let refs: Vec<Option<u32>> = it
        .take(nt)
        .map(|l| match l.split_first() { Some((&tmpl::DICT, n)) => tmpl::parse_num_text(n).ok().map(|k| k as u32), _ => None })
        .collect();
    let counts = tmpl::line_counts(p).unwrap_or_default();
    let mut ids: Vec<(u32, u64)> = refs.iter().enumerate().filter_map(|(i, r)| Some((r.as_ref().copied()?, counts.get(i).copied().unwrap_or(0)))).collect();
    ids.sort_unstable();
    ids
}

fn edge_lines(b: &[u8], parser: Option<&dyn Parser>) -> (Vec<u8>, Vec<u8>) {
    let body = b.strip_suffix(b"\n").unwrap_or(b);
    let first = &body[..body.iter().position(|&c| c == b'\n').unwrap_or(body.len())];
    let last = &body[body.iter().rposition(|&c| c == b'\n').map_or(0, |k| k + 1)..];
    let cut = |l: &[u8]| {
        let mut x = match parser { Some(p) => p.excerpt(l, LINE_MAX), None => l[..l.len().min(LINE_MAX)].to_vec() };
        x.truncate(LINE_MAX);
        x
    };
    (cut(first), cut(last))
}

/// Input cut into blocks while it is read: the same cut points as `blocks` on the whole input.
struct BlockReader<R> { r: R, block: usize, carry: Vec<u8> }

impl<R: Read> BlockReader<R> {
    fn next(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        let b = self.block.max(1);
        let mut buf = std::mem::take(&mut self.carry);
        // one byte past the block tells whether this is the last one (a last block is not cut at a line end)
        if buf.len() <= b { buf.reserve_exact(b + 1 - buf.len()); (&mut self.r).take((b + 1 - buf.len()) as u64).read_to_end(&mut buf)?; }
        if buf.is_empty() { return Ok(None) }
        if buf.len() <= b { return Ok(Some(buf)) }
        let e = buf[..b].iter().rposition(|&c| c == b'\n').map_or(b, |k| k + 1);
        self.carry = buf.split_off(e);
        Ok(Some(buf))
    }
}

/// Counts the bytes written: frame offsets for the index.
struct Counted<W> { w: W, n: u64 }

impl<W: Write> Counted<W> {
    fn put(&mut self, b: &[u8]) -> Result<(), Error> { self.n += b.len() as u64; Ok(self.w.write_all(b)?) }
    fn frame(&mut self, kind: u8, body: &[&[u8]]) -> Result<(), Error> {
        self.put(&[kind])?;
        self.put(&(body.iter().map(|b| b.len()).sum::<usize>() as u64).to_le_bytes())?;
        for b in body { self.put(b)? }
        Ok(())
    }
}

/// A block on its way to the writer: the dictionary increment that goes before it, then the block itself.
struct Coded { inc: Option<Vec<u8>>, head: Vec<u8>, code: Vec<u8>, entry: Vec<u8> }

/// What the block header and the index keep of a raw block: length, line count, crc, first and last lines.
struct Meta { len: u64, nl: u64, crc: u32, edges: (Vec<u8>, Vec<u8>) }

/// A block for a worker: the template payload with its sections, or the raw block when it was not parsed.
enum Body { Parsed((Vec<u8>, Vec<(usize, String)>)), Raw(Vec<u8>) }

/// A block on its way to a worker: what it keeps of the raw block, its body, the dictionary increment that goes
/// before it, and the dictionary as it stood after its parse.
struct Pending { meta: Meta, body: Body, inc: Option<Vec<u8>>, dict: Arc<Vec<Vec<u8>>> }

/// `parser`: None codes every block raw (no templates, no dictionary).
pub fn compress(data: &[u8], mask: u32, tbits: u32, threads: usize, block: usize, parser: Option<&dyn Parser>) -> Vec<u8> {
    let mut out = Vec::new();
    compress_stream(data, &mut out, mask, tbits, threads, block, parser).unwrap_or_else(|e| panic!("{e}"));
    out
}

/// Streaming writer. Templates are parsed in order on this thread (the dictionary grows block by block), blocks
/// are coded on `threads` workers and written in order; a few blocks are in memory at a time. Returns the input length.
pub fn compress_stream(r: impl Read, w: impl Write, mask: u32, tbits: u32, threads: usize, block: usize, parser: Option<&dyn Parser>) -> Result<u64, Error> {
    let mut rd = BlockReader { r, block, carry: Vec::new() };
    let mut first = rd.next()?;
    let multi = !rd.carry.is_empty();
    let use_dict = multi && parser.is_some();
    let mut out = Counted { w, n: 0 };
    out.put(MAGIC)?;
    out.put(&[4, use_dict as u8 | (use_dict as u8) << 1])?;
    out.put(&mask.to_le_bytes())?;
    out.put(&[tbits as u8])?;
    out.put(&(block as u64).to_le_bytes())?;
    let mut dict = tmpl::Dict::default();
    // the blocks see the dictionary as it stood after their own parse: they only reference ids below that
    let mut snap: Arc<Vec<Vec<u8>>> = Arc::new(Vec::new());
    // dictionary increments: one model across all of them
    let mut dm: Option<model::Predictor> = None;
    let mut nblocks = 0u32;
    let mut index = Vec::new();
    // what the block header and the index keep of the raw block; worked out next to the parse, after which a parsed
    // block is dropped: the job carries only its payload
    let meta = |b: &[u8]| -> Meta {
        let nl = b.iter().filter(|&&c| c == b'\n').count() as u64 + (!b.ends_with(b"\n")) as u64;
        // a single-block archive is always decoded whole: no edge lines needed
        let edges = if multi { edge_lines(b, parser) } else { (Vec::new(), Vec::new()) };
        Meta { len: b.len() as u64, nl, crc: crc32c(b), edges }
    };
    let next = || -> Result<Option<Pending>, Error> {
        let b = match first.take() { Some(b) => b, None => match rd.next()? { Some(b) => b, None => return Ok(None) } };
        let (m, p) = std::thread::scope(|sc| {
            let m = sc.spawn(|| meta(&b));
            let p = parser.and_then(|ps| tmpl::encode_sections_dict(&b, ps, if use_dict { Some(&mut dict) } else { None }));
            (m.join().unwrap(), p)
        });
        let mut inc = None;
        if dict.list.len() > snap.len() {
            let text = join(&dict.list[snap.len()..]);
            let dm = dm.get_or_insert_with(|| model::Predictor::new(mask, tbits, false));
            let mut e = coder::Encoder::new();
            code_into(dm, &text, &mut e);
            inc = Some([&((dict.list.len() - snap.len()) as u32).to_le_bytes()[..], &(text.len() as u64).to_le_bytes(), &e.finish()].concat());
            snap = Arc::new(dict.list.clone());
        }
        let body = match p { Some(p) => Body::Parsed(p), None => Body::Raw(b) };
        Ok(Some(Pending { meta: m, body, inc, dict: snap.clone() }))
    };
    let work = |Pending { meta, body, inc, dict }: Pending| -> Coded {
        let (m, pl, code, ids) = match body {
            Body::Parsed((p, s)) => {
                let ids = if use_dict { payload_ids(&p) } else { Vec::new() };
                let p = lead_ranks_by_trial(p, &s, mask, tbits);
                let c = compress_seg_dict(&p, mask, tbits, true, use_dict.then_some(dict));
                (1u8, p.len(), c, ids)
            }
            Body::Raw(b) => (0u8, b.len(), compress_seg(&b, mask, tbits, false), Vec::new()),
        };
        let head = [&[m][..], &meta.len.to_le_bytes(), &(pl as u64).to_le_bytes(), &meta.crc.to_le_bytes()].concat();
        // index entry without the frame offset, which is known only when the block is written
        let mut entry = Vec::new();
        entry.extend_from_slice(&meta.len.to_le_bytes());
        entry.extend_from_slice(&meta.nl.to_le_bytes());
        entry.extend_from_slice(&(ids.len() as u32).to_le_bytes());
        let mut prev = 0u32;
        for (i, &(t, _)) in ids.iter().enumerate() { put_varint(&mut entry, (t - if i == 0 { 0 } else { prev + 1 }) as u64); prev = t }
        for &(_, n) in &ids { put_varint(&mut entry, n) }
        let (f, l) = meta.edges;
        for x in [f, l] { entry.extend_from_slice(&(x.len() as u32).to_le_bytes()); entry.extend_from_slice(&x) }
        Coded { inc, head, code, entry }
    };
    let mut written = 0u64;
    pipeline(threads, next, work, |c: Coded| {
        if let Some(inc) = &c.inc { out.frame(K_DICT, &[inc])? }
        index.extend_from_slice(&out.n.to_le_bytes());
        index.extend_from_slice(&c.entry);
        written += u64::from_le_bytes(c.head[1..9].try_into().unwrap());
        nblocks += 1;
        out.frame(K_BLOCK, &[&c.head, &c.code])
    })?;
    let ioff = out.n;
    // the index is coded too (template id lists are most of it); its crc covers the coded body
    let raw_index = [&nblocks.to_le_bytes()[..], &index].concat();
    let index = [&(raw_index.len() as u64).to_le_bytes()[..], &compress_seg(&raw_index, mask, tbits.min(16), false)].concat();
    out.frame(K_INDEX, &[&index])?;
    let ilen = out.n - ioff;
    out.put(&ioff.to_le_bytes())?;
    out.put(&ilen.to_le_bytes())?;
    out.put(&written.to_le_bytes())?;
    out.put(&crc32c(&index).to_le_bytes())?;
    out.put(TAIL)?;
    out.w.flush()?;
    Ok(written)
}

/// Bounds-checked little-endian reader.
struct Rd<'a> { b: &'a [u8], o: usize }
impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let e = self.o.checked_add(n).filter(|&e| e <= self.b.len()).ok_or("truncated lzcore archive")?;
        let s = &self.b[self.o..e];
        self.o = e;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, Error> { Ok(self.take(1)?[0]) }
    fn u32(&mut self) -> Result<u32, Error> { Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap())) }
    fn u64(&mut self) -> Result<usize, Error> { Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()) as usize) }
    fn varint(&mut self) -> Result<u64, Error> {
        let mut x = 0u64;
        for s in (0..64).step_by(7) {
            let b = self.u8()?;
            x |= ((b & 0x7F) as u64) << s;
            if b < 0x80 { return Ok(x) }
        }
        Err("bad varint".into())
    }
}

pub struct Header { pub dict: bool, pub counts: bool, pub mask: u32, pub tbits: u32, pub block: usize }

fn header(r: &mut Rd) -> Result<Header, Error> {
    if r.take(4)? != MAGIC { return Err("not an lzcore archive".into()) }
    if r.u8()? != 4 { return Err("unknown lzcore format version".into()) }
    let flags = r.u8()?;
    let h = Header { dict: flags & 1 != 0, counts: flags & 2 != 0, mask: r.u32()?, tbits: r.u8()? as u32, block: r.u64()? };
    if flags & !3 != 0 { return Err("unknown header flags".into()) }
    if h.mask == 0 || h.mask & !model::ALL_MODELS != 0 { return Err("unknown model set".into()) }
    if !(model::TBITS_MIN..=model::TBITS_LIMIT).contains(&h.tbits) { return Err("table size out of range".into()) }
    if h.block == 0 || h.block > MAX_BLOCK { return Err("block size out of range".into()) }
    Ok(h)
}

/// A block frame: mode, input length, payload length, crc, coded bytes.
type Job<'a> = (u8, usize, usize, u32, &'a [u8]);

/// Header, the whole template dictionary and the block frames, in order; blocks are not decoded.
fn load(blob: &[u8]) -> Result<(Header, Arc<Vec<Vec<u8>>>, Vec<Job<'_>>), Error> {
    let mut r = Rd { b: blob, o: 0 };
    let h = header(&mut r)?;
    let mut dict: Vec<Vec<u8>> = Vec::new();
    let mut dm = model::Predictor::new(h.mask, h.tbits, false);
    let mut jobs = Vec::new();
    loop {
        let kind = r.u8()?;
        let len = r.u64()?;
        let body = r.take(len)?;
        let mut f = Rd { b: body, o: 0 };
        match kind {
            K_DICT => {
                let (n, tl) = (f.u32()? as usize, f.u64()?);
                let text = decode_from(&mut dm, f.take(body.len() - f.o)?, tl)?;
                let mut add: Vec<Vec<u8>> = text.split(|&b| b == b'\n').map(|l| l.to_vec()).collect();
                if add.pop().as_deref() != Some(&b""[..]) || add.len() != n { return Err("corrupt dictionary increment".into()) }
                dict.extend(add);
            }
            K_BLOCK => {
                let (m, n, pl, crc) = (f.u8()?, f.u64()?, f.u64()?, f.u32()?);
                if n > h.block { return Err("block longer than the block size".into()) }
                jobs.push((m, n, pl, crc, &body[f.o..]));
            }
            K_INDEX => break,
            _ => return Err("unknown frame".into()),
        }
    }
    Ok((h, Arc::new(dict), jobs))
}

fn decode_block(h: &Header, d: &Arc<Vec<Vec<u8>>>, &(m, n, pl, crc, c): &Job) -> Result<Vec<u8>, Error> {
    let raw = match m {
        0 => decompress_seg(c, pl, h.mask, h.tbits, false)?,
        1 => {
            let p = decompress_seg_dict(c, pl, h.mask, h.tbits, true, h.dict.then(|| d.clone()))?;
            tmpl::decode_sized(&p, d, n).map_err(|e| format!("corrupt template payload: {e}"))?
        }
        _ => return Err("unknown block mode".into()),
    };
    if raw.len() != n || crc32c(&raw) != crc { return Err("block checksum mismatch".into()) }
    Ok(raw)
}

pub fn decompress(blob: &[u8], threads: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    decompress_stream(blob, &mut out, threads)?;
    Ok(out)
}

/// Streaming reader: frames in file order, dictionary increments as they come, blocks decoded on `threads`
/// workers and written in order. Checks every block, the index checksum and the total length in the tail.
pub fn decompress_stream(mut r: impl Read, w: impl Write, threads: usize) -> Result<u64, Error> {
    let io = |e: std::io::Error| if e.kind() == std::io::ErrorKind::UnexpectedEof { Error::from("truncated lzcore archive") } else { Error::from(e) };
    let mut hb = [0u8; 19];
    r.read_exact(&mut hb).map_err(io)?;
    let h = header(&mut Rd { b: &hb, o: 0 })?;
    let mut dict: Vec<Vec<u8>> = Vec::new();
    let mut snap: Arc<Vec<Vec<u8>>> = Arc::new(Vec::new());
    let mut dm: Option<model::Predictor> = None;
    let mut index: Option<Vec<u8>> = None;
    let mut out = Counted { w, n: 0 };
    let next = || -> Result<Option<(Vec<u8>, Arc<Vec<Vec<u8>>>)>, Error> {
        loop {
            let mut fh = [0u8; 9];
            r.read_exact(&mut fh).map_err(io)?;
            let len = u64::from_le_bytes(fh[1..].try_into().unwrap());
            let mut body = Vec::new();
            (&mut r).take(len).read_to_end(&mut body).map_err(io)?;
            if body.len() as u64 != len { return Err("truncated lzcore archive".into()) }
            match fh[0] {
                K_DICT => {
                    let mut f = Rd { b: &body, o: 0 };
                    let (n, tl) = (f.u32()? as usize, f.u64()?);
                    let dm = dm.get_or_insert_with(|| model::Predictor::new(h.mask, h.tbits, false));
                    let text = decode_from(dm, &body[f.o..], tl)?;
                    let mut add: Vec<Vec<u8>> = text.split(|&b| b == b'\n').map(|l| l.to_vec()).collect();
                    if add.pop().as_deref() != Some(&b""[..]) || add.len() != n { return Err("corrupt dictionary increment".into()) }
                    dict.extend(add);
                    snap = Arc::new(dict.clone());
                }
                K_BLOCK => return Ok(Some((body, snap.clone()))),
                K_INDEX => { index = Some(body); return Ok(None) }
                _ => return Err("unknown frame".into()),
            }
        }
    };
    let work = |(body, d): (Vec<u8>, Arc<Vec<Vec<u8>>>)| -> Result<Vec<u8>, Error> {
        let mut f = Rd { b: &body, o: 0 };
        let (m, n, pl, crc) = (f.u8()?, f.u64()?, f.u64()?, f.u32()?);
        if n > h.block { return Err("block longer than the block size".into()) }
        decode_block(&h, &d, &(m, n, pl, crc, &body[f.o..]))
    };
    pipeline(threads, next, work, |raw: Result<Vec<u8>, Error>| out.put(&raw?))?;
    let index = index.ok_or("missing lzcore index")?;
    let mut tb = [0u8; TAIL_LEN];
    r.read_exact(&mut tb).map_err(io)?;
    let mut t = Rd { b: &tb, o: 0 };
    let (_, ilen, total, crc) = (t.u64()?, t.u64()?, t.u64()?, t.u32()?);
    if &tb[TAIL_LEN - 4..] != TAIL { return Err("missing lzcore tail".into()) }
    if ilen != 9 + index.len() || crc32c(&index) != crc { return Err("index checksum mismatch".into()) }
    if total as u64 != out.n { return Err("input length mismatch".into()) }
    out.w.flush()?;
    Ok(out.n)
}

/// An archive opened for reading block by block: header, template dictionary, block frames (not decoded).
pub struct Archive<'a> { pub header: Header, pub dict: Arc<Vec<Vec<u8>>>, jobs: Vec<Job<'a>> }

impl<'a> Archive<'a> {
    pub fn open(blob: &'a [u8]) -> Result<Self, Error> { let (header, dict, jobs) = load(blob)?; Ok(Archive { header, dict, jobs }) }
    pub fn blocks(&self) -> usize { self.jobs.len() }
    /// 0 raw, 1 template payload.
    pub fn mode(&self, k: usize) -> u8 { self.jobs[k].0 }
    /// The original bytes of block `k`, checked against its crc.
    pub fn decode(&self, k: usize) -> Result<Vec<u8>, Error> { decode_block(&self.header, &self.dict, &self.jobs[k]) }
    /// Templates of template block `k` and the number of lines of each, from the start of its payload only
    /// (header, templates, lead column, template ids): the columns are not decoded.
    pub fn template_counts(&self, k: usize) -> Result<(Vec<Vec<u8>>, Vec<u64>), Error> {
        let &(_, _, pl, _, c) = &self.jobs[k];
        let mut pr = model::Predictor::new(self.header.mask, self.header.tbits, true);
        if self.header.dict { pr.set_dict(self.dict.clone()) }
        let pre = decode_until(&mut pr, c, pl, true)?;
        Ok(tmpl::template_counts(&pre, &self.dict)?)
    }
}

/// `counts`: lines per template, same order as `templates`; empty in archives without flag bit 1.
pub struct BlockInfo { pub offset: usize, pub len: usize, pub lines: u64, pub templates: Vec<u32>, pub counts: Vec<u64>, pub first: Vec<u8>, pub last: Vec<u8> }

/// Header and index from the tail, without touching the blocks.
pub fn read_index(blob: &[u8]) -> Result<(Header, usize, Vec<BlockInfo>), Error> {
    let h = header(&mut Rd { b: blob, o: 0 })?;
    if blob.len() < TAIL_LEN || &blob[blob.len() - 4..] != TAIL { return Err("missing lzcore tail".into()) }
    let mut t = Rd { b: blob, o: blob.len() - TAIL_LEN };
    let (ioff, ilen, total, crc) = (t.u64()?, t.u64()?, t.u64()?, t.u32()?);
    let mut r = Rd { b: blob, o: ioff };
    if r.u8()? != K_INDEX { return Err("bad index offset".into()) }
    let bl = r.u64()?;
    let body = r.take(bl)?;
    if 9 + body.len() != ilen || crc32c(body) != crc { return Err("index checksum mismatch".into()) }
    let mut f = Rd { b: body, o: 0 };
    let n = f.u64()?;
    let body = decompress_seg(&body[8..], n, h.mask, h.tbits.min(16), false)?;
    let mut f = Rd { b: &body, o: 0 };
    let n = f.u32()? as usize;
    let mut out = Vec::with_capacity(n.min(1 << 16));
    for _ in 0..n {
        let (offset, len, lines) = (f.u64()?, f.u64()?, f.u64()? as u64);
        let nt = f.u32()? as usize;
        let mut templates = Vec::with_capacity(nt.min(1 << 16));
        let mut prev: Option<u32> = None;
        for _ in 0..nt {
            let g = u32::try_from(f.varint()?).map_err(|_| "bad template id in the index")?;
            let t = match prev { None => Some(g), Some(p) => p.checked_add(1).and_then(|p| p.checked_add(g)) }.ok_or("bad template id in the index")?;
            templates.push(t);
            prev = Some(t);
        }
        let counts = if h.counts { (0..nt).map(|_| f.varint()).collect::<Result<Vec<_>, _>>()? } else { Vec::new() };
        let fl = f.u32()? as usize;
        let first = f.take(fl)?.to_vec();
        let ll = f.u32()? as usize;
        let last = f.take(ll)?.to_vec();
        out.push(BlockInfo { offset, len, lines, templates, counts, first, last });
    }
    Ok((h, total, out))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn block_reader_cuts_like_blocks() {
        let d = logs(700);
        let long = [&b"x"[..]; 300].concat();
        for data in [&d[..], b"", b"a", b"\n", b"ab\ncd", &long, &[&long[..], b"\n", &d[..500]].concat()] {
            for bl in [1, 2, 3, 64, 100, 299, 300, 301, 4096, 1 << 20] {
                let mut rd = BlockReader { r: Trickle(data, 0), block: bl, carry: Vec::new() };
                let mut got = Vec::new();
                while let Some(b) = rd.next().unwrap() { got.push(b) }
                assert_eq!(got, blocks(data, bl).iter().map(|b| b.to_vec()).collect::<Vec<_>>(), "block {bl}");
            }
        }
    }

    #[test]
    fn raw_roundtrip_without_a_parser() {
        let d = logs(1500);
        for bl in [4 << 10, 1 << 20] {
            let c = compress(&d, model::ALL_MODELS, 16, 2, bl, None);
            assert_eq!(decompress(&c, 2).unwrap(), d);
            let a = Archive::open(&c).unwrap();
            assert!(!a.header.dict && (0..a.blocks()).all(|k| a.mode(k) == 0));
        }
    }
}
