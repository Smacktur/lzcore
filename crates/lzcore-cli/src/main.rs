//! The lzcore command line tool: compress, decompress, search, inspect.
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use clap::{Args, Parser, Subcommand};
use lzcore::{container, model, Error, Options};
use lzcore_logs::{grep, timeparse, LogParser};

#[derive(Parser)]
#[command(name = "lzcore", version, about = "Log compressor with search over the compressed archive")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Compress a file ("-" reads stdin, writes stdout)
    #[command(visible_alias = "c")]
    Compress {
        input: PathBuf,
        output: PathBuf,
        #[command(flatten)]
        opt: CompressArgs,
    },
    /// Decompress an archive ("-" reads stdin, writes stdout)
    #[command(visible_alias = "d")]
    Decompress {
        input: PathBuf,
        output: PathBuf,
        #[arg(short = 't', long)]
        threads: Option<usize>,
    },
    /// Print lines that contain a fixed string, decoding only the blocks that can match
    Grep {
        archive: PathBuf,
        /// Fixed string (not a regex); empty matches every line
        pattern: String,
        /// Start of the time window: "YYYY-MM-DD[ HH:MM[:SS]]" or epoch seconds
        #[arg(long)]
        from: Option<String>,
        /// End of the time window, same forms as --from
        #[arg(long)]
        to: Option<String>,
        /// Print the number of matching lines
        #[arg(long, conflicts_with = "fast_count")]
        count: bool,
        /// Count lines whose template contains the pattern, from the index only. A lower bound: matches inside
        /// variable values (ids, numbers, JSON values) are not counted
        #[arg(long)]
        fast_count: bool,
        /// Print how much would be decoded and stop
        #[arg(long)]
        estimate: bool,
        #[arg(short = 't', long)]
        threads: Option<usize>,
    },
    /// Print the archive index as JSON lines
    Info { archive: PathBuf },
    /// Compress and decompress in memory, print ratio and speed as JSON
    Bench {
        input: PathBuf,
        #[command(flatten)]
        opt: CompressArgs,
    },
}

#[derive(Args)]
struct CompressArgs {
    /// Worker threads [default: CPU count, at most 8]
    #[arg(short = 't', long)]
    threads: Option<usize>,
    /// Block size in MB [default: 32]
    #[arg(long, value_name = "MB", conflicts_with = "fast")]
    block: Option<f64>,
    /// 16 MB blocks: faster queries, slightly larger archive
    #[arg(long)]
    fast: bool,
    /// Larger model tables: smaller archive, 8x the memory per thread
    #[arg(long, conflicts_with = "table_bits")]
    max: bool,
    /// log2 of the model table size
    #[arg(long, value_parser = clap::value_parser!(u32).range(10..=22))]
    table_bits: Option<u32>,
    /// Code lines as plain text, without templates
    #[arg(long)]
    raw: bool,
    /// Context models in use: "all", "all-a,b" or "a,b" (for ablation studies)
    #[arg(long, hide = true, default_value = "all")]
    models: String,
}

impl CompressArgs {
    fn options(&self) -> Result<Options, Error> {
        let mut o = if self.fast { Options::fast() } else if self.max { Options::max() } else { Options::default() };
        if let Some(t) = self.threads { o.threads = t.max(1) }
        if let Some(b) = self.block {
            if b.is_nan() || b <= 0.0 { return Err("--block must be positive".into()) }
            o.block_size = (b * (1 << 20) as f64) as usize;
            if o.block_size > container::MAX_BLOCK { return Err("--block is at most 4096 MB".into()) }
        }
        if let Some(t) = self.table_bits { o.table_bits = t }
        o.models = parse_models(&self.models)?;
        Ok(o)
    }

    fn parser(&self) -> Option<&'static dyn lzcore::Parser> { if self.raw { None } else { Some(&LogParser) } }
}

fn parse_models(s: &str) -> Result<u32, Error> {
    let idx = |n: &str| model::MODEL_NAMES.iter().position(|&m| m == n).ok_or_else(|| Error::from(format!("unknown model {n}")));
    if let Some(rest) = s.strip_prefix("all") {
        let mut m = model::ALL_MODELS;
        for n in rest.trim_start_matches('-').split(',').filter(|x| !x.is_empty()) { m &= !(1 << idx(n)?) }
        Ok(m)
    } else {
        s.split(',').try_fold(0, |m, n| Ok(m | 1 << idx(n)?))
    }
}

