# Contributing

Bug reports, test cases and pull requests are welcome.

## Before you open a pull request

- `cargo test --release` passes. The tests pin archive bytes: if a change alters them, say so in the pull
  request and explain why. Format changes need an update of `tests/vectors`
  (`python3 tests/vectors/make.py target/release/lzcore`).
- `cargo clippy --release --all-targets -- -D warnings` is clean.
- Changes to compression ratio or speed come with numbers: the files, the command and the machine. The
  scripts in `bench/` produce them.
- The core crate (`crates/lzcore`) has no dependencies. Keep it that way.

## Bug reports

For a wrong decode, attach the smallest input that reproduces it, or the archive, and the exact
command. If the data cannot be shared, the output of `lzcore info` on the archive helps.

## Sign-off

Commits carry a `Signed-off-by` line ([Developer Certificate of Origin](https://developercertificate.org/)):
`git commit -s`.

## License

By contributing you agree that your work is dual licensed under MIT and Apache-2.0, like the rest of the
project, without additional terms.
