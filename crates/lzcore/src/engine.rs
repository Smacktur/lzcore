//! The coding loops shared by every format: one model per segment, the arithmetic coder, thread helpers.
use std::sync::Arc;
use crate::{coder, model};

pub fn compress_seg(data: &[u8], mask: u32, tbits: u32, records: bool) -> Vec<u8> { compress_seg_dict(data, mask, tbits, records, None) }

pub fn compress_seg_dict(data: &[u8], mask: u32, tbits: u32, records: bool, dict: Option<Arc<Vec<Vec<u8>>>>) -> Vec<u8> {
    let mut p = model::Predictor::new(mask, tbits, records);
    if let Some(d) = dict { p.set_dict(d) }
    let mut e = coder::Encoder::new();
    code_into(&mut p, data, &mut e);
    e.finish()
}

/// The encoder loop: codes `data` with predictor `p` (which may already be warm) into `e`.
pub fn code_into(p: &mut model::Predictor, data: &[u8], e: &mut coder::Encoder) {
    let mut i = 0;
    while i < data.len() {
        let mut skip = 0;
        while let Some(q) = p.hit_offer() {
            let hit = p.offer_bit(&data[i..]);
            e.encode16(hit as u32, q);
            if let Some(v) = p.hit_done(hit) { skip = v.len(); break }
        }
        if skip > 0 { i += skip; continue }
        let c = data[i];
        i += 1;
        for k in (0..8).rev() {
            let bit = (c >> k) as u32 & 1;
            if let Some(f) = p.forced_bit() {
                assert_eq!(f, bit, "payload does not follow its grammar");
                p.skip_bit(bit);
                continue;
            }
            let q = p.p();
            if p.lane16() { e.encode16(bit, q) } else { e.encode(bit, q >> 4) }
            p.update(bit);
        }
    }
}

pub fn decompress_seg(blob: &[u8], n: usize, mask: u32, tbits: u32, records: bool) -> Result<Vec<u8>, crate::Error> { decompress_seg_dict(blob, n, mask, tbits, records, None) }

pub fn decompress_seg_dict(blob: &[u8], n: usize, mask: u32, tbits: u32, records: bool, dict: Option<Arc<Vec<Vec<u8>>>>) -> Result<Vec<u8>, crate::Error> {
    let mut p = model::Predictor::new(mask, tbits, records);
    if let Some(d) = dict { p.set_dict(d) }
    decode_from(&mut p, blob, n)
}

/// The decoder loop with a given (possibly warm) predictor: the `n` bytes after what `p` has already seen.
pub fn decode_from(p: &mut model::Predictor, blob: &[u8], n: usize) -> Result<Vec<u8>, crate::Error> { decode_until(p, blob, n, false) }

/// With `ids_only`, stops once the template id section of a template payload has been decoded (`lzcore grep
/// --fast-count`): returns that prefix of the payload. Fails when the coded bytes run out first (corrupt input).
pub fn decode_until(p: &mut model::Predictor, blob: &[u8], n: usize, ids_only: bool) -> Result<Vec<u8>, crate::Error> {
    let start = p.buf.len();
    let n = start + n;
    // lengths come from the archive: do not trust them for the allocation
    p.buf.reserve(n.saturating_sub(start).min(blob.len().saturating_mul(16)).min(64 << 20));
    let mut d = coder::Decoder::new(blob);
    while p.buf.len() < n {
        if ids_only && p.ids_done() { break }
        if d.overrun() { return Err("corrupt coded data".into()) }
        let mut got = false;
        while let Some(q) = p.hit_offer() {
            let hit = d.decode16(q) != 0;
            if p.hit_done(hit).is_some() { got = true; break }
        }
        if got { continue }
        for _ in 0..8 {
            if let Some(f) = p.forced_bit() { p.skip_bit(f); continue }
            let q = p.p();
            let bit = if p.lane16() { d.decode16(q) } else { d.decode(q >> 4) };
            p.update(bit);
        }
    }
    if d.overrun() { return Err("corrupt coded data".into()) }
    Ok(p.buf[start..].to_vec())
}

