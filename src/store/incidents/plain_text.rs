use super::{invalid, Result};

/// Preserve the original Markdown for editing and derive a separate text value.
/// This deliberately supports a small Markdown subset. Raw HTML blocks and
/// reference definitions have no public representation.
pub fn body(markdown: &str) -> Result<String> {
    if markdown.len() > 16 * 1024
        || markdown
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return Err(invalid("body_markdown"));
    }

    let clean = without_hidden_html(&markdown.replace("\r\n", "\n").replace('\r', "\n"));
    let mut paragraphs = Vec::new();
    let mut lines = Vec::new();
    let mut skip_block = false;
    let mut fence = None;
    for line in clean.lines() {
        let line = block_prefixes(line);
        if let Some((marker, width)) = fence {
            if line.chars().take_while(|c| *c == marker).count() >= width
                && line.trim_start_matches(marker).trim().is_empty()
            {
                fence = None;
            }
            continue;
        }
        let marker = line.chars().next();
        let width = line.chars().take_while(|c| Some(*c) == marker).count();
        if width >= 3 && matches!(marker, Some('`' | '~')) {
            fence = marker.map(|marker| (marker, width));
            continue;
        }
        if line.is_empty() {
            if !lines.is_empty() {
                paragraphs.push(inline(&lines.join("\n"), 0));
                lines.clear();
            }
            skip_block = false;
            continue;
        }
        // Discard the remainder of an HTML/definition block, including wrapped metadata.
        skip_block |= starts_definition(line) || line.starts_with('<') && looks_like_html(line);
        if !skip_block {
            lines.push(line);
        }
    }
    if !lines.is_empty() {
        paragraphs.push(inline(&lines.join("\n"), 0));
    }
    let text = paragraphs
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if text.is_empty() {
        return Err(invalid("body_markdown"));
    }
    Ok(text)
}

fn without_hidden_html(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut safe = String::new();
    let mut copied = 0;
    let mut scan = 0;
    while let Some(index) = lower[scan..].find('<') {
        let start = scan + index;
        let rest = &lower[start..];
        let end_marker = match rest {
            html if html.starts_with("<!--") => Some("-->"),
            html if html.starts_with("<![cdata[") => Some("]]>"),
            html if html.starts_with("<?") => Some("?>"),
            html => [
                ("<script", "</script"),
                ("<style", "</style"),
                ("<pre", "</pre"),
                ("<textarea", "</textarea"),
            ]
            .into_iter()
            .find_map(|(open, close)| {
                let after = html.strip_prefix(open)?;
                (after.is_empty() || after.starts_with(|c: char| matches!(c, '>' | '/') || c.is_ascii_whitespace()))
                    .then_some(close)
            }),
        };
        scan = start + 1;
        if let Some(marker) = end_marker {
            safe.push_str(&input[copied..start]);
            let Some(end) = hidden_html_end(&lower[scan..], marker) else {
                return safe;
            };
            scan += end;
            copied = scan;
        }
    }
    safe.push_str(&input[copied..]);
    safe
}

fn hidden_html_end(input: &str, marker: &str) -> Option<usize> {
    if !marker.starts_with("</") {
        return input.find(marker).map(|start| start + marker.len());
    }
    input.match_indices(marker).find_map(|(start, _)| {
        let after = input[start + marker.len()..]
            .trim_start_matches(|c: char| c.is_ascii_whitespace())
            .strip_prefix('>')?;
        Some(input.len() - after.len())
    })
}

fn block_prefixes(mut line: &str) -> &str {
    loop {
        line = line.trim();
        if let Some(rest) = line.strip_prefix('>') {
            line = rest;
        } else if let Some(rest) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("+ "))
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| ordered_list_text(line))
        {
            line = rest;
        } else {
            let headings = line.trim_start_matches('#');
            return if headings.starts_with(' ') {
                headings.trim()
            } else {
                line
            };
        }
    }
}

