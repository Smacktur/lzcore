# Security

## Reporting

Report vulnerabilities through GitHub's private reporting: the "Report a vulnerability" button on the
Security tab of this repository. Do not open a public issue for them.

## Untrusted archives

The reader is meant to accept any input: it returns an error for anything that is not a valid archive
and checks every block against its CRC-32C. A panic, an abort or an unbounded allocation on any input is a
bug; please report it. The decoder is fuzzed (`fuzz/`).

Resource use is set by the archive header. A valid archive may ask for model tables of up to 4.6 GB per
decoding thread (`table_bits` 22) and blocks of up to 4 GiB. If you decode archives from untrusted sources,
check the header first (`lzcore info`, or `container::read_index` in the library) and refuse values above
your limits.
