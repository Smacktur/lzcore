# Changelog

## 0.1.1 (unreleased)

- `grep --fast-count` prints only the total on stdout; the lines per template and a note go to stderr.
- `grep --fast-count` is documented as a lower bound: lines where the pattern is inside a variable value (an
  id, a number, a JSON value) are not counted. A test pins this behaviour.

## 0.1.0 (2026-12-15)

First public release.

- Archive format draft: independent blocks, a shared template dictionary, an index at the
  end, CRC-32C per block.
- `lzcore compress`, `decompress` (streaming, `-` for stdin and stdout), `grep` (fixed string, time window,
  `--count`, `--fast-count`, `--estimate`), `info`, `bench`.
- Library crates `lzcore` (no dependencies) and `lzcore-logs`.
