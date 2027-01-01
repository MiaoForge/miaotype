//! Layer 1: Personal glossary replacement and no-LLM text cleanup.
//!
//! Guarantees:
//! - Longest-match-first, single-pass alias replacement (no cascading rewrites).
//! - Protects URLs, file paths, compound code identifiers (`snake_case`,
//!   `camelCase`, `PascalCase`), pure numbers, and version strings (`v2.5.0`).
//! - Performs basic CJK/ASCII spacing and punctuation normalization.
//! - Never attempts to parse or resolve spoken semantic corrections with regex.

use std::fmt;

use crate::config::GlossaryConfig;

/// Result of running Layer 1 over an ASR transcript.
#[derive(Clone, PartialEq, Eq)]
pub struct Layer1Output {
    pub text: String,
    /// Canonical glossary terms matched in the transcript (for minimal Layer 2 hints).
    pub matched_terms: Vec<String>,
    pub applied_aliases: usize,
}

impl fmt::Debug for Layer1Output {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Layer1Output")
            .field("text_chars", &self.text.chars().count())
            .field("matched_terms_count", &self.matched_terms.len())
            .field("applied_aliases", &self.applied_aliases)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SegmentKind {
    Plain,
    Protected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Segment {
    kind: SegmentKind,
    text: String,
}

/// Apply personal alias replacements and basic spacing/punctuation cleanup.
pub fn apply_layer1(input: &str, glossary: &GlossaryConfig) -> Layer1Output {
    let mut sorted_aliases: Vec<(&str, &str)> = glossary
        .aliases
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    sorted_aliases.sort_by(|a, b| {
        b.0.chars()
            .count()
            .cmp(&a.0.chars().count())
            .then_with(|| b.0.len().cmp(&a.0.len()))
            .then_with(|| a.0.cmp(b.0))
    });

    let mut applied_aliases = 0usize;
    let mut segments = Vec::new();
    let mut line_iter = input.split('\n').peekable();
    while let Some(line) = line_iter.next() {
        let protected = find_protected_spans(line);
        let replaced_segments =
            replace_aliases_in_line(line, &protected, &sorted_aliases, &mut applied_aliases);
        segments.extend(replaced_segments);
        if line_iter.peek().is_some() {
            segments.push(Segment {
                kind: SegmentKind::Plain,
                text: "\n".to_owned(),
            });
        }
    }

    let normalized = normalize_segments(&segments);
    let unwrapped = strip_spurious_asr_outer_quotes(&normalized);
    let cleaned = unwrapped
        .split('\n')
        .map(|line| {
            let no_fillers = strip_standalone_fillers_line(line);
            format_explicit_lists_line(&no_fillers)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let matched_terms = find_matched_terms(&cleaned, &glossary.terms);

    Layer1Output {
        text: cleaned,
        matched_terms,
        applied_aliases,
    }
}

/// Find non-overlapping protected byte ranges `[start, end)` inside a single line.
fn find_protected_spans(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let rest = &line[i..];

        // 1. URLs: http://... or https://...
        if rest.starts_with("https://") || rest.starts_with("http://") {
            let end = scan_url_end(line, i);
            if end > i {
                spans.push((i, end));
                i = end;
                continue;
            }
        }

        // 2. File paths starting with ~/, ./, ../, or /
        if (rest.starts_with("~/")
            || rest.starts_with("./")
            || rest.starts_with("../")
            || (rest.starts_with('/') && rest.len() > 1))
            && is_path_start_boundary(line, i)
            && let Some(end) = scan_path_end(line, i)
        {
            spans.push((i, end));
            i = end;
            continue;
        }

        // 3. ASCII token (relative path, version, number, or code identifier)
        let ch = rest.chars().next().unwrap();
        if ch.is_ascii_alphanumeric() || ch == '_' {
            if let Some(end) = scan_relative_path(line, i) {
                spans.push((i, end));
                i = end;
                continue;
            }

            let token_end = scan_version_or_number_or_ident(line, i);
            let token = &line[i..token_end];
            if is_protected_ascii_token(token) {
                spans.push((i, token_end));
                i = token_end;
                continue;
            }
            i = token_end;
            continue;
        }

        i += ch.len_utf8();
    }

    spans
}

fn is_path_start_boundary(line: &str, start: usize) -> bool {
    if start == 0 {
        return true;
    }
    match line[..start].chars().next_back() {
        None => true,
        Some(prev) => {
            prev.is_whitespace()
                || is_cjk(prev)
                || matches!(
                    prev,
                    '(' | '['
                        | '{'
                        | '"'
                        | '\''
                        | '`'
                        | ','
                        | ':'
                        | ';'
                        | '，'
                        | '：'
                        | '（'
                        | '「'
                )
        }
    }
}

fn scan_url_end(line: &str, start: usize) -> usize {
    let mut end = start;
    for ch in line[start..].chars() {
        if ch.is_whitespace()
            || is_cjk(ch)
            || matches!(
                ch,
                '，' | '。'
                    | '；'
                    | '！'
                    | '？'
                    | '、'
                    | '）'
                    | '】'
                    | '」'
                    | '』'
                    | '"'
                    | '\''
                    | '`'
                    | '<'
                    | '>'
            )
        {
            break;
        }
        end += ch.len_utf8();
    }
    // Trim common trailing ASCII sentence punctuation outside balanced parens.
    while end > start {
        let last = line[start..end].chars().next_back().unwrap();
        if matches!(last, '.' | ',' | ';' | '!' | '?') {
            end -= last.len_utf8();
        } else if last == ')' {
            let slice = &line[start..end];
            let opens = slice.chars().filter(|&c| c == '(').count();
            let closes = slice.chars().filter(|&c| c == ')').count();
            if closes > opens {
                end -= 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    end
}

fn scan_path_end(line: &str, start: usize) -> Option<usize> {
    let mut end = start;
    let mut saw_slash = false;
    let mut saw_segment_char = false;

    for ch in line[start..].chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | '~' | '+') {
            if ch == '/' {
                saw_slash = true;
            } else if saw_slash && (ch.is_ascii_alphanumeric() || ch == '_' || ch == '.') {
                saw_segment_char = true;
            }
            end += ch.len_utf8();
        } else {
            break;
        }
    }

    // Strip trailing sentence punctuation like `.`
    while end > start && line[start..end].ends_with('.') {
        end -= 1;
    }

    if saw_slash && saw_segment_char && end > start + 1 {
        Some(end)
    } else {
        None
    }
}

fn scan_relative_path(line: &str, start: usize) -> Option<usize> {
    if !is_path_start_boundary(line, start) {
        return None;
    }
    let mut end = start;
    let mut saw_slash = false;
    let mut seg_before_slash = false;
    let mut seg_after_slash = false;

    for ch in line[start..].chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            if saw_slash {
                seg_after_slash = true;
            } else {
                seg_before_slash = true;
            }
            end += ch.len_utf8();
        } else if ch == '/' && seg_before_slash {
            saw_slash = true;
            end += 1;
        } else {
            break;
        }
    }

    while end > start && line[start..end].ends_with('.') {
        end -= 1;
    }

    if saw_slash && seg_before_slash && seg_after_slash {
        let candidate = &line[start..end];
        // Require either multiple slashes (`a/b/c`) or a file extension (`src/main.rs`)
        // to avoid confusing ratios like `15/50` or prose slashes if ambiguous.
        let slash_count = candidate.bytes().filter(|&b| b == b'/').count();
        let last_seg = candidate.rsplit('/').next().unwrap_or("");
        let has_ext = last_seg.contains('.') && !last_seg.ends_with('.');
        let is_ratio = candidate
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'/' || b == b'.');
        if !is_ratio && (slash_count >= 2 || has_ext || last_seg.contains('_')) {
            return Some(end);
        }
    }
    None
}

fn scan_version_or_number_or_ident(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    let mut i = start;

    // Check version strings like v2.5.0 or v1.0.0-rc.1
    if (bytes[i] == b'v' || bytes[i] == b'V')
        && i + 1 < bytes.len()
        && bytes[i + 1].is_ascii_digit()
    {
        let mut j = i + 1;
        let mut saw_dot = false;
        while j < bytes.len() {
            let b = bytes[j];
            if b.is_ascii_digit() {
                j += 1;
            } else if b == b'.' && j + 1 < bytes.len() && bytes[j + 1].is_ascii_alphanumeric() {
                saw_dot = true;
                j += 1;
            } else if (b == b'-' || b == b'+')
                && saw_dot
                && j + 1 < bytes.len()
                && bytes[j + 1].is_ascii_alphanumeric()
            {
                j += 1;
                while j < bytes.len()
                    && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'.' | b'-' | b'_'))
                {
                    j += 1;
                }
                break;
            } else {
                break;
            }
        }
        if j < bytes.len() && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
            // Fall through to full identifier scan (e.g., v2beta_handler).
        } else if saw_dot {
            return j;
        }
    }

    // Check numbers / dotted numeric versions like 2.5.0, 3.14, 1,000, 42
    if bytes[i].is_ascii_digit() {
        let mut j = i;
        while j < bytes.len() {
            let b = bytes[j];
            if b.is_ascii_digit()
                || ((b == b'.' || b == b',')
                    && j + 1 < bytes.len()
                    && bytes[j + 1].is_ascii_digit())
            {
                j += 1;
            } else {
                break;
            }
        }
        // Only stop if not immediately glued into an identifier (like `32bit` or `2fa`).
        if j >= bytes.len() || !(bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
            return j;
        }
    }

    // General ASCII identifier token
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    i
}

