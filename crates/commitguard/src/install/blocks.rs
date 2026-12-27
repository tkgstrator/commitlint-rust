//! Managed text blocks delimited by marker lines, shared by agent instructions
//! and shell profiles. Blocks written under a retired marker are superseded.
use crate::Result;
use std::ops::Range;

/// Marker lines. Only a complete line counts; inline mentions are user text.
pub(super) struct Markers {
    pub(super) begin: String,
    pub(super) end: String,
}

fn content(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}
fn ending(line: &str) -> &str {
    &line[content(line).len()..]
}

/// Line endings of the text generated here.
#[derive(Clone, Copy)]
pub(super) enum Eol {
    /// Follow the block being replaced, or the file when appending.
    Matching,
    /// For shell profiles: a shell reads `\r` as part of a command's last word.
    Lf,
}
impl Eol {
    /// Terminator to write where `found` ended a line; none stays none.
    fn like(self, found: &str) -> &str {
        match self {
            Eol::Lf if !found.is_empty() => "\n",
            _ => found,
        }
    }
}

/// Line ranges of all managed blocks, or the 1-based line of the first marker
/// that is stray, unclosed, nested or closed by the other generation.
fn spans(
    lines: &[&str],
    generations: [&Markers; 2],
) -> std::result::Result<Vec<Range<usize>>, usize> {
    let mut found = Vec::new();
    let mut open: Option<(usize, &Markers)> = None;
    for (index, line) in lines.iter().map(|line| content(line)).enumerate() {
        if let Some(markers) = generations.iter().find(|m| m.begin == line) {
            if open.is_some() {
                return Err(index + 1);
            }
            open = Some((index, markers));
        } else if generations.iter().any(|m| m.end == line) {
            match open.take() {
                Some((start, markers)) if markers.end == line => found.push(start..index + 1),
                _ => return Err(index + 1),
            }
        }
    }
    match open {
        Some((start, _)) => Err(start + 1),
        None => Ok(found),
    }
}

