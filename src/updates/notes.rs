//! GitHub release-note Markdown, reduced to plain display lines.

const MAX_BYTES: usize = 12 * 1024;
const MAX_NOTES: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind {
    Heading,
    Bullet,
    Paragraph,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub kind: NoteKind,
    pub text: String,
}

/// Markdown syntax is removed; the result is only ever displayed as plain text.
pub fn parse(markdown: &str) -> Vec<Note> {
    let mut end = markdown.len().min(MAX_BYTES);
    while !markdown.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = end < markdown.len();
    let mut notes: Vec<Note> = Vec::new();
    let (mut joinable, mut fenced, mut comment) = (false, false, false);
    for line in markdown[..end].lines() {
        let line = line.trim();
        if comment || line.starts_with("<!--") {
            comment = !line.contains("-->");
            continue;
        }
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            joinable = false;
            continue;
        }
        let line = if fenced {
            line
        } else {
            line.trim_start_matches('>').trim_start()
        };
        if line.is_empty() || (!fenced && rule(line)) {
            joinable = false;
            continue;
        }
        let (kind, text) = if fenced {
            (NoteKind::Paragraph, plain(line))
        } else if let Some(text) = heading(line) {
            (NoteKind::Heading, inline(text))
        } else if let Some(text) = bullet(line) {
            (NoteKind::Bullet, inline(text))
        } else {
            (NoteKind::Paragraph, inline(line))
        };
        if text.is_empty() {
            continue;
        }
        // Soft-wrapped paragraph and list-item lines continue the previous note.
        if kind == NoteKind::Paragraph
            && joinable
            && !ordered(line)
            && let Some(last) = notes.last_mut()
        {
            last.text.push(' ');
            last.text.push_str(&text);
            continue;
        }
        if notes.len() == MAX_NOTES {
            truncated = true;
            break;
        }
        joinable = !fenced && kind != NoteKind::Heading;
        notes.push(Note { kind, text });
    }
    if truncated {
        notes.push(Note {
            kind: NoteKind::Paragraph,
            text: "The full release notes continue on GitHub.".into(),
        });
    }
    notes
}

/// CommonMark for Slint's `StyledText`: bold headings, list items, and paragraphs.
/// Every ASCII punctuation mark is escaped, so release text can't add links, HTML,
/// or any other formatting.
pub fn markdown(notes: &[Note]) -> String {
    let mut output = String::new();
    let mut previous = None;
    for note in notes {
        if let Some(previous) = previous {
            // StyledText has no paragraph spacing, so a no-break space paragraph separates blocks.
            output.push_str(match (previous, note.kind) {
                (NoteKind::Bullet, NoteKind::Bullet) => "\n",
                (NoteKind::Heading, _) => "\n\n",
                _ => "\n\n\u{a0}\n\n",
            });
        }
        let text = escape(&note.text);
        match note.kind {
            NoteKind::Heading => output.push_str(&format!("**{text}**")),
            NoteKind::Bullet => output.push_str(&format!("- {text}")),
            NoteKind::Paragraph => output.push_str(&text),
        }
        previous = Some(note.kind);
    }
    output
}

/// The notes as plain lines, for screen readers and as a formatting fallback.
pub fn plain_text(notes: &[Note]) -> String {
    let lines: Vec<_> = notes
        .iter()
        .map(|note| match note.kind {
            NoteKind::Bullet => format!("• {}", note.text),
            NoteKind::Heading | NoteKind::Paragraph => note.text.clone(),
        })
        .collect();
    lines.join("\n")
}

fn escape(text: &str) -> String {
    let mut output = String::with_capacity(text.len() * 2);
    // U+E541 marks interpolation slots in Slint's Markdown parser.
    for ch in text.chars().filter(|&ch| ch != '\u{e541}') {
        if ch.is_ascii_punctuation() {
            output.push('\\');
        }
        output.push(ch);
    }
    output
}

fn heading(line: &str) -> Option<&str> {
    let text = line.trim_start_matches('#');
    let level = line.len() - text.len();
    if !(1..=6).contains(&level) || !text.starts_with(' ') {
        return None;
    }
    let text = text.trim();
    let open = text.trim_end_matches('#');
    Some(if open.is_empty() || open.ends_with(' ') {
        open.trim_end()
    } else {
        text
    })
}

fn bullet(line: &str) -> Option<&str> {
    let item = ["- ", "* ", "+ "]
        .iter()
        .find_map(|marker| line.strip_prefix(marker))?;
    Some(
        ["[ ] ", "[x] ", "[X] "]
            .iter()
            .find_map(|task| item.strip_prefix(task))
            .unwrap_or(item),
    )
}

fn ordered(line: &str) -> bool {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    (1..=3).contains(&digits)
        && [". ", ") "]
            .iter()
            .any(|mark| line[digits..].starts_with(mark))
}