fn is_protected_ascii_token(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    // Pure number or dotted version/number (e.g. `42`, `3.14`, `2.5.0`, `v2.5.0`)
    if token
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b','))
    {
        return true;
    }
    if (token.starts_with('v') || token.starts_with('V'))
        && token.contains('.')
        && token[1..]
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_digit())
    {
        return true;
    }
    // snake_case / SCREAMING_SNAKE_CASE
    if token.contains('_') {
        return true;
    }
    // camelCase / PascalCase (internal lower -> upper transition, or upper -> upper -> lower like HTTPClient)
    let chars: Vec<char> = token.chars().collect();
    for w in chars.windows(2) {
        if w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase() {
            return true;
        }
    }
    for w in chars.windows(3) {
        if w[0].is_ascii_uppercase() && w[1].is_ascii_uppercase() && w[2].is_ascii_lowercase() {
            return true;
        }
    }
    false
}

fn replace_aliases_in_line(
    line: &str,
    protected: &[(usize, usize)],
    sorted_aliases: &[(&str, &str)],
    applied_aliases: &mut usize,
) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut plain_buf = String::new();
    let mut cursor = 0usize;
    let mut prot_idx = 0usize;

    while cursor < line.len() {
        if prot_idx < protected.len() {
            let (p_start, p_end) = protected[prot_idx];
            if cursor == p_start {
                if !plain_buf.is_empty() {
                    segments.push(Segment {
                        kind: SegmentKind::Plain,
                        text: std::mem::take(&mut plain_buf),
                    });
                }
                segments.push(Segment {
                    kind: SegmentKind::Protected,
                    text: line[p_start..p_end].to_owned(),
                });
                cursor = p_end;
                prot_idx += 1;
                continue;
            }
        }

        let limit = protected
            .get(prot_idx)
            .map(|(s, _)| *s)
            .unwrap_or(line.len());

        // Single-pass, longest-match-first alias replacement within unprotected slice.
        let mut matched = None;
        for &(alias, canonical) in sorted_aliases {
            if let Some(match_len) = match_alias_at(line, cursor, limit, alias) {
                matched = Some((match_len, canonical));
                break;
            }
        }

        if let Some((match_len, canonical)) = matched {
            // Emit replacement as Protected? Keep Plain so CJK/ASCII spacing works
            // around it, and because cursor jumps past `match_len` we never re-scan it.
            plain_buf.push_str(canonical);
            cursor += match_len;
            *applied_aliases += 1;
        } else {
            let ch = line[cursor..].chars().next().unwrap();
            plain_buf.push(ch);
            cursor += ch.len_utf8();
        }
    }

    if !plain_buf.is_empty() {
        segments.push(Segment {
            kind: SegmentKind::Plain,
            text: plain_buf,
        });
    }

    segments
}

fn match_alias_at(line: &str, start: usize, limit: usize, alias: &str) -> Option<usize> {
    if alias.is_empty() || start + alias.len() > limit {
        return None;
    }

    let first_alias = alias.chars().next()?;
    let last_alias = alias.chars().next_back()?;

    // Enforce ASCII identifier boundary on whichever end is ASCII alphanumeric or `_`.
    if is_ascii_ident_char(first_alias)
        && let Some(prev) = line[..start].chars().next_back()
        && is_ascii_ident_char(prev)
    {
        return None;
    }

    let slice = &line[start..limit];
    let matched_len = if alias.is_ascii() {
        let candidate = slice.get(..alias.len())?;
        if candidate.eq_ignore_ascii_case(alias) {
            alias.len()
        } else {
            return None;
        }
    } else if starts_with_ascii_ci(slice, alias) {
        alias.len()
    } else {
        return None;
    };

    if is_ascii_ident_char(last_alias)
        && let Some(next) = line[start + matched_len..].chars().next()
        && is_ascii_ident_char(next)
    {
        return None;
    }

    Some(matched_len)
}

