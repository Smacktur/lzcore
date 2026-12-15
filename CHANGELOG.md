# Changelog

## 0.1.1 (2026-12-15)

- `grep --fast-count` prints only the total on stdout; the lines per template and a note go to stderr.
- `grep --fast-count` is documented as a lower bound: lines where the pattern is inside a variable value (an
  id, a number, a JSON value) are not counted. A test pins this behaviour.
- `grep --from/--to` reads the time of JSON lines from a time key anywhere in the line (`_time`, `@timestamp`,
  `timestamp`, `time`, `ts`, `timeUnixNano` and others), as an ISO date or epoch seconds, milliseconds,
  microseconds or nanoseconds. Before, only the first 64 bytes of a line were searched.
- The index keeps the time key of long JSON lines: for a first or last line of a block longer than 512 bytes it
  stores the start of the line and the time key, so a time window skips blocks of JSON exports such as
  VictoriaLogs, where the time comes after a long message. The archive format does not change.
- `Parser::excerpt`: a parser chooses what the index keeps of a block's first and last lines (default: the start
  of the line).

## 0.1.0 (2026-12-15)

First public release.

- Archive format draft: independent blocks, a shared template dictionary, an index at the
  end, CRC-32C per block.
- `lzcore compress`, `decompress` (streaming, `-` for stdin and stdout), `grep` (fixed string, time window,
  `--count`, `--fast-count`, `--estimate`), `info`, `bench`.
- Library crates `lzcore` (no dependencies) and `lzcore-logs`.