/// Runs f over items on up to `threads` OS threads, results in input order.
pub fn par_map<T: Sync, R: Send>(items: &[T], threads: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut res: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
    let slots = std::sync::Mutex::new(&mut res);
    std::thread::scope(|sc| {
        for _ in 0..threads.max(1).min(items.len()) {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= items.len() { break }
                let r = f(&items[i]);
                slots.lock().unwrap()[i] = Some(r);
            });
        }
    });
    res.into_iter().map(|r| r.unwrap()).collect()
}

/// Ordered pipeline: `next` yields jobs on this thread, `work` runs them on `threads` workers, `sink` gets the results
/// in job order. At most threads + 2 jobs are in flight, so memory stays bounded on any input length.
pub fn pipeline<J: Send, R: Send>(
    threads: usize,
    mut next: impl FnMut() -> Result<Option<J>, crate::Error>,
    work: impl Fn(J) -> R + Sync,
    mut sink: impl FnMut(R) -> Result<(), crate::Error>,
) -> Result<(), crate::Error> {
    use std::sync::mpsc;
    let t = threads.max(1);
    let limit = t + 2;
    let (jtx, jrx) = mpsc::channel::<(usize, J)>();
    let jrx = std::sync::Mutex::new(jrx);
    let (rtx, rrx) = mpsc::channel::<(usize, Option<R>)>();
    std::thread::scope(|sc| {
        for _ in 0..t {
            let (rtx, jrx, work) = (rtx.clone(), &jrx, &work);
            sc.spawn(move || loop {
                let job = jrx.lock().unwrap().recv();
                let Ok((k, j)) = job else { break };
                // a panicking job is reported, not lost: the writer would wait for it forever
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(j))).ok();
                if rtx.send((k, r)).is_err() { break }
            });
        }
        drop(rtx);
        let mut ready = std::collections::BTreeMap::new();
        let (mut sent, mut done) = (0usize, 0usize);
        let mut run = || -> Result<(), crate::Error> {
            let mut fin = false;
            while !fin || done < sent {
                if !fin && sent - done < limit {
                    match next()? {
                        Some(j) => { jtx.send((sent, j)).map_err(|_| "worker pool is gone")?; sent += 1 }
                        None => fin = true,
                    }
                    continue;
                }
                let (k, r) = rrx.recv().map_err(|_| "worker pool is gone")?;
                ready.insert(k, r.ok_or("a worker panicked")?);
                while let Some(r) = ready.remove(&done) { sink(r)?; done += 1 }
            }
            Ok(())
        };
        let res = run();
        drop(jtx);
        res
    })
}

/// With a lead column, code the first eighth of its values both as text and as ranks and keep the smaller
/// ("L<col>r" in the payload header selects ranks). The trial codes the header and the lead prefix only.
pub fn lead_ranks_by_trial(p: Vec<u8>, secs: &[(usize, String)], mask: u32, tbits: u32) -> Vec<u8> {
    let Some(k) = secs.iter().position(|s| s.1.starts_with("lead col")) else { return p };
    let (start, end) = (secs[k].0, secs.get(k + 1).map_or(p.len(), |s| s.0));
    let cut = start + (end - start) / 8;
    let cut = p[cut..].iter().position(|&b| b == b'\n').map_or(p.len(), |j| cut + j + 1);
    let h = p.iter().position(|&b| b == b'\n').unwrap_or(p.len());
    let Some(t) = String::from_utf8_lossy(&p[..h]).split(' ').position(|f| f.starts_with('L')) else { return p };
    let head: Vec<String> = String::from_utf8_lossy(&p[..h]).split(' ').enumerate().map(|(i, f)| if i == t { format!("{f}r") } else { f.to_string() }).collect();
    // the trial skips the template text: "<lines> 0 ..." in its header, then the lead prefix
    let trial = |hd: &[String]| {
        let mut t: Vec<String> = hd.to_vec();
        t[1] = "0".to_string();
        let mut b = t.join(" ").into_bytes();
        b.push(b'\n');
        b.extend_from_slice(&p[start..cut]);
        compress_seg(&b, mask, tbits, true).len()
    };
    let plain: Vec<String> = String::from_utf8_lossy(&p[..h]).split(' ').map(|f| f.to_string()).collect();
    if trial(&head) >= trial(&plain) { return p }
    let mut q = head.join(" ").into_bytes();
    q.extend_from_slice(&p[h..]);
    q
}