fn starts_with_ascii_ci(haystack: &str, needle: &str) -> bool {
    let mut h = haystack.chars();
    for n in needle.chars() {
        match h.next() {
            Some(c) if c == n || (c.is_ascii() && n.is_ascii() && c.eq_ignore_ascii_case(&n)) => {}
            _ => return false,
        }
    }
    true
}

fn is_ascii_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{3000}'..='\u{303F}'
            | '\u{F900}'..='\u{FAFF}'
    ) && !is_cjk_punct(ch)
}

fn is_cjk_punct(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。'
            | '；'
            | '：'
            | '！'
            | '？'
            | '、'
            | '（'
            | '）'
            | '【'
            | '】'
            | '「'
            | '」'
            | '『'
            | '』'
            | '《'
            | '》'
            | '“'
            | '”'
            | '‘'
            | '’'
    )
}

fn normalize_segments(segments: &[Segment]) -> String {
    let mut out = String::new();
    let mut prev_kind: Option<SegmentKind> = None;

    for seg in segments {
        if seg.kind == SegmentKind::Protected {
            if let Some(prev_ch) = out.chars().next_back()
                && let Some(first_ch) = seg.text.chars().next()
                && (needs_space_between(prev_ch, first_ch)
                    || (is_cjk(prev_ch) && matches!(first_ch, '~' | '/' | '.')))
            {
                out.push(' ');
            }
            out.push_str(&seg.text);
            prev_kind = Some(SegmentKind::Protected);
            continue;
        }

        // Normalize plain text segment (preserving newlines).
        let text = normalize_plain_text(&seg.text, prev_kind == Some(SegmentKind::Protected));
        if let Some(prev_ch) = out.chars().next_back()
            && let Some(first_ch) = text.chars().next()
            && needs_space_between(prev_ch, first_ch)
        {
            out.push(' ');
        }
        // Avoid doubled spaces across segment boundaries.
        let trimmed_start = if out.ends_with(' ') {
            text.trim_start_matches(' ')
        } else {
            text.as_str()
        };
        out.push_str(trimmed_start);
        prev_kind = Some(SegmentKind::Plain);
    }

    // Final line-level trim of horizontal whitespace.
    out.split('\n')
        .map(|l| l.trim_matches(|c: char| c == ' ' || c == '\t'))
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalize_plain_text(text: &str, preceded_by_protected: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '\n' {
            while out.ends_with(' ') || out.ends_with('\t') {
                out.pop();
            }
            out.push('\n');
            i += 1;
            continue;
        }

        // Collapse horizontal whitespace
        if ch == ' ' || ch == '\t' {
            let prev = out.chars().next_back();
            let next = chars[i..].iter().copied().find(|&c| c != ' ' && c != '\t');
            // Skip spaces before/after CJK punctuation or newlines, or after opening CJK brackets.
            if (next.is_none() && !preceded_by_protected && prev.is_none())
                || matches!(next, Some('\n'))
                || next.is_some_and(is_closing_or_pause_cjk_punct)
                || prev.is_some_and(is_closing_or_pause_cjk_punct)
                || prev.is_some_and(is_opening_cjk_punct)
                || prev == Some('\n')
            {
                while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                    i += 1;
                }
                continue;
            }
            if !out.ends_with(' ') {
                out.push(' ');
            }
            while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                i += 1;
            }
            continue;
        }

        // Normalize ASCII punctuation adjacent to CJK chars.
        let normalized_ch = match ch {
            ',' | ';' | ':' | '!' | '?' => {
                let prev_is_cjk = out
                    .chars()
                    .rev()
                    .find(|&c| c != ' ')
                    .is_some_and(|c| is_cjk(c) || is_cjk_punct(c));
                let next_is_cjk = chars[i + 1..]
                    .iter()
                    .copied()
                    .find(|&c| c != ' ')
                    .is_some_and(is_cjk);
                let prev_is_digit = out.chars().next_back().is_some_and(|c| c.is_ascii_digit());
                let next_is_digit = chars.get(i + 1).is_some_and(|c| c.is_ascii_digit());
                if (ch == ':' || ch == ',') && prev_is_digit && next_is_digit {
                    ch
                } else if prev_is_cjk || next_is_cjk {
                    match ch {
                        ',' => '，',
                        ';' => '；',
                        ':' => '：',
                        '!' => '！',
                        '?' => '？',
                        _ => ch,
                    }
                } else {
                    ch
                }
            }
            _ => ch,
        };

        // Remove horizontal space immediately before CJK pause/closing punctuation.
        if is_closing_or_pause_cjk_punct(normalized_ch) {
            while out.ends_with(' ') {
                out.pop();
            }
            // Collapse duplicate Chinese punctuation like `，，` or `。。`.
            if matches!(normalized_ch, '，' | '。' | '！' | '？' | '；')
                && out.ends_with(normalized_ch)
            {
                i += 1;
                continue;
            }
        }

        if let Some(prev_ch) = out.chars().next_back()
            && needs_space_between(prev_ch, normalized_ch)
        {
            out.push(' ');
        }

        out.push(normalized_ch);
        i += 1;
    }

    out
}

fn is_closing_or_pause_cjk_punct(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。'
            | '；'
            | '：'
            | '！'
            | '？'
            | '、'
            | '）'
            | '】'
            | '」'
            | '』'
            | '》'
            | '”'
            | '’'
    )
}

fn is_opening_cjk_punct(ch: char) -> bool {
    matches!(ch, '（' | '【' | '「' | '『' | '《' | '“' | '‘')
}

fn needs_space_between(prev: char, next: char) -> bool {
    (is_cjk(prev) && next.is_ascii_alphanumeric()) || (prev.is_ascii_alphanumeric() && is_cjk(next))
}

fn strip_spurious_asr_outer_quotes(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.contains('\n') {
        return text.to_owned();
    }
    for (open, close) in [('“', '”'), ('"', '"'), ('「', '」')] {
        if let Some(rest) = trimmed.strip_prefix(open)
            && let Some(inner) = rest.strip_suffix(close)
            && !inner.contains(close)
            && has_substantive_content(inner)
        {
            return inner.trim().to_owned();
        }
    }
    text.to_owned()
}

fn is_cjk_or_ascii_substantive(ch: char) -> bool {
    ch.is_alphanumeric() || is_cjk(ch)
}

fn has_substantive_content(text: &str) -> bool {
    text.chars().any(is_cjk_or_ascii_substantive)
}

fn is_filler_char(ch: char) -> bool {
    matches!(ch, '呃' | '嗯' | '额')
}

fn is_clause_boundary_before_marker(line: &str, start: usize) -> bool {
    match line[..start].chars().rev().find(|&c| c != ' ' && c != '\t') {
        None => true,
        Some(prev) => matches!(
            prev,
            '，' | '。' | '；' | '！' | '？' | '：' | '、' | ',' | '.' | ';' | '!' | '?' | ':'
        ),
    }
}

