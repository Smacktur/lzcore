//! Any input: the readers return an error or the original bytes, never panic or abort.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = lzcore::decompress(data, 1);
    let _ = lzcore::decompress_stream(data, std::io::sink(), 2);
    let _ = lzcore::container::read_index(data);
    if let Ok(a) = lzcore::container::Archive::open(data) {
        for k in 0..a.blocks() {
            let _ = a.template_counts(k);
            let _ = a.decode(k);
        }
    }
});
