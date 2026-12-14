//! The archives in `tests/vectors` decode to their inputs, and compressing the inputs gives the same bytes.
use std::path::PathBuf;

use lzcore::Options;
use lzcore_logs::LogParser;

fn dir() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/vectors") }

#[test]
fn vectors() {
    let mut n = 0;
    for e in std::fs::read_dir(dir()).unwrap() {
        let p = e.unwrap().path();
        if p.extension().and_then(|x| x.to_str()) != Some("lzc") { continue }
        let input = std::fs::read(p.with_extension("in")).unwrap();
        let archive = std::fs::read(&p).unwrap();
        let flags = std::fs::read_to_string(p.with_extension("flags")).unwrap();
        let f: Vec<&str> = flags.split_whitespace().collect();
        let mut o = if f.contains(&"--max") { Options::max() } else { Options::default() };
        if let Some(i) = f.iter().position(|&x| x == "--block") { o.block_size = (f[i + 1].parse::<f64>().unwrap() * (1 << 20) as f64) as usize }
        o.threads = 2;
        let parser: Option<&dyn lzcore::Parser> = if f.contains(&"--raw") { None } else { Some(&LogParser) };
        assert_eq!(lzcore::decompress(&archive, 2).unwrap(), input, "{}: decode", p.display());
        assert!(lzcore::compress(&input, &o, parser) == archive, "{}: encode", p.display());
        n += 1;
    }
    assert!(n >= 7, "only {n} vectors found");
}