/// Leaves exactly one block under `current`. It takes the place of the first
/// managed block of either generation, so precedence relative to surrounding
/// text survives a rename; without one it is appended. All markers are checked
/// before anything is built, and other lines keep their bytes and endings.
/// `eol` governs only the block and the terminator added to an open last line.
pub(super) fn replace(
    original: &str,
    current: &Markers,
    legacy: &Markers,
    body: &str,
    eol: Eol,
    malformed: &str,
) -> Result<String> {
    let lines: Vec<&str> = original.split_inclusive('\n').collect();
    let blocks = spans(&lines, [current, legacy])
        .map_err(|line| format!("{malformed}: unmatched marker at line {line}"))?;
    let block = |eol: &str| format!("{}{eol}{body}{eol}{}", current.begin, current.end);
    let mut text = String::with_capacity(original.len() + body.len());
    let mut next = 0;
    for (index, span) in blocks.iter().enumerate() {
        text.extend(lines[next..span.start].iter().copied());
        if index == 0 {
            text.push_str(&block(eol.like(ending(lines[span.start]))));
            text.push_str(eol.like(ending(lines[span.end - 1])));
        }
        next = span.end;
    }
    text.extend(lines[next..].iter().copied());
    if blocks.is_empty() {
        let eol = eol.like(match lines.first() {
            Some(line) if line.ends_with("\r\n") => "\r\n",
            _ => "\n",
        });
        if !text.is_empty() && !text.ends_with('\n') {
            text.push_str(eol);
        }
        text.push_str(&block(eol));
        text.push_str(eol);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn markers(name: &str) -> Markers {
        Markers {
            begin: format!("# {name}"),
            end: format!("# /{name}"),
        }
    }
    fn run(original: &str) -> Result<String> {
        with(original, Eol::Matching)
    }
    fn with(original: &str, eol: Eol) -> Result<String> {
        let (new, old) = (markers("new"), markers("old"));
        replace(original, &new, &old, "body", eol, "bad")
    }
    /// Replacement must also be stable when setup runs again.
    fn becomes(original: &str, expected: &str) {
        assert_eq!(run(original).unwrap(), expected, "{original:?}");
        assert_eq!(run(expected).unwrap(), expected, "{original:?}");
    }
    #[test]
    fn legacy_block_is_replaced_in_place() {
        becomes(
            "before\n# old\nstale\n# /old\nafter\n",
            "before\n# new\nbody\n# /new\nafter\n",
        );
    }
    #[test]
    fn first_block_of_either_generation_is_replaced_and_the_rest_removed() {
        becomes(
            "# old\nstale\n# /old\nkeep\n# new\nstale\n# /new\nmine\n# old\nstale\n# /old\nafter\n",
            "# new\nbody\n# /new\nkeep\nmine\nafter\n",
        );
        becomes(
            "# new\nstale\n# /new\nkeep\n# old\nstale\n# /old\n",
            "# new\nbody\n# /new\nkeep\n",
        );
    }
    #[test]
    fn repeated_current_blocks_become_one() {
        becomes(
            "a\n# new\none\n# /new\n\nb\n# new\ntwo\n# /new\n# new\nthree\n# /new\nc",
            "a\n# new\nbody\n# /new\n\nb\nc",
        );
    }
    #[test]
    fn appended_when_absent_and_unterminated_text_is_kept() {
        becomes("", "# new\nbody\n# /new\n");
        becomes("text", "text\n# new\nbody\n# /new\n");
        becomes("# old\nstale\n# /old", "# new\nbody\n# /new");
    }
    #[test]
    fn inline_marker_mentions_are_user_text() {
        let text = "see # new and # /old\n # old\n# new \n# newer\n## /new\n";
        becomes(text, &format!("{text}# new\nbody\n# /new\n"));
        // A mention inside or before a block neither opens nor closes it.
        becomes(
            "echo '# old'\n# old\nuse # /old here\n# /old\necho '# /old'\n",
            "echo '# old'\n# new\nbody\n# /new\necho '# /old'\n",
        );
    }
    #[test]
    fn crlf_line_endings_are_preserved() {
        becomes(
            "a\r\n# old\r\nstale\r\n# /old\r\nb\r\n",
            "a\r\n# new\r\nbody\r\n# /new\r\nb\r\n",
        );
        becomes("a\r\nb", "a\r\nb\r\n# new\r\nbody\r\n# /new\r\n");
        // Mixed files keep each surrounding line as written.
        becomes(
            "a\n# new\r\nstale\r\n# /new\r\nb\n",
            "a\n# new\r\nbody\r\n# /new\r\nb\n",
        );
    }
    #[test]
    fn lf_blocks_leave_surrounding_crlf_lines_alone() {
        for (original, expected) in [
            (
                "a\r\n# new\r\nbody\r\n# /new\r\nb\r\n",
                "a\r\n# new\nbody\n# /new\nb\r\n",
            ),
            ("a\r\n# old\r\nstale\r\n# /old", "a\r\n# new\nbody\n# /new"),
            ("a\r\nb", "a\r\nb\n# new\nbody\n# /new\n"),
        ] {
            assert_eq!(with(original, Eol::Lf).unwrap(), expected, "{original:?}");
            assert_eq!(with(expected, Eol::Lf).unwrap(), expected, "{original:?}");
        }
    }
    #[test]
    fn unusual_marker_endings_never_join_lines() {
        let doubled = "a\r\r\n# old\r\r\nstale\r\r\n# /old\r\r\nb";
        becomes(doubled, "a\r\r\n# new\r\r\nbody\r\r\n# /new\r\r\nb");
        becomes("# old\nstale\n# /old\r", "# new\nbody\n# /new\r");
        let original = "a\r\n# new\r\r\nbody\r\r\n# /new\r\r\nb\r\n";
        let expected = "a\r\n# new\nbody\n# /new\nb\r\n";
        assert_eq!(with(original, Eol::Lf).unwrap(), expected);
        assert_eq!(with(expected, Eol::Lf).unwrap(), expected);
    }
    #[test]
    fn unpaired_nested_and_crossing_markers_are_refused() {
        for (text, line) in [
            ("# new\n", 1),
            ("# /new\n", 1),
            ("mine\n# old\n", 2),
            ("# /old\n# old\n", 1),
            ("# new\nbody\n# /new\n# old\n", 4),
            ("# new\nbody\n# /new\n# /new\n", 4),
            ("# new\n# /old\n", 2),
            // Nested, in both directions and within one generation.
            ("# new\n# old\nx\n# /old\n# /new\n", 2),
            ("# old\n# new\nx\n# /new\n# /old\n", 2),
            ("# new\n# new\nx\n# /new\n# /new\n", 2),
            // Crossing.
            ("# new\n# old\nx\n# /new\n# /old\n", 2),
            ("# old\r\n# new\r\nx\r\n# /old\r\n# /new\r\n", 2),
        ] {
            assert_eq!(
                run(text).unwrap_err(),
                format!("bad: unmatched marker at line {line}"),
                "{text:?}"
            );
        }
    }
}
