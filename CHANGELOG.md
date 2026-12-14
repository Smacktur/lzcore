# Changelog

## 0.1.0 (2026-12-15)

First public release.

- Archive format draft: independent blocks, a shared template dictionary, an index at the
  end, CRC-32C per block.
- `lzcore compress`, `decompress` (streaming, `-` for stdin and stdout), `grep` (fixed string, time window,
  `--count`, `--fast-count`, `--estimate`), `info`, `bench`.
- Library crates `lzcore` (no dependencies) and `lzcore-logs`.
