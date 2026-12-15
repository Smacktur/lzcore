# lzcore

[![ci](https://github.com/Smacktur/lzcore/actions/workflows/ci.yml/badge.svg)](https://github.com/Smacktur/lzcore/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/lzcore.svg)](https://crates.io/crates/lzcore)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

lzcore is a lossless compressor for logs and other line-oriented machine text. On 14 Loghub systems its
archives are 1.6x smaller than those of Denum and LogShrink run on the same files (geometric mean; 1.1x to 2.4x
per system), 1.5x smaller than the best whole-file results published for log compressors, and 3.5x smaller than
`zstd -19`. Decompression restores the input byte for byte. An archive is made of independent blocks with an
index, so a search decodes only the blocks that can match.

It is built for cold storage: logs that are kept for months and read rarely. It is slow, 2 to 20 MB/s per
machine, and is not meant for hot ingest or interactive search.

The archive format is a draft and may change before 1.0.

## Compression ratio

Original size divided by archive size, whole files from [Loghub](https://github.com/logpai/loghub). Higher is
better. Every archive was decompressed and compared byte for byte, except where noted.

| System | Size, MB | xz -9e | zstd -19 | CLP | Denum | LogShrink¹ | lzcore |
|---|---:|---:|---:|---:|---:|---:|---:|
| Android | 192 | 27.1 | 24.4 | 31.5 | 46.1 | 21.5 | 88.8 |
| Apache | 5 | 32.7 | 28.9 | 18.0 | 58.6 | 43.4 | 81.4 |
| BGL | 743 | 26.2 | 22.2 | 13.8 | 44.2 | 42.5 | 68.2 |
| Hadoop | 49 | 50.4 | 43.6 | 32.9 | 93.9 | 59.8 | 163.7 |
| HDFS | 1578 | 18.4 | 16.4 | 20.8 | 32.9 | 24.5 | 36.8 |
| HealthApp | 24 | 19.0 | 16.4 | 16.4 | 47.4 | 35.6 | 93.3 |
| HPC | 34 | 20.3 | 17.0 | 19.2 | 45.6 | 36.6 | 56.1 |
| Linux | 2 | 22.6 | 19.6 | 11.7 | 30.6 | 28.9 | 50.4 |
| Mac | 17 | 29.8 | 26.8 | 16.9 | 43.6 | 39.5 | 104.7 |
| OpenSSH | 73 | 31.4 | 24.6 | 24.2 | 107.0 | 105.2 | 149.1 |
| OpenStack | 61 | 17.5 | 16.2 | 15.2 | 22.0 | 22.6 | 32.3 |
| Proxifier | 3 | 22.7 | 21.0 | 12.1 | 27.2 | 26.7 | 53.2 |
| Spark² | 210 | 30.8 | 26.6 | 33.5 | 54.0 | 63.1 | 97.8 |
| Zookeeper | 10 | 49.8 | 39.0 | 45.1 | 136.1 | 104.3 | 273.0 |

¹ LogShrink did not restore any of its archives in our runs, so its numbers are an upper bound for a lossy result.
² First 200 MB of the file.

lzcore defaults: 32 MB blocks, `table_bits` 16. Denum and LogShrink ran on the same files on Linux x86-64;
lzcore archives are byte-identical on x86-64 and arm64. Tool versions, commands and the remaining caveats are in
[bench/README.md](bench/README.md) and `bench/results/`. The model parameters of lzcore were tuned on 12 of these 14 systems;
HDFS and Spark were held out.

## Search

`lzcore grep` reads the index, skips blocks outside the time window, and decodes the rest in parallel.
`--fast-count` answers from the line counts per template stored in the index, without decoding. It counts only
lines where the pattern is template text, so it is a lower bound: a pattern inside a variable value (an id, a
number, a JSON value) is not counted. `--count` is exact.

| HDFS, 1.6 GB | lzcore | CLP | LogGrep | zstd + rg |
|---|---:|---:|---:|---:|
| Archive size | 42 MB | 76 MB | 84 MB | 98 MB |
| Rare id, 12 lines | 50 s | 0.8 s | 2.1 s | 0.7 s |
| `WARN`, 362 793 lines | 53 s | 1.2 s | 0.1 s | 0.7 s |
| `WARN`, count only (`--fast-count`) | 0.09 s | | | |
| Rare id within one hour | 13.5 s | no time parsed | | |

lzcore archives in this table use `--max`; Apple M3 Max, 12 threads. LogGrep ran its own query set (another
rare id, the same word). In our runs CLP stored every line of this file with timestamp 0, so its time filter returned nothing.

Queries that touch a large part of the archive are 10 to 80 times slower than in CLP and LogGrep, because
the decoder runs at about 2 MB/s per core. Time windows and template counts from the index are fast.

## Install

```sh
cargo install lzcore-cli
```

Prebuilt binaries for Linux, macOS and Windows are on the [releases](https://github.com/Smacktur/lzcore/releases)
page.

## Usage

```sh
lzcore compress app.log app.lzc          # or: lzcore c, "-" for stdin or stdout
lzcore decompress app.lzc app.log        # or: lzcore d
lzcore grep app.lzc "connection reset"
lzcore grep app.lzc ERROR --from "2024-03-01 10:00" --to "2024-03-01 11:00"
lzcore grep app.lzc ERROR --fast-count   # lower bound from the index, no decoding
lzcore info app.lzc                      # the index, as JSON lines
```

`--max` gives archives 0.6 to 2.7% smaller with 8 times larger model tables. `--fast` uses 16 MB blocks: queries decode
less, archives are a few percent larger. `-t` sets the number of threads; the archive does not depend on it.

## Library

```rust
use lzcore::Options;
use lzcore_logs::LogParser;

let archive = lzcore::compress(&data, &Options::default(), Some(&LogParser));
let restored = lzcore::decompress(&archive, 4)?;
```

The `lzcore` crate has no dependencies. It takes a `Parser` that splits lines into templates and variables;
`lzcore-logs` provides one for logs, and other kinds of records can bring their own. Decoding needs no parser.

## How it works

1. Each line is split into a template (the constant text) and variables (numbers, ids, timestamps). Variables of
   the same slot go into a column; timestamps and other numeric composites become deltas.
2. The template list, the template id of each line and the columns are written as one text payload per block.
3. A bit-level context-mixing model predicts the payload, with contexts built from the line and column structure,
   and a binary arithmetic coder codes it.
4. Blocks are coded independently. Templates go into a dictionary shared by all blocks, and an index at the end
   records for every block its offset, line count, templates, line count per template and first and last line.

## Memory

Peak resident memory on Android (192 MB):

| | 1 thread | 4 threads |
|---|---:|---:|
| compress | 1.2 GB | 1.4 GB |
| decompress | 1.0 GB | 1.3 GB |
| compress, `--max` | 2.2 GB | 3.5 GB |
| decompress, `--max` | 1.7 GB | 3.5 GB |

## Building and testing

```sh
cargo build --release
cargo test --release
```

Rust 1.85 or later. `tests/vectors` holds reference archives; CI checks on Linux, macOS and Windows that they
decode and that compressing their inputs gives the same bytes. The decoder is fuzzed (`fuzz/`).

To reproduce the benchmarks, see [bench/README.md](bench/README.md).

## Citing

```bibtex
@software{lzcore,
  author = {Smacktur},
  title  = {lzcore: log compression with search over the compressed archive},
  url    = {https://github.com/Smacktur/lzcore},
  year   = {2026}
}
```

The Loghub datasets: Jieming Zhu, Shilin He, Pinjia He, Jinyang Liu, Michael R. Lyu. "Loghub: A Large
Collection of System Log Datasets for AI-driven Log Analytics". ISSRE 2023.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your
option. Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this
project shall be dual licensed as above, without any additional terms or conditions.