fn rule(line: &str) -> bool {
    let mut marks = line.chars().filter(|ch| !ch.is_whitespace());
    marks.next().is_some_and(|first| {
        "-*_=".contains(first) && marks.clone().count() >= 2 && marks.all(|ch| ch == first)
    })
}

fn plain(text: &str) -> String {
    collapse(&text.replace(|ch: char| ch.is_control(), " "))
}

fn inline(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    while let Some(&ch) = chars.get(index) {
        index += 1;
        match ch {
            '\\' if chars.get(index).is_some_and(char::is_ascii_punctuation) => {
                output.push(chars[index]);
                index += 1;
            }
            '*' | '`' | '[' => {}
            '_' if chars.get(index) == Some(&'_') => index += 1,
            '!' if chars.get(index) == Some(&'[') => {}
            ']' if chars.get(index) == Some(&'(') => {
                // Keep the link text and drop its target.
                let mut depth = 0_usize;
                while let Some(&next) = chars.get(index) {
                    index += 1;
                    match next {
                        '(' => depth += 1,
                        ')' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
            ']' => {}
            '<' => match chars[index..]
                .iter()
                .take(256)
                .position(|&next| next == '>')
            {
                Some(length) => {
                    let inner: String = chars[index..index + length].iter().collect();
                    if inner.starts_with("https://") || inner.starts_with("http://") {
                        output.push_str(&inner);
                        index += length + 1;
                    } else if inner.starts_with(|first: char| {
                        first.is_ascii_alphabetic() || "/!".contains(first)
                    }) {
                        index += length + 1;
                    } else {
                        output.push('<');
                    }
                }
                None => output.push('<'),
            },
            ch if ch.is_control() => output.push(' '),
            ch => output.push(ch),
        }
    }
    collapse(&output)
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(kind: NoteKind, text: &str) -> Note {
        Note {
            kind,
            text: text.into(),
        }
    }

    #[test]
    fn markdown_becomes_plain_headings_bullets_and_paragraphs() {
        let markdown = "## Smoother scrolling\r\n\r\nThis update removes a warning\nand retries cold connections.\n\n<!-- release-tool: v2\n-->\n### What changed\n\n- **Scroll freely.** Fast `wheel` input\n  stays bounded.\n* See [the guide](https://example.test/a_(b)) and <https://example.test/c>.\n- [x] Task <br> done \\*literally\\*\n\n---\n1. First\n2. Second\n\n> Quoted __note__\n\n```\nirm https://example.test/install.ps1 | iex\n```\n**Full changelog:** https://example.test/compare\u{7}";
        assert_eq!(
            parse(markdown),
            [
                note(NoteKind::Heading, "Smoother scrolling"),
                note(
                    NoteKind::Paragraph,
                    "This update removes a warning and retries cold connections."
                ),
                note(NoteKind::Heading, "What changed"),
                note(
                    NoteKind::Bullet,
                    "Scroll freely. Fast wheel input stays bounded."
                ),
                note(
                    NoteKind::Bullet,
                    "See the guide and https://example.test/c."
                ),
                note(NoteKind::Bullet, "Task done *literally*"),
                note(NoteKind::Paragraph, "1. First"),
                note(NoteKind::Paragraph, "2. Second"),
                note(NoteKind::Paragraph, "Quoted note"),
                note(
                    NoteKind::Paragraph,
                    "irm https://example.test/install.ps1 | iex"
                ),
                note(
                    NoteKind::Paragraph,
                    "Full changelog: https://example.test/compare"
                ),
            ]
        );
    }

    #[test]
    fn display_markdown_escapes_release_text_instead_of_formatting_it() {
        let notes = [
            note(NoteKind::Heading, "What changed"),
            note(NoteKind::Bullet, "Faster *scroll*"),
            note(NoteKind::Bullet, "See <u>x</u> [link](https://x.test) 1."),
            note(NoteKind::Paragraph, "# not a heading \u{e541}"),
        ];
        assert_eq!(
            markdown(&notes),
            "**What changed**\n\n- Faster \\*scroll\\*\n- See \\<u\\>x\\<\\/u\\> \\[link\\]\\(https\\:\\/\\/x\\.test\\) 1\\.\n\n\u{a0}\n\n\\# not a heading "
        );
        assert!(markdown(&[]).is_empty());
    }

    #[test]
    fn long_notes_are_bounded_and_say_where_they_continue() {
        let many = "- item\n".repeat(MAX_NOTES + 5);
        let notes = parse(&many);
        assert_eq!(notes.len(), MAX_NOTES + 1);
        assert_eq!(
            notes[MAX_NOTES].text,
            "The full release notes continue on GitHub."
        );

        let huge = format!("{}é", "x".repeat(MAX_BYTES - 1));
        let notes = parse(&huge);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].text.len(), MAX_BYTES - 1);
        assert!(parse("").is_empty());
    }
}
