//! Binary arithmetic coder. Probabilities are 12-bit (p = P(bit = 1) * 4096, in 1..=4095) or 16-bit for nearly
//! certain decisions; the split is computed exactly in 64 bits.

pub struct Encoder {
    x1: u32,
    x2: u32,
    pub out: Vec<u8>,
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Encoder {
    pub fn new() -> Self {
        Encoder { x1: 0, x2: u32::MAX, out: Vec::new() }
    }

    #[inline]
    pub fn encode(&mut self, bit: u32, p: u32) {
        let xmid = self.x1 + (((self.x2 - self.x1) as u64 * p as u64) >> 12) as u32;
        if bit != 0 { self.x2 = xmid } else { self.x1 = xmid + 1 }
        self.flush();
    }

    /// Like `encode`, with a 16-bit probability (1..=65535) for decisions that are nearly certain.
    #[inline]
    pub fn encode16(&mut self, bit: u32, p: u32) {
        let xmid = self.x1 + (((self.x2 - self.x1) as u64 * p as u64) >> 16) as u32;
        if bit != 0 { self.x2 = xmid } else { self.x1 = xmid + 1 }
        self.flush();
    }

    #[inline]
    fn flush(&mut self) {
        while (self.x1 ^ self.x2) & 0xff00_0000 == 0 {
            self.out.push((self.x2 >> 24) as u8);
            self.x1 <<= 8;
            self.x2 = (self.x2 << 8) | 255;
        }
    }

    pub fn finish(mut self) -> Vec<u8> {
        // any value in [x1, x2] decodes correctly; x1 written in full is the simplest choice
        self.out.extend_from_slice(&self.x1.to_be_bytes());
        self.out
    }
}

pub struct Decoder<'a> {
    x1: u32,
    x2: u32,
    x: u32,
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        let mut d = Decoder { x1: 0, x2: u32::MAX, x: 0, buf, pos: 0 };
        for _ in 0..4 { d.x = (d.x << 8) | d.next() }
        d
    }

    /// The decoder has read past the end of its input: a valid stream never does (the encoder writes every byte the
    /// decoder shifts in), so the stream is corrupt.
    pub fn overrun(&self) -> bool { self.pos > self.buf.len() }

    #[inline]
    fn next(&mut self) -> u32 {
        let b = self.buf.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        b as u32
    }

    #[inline]
    pub fn decode(&mut self, p: u32) -> u32 {
        let xmid = self.x1 + (((self.x2 - self.x1) as u64 * p as u64) >> 12) as u32;
        self.split(xmid)
    }

    #[inline]
    pub fn decode16(&mut self, p: u32) -> u32 {
        let xmid = self.x1 + (((self.x2 - self.x1) as u64 * p as u64) >> 16) as u32;
        self.split(xmid)
    }

    #[inline]
    fn split(&mut self, xmid: u32) -> u32 {
        let bit = (self.x <= xmid) as u32;
        if bit != 0 { self.x2 = xmid } else { self.x1 = xmid + 1 }
        while (self.x1 ^ self.x2) & 0xff00_0000 == 0 {
            self.x1 <<= 8;
            self.x2 = (self.x2 << 8) | 255;
            self.x = (self.x << 8) | self.next();
        }
        bit
    }
}