fn is_list_boundary_before_marker(line: &str, start: usize) -> bool {
    match line[..start].chars().next_back() {
        None => true,
        Some(prev) => matches!(
            prev,
            ' ' | '\t' | '，' | '。' | '；' | '！' | '？' | '：' | ',' | ';' | '!' | '?' | ':'
        ),
    }
}

fn is_in_protected_span(pos: usize, protected: &[(usize, usize)]) -> bool {
    protected.iter().any(|&(s, e)| pos >= s && pos < e)
}

fn is_filler_pause_sep(ch: char) -> bool {
    matches!(ch, '，' | '、' | ',' | ' ' | '\t')
}

fn is_ascii_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')
}

/// Extract a single-line word/phrase correction between `before` (initial draft)
/// and `after` (user-edited draft) suitable for one-click glossary learning.
///
/// Expands partial ASCII edits to full `[A-Za-z0-9_-]` word boundaries so edits
/// like `Typelise` -> `Typeless` never yield fragmented substrings like `is` -> `es`.
pub fn extract_learned_alias(before: &str, after: &str) -> Option<(String, String)> {
    if before == after {
        return None;
    }

    let b_chars: Vec<char> = before.chars().collect();
    let a_chars: Vec<char> = after.chars().collect();

    let mut prefix = 0usize;
    while prefix < b_chars.len() && prefix < a_chars.len() && b_chars[prefix] == a_chars[prefix] {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < b_chars.len() - prefix
        && suffix < a_chars.len() - prefix
        && b_chars[b_chars.len() - 1 - suffix] == a_chars[a_chars.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut b_start = prefix;
    let mut b_end = b_chars.len() - suffix;
    let mut a_start = prefix;
    let mut a_end = a_chars.len() - suffix;

    // Reject multi-line edits.
    if b_chars[b_start..b_end]
        .iter()
        .any(|&c| matches!(c, '\n' | '\r'))
        || a_chars[a_start..a_end]
            .iter()
            .any(|&c| matches!(c, '\n' | '\r'))
    {
        return None;
    }

    // Expand left/right to full ASCII identifier boundaries when the edit touches ASCII word chars.
    let touches_left = (b_start < b_end && is_ascii_word_char(b_chars[b_start]))
        || (a_start < a_end && is_ascii_word_char(a_chars[a_start]));
    if touches_left {
        while b_start > 0 && a_start > 0 && is_ascii_word_char(b_chars[b_start - 1]) {
            b_start -= 1;
            a_start -= 1;
        }
    }

    let touches_right = (b_end > b_start && is_ascii_word_char(b_chars[b_end - 1]))
        || (a_end > a_start && is_ascii_word_char(a_chars[a_end - 1]));
    if touches_right {
        while b_end < b_chars.len() && a_end < a_chars.len() && is_ascii_word_char(b_chars[b_end]) {
            b_end += 1;
            a_end += 1;
        }
    }

    let from: String = b_chars[b_start..b_end].iter().collect();
    let to: String = a_chars[a_start..a_end].iter().collect();
    let from = from.trim().to_owned();
    let to = to.trim().to_owned();

    if from.is_empty() || to.is_empty() || from == to {
        return None;
    }
    if from.contains(['\n', '\r']) || to.contains(['\n', '\r']) {
        return None;
    }

    let from_len = from.chars().count();
    let to_len = to.chars().count();
    if !(2..=20).contains(&from_len) || !(1..=32).contains(&to_len) {
        return None;
    }

    // Reject sentence punctuation inside `from`.
    if from.chars().any(|c| {
        matches!(
            c,
            '，' | '。' | '！' | '？' | '；' | '：' | ',' | '.' | '!' | '?' | ';' | ':'
        )
    }) {
        return None;
    }

    // Reject pure numbers or pure punctuation/whitespace.
    if from.chars().all(|c| c.is_ascii_digit() || c.is_numeric()) {
        return None;
    }
    if !is_valid_learned_alias(&from, &to) {
        return None;
    }

    Some((from, to))
}

fn is_valid_learned_alias(from: &str, to: &str) -> bool {
    if from.is_empty() || to.is_empty() || from == to {
        return false;
    }
    if from.contains(['\n', '\r']) || to.contains(['\n', '\r']) {
        return false;
    }
    let from_len = from.chars().count();
    let to_len = to.chars().count();
    if !(2..=20).contains(&from_len) || !(1..=32).contains(&to_len) {
        return false;
    }
    if from.chars().any(|c| {
        matches!(
            c,
            '，' | '。' | '！' | '？' | '；' | '：' | ',' | '.' | '!' | '?' | ';' | ':'
        )
    }) {
        return false;
    }
    if from.chars().all(|c| c.is_ascii_digit() || c.is_numeric()) {
        return false;
    }
    if from
        .chars()
        .all(|c| c.is_ascii_punctuation() || is_cjk_punct(c) || c.is_whitespace())
    {
        return false;
    }
    // Reject negation/constraint flips so meaning edits are never learned as aliases.
    const GUARD_WORDS: &[&str] = &[
        "不要", "不能", "不是", "没有", "别碰", "别改", "禁止", "必须", "只能", "除了",
    ];
    !GUARD_WORDS
        .iter()
        .any(|w| from.contains(w) != to.contains(w))
}

/// Tokenize text into ASCII word runs (`[A-Za-z0-9_.-]+`) and single non-ASCII/punctuation chars
/// for multi-edit diffing.
fn tokenize_for_alias_diff(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = text[i..].chars().next().unwrap();
        if is_ascii_word_char(ch) {
            let start = i;
            i += ch.len_utf8();
            while i < bytes.len() {
                let next = text[i..].chars().next().unwrap();
                if is_ascii_word_char(next)
                    || (next == '.'
                        && i + 1 < bytes.len()
                        && text[i + 1..].chars().next().is_some_and(is_ascii_word_char))
                {
                    i += next.len_utf8();
                } else {
                    break;
                }
            }
            out.push(&text[start..i]);
        } else {
            let end = i + ch.len_utf8();
            out.push(&text[i..end]);
            i = end;
        }
    }
    out
}

/// Extract up to 6 word/phrase corrections between `before` and `after` using
/// token-level LCS diffing, supporting multiple corrections in one utterance.
pub fn extract_learned_aliases(before: &str, after: &str) -> Vec<(String, String)> {
    if before == after || before.trim().is_empty() || after.trim().is_empty() {
        return Vec::new();
    }

    let a = tokenize_for_alias_diff(before);
    let b = tokenize_for_alias_diff(after);
    // Bound DP table size so very long edits stay fast (< 1ms); fall back to single-edit.
    if a.len() > 260 || b.len() > 260 {
        return extract_learned_alias(before, after).into_iter().collect();
    }

    let n = a.len();
    let m = b.len();
    let mut dp = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    // Walk LCS to collect contiguous replacement hunks `(a_span, b_span)`.
    let mut i = 0usize;
    let mut j = 0usize;
    let mut matched_tokens = 0usize;
    let mut hunks: Vec<(String, String)> = Vec::new();
    let mut cur_a = String::new();
    let mut cur_b = String::new();

    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            if !cur_a.is_empty() || !cur_b.is_empty() {
                hunks.push((std::mem::take(&mut cur_a), std::mem::take(&mut cur_b)));
            }
            matched_tokens += 1;
            i += 1;
            j += 1;
        } else if i < n && (j == m || dp[i + 1][j] >= dp[i][j + 1]) {
            cur_a.push_str(a[i]);
            i += 1;
        } else {
            cur_b.push_str(b[j]);
            j += 1;
        }
    }
    if !cur_a.is_empty() || !cur_b.is_empty() {
        hunks.push((cur_a, cur_b));
    }

    // Require strong shared context (>= 45% tokens unchanged) so unrelated texts never produce aliases.
    let denom = n.max(m).max(1);
    if matched_tokens.saturating_mul(100) < denom.saturating_mul(45) {
        return Vec::new();
    }

    let mut out = Vec::new();
    for (raw_from, raw_to) in hunks {
        let from = raw_from.trim().to_owned();
        let to = raw_to.trim().to_owned();
        if is_valid_learned_alias(&from, &to) && !out.iter().any(|(f, t)| f == &from && t == &to) {
            out.push((from, to));
            if out.len() >= 6 {
                break;
            }
        }
    }
    if out.is_empty() {
        return extract_learned_alias(before, after).into_iter().collect();
    }
    out
}

