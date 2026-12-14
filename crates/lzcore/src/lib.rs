//! lzcore: a context-mixing compressor for line-oriented machine text, with an archive format that can be
//! searched block by block.
//!
//! ```
//! use lzcore::Options;
//!
//! let text = b"081109 203615 INFO dfs.DataNode: Receiving block blk_38865049064139660\n".repeat(100);
//! let archive = lzcore::compress(&text, &Options::default(), None);
//! assert_eq!(lzcore::decompress(&archive, 1).unwrap(), text);
//! ```
//!
//! Pass a [`Parser`] (for logs, `lzcore_logs::LogParser`) to split lines into templates and variables; without
//! one, blocks are coded as plain text. Decoding never needs a parser.
//!
//! Layers, bottom up:
//! - `coder`: binary arithmetic coder.
//! - `model`: bit-level context-mixing predictor.
//! - `tmpl`: the record payload. A `Parser` splits lines into templates and variables; `tmpl` turns those
//!   records into columns and a text payload the model predicts well, and back.
//! - `engine`: the coding loops and thread helpers.
//! - `container`: the archive format (blocks, template dictionary, index).
pub mod coder;
pub mod container;
pub mod engine;
pub mod model;
mod schema;
pub mod tmpl;

use std::io::{Read, Write};

pub use tmpl::Parser;

/// An error while reading or writing an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(s: String) -> Self { Error(s) }
}

impl From<&str> for Error {
    fn from(s: &str) -> Self { Error(s.to_string()) }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self { Error(e.to_string()) }
}

/// Compression settings. The archive does not depend on `threads`.
#[derive(Debug, Clone)]
pub struct Options {
    /// Input bytes per block. Blocks are cut at line ends and decoded independently.
    pub block_size: usize,
    /// Worker threads.
    pub threads: usize,
    /// log2 of the model table size: memory per thread grows 2x per step.
    pub table_bits: u32,
    /// Bit set of the context models in use (`model::MODEL_NAMES`).
    pub models: u32,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            block_size: container::DEFAULT_BLOCK,
            threads: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(8),
            table_bits: model::TBITS_DEFAULT,
            models: model::ALL_MODELS,
        }
    }
}

impl Options {
    /// 16 MB blocks: queries decode less, archives are a few percent larger.
    pub fn fast() -> Self { Options { block_size: 16 << 20, ..Self::default() } }
    /// Larger model tables: 0.6-2.7% smaller archives, 8x the memory per thread.
    pub fn max() -> Self { Options { table_bits: model::TBITS_MAX, ..Self::default() } }

    fn check(&self) -> Result<(), Error> {
        if self.block_size == 0 || self.block_size > container::MAX_BLOCK { return Err("block size out of range".into()) }
        if !(model::TBITS_MIN..=model::TBITS_LIMIT).contains(&self.table_bits) { return Err("table size out of range".into()) }
        if self.models == 0 || self.models & !model::ALL_MODELS != 0 { return Err("unknown model set".into()) }
        Ok(())
    }
}

/// Compresses `data` into an archive.
///
/// Panics if `opt.block_size` is 0 or above `container::MAX_BLOCK`, or `opt.table_bits` is outside
/// `model::TBITS_MIN..=model::TBITS_LIMIT`.
pub fn compress(data: &[u8], opt: &Options, parser: Option<&dyn Parser>) -> Vec<u8> {
    opt.check().unwrap_or_else(|e| panic!("{e}"));
    container::compress(data, opt.models, opt.table_bits, opt.threads, opt.block_size, parser)
}

/// Compresses `r` into `w` while reading; a few blocks are in memory at a time. Returns the input length.
pub fn compress_stream(r: impl Read, w: impl Write, opt: &Options, parser: Option<&dyn Parser>) -> Result<u64, Error> {
    opt.check()?;
    container::compress_stream(r, w, opt.models, opt.table_bits, opt.threads, opt.block_size, parser)
}

/// Decompresses a whole archive. Every block is checked against its CRC-32C.
pub fn decompress(archive: &[u8], threads: usize) -> Result<Vec<u8>, Error> { container::decompress(archive, threads) }

/// Decompresses `r` into `w` while reading. Returns the output length.
pub fn decompress_stream(r: impl Read, w: impl Write, threads: usize) -> Result<u64, Error> {
    container::decompress_stream(r, w, threads)
}
