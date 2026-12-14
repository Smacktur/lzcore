//! Logs on top of lzcore: the line parser, the time of a line, grep over an archive.
pub mod grep;
pub mod parse;
pub mod timeparse;

pub use parse::LogParser;

#[cfg(test)]
mod tests;