/// Extract learned aliases even when `edited_snippet` is only a partial excerpt
/// (e.g. one edited sentence copied from a longer pasted paragraph).
pub fn extract_learned_aliases_from_snippet(
    full_before: &str,
    edited_snippet: &str,
) -> Vec<(String, String)> {
    let direct = extract_learned_aliases(full_before, edited_snippet);
    if !direct.is_empty() {
        return direct;
    }

    let snippet = edited_snippet.trim();
    if snippet.chars().count() < 4 || snippet.len() >= full_before.len() {
        return Vec::new();
    }

    // Split `full_before` into clauses/sentences and align `snippet` against the best match.
    let mut best_clause = "";
    let mut best_score = 0usize;
    let snippet_tokens = tokenize_for_alias_diff(snippet);
    if snippet_tokens.is_empty() {
        return Vec::new();
    }

    for clause in full_before.split(['\n', '。', '！', '？', '；']) {
        let c = clause.trim();
        if c.chars().count() < 4 {
            continue;
        }
        let c_tokens = tokenize_for_alias_diff(c);
        let shared = snippet_tokens
            .iter()
            .filter(|t| !t.trim().is_empty() && c_tokens.contains(t))
            .count();
        if shared > best_score {
            best_score = shared;
            best_clause = c;
        }
    }

    // Require at least 45% token overlap with the matched clause.
    if !best_clause.is_empty()
        && best_score.saturating_mul(100) >= snippet_tokens.len().saturating_mul(45)
    {
        return extract_learned_aliases(best_clause, snippet);
    }

    Vec::new()
}

/// Detect spoken filler words that the user explicitly deleted between `before` and `after`.
pub fn extract_removed_fillers(before: &str, after: &str) -> Vec<String> {
    const CANDIDATE_FILLERS: &[&str] = &[
        "就是说",
        "然后的话",
        "怎么说呢",
        "其实吧",
        "反正就是",
        "那个什么",
        "也就是说",
        "基本上就是",
        "然后",
        "就是",
        "那个",
        "其实",
        "反正",
        "对吧",
        "是吧",
    ];
    if before == after || before.trim().is_empty() || after.trim().is_empty() {
        return Vec::new();
    }
    let mut removed = Vec::new();
    for &filler in CANDIDATE_FILLERS {
        let before_cnt = before.matches(filler).count();
        let after_cnt = after.matches(filler).count();
        if before_cnt > after_cnt {
            // Avoid double-counting a shorter filler when a longer one containing it was already recorded.
            if !removed
                .iter()
                .any(|existing: &String| existing.contains(filler))
            {
                removed.push(filler.to_owned());
            }
        }
    }
    removed
}

/// Return `true` when `(spoken, edited)` is a safe, moderate stylistic edit suitable
/// for automatic few-shot style learning (no URLs/paths/long numbers, risk-clear,
/// and neither trivial nor a full rewrite).
pub fn is_safe_auto_style_example(spoken: &str, edited: &str) -> bool {
    let s = spoken.trim();
    let e = edited.trim();
    if s.is_empty() || e.is_empty() || s == e {
        return false;
    }
    let s_chars = s.chars().count();
    let e_chars = e.chars().count();
    if !(12..=120).contains(&s_chars) || !(10..=120).contains(&e_chars) {
        return false;
    }
    // Skip anything that looks like a URL, file path, email, token, or multi-line block.
    for text in [s, e] {
        if text.contains('\n')
            || text.contains("://")
            || text.contains('@')
            || text.contains('/')
            || text.contains('\\')
        {
            return false;
        }
        // Skip strings containing long digit sequences (phone numbers, IDs, ports).
        let mut digit_run = 0usize;
        for ch in text.chars() {
            if ch.is_ascii_digit() {
                digit_run += 1;
                if digit_run >= 5 {
                    return false;
                }
            } else {
                digit_run = 0;
            }
        }
    }
    // Must not introduce any semantic risk (negation/number/unit/identifier change).
    if crate::risk::assess_risk(s, e).is_flagged() {
        return false;
    }
    // Must be a genuine stylistic adjustment (not a single typo and not a complete rewrite).
    let s_toks = tokenize_for_alias_diff(s);
    let e_toks = tokenize_for_alias_diff(e);
    if s_toks.is_empty() || e_toks.is_empty() {
        return false;
    }
    let shared = e_toks.iter().filter(|t| s_toks.contains(t)).count();
    let overlap_pct = shared.saturating_mul(100) / s_toks.len().max(e_toks.len());
    (55..=92).contains(&overlap_pct)
}

fn is_list_sep(ch: char) -> bool {
    matches!(ch, '，' | '、' | '：' | ':' | ' ' | '\t')
}