fn default_threads() -> usize { Options::default().threads }

fn reader(p: &PathBuf) -> Result<Box<dyn Read>, Error> {
    Ok(if p.as_os_str() == "-" {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?)
    })
}

fn writer(p: &PathBuf) -> Result<Box<dyn Write>, Error> {
    Ok(if p.as_os_str() == "-" {
        Box::new(std::io::stdout().lock())
    } else {
        Box::new(std::fs::File::create(p).map_err(|e| format!("{}: {e}", p.display()))?)
    })
}

fn read_all(p: &PathBuf) -> Result<Vec<u8>, Error> {
    let mut v = Vec::new();
    reader(p)?.read_to_end(&mut v)?;
    Ok(v)
}

fn run(cmd: Cmd) -> Result<(), Error> {
    match cmd {
        Cmd::Compress { input, output, opt } => {
            let r = BufReader::with_capacity(1 << 20, reader(&input)?);
            let mut w = BufWriter::with_capacity(1 << 20, writer(&output)?);
            lzcore::compress_stream(r, &mut w, &opt.options()?, opt.parser())?;
            w.flush()?;
        }
        Cmd::Decompress { input, output, threads } => {
            let r = BufReader::with_capacity(1 << 20, reader(&input)?);
            let mut w = BufWriter::with_capacity(1 << 20, writer(&output)?);
            lzcore::decompress_stream(r, &mut w, threads.unwrap_or_else(default_threads))?;
            w.flush()?;
        }
        Cmd::Grep { archive, pattern, from, to, count, fast_count, estimate, threads } => {
            let tq = |s: Option<String>| -> Result<Option<(i64, i64)>, Error> {
                s.map(|s| timeparse::query_time(&s).ok_or_else(|| Error::from(format!("bad time {s:?}: use YYYY-MM-DD[ HH:MM[:SS]] or epoch seconds")))).transpose()
            };
            let (from, to) = (tq(from)?, tq(to)?);
            let q = grep::Query {
                pattern: pattern.as_bytes(),
                from: from.map(|x| x.0),
                to: to.map(|x| x.0),
                year: from.or(to).map_or(1970, |x| x.1),
                count,
                estimate,
                fast_count,
            };
            let blob = read_all(&archive)?;
            let mut w = BufWriter::new(std::io::stdout().lock());
            grep::grep(&blob, &q, threads.unwrap_or_else(default_threads), &mut w)?;
            w.flush()?;
        }
        Cmd::Info { archive } => {
            let blob = read_all(&archive)?;
            let (h, total, bs) = container::read_index(&blob)?;
            let mut w = BufWriter::new(std::io::stdout().lock());
            writeln!(w, "{{\"input\": {total}, \"archive\": {}, \"block\": {}, \"dictionary\": {}, \"table_bits\": {}, \"blocks\": {}}}", blob.len(), h.block, h.dict, h.tbits, bs.len())?;
            let q = |x: &[u8]| String::from_utf8_lossy(x).replace('\\', "\\\\").replace('"', "\\\"").replace(|c: char| c.is_control(), " ");
            for (k, b) in bs.iter().enumerate() {
                writeln!(w, "{{\"block\": {k}, \"offset\": {}, \"len\": {}, \"lines\": {}, \"templates\": {}, \"first\": \"{}\", \"last\": \"{}\"}}", b.offset, b.len, b.lines, b.templates.len(), q(&b.first), q(&b.last))?;
            }
            w.flush()?;
        }
        Cmd::Bench { input, opt } => {
            let o = opt.options()?;
            let inp = read_all(&input)?;
            let t = Instant::now();
            let c = lzcore::compress(&inp, &o, opt.parser());
            let te = t.elapsed().as_secs_f64();
            let t = Instant::now();
            let r = lzcore::decompress(&c, o.threads)?;
            let td = t.elapsed().as_secs_f64();
            let ok = r == inp;
            println!(
                "{{\"raw\": {}, \"size\": {}, \"cr\": {:.2}, \"enc_mbs\": {:.2}, \"dec_mbs\": {:.2}, \"ok\": {}}}",
                inp.len(), c.len(), inp.len() as f64 / c.len() as f64, inp.len() as f64 / te / 1e6, inp.len() as f64 / td / 1e6, ok
            );
            if !ok { return Err("round trip mismatch".into()) }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse().cmd) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lzcore: {e}");
            ExitCode::FAILURE
        }
    }
}
