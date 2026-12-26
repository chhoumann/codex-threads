//! Shortens a title or message to the part around its search matches.

use std::collections::HashMap;
use std::ops::Range;

use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

/// Most characters kept, not counting `…` and the rest of a letter at each end. Two lines
/// of an 80-column terminal.
const WIDTH: usize = 160;

/// An occurrence of a search term, in characters from the start of the text.
pub struct Match {
    pub term: usize,
    pub chars: Range<usize>,
}

/// Returns the text on one line and whether part of it was left out. Text that fits is
/// kept whole; otherwise `…` marks each end that was cut.
pub fn excerpt(text: &str, matches: Vec<Match>) -> (String, bool) {
    let length = text.chars().count();
    if length <= WIDTH {
        return (one_line(text), false);
    }
    let shown = best_span(matches);
    let start = shown
        .start
        .saturating_sub((WIDTH - shown.len()) / 2)
        .min(length - WIDTH);
    let byte = |chars| {
        text.char_indices()
            .nth(chars)
            .map_or(text.len(), |(i, _)| i)
    };
    let (shown, mut start, mut end) = (
        byte(shown.start)..byte(shown.end),
        byte(start),
        byte(start + WIDTH),
    );

    // Cut at a nearby space. Chinese text and long paths may not have one.
    let nearby = WIDTH / 4;
    if start > 0 {
        start = match text[start..shown.start].find(char::is_whitespace) {
            Some(dropped) if dropped < nearby => start + dropped,
            _ => letter_boundary(text, start, GraphemeCursor::prev_boundary),
        };
    }
    if end < text.len() {
        end = match text[shown.end..end].rfind(char::is_whitespace) {
            Some(kept) if end - shown.end - kept < nearby => shown.end + kept,
            _ => letter_boundary(text, end, GraphemeCursor::next_boundary),
        };
    }

    let mut out = one_line(&text[start..end]);
    let cut_before = !text[..start].trim().is_empty();
    let cut_after = !text[end..].trim().is_empty();
    if cut_before {
        out.insert(0, '…');
    }
    if cut_after {
        out.push('…');
    }
    (out, cut_before || cut_after)
}

/// `at`, moved in the direction of `step` if it would separate a letter from its accents.
fn letter_boundary(
    text: &str,
    at: usize,
    step: fn(&mut GraphemeCursor, &str, usize) -> Result<Option<usize>, GraphemeIncomplete>,
) -> usize {
    // The cursor only fails when it sees part of the text, and this passes all of it.
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    match cursor.is_boundary(text, 0) {
        Ok(false) => step(&mut cursor, text, 0).ok().flatten().unwrap_or(at),
        _ => at,
    }
}

/// The shortest stretch holding the most distinct terms within `WIDTH`. When terms only
/// occur far apart, the one with the fewest occurrences says the most about the hit. Among
/// equally rare ones, the longest is the most specific, unless it fills all of `WIDTH`.
fn best_span(mut matches: Vec<Match>) -> Range<usize> {
    use std::cmp::Reverse;

    let mut frequency = HashMap::new();
    for found in &matches {
        *frequency.entry(found.term).or_insert(0usize) += 1;
    }
    matches.sort_unstable_by_key(|found| (found.chars.start, found.chars.end));
    let mut latest: HashMap<usize, Range<usize>> = HashMap::new();
    let mut best = None;
    for Match { term, mut chars } in matches {
        // FTS5 joins overlapping matches, and a phrase match includes everything between
        // its words, so one match can be as long as the message.
        chars.end = chars.end.min(chars.start + WIDTH);
        latest.retain(|_, other| chars.end.saturating_sub(other.start) <= WIDTH);
        latest.insert(term, chars.clone());
        let start = latest.values().map(|other| other.start).min();
        let end = latest.values().map(|other| other.end).max();
        let span = start.unwrap_or(chars.start)..end.unwrap_or(chars.end);
        let score = if latest.len() == 1 {
            (1, Reverse(frequency[&term]), span.len() % WIDTH)
        } else {
            (latest.len(), Reverse(span.len()), 0)
        };
        if best.as_ref().is_none_or(|(top, _)| score > *top) {
            best = Some((score, span));
        }
    }
    best.map_or(0..0, |(_, span)| span)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
