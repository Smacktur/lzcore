//! Log lines -> records for lzcore (`lzcore::Parser`).
//!
//! Tokens made of [A-Za-z0-9_.-+$#@*] that contain a digit are variables,
//! everything else is template text. JSON objects and tab-separated records have their own rules. Then the
//! records go through `word_slots` (a word that varies across many templates becomes a variable) and
//! `merge_composites` (adjacent slots of one timestamp become one slot).
use std::collections::{HashMap, HashSet};
use lzcore::tmpl::{is_word, merge_composites, word_slots, Parser, PH, WORD_GROUP};

/// The log line parser.
pub struct LogParser;

impl Parser for LogParser {
    /// A long JSON line keeps its time key in the index: the start of the line, then "," and the key and value.
    fn excerpt(&self, line: &[u8], max: usize) -> Vec<u8> {
        let head = |n: usize| line[..line.len().min(n)].to_vec();
        if line.len() <= max || line.trim_ascii_start().first() != Some(&b'{') { return head(max) }
        match crate::timeparse::json_time_span(line) {
            Some((_, r)) if r.end > max && r.len() < max / 2 => {
                let mut x = head(max - r.len() - 1);
                x.push(b',');
                x.extend_from_slice(&line[r]);
                x
            }
            _ => head(max),
        }
    }

    fn parse<'a>(&self, lines: &[&'a [u8]]) -> Vec<(Vec<u8>, Vec<&'a [u8]>)> {
        let tsv = tsv_fields(lines);
        let parsed = word_slots(lines, lines.iter().map(|l| parse_line(l, &tsv)).collect());
        merge_composites(lines, parsed)
    }
}

/// Splits one line into (template, variables).
pub(crate) fn parse_line<'a>(line: &'a [u8], tsv: &HashSet<(usize, usize)>) -> (Vec<u8>, Vec<&'a [u8]>) {
    let mut tpl = Vec::with_capacity(line.len());
    let mut vars = Vec::new();
    if !json_line(line, &mut tpl, &mut vars) {
        tpl.clear();
        vars.clear();
        let tabs = line.iter().filter(|&&b| b == b'\t').count();
        if tabs >= TSV_TABS {
            tsv_line(line, tabs, tsv, &mut tpl, &mut vars);
        } else {
            tokens(line, &mut tpl, &mut vars);
        }
    }
    (tpl, vars)
}

/// A line with this many tabs is a tab-separated record.
const TSV_TABS: usize = 8;

/// A field with a word of letters and no digits is text.
fn tsv_text(f: &[u8]) -> bool {
    f.split(|&b| !is_word(b)).any(|w| w.iter().any(u8::is_ascii_alphabetic) && !w.iter().any(u8::is_ascii_digit))
}

/// Field positions (number of tabs of the line, field index) whose text fields take at least WORD_GROUP
/// distinct values in the input; fewer values (protocol, method, state) stay template text.
pub(crate) fn tsv_fields<'a>(lines: &[&'a [u8]]) -> HashSet<(usize, usize)> {
    let mut seen: HashMap<(usize, usize), HashSet<&'a [u8]>> = HashMap::new();
    for l in lines {
        let tabs = l.iter().filter(|&&b| b == b'\t').count();
        if tabs < TSV_TABS || l.first() == Some(&b'{') { continue }
        for (k, f) in l.split(|&b| b == b'\t').enumerate() {
            if !tsv_text(f) { continue }
            let s = seen.entry((tabs, k)).or_default();
            if s.len() < WORD_GROUP { s.insert(f); }
        }
    }
    seen.into_iter().filter(|(_, s)| s.len() >= WORD_GROUP).map(|(k, _)| k).collect()
}

/// A text field at a varying position is one variable; other fields follow the base rule.
fn tsv_line<'a>(line: &'a [u8], tabs: usize, var: &HashSet<(usize, usize)>, tpl: &mut Vec<u8>, vars: &mut Vec<&'a [u8]>) {
    for (k, f) in line.split(|&b| b == b'\t').enumerate() {
        if k > 0 { tpl.push(b'\t') }
        if var.contains(&(tabs, k)) && tsv_text(f) {
            tpl.push(PH);
            vars.push(f);
        } else {
            tokens(f, tpl, vars);
        }
    }
}

/// The base rule: word tokens that contain a digit are variables.
fn tokens<'a>(s: &'a [u8], tpl: &mut Vec<u8>, vars: &mut Vec<&'a [u8]>) {
    let mut i = 0;
    while i < s.len() {
        let w = is_word(s[i]);
        let mut j = i + 1;
        while j < s.len() && is_word(s[j]) == w { j += 1 }
        let t = &s[i..j];
        if w && t.iter().any(u8::is_ascii_digit) {
            tpl.push(PH);
            vars.push(t);
        } else {
            tpl.extend_from_slice(t);
        }
        i = j;
    }
}

/// Some word token of s has no digit (or s has no word at all): s is text, not a number or a timestamp.
fn has_plain_word(s: &[u8]) -> bool {
    let mut words = s.split(|&b| !is_word(b)).filter(|w| !w.is_empty()).peekable();
    words.peek().is_none() || words.any(|w| !w.iter().any(u8::is_ascii_digit))
}

/// A line that is a JSON object: a string value with a word that has no digit is one variable,
/// whatever its words; numbers and number-like strings (timestamps, hashes, ids) follow the base rule. Keys, punctuation, true, false, null stay template
/// text, so lines of one JSON shape share a template. False (nothing written that counts) if the line
/// is not a well-nested object.
fn json_line<'a>(line: &'a [u8], tpl: &mut Vec<u8>, vars: &mut Vec<&'a [u8]>) -> bool {
    if line.first() != Some(&b'{') { return false }
    let mut stack: Vec<u8> = Vec::new();
    let mut key = false; // the next string is an object key
    let mut i = 0;
    while i < line.len() {
        match line[i] {
            b'"' => {
                let mut j = i + 1;
                while j < line.len() && line[j] != b'"' { j += if line[j] == b'\\' { 2 } else { 1 } }
                if j >= line.len() { return false }
                let s = &line[i + 1..j];
                tpl.push(b'"');
                if !key && !s.is_empty() && has_plain_word(s) {
                    tpl.push(PH);
                    vars.push(s);
                } else {
                    tokens(s, tpl, vars);
                }
                tpl.push(b'"');
                i = j + 1;
                continue;
            }
            b'{' => { stack.push(b'}'); key = true }
            b'[' => { stack.push(b']'); key = false }
            b'}' | b']' => { if stack.pop() != Some(line[i]) { return false } key = false }
            b',' => key = stack.last() == Some(&b'}'),
            b':' => key = false,
            _ => {
                let mut j = i;
                while j < line.len() && !matches!(line[j], b'"' | b'{' | b'}' | b'[' | b']' | b',' | b':') { j += 1 }
                tokens(&line[i..j], tpl, vars);
                i = j;
                continue;
            }
        }
        tpl.push(line[i]);
        i += 1;
    }
    stack.is_empty()
}