/// Remove standalone hesitation fillers (`呃`/`嗯`/`额` followed by pause separator)
/// only at line start or immediately after clause punctuation, and only when substantive
/// content follows. Never removes `呃不`, standalone `嗯。`, or words like `那个`/`就是`.
fn strip_standalone_fillers_line(line: &str) -> String {
    if line.is_empty() {
        return String::new();
    }
    let protected = find_protected_spans(line);
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    let mut changed = false;

    while i < line.len() {
        if is_in_protected_span(i, &protected) {
            let &(p_start, p_end) = protected.iter().find(|&&(s, e)| i >= s && i < e).unwrap();
            let _ = p_start;
            out.push_str(&line[i..p_end]);
            i = p_end;
            continue;
        }

        let ch = line[i..].chars().next().unwrap();
        if is_filler_char(ch) && is_clause_boundary_before_marker(line, i) {
            let mut end = i + ch.len_utf8();
            let sep_start = end;
            while end < line.len() {
                let next = line[end..].chars().next().unwrap();
                if is_filler_pause_sep(next) {
                    end += next.len_utf8();
                } else {
                    break;
                }
            }
            if end > sep_start && has_substantive_content(&line[end..]) {
                i = end;
                changed = true;
                continue;
            }
        }

        out.push(ch);
        i += ch.len_utf8();
    }

    if !changed {
        return line.to_owned();
    }
    let trimmed = out.trim_matches(|c: char| c == ' ' || c == '\t');
    if !has_substantive_content(trimmed) {
        line.to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[derive(Debug, Clone, Copy)]
struct ListMarker {
    start: usize,
    end: usize,
    rank: usize,
}

/// Format explicit paired enumerations into clean multiline lists:
/// - `第一` + `第二` [+ `第三`..`第九`] -> `1. ...` / `2. ...`
/// - `首先` + `其次` [+ `再次` / `最后`] -> `- ...` (avoids inventing numbers for Layer 3)
fn format_explicit_lists_line(line: &str) -> String {
    if line.is_empty() {
        return String::new();
    }
    let protected = find_protected_spans(line);

    if let Some(formatted) = try_format_numbered_list(line, &protected) {
        return formatted;
    }
    if let Some(formatted) = try_format_bullet_list(line, &protected) {
        return formatted;
    }
    line.to_owned()
}

fn try_format_numbered_list(line: &str, protected: &[(usize, usize)]) -> Option<String> {
    const ORD_DIGITS: [char; 9] = ['一', '二', '三', '四', '五', '六', '七', '八', '九'];
    let mut all_markers = Vec::new();
    let mut i = 0usize;

    while i < line.len() {
        if is_in_protected_span(i, protected) {
            let &(_, p_end) = protected.iter().find(|&&(s, e)| i >= s && i < e).unwrap();
            i = p_end;
            continue;
        }
        let rest = &line[i..];
        let ch = rest.chars().next().unwrap();
        if ch == '第' && is_list_boundary_before_marker(line, i) {
            let after_di = i + ch.len_utf8();
            if let Some(digit) = line[after_di..].chars().next()
                && let Some(pos) = ORD_DIGITS.iter().position(|&d| d == digit)
            {
                let mut end = after_di + digit.len_utf8();
                if let Some(clf) = line[end..].chars().next()
                    && matches!(clf, '点' | '条' | '步' | '个')
                {
                    end += clf.len_utf8();
                }
                let sep_start = end;
                while end < line.len() {
                    let sep = line[end..].chars().next().unwrap();
                    if is_list_sep(sep) {
                        end += sep.len_utf8();
                    } else {
                        break;
                    }
                }
                if end > sep_start {
                    all_markers.push(ListMarker {
                        start: i,
                        end,
                        rank: pos + 1,
                    });
                    i = end;
                    continue;
                }
            }
        }
        i += ch.len_utf8();
    }

    // Require consecutive ordinal run starting at 1 (`第一`, `第二`, ...), length >= 2.
    let mut run = Vec::new();
    let mut expected_rank = 1usize;
    for marker in all_markers {
        if marker.rank == expected_rank {
            run.push(marker);
            expected_rank += 1;
        } else if !run.is_empty() {
            break;
        }
    }
    if run.len() < 2 {
        return None;
    }

    render_list(line, &run, |idx| format!("{}. ", idx + 1))
}

fn try_format_bullet_list(line: &str, protected: &[(usize, usize)]) -> Option<String> {
    const WORDS: [(&str, usize); 4] = [("首先", 1), ("其次", 2), ("再次", 3), ("最后", 4)];
    let mut all_markers = Vec::new();
    let mut i = 0usize;

    while i < line.len() {
        if is_in_protected_span(i, protected) {
            let &(_, p_end) = protected.iter().find(|&&(s, e)| i >= s && i < e).unwrap();
            i = p_end;
            continue;
        }
        let rest = &line[i..];
        let mut matched = None;
        if is_list_boundary_before_marker(line, i) {
            for &(word, rank) in &WORDS {
                if rest.starts_with(word) {
                    let mut end = i + word.len();
                    let sep_start = end;
                    while end < line.len() {
                        let sep = line[end..].chars().next().unwrap();
                        if is_list_sep(sep) {
                            end += sep.len_utf8();
                        } else {
                            break;
                        }
                    }
                    if end > sep_start {
                        matched = Some(ListMarker {
                            start: i,
                            end,
                            rank,
                        });
                        break;
                    }
                }
            }
        }
        if let Some(m) = matched {
            all_markers.push(m);
            i = m.end;
        } else {
            i += rest.chars().next().unwrap().len_utf8();
        }
    }

    // Require at least `首先` (1) followed by `其次` (2), then optional strictly increasing `再次` (3) / `最后` (4).
    let mut run: Vec<ListMarker> = Vec::new();
    for m in all_markers {
        if run.is_empty() {
            if m.rank == 1 {
                run.push(m);
            }
        } else if run.len() == 1 {
            if m.rank == 2 {
                run.push(m);
            }
        } else if m.rank > run.last().unwrap().rank {
            run.push(m);
        }
    }
    if run.len() < 2 || run[0].rank != 1 || run[1].rank != 2 {
        return None;
    }

    render_list(line, &run, |_| "- ".to_owned())
}

fn render_list<F>(line: &str, markers: &[ListMarker], prefix: F) -> Option<String>
where
    F: Fn(usize) -> String,
{
    let lead = line[..markers[0].start].trim_matches(|c: char| c == ' ' || c == '\t');
    let mut out_lines = Vec::new();
    if !lead.is_empty() {
        out_lines.push(lead.to_owned());
    }

    for (idx, m) in markers.iter().enumerate() {
        let next_start = markers.get(idx + 1).map_or(line.len(), |n| n.start);
        let mut body = line[m.end..next_start].trim_matches(|c: char| c == ' ' || c == '\t');
        if idx + 1 < markers.len() {
            body = body.trim_end_matches(['，', '、', '；', ',', ';']);
            body = body.trim_end_matches([' ', '\t']);
        }
        if !has_substantive_content(body) {
            return None;
        }
        out_lines.push(format!("{}{}", prefix(idx), body));
    }

    Some(out_lines.join("\n"))
}

fn find_matched_terms(text: &str, terms: &[String]) -> Vec<String> {
    let mut matched = Vec::new();
    for term in terms {
        if term.is_empty() {
            continue;
        }
        if contains_term_with_boundary(text, term) && !matched.iter().any(|t| t == term) {
            matched.push(term.clone());
        }
    }
    matched
}

fn contains_term_with_boundary(text: &str, term: &str) -> bool {
    let first_is_ident = term.chars().next().is_some_and(is_ascii_ident_char);
    let last_is_ident = term.chars().next_back().is_some_and(is_ascii_ident_char);

    let lower_text = text.to_ascii_lowercase();
    let lower_term = term.to_ascii_lowercase();
    let mut search_from = 0usize;

    while let Some(rel) = lower_text[search_from..].find(&lower_term) {
        let start = search_from + rel;
        let end = start + lower_term.len();
        let left_ok = !first_is_ident
            || lower_text[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !is_ascii_ident_char(c));
        let right_ok = !last_is_ident
            || lower_text[end..]
                .chars()
                .next()
                .is_none_or(|c| !is_ascii_ident_char(c));
        if left_ok && right_ok {
            return true;
        }
        let step = lower_text[start..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        search_from = start + step;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_glossary() -> GlossaryConfig {
        let mut g = GlossaryConfig {
            terms: vec![
                "SystemVerilog".to_owned(),
                "Vivado".to_owned(),
                "XDC".to_owned(),
                "T3 Code".to_owned(),
                "staging".to_owned(),
                "prod".to_owned(),
            ],
            aliases: Default::default(),
        };
        g.aliases
            .insert("system verilog".to_owned(), "SystemVerilog".to_owned());
        g.aliases.insert("verilog".to_owned(), "Verilog".to_owned());
        g.aliases.insert("维瓦多".to_owned(), "Vivado".to_owned());
        g.aliases.insert("xdc".to_owned(), "XDC".to_owned());
        g.aliases.insert("foo".to_owned(), "BAR".to_owned());
        g.aliases.insert("BAR".to_owned(), "BAZ".to_owned());
        g
    }

    #[test]
    fn longest_match_and_no_cascading_replacement() {
        let g = sample_glossary();
        let out = apply_layer1("先用system verilog再用foo", &g);
        assert_eq!(out.text, "先用 SystemVerilog 再用 BAR");
        assert_eq!(out.applied_aliases, 2);
        assert!(out.matched_terms.contains(&"SystemVerilog".to_owned()));
    }

    #[test]
    fn protects_urls_paths_versions_and_code_identifiers() {
        let mut g = sample_glossary();
        g.aliases.insert("main".to_owned(), "MAIN".to_owned());
        g.aliases.insert("xdc".to_owned(), "XDC".to_owned());
        g.aliases.insert("v2".to_owned(), "V2".to_owned());

        let input = "查看https://example.com/foo/xdc?main=1 和src/main.rs 以及~/foo_xdc.toml，版本v2.5.0，保留foo_bar和camelCaseFoo和PascalFoo";
        let out = apply_layer1(input, &g);
        assert!(out.text.contains("https://example.com/foo/xdc?main=1"));
        assert!(out.text.contains("src/main.rs"));
        assert!(out.text.contains("~/foo_xdc.toml"));
        assert!(out.text.contains("v2.5.0"));
        assert!(out.text.contains("foo_bar"));
        assert!(out.text.contains("camelCaseFoo"));
        assert!(out.text.contains("PascalFoo"));
        assert_eq!(out.applied_aliases, 0);
    }

    #[test]
    fn normalizes_spacing_and_cjk_punctuation() {
        let g = sample_glossary();
        let input = "先把超时改成15秒, 不要碰prod!检查一下xdc?  谢谢。。";
        let out = apply_layer1(input, &g);
        assert_eq!(
            out.text,
            "先把超时改成 15 秒，不要碰 prod！检查一下 XDC？谢谢。"
        );
    }

    #[test]
    fn does_not_rewrite_semantic_corrections_in_layer1() {
        let g = sample_glossary();
        let input = "改成 15 秒，不，50 秒";
        let out = apply_layer1(input, &g);
        assert_eq!(out.text, "改成 15 秒，不，50 秒");
    }

    #[test]
    fn preserves_numeric_times_and_thousands_separators() {
        let g = GlossaryConfig::default();
        let out = apply_layer1("时间12:30，预算1,000元", &g);
        assert_eq!(out.text, "时间 12:30，预算 1,000 元");
    }

    #[test]
    fn debug_output_does_not_leak_transcript() {
        let out = apply_layer1("secret-transcript-text", &GlossaryConfig::default());
        let dbg = format!("{out:?}");
        assert!(!dbg.contains("secret-transcript-text"));
    }

    #[test]
    fn strips_standalone_hesitation_fillers_conservatively() {
        let g = GlossaryConfig::default();
        assert_eq!(
            apply_layer1("呃，我感觉现在确实好很多。", &g).text,
            "我感觉现在确实好很多。"
        );
        assert_eq!(
            apply_layer1("没问题。呃，之前是不是这样？", &g).text,
            "没问题。之前是不是这样？"
        );
        assert_eq!(apply_layer1("嗯，开始吧", &g).text, "开始吧");
        assert_eq!(apply_layer1("额、等一下", &g).text, "等一下");

        // Must preserve standalone utterances with no substantive remainder.
        assert_eq!(apply_layer1("嗯", &g).text, "嗯");
        assert_eq!(apply_layer1("嗯。", &g).text, "嗯。");
        assert_eq!(apply_layer1("呃？", &g).text, "呃？");
        assert_eq!(apply_layer1("嗯，。", &g).text, "嗯，。");

        // Must preserve correction signals and ambiguous/meaningful words.
        assert_eq!(
            apply_layer1("改成 15 秒，呃不，50 秒", &g).text,
            "改成 15 秒，呃不，50 秒"
        );
        assert_eq!(
            apply_layer1("15 秒还是 50 秒，先不定", &g).text,
            "15 秒还是 50 秒，先不定"
        );
        assert_eq!(
            apply_layer1("那个，就是，然后，啊，哦，吧，不", &g).text,
            "那个，就是，然后，啊，哦，吧，不"
        );
    }

    #[test]
    fn formats_explicit_numbered_and_bullet_lists_conservatively() {
        let g = GlossaryConfig::default();
        assert_eq!(
            apply_layer1("有两点：第一，检查日志。第二，别改配置。", &g).text,
            "有两点：\n1. 检查日志。\n2. 别改配置。"
        );
        assert_eq!(
            apply_layer1(
                "第一点，看 src/main.rs。第二点，改 config。第三点，跑测试。",
                &g
            )
            .text,
            "1. 看 src/main.rs。\n2. 改 config。\n3. 跑测试。"
        );
        assert_eq!(
            apply_layer1("首先，检查日志。其次，别改配置。最后，跑测试。", &g).text,
            "- 检查日志。\n- 别改配置。\n- 跑测试。"
        );

        // Must NOT trigger on mid-sentence ordinal nouns or single markers.
        assert_eq!(
            apply_layer1("先把第一条改成 15 秒，第二条改成 50 秒", &g).text,
            "先把第一条改成 15 秒，第二条改成 50 秒"
        );
        assert_eq!(
            apply_layer1("首先我想说一下，但没有第二点", &g).text,
            "首先我想说一下，但没有第二点"
        );
    }

    #[test]
    fn strips_spurious_asr_full_utterance_outer_quotes_only() {
        let g = GlossaryConfig::default();
        assert_eq!(
            apply_layer1("“我希望他能够去跑步。”", &g).text,
            "我希望他能够去跑步。"
        );
        assert_eq!(
            apply_layer1("他说：“我希望他能够去跑步。”", &g).text,
            "他说：“我希望他能够去跑步。”"
        );
        assert_eq!(
            apply_layer1("“不要改”和“别碰”", &g).text,
            "“不要改”和“别碰”"
        );
    }

    #[test]
    fn extract_learned_alias_expands_ascii_boundaries_and_filters_unsafe_edits() {
        // ASCII word boundary expansion (no fragmented substring like `is` -> `es` or `i` -> `e`).
        assert_eq!(
            extract_learned_alias("就比如说 Typelise 很好", "就比如说 Typeless 很好"),
            Some(("Typelise".to_owned(), "Typeless".to_owned()))
        );
        assert_eq!(
            extract_learned_alias("检查 foo-bar 配置", "检查 foo-baz 配置"),
            Some(("foo-bar".to_owned(), "foo-baz".to_owned()))
        );
        // Pure casing correction is allowed.
        assert_eq!(
            extract_learned_alias("不要修改 xdc 文件", "不要修改 XDC 文件"),
            Some(("xdc".to_owned(), "XDC".to_owned()))
        );
        // Multi-char Chinese homophone correction.
        assert_eq!(
            extract_learned_alias("打开维瓦多看看", "打开Vivado看看"),
            Some(("维瓦多".to_owned(), "Vivado".to_owned()))
        );
        assert_eq!(
            extract_learned_alias("用昆山四B跑一下", "用Qwen3-4B跑一下"),
            Some(("昆山四B".to_owned(), "Qwen3-4B".to_owned()))
        );
        // Middle edit inside ASCII word expands on both left and right.
        assert_eq!(
            extract_learned_alias("运行 my_servce 吧", "运行 my_service 吧"),
            Some(("my_servce".to_owned(), "my_service".to_owned()))
        );
        // Trailing punctuation or space does not expand into the adjacent word.
        assert_eq!(extract_learned_alias("用 Vivado", "用 Vivado。"), None);
        assert_eq!(extract_learned_alias("用 Vivado", "用 Vivado "), None);

        // Identical or cross-line diffs rejected.
        assert_eq!(extract_learned_alias("相同文本", "相同文本"), None);
        assert_eq!(
            extract_learned_alias("第一行\n第二行", "第一行第二行"),
            None
        );
        // Same-line edit on one line of a multiline draft still extracts cleanly.
        assert_eq!(
            extract_learned_alias("第一行\n用 Typelise 吧", "第一行\n用 Typeless 吧"),
            Some(("Typelise".to_owned(), "Typeless".to_owned()))
        );

        // Single Chinese character edit rejected.
        assert_eq!(extract_learned_alias("今天吃面", "今天吃饭"), None);
        // Pure digits or punctuation rejected.
        assert_eq!(extract_learned_alias("超时 15 秒", "超时 50 秒"), None);
        assert_eq!(extract_learned_alias("哈哈。。", "哈哈！！"), None);
        // Sentence punctuation inside `from` rejected.
        assert_eq!(extract_learned_alias("你好，世界", "再见世界"), None);
        // Overlong `from` (> 20 chars) rejected.
        assert_eq!(
            extract_learned_alias("abcdefghijklmnopqrstuvwxyz", "short"),
            None
        );
        // Overlong `to` (> 32 chars) rejected.
        assert_eq!(
            extract_learned_alias("ab", "123456789012345678901234567890123"),
            None
        );
    }

    #[test]
    fn extracts_multiple_edits_and_partial_snippets_while_rejecting_negation_flips() {
        let multi = extract_learned_aliases(
            "我们在海普兰上用维瓦多和 LMMCP 跑一下",
            "我们在Hyprland上用Vivado和 llama.cpp 跑一下",
        );
        assert!(multi.contains(&("海普兰".to_owned(), "Hyprland".to_owned())));
        assert!(multi.contains(&("维瓦多".to_owned(), "Vivado".to_owned())));
        assert!(multi.contains(&("LMMCP".to_owned(), "llama.cpp".to_owned())));

        // Partial snippet copied from a longer pasted paragraph.
        let full =
            "今天先把前端页面改一下。然后我们在海普兰上把 LMMCP 的端口调好。最后再跑一遍测试。";
        let snippet = "然后我们在Hyprland上把 llama.cpp 的端口调好";
        let from_snippet = extract_learned_aliases_from_snippet(full, snippet);
        assert!(from_snippet.contains(&("海普兰".to_owned(), "Hyprland".to_owned())));
        assert!(from_snippet.contains(&("LMMCP".to_owned(), "llama.cpp".to_owned())));

        // Negation flip must never be learned as an alias.
        assert!(extract_learned_aliases("不要修改这个文件", "要修改这个文件").is_empty());

        // Automatic filler removal extraction.
        let fillers = extract_removed_fillers(
            "就是说然后的话我觉得这个功能挺好用的",
            "我觉得这个功能挺好用的",
        );
        assert!(fillers.contains(&"就是说".to_owned()));
        assert!(fillers.contains(&"然后的话".to_owned()));

        // Safe auto style example accepts moderate stylistic tweaks, rejects sensitive/risky edits.
        assert!(is_safe_auto_style_example(
            "就是说我觉得今天先把测试全部跑通了然后再发布吧",
            "我觉得今天先把测试跑通再发布吧。"
        ));
        assert!(!is_safe_auto_style_example(
            "打开 https://example.com 检查接口状态",
            "打开 https://example.com 检查状态"
        ));
        assert!(!is_safe_auto_style_example(
            "把超时改成 15 秒不要碰 prod 环境",
            "把超时改成 50 秒碰 prod 环境"
        ));
    }
}
