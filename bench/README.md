# Benchmarks

Scripts that measure lzcore against general-purpose compressors and log-specific tools on the
[Loghub](https://github.com/logpai/loghub) datasets. Python 3.9+, standard library only (matplotlib for
`plot.py`).

## Data

```sh
bench/fetch_loghub.sh                 # 14 systems, 0.47 GB download, 3.0 GB prepared, into bench/data
bench/fetch_loghub.sh --thunderbird   # also Thunderbird (2 GB download, 31.8 GB) and its first GiB
```

The archives come from Loghub 1.0 on Zenodo (record 8196385) and are checked against Zenodo's MD5. The script
prepares one file per system as described in its header and compares the SHA-256 of each file with
`datasets.sha256`. The datasets are not part of this repository; see Loghub for their terms and citation.

## Ratio and speed

```sh
cargo build --release
python3 bench/ratio.py --lzcore target/release/lzcore --name ratio
```

Runs lzcore (default and `--max`), `zstd -19 --long=27`, `zstd -3`, `xz -9e` and `brotli -q 11 -w 24` (files up
to 1 GB) on each file, decompresses every output and compares it byte for byte. Writes `results/ratio.json` and
`results/ratio.md` with sizes, wall times, peak RSS (`/usr/bin/time`), tool versions, CPU and OS, and the
SHA-256 of every lzcore archive. A rerun skips finished rows. `--threads` sets the thread count of lzcore, zstd
and xz (default: CPU count, at most 8). Pass system names or file paths to run a subset.

## Other log compressors

```sh
# CLP 0.14.1, official release package, in docker
docker build -t lzcore-bench-clp:0.14.1 bench/competitors/clp
python3 bench/competitors/clp/clp_bench.py --name clp

# Denum and LogShrink at pinned commits, Linux only (build steps and patches in the script header)
bash bench/competitors/denum_logshrink.sh bench/data bench/results/denum_logshrink.tsv

# LogGrep at a pinned commit, in docker
docker build -t lzcore-bench-loggrep:a9478ff bench/competitors/loggrep
python3 bench/competitors/loggrep/loggrep_bench.py --name HDFS --input bench/data/HDFS/HDFS.log \
    -q WARN -q "error and blk_8846" -q blk_-5042066897524851585 > bench/results/loggrep_HDFS.jsonl
```

`published.json` holds the ratios printed in the Denum and LogPrism papers for whole files, with citations.

## Search

```sh
python3 bench/competitors/search.py --lzcore target/release/lzcore \
    --loggrep bench/results/loggrep_*.jsonl --out bench/results/search.json
```

Uses HDFS, BGL and Thunderbird1G. Builds the lzcore, zstd and CLP archives in `bench/work/search`, runs the
same queries with `lzcore grep`, `clg` and `zstd -dc | rg`, and checks every count against `rg` on the raw file.
`--no-clp` skips docker. LogGrep queries used before: BGL `FATAL`, `ERROR and R00-M1-ND`,
`2005-06-29-18.17.30.101164`; Thunderbird1G `error`, `sshd(pam_unix)[6018]`, `Doorbell ACK timeout`.

## Figures

```sh
python3 bench/plot.py --ratio bench/results/ratio.json bench/results/clp.json --search bench/results/search.json
```

Writes three SVG files into `figures/`: ratio per system (lzcore, best log-specific compressor, zstd -19),
ratio against compression speed, and query latency against archive size. Without arguments it draws the results
in `results/lab/`, measured before the first release (see `provenance` in each file).