fn ordered_list_text(line: &str) -> Option<&str> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=9).contains(&digits) {
        return None;
    }
    let rest = line[digits..].strip_prefix(['.', ')'])?;
    rest.starts_with([' ', '\t']).then_some(rest)
}

fn starts_definition(line: &str) -> bool {
    line.strip_prefix('[')
        .and_then(|label| matching_end(label, '[', ']'))
        .is_some_and(|(_, rest)| rest.starts_with(':'))
}

fn looks_like_html(line: &str) -> bool {
    line.as_bytes()
        .get(1)
        .is_some_and(|next| next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?'))
}

/// Return a link label or destination and the text after its closing delimiter.
fn matching_end(input: &str, open: char, close: char) -> Option<(&str, &str)> {
    let mut depth = 1;
    let mut escaped = false;
    let mut quoted = None;
    let mut previous = ' ';
    for (index, ch) in input.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if let Some(quote) = quoted {
            if ch == quote {
                quoted = None;
            }
        } else if open == '(' && (matches!(ch, '\'' | '"') && previous.is_whitespace() || ch == '<' && index == 0) {
            quoted = Some(if ch == '<' { '>' } else { ch });
        } else if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some((&input[..index], &input[index + ch.len_utf8()..]));
            }
        }
        previous = ch;
    }
    None
}

fn web_address(destination: &str) -> Option<&str> {
    let address = match destination.strip_prefix('<') {
        Some(bracketed) => bracketed.split_once('>')?.0,
        None => destination.split_whitespace().next()?,
    };
    (address.starts_with("https://") || address.starts_with("http://")).then_some(address)
}

fn inline(mut rest: &str, depth: u8) -> String {
    // Limit stack use for adversarial nesting.
    if depth >= 16 {
        return String::new();
    }
    let mut text = String::new();
    while let Some(ch) = rest.chars().next() {
        let after = &rest[ch.len_utf8()..];
        if ch == '<' && looks_like_html(rest) {
            // Inline raw HTML can contain a private attribute or non-visible body.
            // Ignore the remaining block rather than guess what was rendered.
            break;
        }
        if ch == '\\' {
            if let Some(next) = after.chars().next().filter(char::is_ascii_punctuation) {
                text.push(next);
                rest = &after[next.len_utf8()..];
                continue;
            }
        }
        if let Some(label_start) = rest.strip_prefix("![").or_else(|| rest.strip_prefix('[')) {
            let Some((label, following)) = matching_end(label_start, '[', ']') else {
                break;
            };
            let label = inline(label, depth + 1);
            text.push_str(&label);
            let metadata = following.trim_start();
            rest = if let Some(link) = metadata.strip_prefix('(') {
                let Some((destination, after)) = matching_end(link.trim_start(), '(', ')') else {
                    break;
                };
                // Plain text cannot carry a link, so a reader would otherwise never see where it leads.
                if let Some(address) = web_address(destination).filter(|address| ch == '[' && *address != label.trim())
                {
                    text.push_str(" (");
                    text.push_str(address);
                    text.push(')');
                }
                after
            } else if let Some(reference) = metadata.strip_prefix('[') {
                matching_end(reference, '[', ']').map_or("", |(_, after)| after)
            } else {
                following
            };
            continue;
        }
        if matches!(ch, '*' | '_' | '`' | '~') {
            let width = rest.bytes().take_while(|b| *b == ch as u8).count();
            let delimiter = &rest[..width];
            let after_delimiter = &rest[width..];
            if let Some((middle, following)) = after_delimiter.split_once(delimiter) {
                if !middle.trim().is_empty() {
                    if ch == '`' {
                        text.push_str(middle);
                    } else {
                        text.push_str(&inline(middle, depth + 1));
                    }
                    rest = following;
                    continue;
                }
            }
            text.push_str(delimiter);
            rest = after_delimiter;
            continue;
        }
        text.push(ch);
        rest = after;
    }
    text
}
