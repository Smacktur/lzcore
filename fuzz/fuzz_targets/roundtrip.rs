//! Any input compresses and decompresses to itself, with and without the log parser.
#![no_main]
use libfuzzer_sys::fuzz_target;
use lzcore::Options;

fuzz_target!(|data: &[u8]| {
    let o = Options { block_size: 4096, threads: 1, table_bits: 10, ..Options::default() };
    for parser in [None, Some(&lzcore_logs::LogParser as &dyn lzcore::Parser)] {
        let c = lzcore::compress(data, &o, parser);
        assert_eq!(lzcore::decompress(&c, 1).unwrap(), data);
    }
});
