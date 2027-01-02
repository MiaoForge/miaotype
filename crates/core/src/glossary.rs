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

/// Strict allowlist of pure spoken Chinese fillers eligible for P2.2 adaptation.
/// Prevents arbitrary words (negations, numbers, technical terms) from ever being adopted.
pub const ADOPTABLE_FILLERS: &[&str] = &[
    "呃",
    "嗯",
    "额",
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
    "我觉得",
];

pub fn is_adoptable_filler(word: &str) -> bool {
    ADOPTABLE_FILLERS.contains(&word.trim())
}

/// Apply personal alias replacements and basic spacing/punctuation cleanup.
pub fn apply_layer1(input: &str, glossary: &GlossaryConfig) -> Layer1Output {
    apply_layer1_inner(input, glossary, true, true, &[], true)
}

/// Apply Layer 1 respecting the user's explicit `StyleConfig` switches
/// (`clean_fillers`, `semantic_formatting`, `auto_lists`) and any locally adopted
/// safe filler preferences (`style.adapted_fillers`).
pub fn apply_layer1_with_style(
    input: &str,
    glossary: &GlossaryConfig,
    style: &crate::config::StyleConfig,
) -> Layer1Output {
    let strip_fillers = style.clean_fillers && !style.fix_only_mode;
    let format_lists =
        (style.semantic_formatting && style.auto_lists && !style.fix_only_mode) || style.list_mode;
    let adopted = if strip_fillers && style.conciseness != crate::config::Conciseness::Verbatim {
        style.adapted_fillers.as_slice()
    } else {
        &[]
    };
    apply_layer1_inner(
        input,
        glossary,
        strip_fillers,
        format_lists,
        adopted,
        style.dedupe_repetition && !style.fix_only_mode,
    )
}

/// Pure rule-based typo/alias/spacing/punctuation cleanup **without** deleting
/// fillers or reformatting lists. Used by `DraftRepolishMode::FixOnly`.
pub fn apply_layer1_fix_only(input: &str, glossary: &GlossaryConfig) -> Layer1Output {
    apply_layer1_inner(input, glossary, false, false, &[], false)
}

fn apply_layer1_inner(
    input: &str,
    glossary: &GlossaryConfig,
    strip_fillers: bool,
    format_lists: bool,
    adapted_fillers: &[(String, u8)],
    dedupe_repetition: bool,
) -> Layer1Output {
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

    // Identify full-text structural protected spans (fenced code blocks, inline
    // paired backticks, and explicit paired quotes including multi-line quotes)
    // BEFORE splitting by newline so indentation, double spaces, internal newlines,
    // fillers, and terms inside them remain verbatim across every Layer 1 step.
    let structural = find_structural_protected_spans(input);
    let mut applied_aliases = 0usize;
    let mut segments = Vec::new();
    let mut cursor = 0usize;

    let push_plain_chunk =
        |chunk: &str, segments: &mut Vec<Segment>, applied_aliases: &mut usize| {
            if chunk.is_empty() {
                return;
            }
            let mut line_iter = chunk.split('\n').peekable();
            while let Some(line) = line_iter.next() {
                let mut protected = find_protected_spans(line);
                // Protect exact canonical multi-word glossary terms and active scene built-in
                // multi-word terms (e.g., `T3 Code`) from being partially rewritten by shorter
                // legacy aliases (e.g., `code -> tool call`), even when personal `terms` is empty.
                let term_spans = find_canonical_multiword_term_spans(
                    line,
                    &glossary.terms,
                    glossary.scene.builtin_terms(),
                );
                for (ts, te) in term_spans {
                    if !protected.iter().any(|&(ps, pe)| ts < pe && te > ps) {
                        protected.push((ts, te));
                    }
                }
                protected.sort_by_key(|&(s, e)| (s, e));
                let replaced_segments =
                    replace_aliases_in_line(line, &protected, &sorted_aliases, applied_aliases);
                segments.extend(replaced_segments);
                if line_iter.peek().is_some() {
                    segments.push(Segment {
                        kind: SegmentKind::Plain,
                        text: "\n".to_owned(),
                    });
                }
            }
        };

    for (s, e) in structural {
        if cursor < s {
            push_plain_chunk(&input[cursor..s], &mut segments, &mut applied_aliases);
        }
        segments.push(Segment {
            kind: SegmentKind::Protected,
            text: input[s..e].to_owned(),
        });
        cursor = e;
    }
    if cursor < input.len() {
        push_plain_chunk(&input[cursor..], &mut segments, &mut applied_aliases);
    }

    let normalized = normalize_segments(&segments);
    let with_fillers = if strip_fillers || format_lists {
        apply_line_transforms_outside_structural(&normalized, strip_fillers, format_lists)
    } else {
        normalized
    };
    // Run adopted P2.2 filler cleanup on the FULL text so multi-line quotes
    // (`他说：“第一句。\n那个，就是，第二句。”`), fenced code blocks, and inline
    // backtick code spans (`` `A，就是，B` ``) are strictly preserved across newlines.
    let cleaned = if !adapted_fillers.is_empty() {
        clean_adopted_fillers_text(&with_fillers, adapted_fillers, dedupe_repetition)
    } else {
        with_fillers
    };
    // Strip spurious full-utterance ASR outer quotes ONLY AFTER all filler/list/
    // adaptation transforms so internal text inside quotes is never cleaned after
    // unwrapping, while preserving agreed ASR compatibility (`“我希望他能够去跑步。”`).
    let final_text = if strip_fillers || format_lists {
        strip_spurious_asr_outer_quotes(&cleaned)
    } else {
        cleaned
    };
    let matched_terms = find_matched_terms(&final_text, &glossary.terms);

    Layer1Output {
        text: final_text,
        matched_terms,
        applied_aliases,
    }
}

/// Apply single-line filler stripping and explicit list formatting strictly OUTSIDE
/// structural protected spans (fenced code blocks, inline backticks, paired quotes).
fn apply_line_transforms_outside_structural(
    text: &str,
    strip_fillers: bool,
    format_lists: bool,
) -> String {
    let structural = find_structural_protected_spans(text);
    if structural.is_empty() {
        return text
            .split('\n')
            .map(|line| {
                let s = if strip_fillers {
                    strip_standalone_fillers_line(line)
                } else {
                    line.to_owned()
                };
                if format_lists {
                    format_explicit_lists_line(&s)
                } else {
                    s
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
    }

    // Track line slices with their exact structural sub-spans so lines containing
    // inline backticks/quotes can still strip leading outer fillers (`呃，保留 `...``)
    // while lines inside fenced blocks or multi-line quotes remain untouched.
    let mut out = String::with_capacity(text.len());
    let mut line_start = 0usize;
    let mut parts = text.split('\n').peekable();
    while let Some(line) = parts.next() {
        let line_end = line_start + line.len();
        let line_structural: Vec<(usize, usize)> = structural
            .iter()
            .filter_map(|&(s, e)| {
                if s < line_end && e > line_start {
                    Some((s.saturating_sub(line_start), e.min(line_end) - line_start))
                } else {
                    None
                }
            })
            .collect();
        let fully_protected = line_structural
            .iter()
            .any(|&(s, e)| s == 0 && e == line.len())
            || structural
                .iter()
                .any(|&(s, e)| s < line_start && e >= line_end);
        let transformed = if fully_protected {
            line.to_owned()
        } else {
            let s = if strip_fillers {
                strip_standalone_fillers_line_with_extra(line, &line_structural)
            } else {
                line.to_owned()
            };
            if format_lists {
                let s_structural = find_structural_protected_spans(&s);
                format_explicit_lists_line_with_extra(&s, &s_structural)
            } else {
                s
            }
        };
        out.push_str(&transformed);
        if parts.peek().is_some() {
            out.push('\n');
        }
        line_start = line_end + 1;
    }
    out
}

/// Find non-overlapping full-text **structural** protected byte ranges across newlines:
/// 1. Fenced code blocks (```` ```...``` ```` with opening fence at line start)
/// 2. Inline paired backticks (`` `...` ``)
/// 3. Explicit paired quotes (`“...”`, `「...」` across newlines; single-line `"..."`)
///
/// Unmatched delimiters are ignored so a lone backtick or quote never swallows the rest
/// of the transcript.
pub(crate) fn find_structural_protected_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        // 1. Fenced code block starting with ``` at line start (optional leading spaces/tabs).
        if bytes[i] == b'`'
            && text[i..].starts_with("```")
            && is_fence_line_start(text, i)
            && let Some(end) = scan_fenced_code_block_end(text, i)
        {
            spans.push((i, end));
            i = end;
            continue;
        }

        // 2. Paired inline backticks (`...`).
        if bytes[i] == b'`' {
            if let Some(rel) = text[i + 1..].find('`') {
                let end = i + 1 + rel + 1;
                spans.push((i, end));
                i = end;
                continue;
            }
            i += 1;
            continue;
        }

        let ch = text[i..].chars().next().unwrap();

        // 3. Explicit paired curly quotes (“...”), allowing nested pairs and newlines.
        if ch == '“' {
            if let Some(end) = scan_balanced_pair_end(text, i, '“', '”') {
                spans.push((i, end));
                i = end;
                continue;
            }
            i += ch.len_utf8();
            continue;
        }

        // 4. Explicit paired corner quotes (「...」), allowing nested pairs and newlines.
        if ch == '「' {
            if let Some(end) = scan_balanced_pair_end(text, i, '「', '」') {
                spans.push((i, end));
                i = end;
                continue;
            }
            i += ch.len_utf8();
            continue;
        }

        // 5. Paired ASCII double quotes ("...") within a single line.
        if ch == '"' {
            let line_end = text[i + 1..]
                .find('\n')
                .map_or(text.len(), |rel| i + 1 + rel);
            if let Some(rel) = text[i + 1..line_end].find('"') {
                let end = i + 1 + rel + 1;
                spans.push((i, end));
                i = end;
                continue;
            }
            i += 1;
            continue;
        }

        i += ch.len_utf8();
    }

    spans
}

fn is_fence_line_start(text: &str, pos: usize) -> bool {
    let line_start = text[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    text[line_start..pos]
        .bytes()
        .all(|b| b == b' ' || b == b'\t')
}

fn scan_fenced_code_block_end(text: &str, start: usize) -> Option<usize> {
    let first_nl = text[start..].find('\n')?;
    let mut line_start = start + first_nl + 1;
    while line_start <= text.len() {
        let line_end = text[line_start..]
            .find('\n')
            .map_or(text.len(), |rel| line_start + rel);
        let line = &text[line_start..line_end];
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.starts_with("```") {
            let fence_end = line_start + line.len();
            return Some(fence_end);
        }
        if line_end == text.len() {
            break;
        }
        line_start = line_end + 1;
    }
    None
}

fn scan_balanced_pair_end(text: &str, start: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    for (rel, ch) in text[start..].char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(start + rel + ch.len_utf8());
            }
        }
    }
    None
}

/// Find non-overlapping exact occurrences of multi-word canonical glossary terms
/// (such as `T3 Code`) so shorter legacy aliases (such as `code -> tool call`)
/// cannot corrupt them mid-phrase.
pub(crate) fn find_canonical_multiword_term_spans(
    line: &str,
    terms: &[String],
    scene_terms: &[&str],
) -> Vec<(usize, usize)> {
    let mut multi: Vec<&str> = terms
        .iter()
        .map(String::as_str)
        .chain(scene_terms.iter().copied())
        .map(str::trim)
        .filter(|t| t.contains(' ') && t.is_ascii())
        .collect();
    multi.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    multi.dedup();
    let mut spans = Vec::new();
    for term in multi {
        let mut from = 0usize;
        while let Some(rel) = line[from..].find(term) {
            let start = from + rel;
            let end = start + term.len();
            let prev_ok = line[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
            let next_ok = line[end..]
                .chars()
                .next()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
            if prev_ok && next_ok && !spans.iter().any(|&(s, e)| start < e && end > s) {
                spans.push((start, end));
                from = end;
            } else {
                from = start + line[start..].chars().next().map_or(1, char::len_utf8);
            }
        }
    }
    spans
}

/// Find non-overlapping protected byte ranges `[start, end)` inside a single line.
pub(crate) fn find_protected_spans(line: &str) -> Vec<(usize, usize)> {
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

        // 2b. Windows file paths like `C:\src\code\a`
        if bytes.len() - i >= 3
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && bytes[i + 2] == b'\\'
            && is_path_start_boundary(line, i)
            && let Some(end) = scan_windows_path_end(line, i)
        {
            spans.push((i, end));
            i = end;
            continue;
        }

        // 3. ASCII token (relative path, dotted member/call, version, number, or code identifier)
        let ch = rest.chars().next().unwrap();
        if ch.is_ascii_alphanumeric() || ch == '_' {
            if let Some(end) = scan_relative_path(line, i) {
                spans.push((i, end));
                i = end;
                continue;
            }

            if let Some(end) = scan_dotted_ident_or_call(line, i) {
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
                        | '、'
                        | '。'
                        | '；'
                        | '！'
                        | '？'
                        | '：'
                        | '（'
                        | '【'
                        | '「'
                        | '『'
                        | '《'
                        | '“'
                        | '‘'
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

fn scan_windows_path_end(line: &str, start: usize) -> Option<usize> {
    let mut end = start;
    let mut saw_after_backslash = false;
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
        if end > start + 2 && ch != '\\' {
            saw_after_backslash = true;
        }
        end += ch.len_utf8();
    }
    while end > start + 3 && matches!(line.as_bytes()[start..end].last(), Some(b'.' | b',' | b';'))
    {
        end -= 1;
    }
    if saw_after_backslash && end > start + 3 {
        Some(end)
    } else {
        None
    }
}

/// Match dotted code member access / method calls (`foo.code()`, `obj.bar.baz`)
/// or direct empty-paren calls (`foo()`) starting at an ASCII identifier boundary.
fn scan_dotted_ident_or_call(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    if !(bytes[start].is_ascii_alphabetic() || bytes[start] == b'_') {
        return None;
    }
    if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        return None;
    }
    let mut i = start;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    let mut saw_dot_segment = false;
    while i + 1 < bytes.len()
        && bytes[i] == b'.'
        && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
    {
        saw_dot_segment = true;
        i += 1;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
    }
    let saw_call_parens = if i + 1 < bytes.len() && bytes[i] == b'(' && bytes[i + 1] == b')' {
        i += 2;
        true
    } else {
        false
    };
    if saw_dot_segment || saw_call_parens {
        Some(i)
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

    // Do NOT globally trim line indentation because `Protected` segments (fenced code
    // blocks, multi-line quotes) preserve their exact leading/trailing spaces verbatim.
    out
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

/// Return `true` when `text` appears to contain sensitive data (credentials, secrets,
/// URLs, emails, API keys, passwords, OTPs, phone/ID numbers) that must NEVER be fed
/// into automatic learning.
pub fn is_sensitive_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("://") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    for kw in [
        "密码",
        "口令",
        "令牌",
        "密钥",
        "私钥",
        "公钥",
        "验证码",
        "身份证",
        "银行卡",
        "信用卡",
        "手机号",
        "password",
        "passwd",
        "secret",
        "api_key",
        "apikey",
        "access_token",
        "private_key",
        "bearer ",
        "credential",
        "sk-",
        "ghp_",
        "akia",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    // Email-like token (`name@domain.tld`).
    if trimmed.contains('@')
        && trimmed.split_whitespace().any(|tok| {
            tok.split_once('@')
                .is_some_and(|(u, d)| !u.is_empty() && d.contains('.'))
        })
    {
        return true;
    }
    // Secret assignment (`token=...`, `secret:...`).
    if lower.contains("token=") || lower.contains("token:") || lower.contains("token：") {
        return true;
    }
    // Long digit runs (OTP, phone numbers, ID cards, ports/bank accounts).
    let mut digit_run = 0usize;
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            digit_run += 1;
            if digit_run >= 6 {
                return true;
            }
        } else {
            digit_run = 0;
        }
    }
    false
}

/// Return `true` when `(from, to)` satisfies the conservative allowlist for
/// **automatic** alias learning (no edit-distance guessing between two English words):
///
/// 1. Unambiguous CJK-source -> pure-ASCII technical term (e.g. `海普兰` -> `Hyprland`,
///    `维瓦多` -> `Vivado`, `昆山` -> `Qwen3`, `昆山四B` -> `Qwen3-4B`).
///    Rejects CJK -> CJK edits (`明天发布` -> `下周发布`, `15秒` -> `50秒`) and digit edits.
/// 2. Pure-ASCII casing or ASCII-whitespace normalization preserving all punctuation
///    (e.g. `xdc` -> `XDC`, `system verilog` -> `SystemVerilog`, `t3code` -> `T3 Code`,
///    or casing alignment to an existing declared term in `existing_terms`).
///    Rejects `C++` <-> `C#`, `foo.bar` <-> `foo_bar`/`foo-bar`/`foobar`,
///    `code` <-> `tool call`, `connect` <-> `context`, `request` <-> `require`,
///    and sentence-initial capitalization (`code` -> `Code`).
/// 3. Exact space-to-dot normalization targeting an already-declared term
///    (e.g. `llama cpp` -> `llama.cpp` only when `llama.cpp` is in `existing_terms`).
/// 4. Strict ALL-CAPS garble -> dotted technical product name with matching deduped
///    consonant skeleton (e.g. `LMMCP` -> `llama.cpp`).
pub fn is_safe_auto_alias(from: &str, to: &str, existing_terms: &[String]) -> bool {
    let from = from.trim();
    let to = to.trim();
    if !is_valid_learned_alias(from, to) {
        return false;
    }
    if is_sensitive_text(from) || is_sensitive_text(to) {
        return false;
    }

    let from_has_cjk = from.chars().any(is_cjk);
    let to_has_cjk = to.chars().any(is_cjk);

    // 1. CJK -> pure-ASCII technical term (reject CJK -> CJK and pure-ASCII -> CJK).
    if from_has_cjk || to_has_cjk {
        if !from_has_cjk || to_has_cjk {
            return false;
        }
        return is_safe_cjk_to_ascii_alias(from, to);
    }

    // 2. Pure ASCII -> pure ASCII: strict normalization only, no edit-distance guessing.
    if !(from.is_ascii() && to.is_ascii()) {
        return false;
    }
    if !from.bytes().any(|b| b.is_ascii_alphanumeric())
        || !to.bytes().any(|b| b.is_ascii_alphanumeric())
    {
        return false;
    }

    // Reject digit changes inside pure-ASCII edits (e.g. `v1` -> `v2`, `Qwen3` -> `Qwen3.5`).
    if digits_only(from) != digits_only(to) {
        return false;
    }

    // Strip ONLY ASCII whitespace and lowercase ASCII — keep ALL punctuation (`.`, `_`, `-`, `+`, `#`, etc.) intact!
    let sf = strip_ascii_spaces_lower(from);
    let st = strip_ascii_spaces_lower(to);
    if sf == st {
        return is_safe_casing_target(to, existing_terms);
    }

    // Allow space-to-dot normalization ONLY when `to` is already an explicitly declared term
    // (e.g. `llama cpp` -> `llama.cpp` when `llama.cpp` is in `glossary.terms`).
    if to.contains('.')
        && !from.contains('.')
        && existing_terms.iter().any(|t| t == to)
        && from.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ')
        && to.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
    {
        let from_parts: Vec<String> = from
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();
        let to_parts: Vec<String> = to.split('.').map(str::to_ascii_lowercase).collect();
        if from_parts.len() >= 2 && from_parts == to_parts {
            return true;
        }
    }

    // Strict ALL-CAPS ASR garble -> dotted product name (e.g. `LMMCP` -> `llama.cpp`).
    if from.len() >= 4
        && to.len() >= 5
        && from.bytes().all(|b| b.is_ascii_uppercase())
        && to.contains('.')
        && to.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
        && from.as_bytes()[0].eq_ignore_ascii_case(&to.as_bytes()[0])
    {
        let sk_f = consonant_skeleton(from);
        let sk_t = consonant_skeleton(to);
        if sk_f.len() >= 3 && sk_f == sk_t {
            return true;
        }
    }

    false
}

/// Conservative helper for the **manual** draft-bar `+ 记词` suggestion chip.
/// Never writes automatically — the user must explicitly click `+ 记词`.
///
/// Allows everything in [`is_safe_auto_alias`], plus high-precision TitleCase/mixed-case
/// single-token spelling suggestions (e.g. `Typelise` -> `Typeless`) while still blocking
/// lowercase English word swaps (`connect` -> `context`, `request` -> `require`,
/// `code` -> `tool call`), punctuation swaps (`C++` <-> `C#`, `foo.bar` <-> `foo_bar`),
/// digit edits, and CJK -> CJK edits (`明天发布` -> `下周发布`, `15秒` -> `50秒`).
pub fn is_safe_manual_alias_suggestion(from: &str, to: &str, existing_terms: &[String]) -> bool {
    if is_safe_auto_alias(from, to, existing_terms) {
        return true;
    }
    let from = from.trim();
    let to = to.trim();
    if !is_valid_learned_alias(from, to) {
        return false;
    }
    if is_sensitive_text(from) || is_sensitive_text(to) {
        return false;
    }
    if !from.is_ascii() || !to.is_ascii() {
        return false;
    }
    if from.chars().any(char::is_whitespace) || to.chars().any(char::is_whitespace) {
        return false;
    }
    if !from.bytes().all(|b| b.is_ascii_alphabetic())
        || !to.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return false;
    }
    if from.len() < 7 || to.len() < 7 {
        return false;
    }
    let f0 = from.as_bytes()[0];
    let t0 = to.as_bytes()[0];
    // Require proper-noun style (both start uppercase) and matching leading letter so
    // ordinary lowercase English words (`connect`/`context`, `request`/`require`, `release`/`replace`)
    // are never suggested.
    if !(f0.is_ascii_uppercase() && t0.is_ascii_uppercase() && f0 == t0) {
        return false;
    }
    let fl = from.to_ascii_lowercase();
    let tl = to.to_ascii_lowercase();
    if fl == tl {
        return false;
    }
    let dist = levenshtein_bytes(fl.as_bytes(), tl.as_bytes());
    let max_len = fl.len().max(tl.len());
    (max_len >= 7 && dist == 1) || (max_len >= 8 && dist == 2)
}

fn is_safe_cjk_to_ascii_alias(from: &str, to: &str) -> bool {
    // Reject any ASCII digits in `from` (e.g. `15秒` -> `50s`) to avoid rewriting quantities.
    if from.bytes().any(|b| b.is_ascii_digit()) {
        return false;
    }
    // Reject sensitive, temporal, quantity/unit, negation, or action/decision words
    // (e.g. `明天` -> `Friday`, `十五秒` -> `50s`, `密码` -> `FakeExample`,
    // `取消` -> `Confirm`, `明天发布` -> `Release`).
    if contains_cjk_meaning_or_sensitive_word(from) || is_english_time_unit_or_action_target(to) {
        return false;
    }
    // `to` must be strictly term-like ASCII (`[A-Za-z0-9._\- ]`), contain at least one letter,
    // and have at most 3 whitespace-separated parts.
    if !to.is_ascii()
        || !to
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b' '))
        || !to.bytes().any(|b| b.is_ascii_alphabetic())
        || to.split_whitespace().count() > 3
    {
        return false;
    }
    // Reject compact/operator-contaminated CJK source spans.
    !from.chars().any(char::is_whitespace)
        && !from
            .chars()
            .any(|c| matches!(c, '+' | '#' | '/' | '\\' | '=' | '<' | '>' | '@' | '%'))
}

fn contains_cjk_meaning_or_sensitive_word(from: &str) -> bool {
    const BLOCKED_SUBSTRINGS: &[&str] = &[
        // Sensitive
        "密码",
        "口令",
        "令牌",
        "密钥",
        "私钥",
        "公钥",
        "验证码",
        "身份证",
        "银行卡",
        "信用卡",
        "手机号",
        // Temporal / calendar
        "今天",
        "明天",
        "后天",
        "昨天",
        "前天",
        "本周",
        "下周",
        "上周",
        "本月",
        "下月",
        "上月",
        "今年",
        "明年",
        "去年",
        "早上",
        "上午",
        "中午",
        "下午",
        "晚上",
        "凌晨",
        "周一",
        "周二",
        "周三",
        "周四",
        "周五",
        "周六",
        "周日",
        "星期",
        // Action / decision / negation / status
        "取消",
        "确认",
        "确定",
        "同意",
        "拒绝",
        "允许",
        "禁止",
        "删除",
        "移除",
        "保留",
        "发布",
        "上线",
        "回滚",
        "重启",
        "停止",
        "启动",
        "开始",
        "结束",
        "打开",
        "关闭",
        "修改",
        "提交",
        "合并",
        "忽略",
        "跳过",
        "不要",
        "不是",
        "没有",
        "先别",
        "暂时",
    ];
    if BLOCKED_SUBSTRINGS.iter().any(|kw| from.contains(kw)) {
        return true;
    }
    // Reject Chinese numeral + unit spans (e.g. `十五秒`, `三分钟`, `两天`).
    let has_zh_num = from.chars().any(|c| {
        matches!(
            c,
            '零' | '一'
                | '二'
                | '两'
                | '三'
                | '四'
                | '五'
                | '六'
                | '七'
                | '八'
                | '九'
                | '十'
                | '百'
                | '千'
                | '万'
                | '亿'
        )
    });
    let ends_with_unit = from.chars().next_back().is_some_and(|c| {
        matches!(
            c,
            '秒' | '分'
                | '时'
                | '天'
                | '周'
                | '月'
                | '年'
                | '次'
                | '个'
                | '条'
                | '项'
                | '米'
                | '克'
        )
    });
    has_zh_num && ends_with_unit
}

fn is_english_time_unit_or_action_target(to: &str) -> bool {
    let lower = to.trim().to_ascii_lowercase();
    const BLOCKED_EXACT: &[&str] = &[
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "today",
        "tomorrow",
        "yesterday",
        "confirm",
        "cancel",
        "delete",
        "remove",
        "release",
        "deploy",
        "approve",
        "reject",
        "start",
        "stop",
        "enable",
        "disable",
        "yes",
        "no",
        "password",
        "secret",
        "token",
        "apikey",
        "api_key",
    ];
    if BLOCKED_EXACT.contains(&lower.as_str()) {
        return true;
    }
    // Reject pure `<digits><unit>` such as `50s`, `15ms`, `10min`, `2h`, `3d`, `4gb`, `100mb`.
    let digit_prefix = lower.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_prefix > 0 {
        let suffix = &lower[digit_prefix..];
        if matches!(
            suffix,
            "s" | "sec"
                | "secs"
                | "ms"
                | "m"
                | "min"
                | "h"
                | "hr"
                | "d"
                | "w"
                | "kb"
                | "mb"
                | "gb"
                | "tb"
                | "%"
                | "b"
        ) {
            return true;
        }
    }
    false
}

fn strip_ascii_spaces_lower(text: &str) -> String {
    text.bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .map(|b| b.to_ascii_lowercase() as char)
        .collect()
}

fn digits_only(text: &str) -> String {
    text.chars().filter(char::is_ascii_digit).collect()
}

fn is_safe_casing_target(to: &str, existing_terms: &[String]) -> bool {
    if existing_terms.iter().any(|t| t == to) {
        return true;
    }
    let letters: Vec<char> = to.chars().filter(char::is_ascii_alphabetic).collect();
    if letters.is_empty() {
        return false;
    }
    // Allow short all-caps acronyms (e.g. `XDC`, `API`, `LLM`, `IPC`) with length 2..=3.
    // Longer uppercase words like `CODE` require being explicitly declared in `existing_terms`.
    if (2..=3).contains(&letters.len()) && letters.iter().all(|c| c.is_ascii_uppercase()) {
        return true;
    }
    // Allow internal uppercase / mixed technical casing (e.g. `SystemVerilog`, `PyTorch`, `T3 Code`, `iOS`).
    // Require at least one lowercase letter so 4+ letter ALL-CAPS words like `CODE` do not slip through.
    letters.iter().any(|c| c.is_ascii_lowercase())
        && letters.iter().skip(1).any(|c| c.is_ascii_uppercase())
}

fn consonant_skeleton(s: &str) -> String {
    let mut out = String::new();
    let mut prev = None;
    for b in s.bytes() {
        let lower = b.to_ascii_lowercase();
        if !lower.is_ascii_alphabetic() || matches!(lower, b'a' | b'e' | b'i' | b'o' | b'u') {
            continue;
        }
        let ch = lower as char;
        if prev != Some(ch) {
            out.push(ch);
            prev = Some(ch);
        }
    }
    out
}

fn levenshtein_bytes(a: &[u8], b: &[u8]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, &ac) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &bc) in b.iter().enumerate() {
            let cost = usize::from(ac != bc);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn is_valid_learned_alias(from: &str, to: &str) -> bool {
    if from.is_empty() || to.is_empty() || from == to {
        return false;
    }
    if from.contains(['\n', '\r', '\u{FFFC}']) || to.contains(['\n', '\r', '\u{FFFC}']) {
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
    // Buffer matched whitespace while inside an open hunk so multi-word replacements
    // like `请检查 code 日志` -> `请检查 tool call 日志` (or the reverse) are never
    // truncated at an accidental space match.
    let mut i = 0usize;
    let mut j = 0usize;
    let mut matched_tokens = 0usize;
    let mut hunks: Vec<(String, String)> = Vec::new();
    let mut cur_a = String::new();
    let mut cur_b = String::new();
    let mut pending_ws = String::new();

    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            let tok = a[i];
            if tok.trim().is_empty() {
                if !cur_a.is_empty() || !cur_b.is_empty() {
                    pending_ws.push_str(tok);
                }
            } else {
                if !cur_a.is_empty() || !cur_b.is_empty() {
                    hunks.push((std::mem::take(&mut cur_a), std::mem::take(&mut cur_b)));
                }
                pending_ws.clear();
                matched_tokens += 1;
            }
            i += 1;
            j += 1;
        } else if i < n && (j == m || dp[i + 1][j] >= dp[i][j + 1]) {
            if !pending_ws.is_empty() {
                cur_a.push_str(&pending_ws);
                cur_b.push_str(&pending_ws);
                pending_ws.clear();
            }
            cur_a.push_str(a[i]);
            i += 1;
        } else {
            if !pending_ws.is_empty() {
                cur_a.push_str(&pending_ws);
                cur_b.push_str(&pending_ws);
                pending_ws.clear();
            }
            cur_b.push_str(b[j]);
            j += 1;
        }
    }
    if !cur_a.is_empty() || !cur_b.is_empty() {
        hunks.push((cur_a, cur_b));
    }

    // Require strong shared non-whitespace context (>= 45% tokens unchanged) so unrelated
    // texts aligned only by spaces never produce aliases. Still allow a single contiguous
    // replacement hunk anchored by at least 2 real non-whitespace tokens (e.g. `打开 海普兰` -> `打开 Hyprland`).
    let non_ws_a = a.iter().filter(|t| !t.trim().is_empty()).count();
    let non_ws_b = b.iter().filter(|t| !t.trim().is_empty()).count();
    let denom = non_ws_a.max(non_ws_b).max(1);
    let single_anchored_edit = hunks.len() == 1 && matched_tokens >= 2;
    if !single_anchored_edit && matched_tokens.saturating_mul(100) < denom.saturating_mul(45) {
        return Vec::new();
    }

    let mut out = Vec::new();
    // When there is a single contiguous hunk inside a clearly anchored utterance,
    // recover shared prefix/suffix context so:
    // - `请核对 check in 的说明` -> `请核对 check out 的说明` extracts `check in -> check out`
    //   instead of corrupting global `in -> out`.
    // - `请核对 North Bay 的说明` -> `请核对 North Point 的说明` extracts `North Bay -> North Point`.
    // - `请核对 台风 的说明` -> `请核对 台峰 的说明` (and `星河 -> 星合`, `接口 -> 借口`, `南京 -> 南宁`)
    //   extracts the explicitly bounded CJK word instead of skipping a 1-char diff.
    if hunks.len() == 1
        && let Some((exp_from, exp_to)) =
            expand_bounded_single_hunk(&a, &b, &hunks[0].0, &hunks[0].1)
        && is_valid_learned_alias(&exp_from, &exp_to)
    {
        out.push((exp_from, exp_to));
    }
    if out.is_empty() {
        for (raw_from, raw_to) in hunks {
            let from = raw_from.trim().to_owned();
            let to = raw_to.trim().to_owned();
            if is_valid_learned_alias(&from, &to)
                && !out.iter().any(|(f, t)| f == &from && t == &to)
            {
                out.push((from, to));
                if out.len() >= 6 {
                    break;
                }
            }
        }
    }
    if out.is_empty() {
        return extract_learned_alias(before, after).into_iter().collect();
    }
    out
}

fn is_explicit_chunk_delim(tok: &str) -> bool {
    let trimmed = tok.trim();
    if trimmed.is_empty() {
        return true;
    }
    trimmed
        .chars()
        .all(|c| c.is_whitespace() || c.is_ascii_punctuation() || is_cjk_punct(c))
}

/// For a single diff hunk `(raw_from, raw_to)` inside tokenized `(a, b)`, expand it
/// to the smallest **explicitly delimited** multi-word ASCII phrase or compact 2–4 char
/// CJK word sharing a prefix/suffix, while refusing to swallow surrounding sentences.
fn expand_bounded_single_hunk(
    a: &[&str],
    b: &[&str],
    raw_from: &str,
    raw_to: &str,
) -> Option<(String, String)> {
    // Compute exact token-level common prefix/suffix of `(a, b)`.
    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let a_end = a.len() - suffix;
    let b_end = b.len() - suffix;

    // 1. Explicitly whitespace/punctuation-delimited compact CJK word (2..=4 CJK chars)
    //    when raw diff dropped a shared prefix/suffix character (`风` -> `峰` inside ` 台风 `).
    let raw_f = raw_from.trim();
    let raw_t = raw_to.trim();
    let hunk_is_cjk = !raw_f.is_empty()
        && !raw_t.is_empty()
        && raw_f.chars().all(is_cjk)
        && raw_t.chars().all(is_cjk);
    if hunk_is_cjk {
        let mut l = prefix;
        while l > 0 && !is_explicit_chunk_delim(a[l - 1]) {
            l -= 1;
        }
        let mut r_a = a_end;
        while r_a < a.len() && !is_explicit_chunk_delim(a[r_a]) {
            r_a += 1;
        }
        let mut r_b = b_end;
        while r_b < b.len() && !is_explicit_chunk_delim(b[r_b]) {
            r_b += 1;
        }
        let has_left_delim = l == 0 || is_explicit_chunk_delim(a[l - 1]);
        let has_right_delim = r_a == a.len() || is_explicit_chunk_delim(a[r_a]);
        // Require explicit boundary on BOTH sides AND non-empty anchor outside the word
        // so unbounded prose edits stay conservatively skipped.
        let left_tok_is_space_or_punct = l > 0 && is_explicit_chunk_delim(a[l - 1]);
        let right_tok_is_space_or_punct = r_a < a.len() && is_explicit_chunk_delim(a[r_a]);
        if has_left_delim
            && has_right_delim
            && left_tok_is_space_or_punct
            && right_tok_is_space_or_punct
        {
            let cand_a: String = a[l..r_a].concat();
            let cand_b: String = b[l..r_b].concat();
            let len_a = cand_a.chars().count();
            let len_b = cand_b.chars().count();
            if (2..=4).contains(&len_a)
                && (2..=4).contains(&len_b)
                && cand_a != cand_b
                && cand_a.chars().all(is_cjk)
                && cand_b.chars().all(is_cjk)
            {
                return Some((cand_a, cand_b));
            }
        }
    }

    // 2. Compact ASCII phrase sharing a prefix/suffix word inside an explicit boundary
    //    (e.g. `请核对 check in 的说明` -> `check in -> check out`,
    //    `请核对 North Bay 的说明` -> `North Bay -> North Point`).
    let is_ascii_word = |tok: &str| {
        !tok.is_empty()
            && tok
                .bytes()
                .all(|x| x.is_ascii_alphanumeric() || matches!(x, b'_' | b'-'))
    };
    let is_space = |tok: &str| !tok.is_empty() && tok.chars().all(|c| c == ' ' || c == '\t');
    let hunk_a_ascii =
        (prefix..a_end).all(|k| is_ascii_word(a[k]) || is_space(a[k])) && (prefix < a_end);
    let hunk_b_ascii =
        (prefix..b_end).all(|k| is_ascii_word(b[k]) || is_space(b[k])) && (prefix < b_end);
    if hunk_a_ascii && hunk_b_ascii {
        let mut l = prefix;
        while l > 0 && (is_ascii_word(a[l - 1]) || is_space(a[l - 1])) {
            l -= 1;
        }
        // Trim leading whitespace inside candidate.
        while l < prefix && is_space(a[l]) {
            l += 1;
        }
        let mut r_a = a_end;
        let mut r_b = b_end;
        while r_a < a.len()
            && r_b < b.len()
            && a[r_a] == b[r_b]
            && (is_ascii_word(a[r_a]) || is_space(a[r_a]))
        {
            r_a += 1;
            r_b += 1;
        }
        // Trim trailing whitespace inside candidate.
        while r_a > a_end && is_space(a[r_a - 1]) {
            r_a -= 1;
            r_b -= 1;
        }
        let expanded_a = a[l..r_a].concat();
        let expanded_b = b[l..r_b].concat();
        let words_a = expanded_a.split_whitespace().count();
        let words_b = expanded_b.split_whitespace().count();
        let actually_expanded = expanded_a != raw_f || expanded_b != raw_t;
        if actually_expanded
            && (2..=3).contains(&words_a)
            && (2..=3).contains(&words_b)
            && expanded_a.len() <= 24
            && expanded_b.len() <= 24
            && expanded_a != expanded_b
        {
            return Some((expanded_a, expanded_b));
        }
    }

    None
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
        "呃",
        "嗯",
        "额",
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
    // Only record `我觉得` when a duplicate/stacked occurrence was collapsed while keeping at
    // least one judgment (NEVER treat deleting a single subjective `我觉得` as a filler removal).
    let wjd_before = before.matches("我觉得").count();
    let wjd_after = after.matches("我觉得").count();
    if wjd_before >= 2 && wjd_before > wjd_after && wjd_after >= 1 {
        removed.push("我觉得".to_owned());
    }
    removed
}

/// Detect conservative formatting/layout adjustments made by the user between
/// `before` and `after` for statistics ONLY (never mutates `config.toml`).
pub fn extract_layout_preferences(before: &str, after: &str) -> Vec<&'static str> {
    if before == after || before.trim().is_empty() || after.trim().is_empty() {
        return Vec::new();
    }
    let mut prefs = Vec::new();
    let before_lines = before.lines().count();
    let after_lines = after.lines().count();
    let is_list_line = |l: &str| {
        let t = l.trim_start();
        t.starts_with("- ")
            || t.starts_with("* ")
            || (t.chars().next().is_some_and(|c| c.is_ascii_digit()) && t.contains(". "))
    };
    let before_lists = before.lines().filter(|l| is_list_line(l)).count();
    let after_lists = after.lines().filter(|l| is_list_line(l)).count();

    if after_lists > before_lists {
        prefs.push("format_list");
    } else if after_lines > before_lines {
        prefs.push("split_paragraph");
    } else if after_lines < before_lines {
        prefs.push("merge_paragraph");
    }

    let quote_count = |s: &str| s.chars().filter(|&c| matches!(c, '“' | '”')).count();
    let bq = quote_count(before);
    let aq = quote_count(after);
    if aq > bq {
        prefs.push("add_quotes");
    } else if aq < bq {
        prefs.push("remove_quotes");
    }
    prefs
}

/// P1.3 strict edit classification order:
/// 1. Sensitive content or meaning change -> skip
/// 2. Spelling / casing / transliteration correction
/// 3. Ambiguous candidate (never auto-promoted)
/// 4. Filler removal statistics
/// 5. Layout preference statistics
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditCategory {
    SkippedSensitive,
    SkippedMeaningChange,
    SkippedUnalignable,
    SpellingCorrection { from: String, to: String },
    AmbiguousCandidate { from: String, to: String },
    FillerStat(String),
    LayoutPreference(&'static str),
}

fn has_non_identifier_meaning_risk(from: &str, to: &str) -> bool {
    crate::risk::assess_risk(from, to)
        .findings()
        .iter()
        .any(|f| f.kind != crate::risk::RiskKind::IdentifierChanged)
}

/// Replace structural protected spans (fences, backticks, explicit paired quotes)
/// and URL/file-path tokens with an opaque sentinel `\u{FFFC}` so edits strictly inside
/// protected content never generate alias or ambiguous learning records.
fn mask_protected_for_learning(text: &str) -> String {
    let structural = find_structural_protected_spans(text);
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mask_plain = |chunk: &str, buf: &mut String| {
        let mut lines = chunk.split('\n').peekable();
        while let Some(line) = lines.next() {
            let mut line_cur = 0usize;
            for (ps, pe) in find_protected_spans(line) {
                let tok = &line[ps..pe];
                let is_path_or_url = tok.starts_with("http://")
                    || tok.starts_with("https://")
                    || tok.contains('/')
                    || tok.contains('\\');
                if is_path_or_url {
                    buf.push_str(&line[line_cur..ps]);
                    buf.push('\u{FFFC}');
                    line_cur = pe;
                }
            }
            buf.push_str(&line[line_cur..]);
            if lines.peek().is_some() {
                buf.push('\n');
            }
        }
    };
    for (s, e) in structural {
        if cursor < s {
            mask_plain(&text[cursor..s], &mut out);
        }
        out.push('\u{FFFC}');
        cursor = e;
    }
    if cursor < text.len() {
        mask_plain(&text[cursor..], &mut out);
    }
    out
}

/// Classify all edits between `before` and `after` using the strict P1.3 priority order.
/// Never auto-saves full-sentence style examples.
pub fn classify_edit_changes(
    before: &str,
    after: &str,
    manual_glossary: &GlossaryConfig,
    is_snippet: bool,
) -> Vec<EditCategory> {
    if before == after || before.trim().is_empty() || after.trim().is_empty() {
        return Vec::new();
    }
    // 1. Whole-context sensitivity check skips everything immediately.
    if is_sensitive_text(before) || is_sensitive_text(after) {
        return vec![EditCategory::SkippedSensitive];
    }

    let mut results = Vec::new();
    // Mask fenced code blocks, inline backticks, explicit paired quotes, URLs, and
    // file paths BEFORE extracting candidate pairs so edits inside protected spans
    // (e.g. `/tmp/sale -> /tmp/sail`, `` `sale` -> `sail` ``, `“sale” -> “sail”`)
    // never pollute personal disambiguation or auto-learning.
    let unprot_before = mask_protected_for_learning(before);
    let unprot_after = mask_protected_for_learning(after);
    let mut pairs = if is_snippet {
        extract_learned_aliases_from_snippet(&unprot_before, &unprot_after)
    } else {
        extract_learned_aliases(&unprot_before, &unprot_after)
    };
    // Allow standalone compact term pairs (e.g. `海普兰` -> `Hyprland`) with no sentence
    // punctuation or whitespace in either side, while keeping multi-word anchorless
    // sentences conservatively skipped.
    if pairs.is_empty()
        && !unprot_before.trim().chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '，' | '。' | '！' | '？' | '；' | ',' | '.' | '!' | '?' | ';' | '\u{FFFC}'
                )
        })
        && !unprot_after.trim().chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '，' | '。' | '！' | '？' | '；' | ',' | '.' | '!' | '?' | ';' | '\u{FFFC}'
                )
        })
        && let Some(p) = extract_learned_alias(&unprot_before, &unprot_after)
    {
        pairs.push(p);
    }

    let whole_risk = has_non_identifier_meaning_risk(before, after);
    if pairs.is_empty() && whole_risk {
        results.push(EditCategory::SkippedMeaningChange);
    } else {
        for (from, to) in pairs {
            if is_sensitive_text(&from) || is_sensitive_text(&to) {
                results.push(EditCategory::SkippedSensitive);
                continue;
            }
            if has_non_identifier_meaning_risk(&from, &to)
                || contains_cjk_meaning_or_sensitive_word(&from)
                || is_english_time_unit_or_action_target(&to)
            {
                results.push(EditCategory::SkippedMeaningChange);
                continue;
            }
            // 2. Conservative allowlist -> spelling / transliteration / casing correction.
            if is_safe_auto_alias(&from, &to, &manual_glossary.terms) {
                results.push(EditCategory::SpellingCorrection { from, to });
            } else {
                // 3. Otherwise ambiguous candidate (never auto-promoted).
                results.push(EditCategory::AmbiguousCandidate { from, to });
            }
        }
    }

    // 4. Filler removal stats (never mutates config.toml).
    for filler in extract_removed_fillers(before, after) {
        results.push(EditCategory::FillerStat(filler));
    }

    // 5. Layout preference stats (never mutates config.toml).
    for pref in extract_layout_preferences(before, after) {
        results.push(EditCategory::LayoutPreference(pref));
    }

    if results.is_empty() {
        let a = tokenize_for_alias_diff(before);
        let b = tokenize_for_alias_diff(after);
        if a.len() >= 4 && b.len() >= 4 {
            results.push(EditCategory::SkippedUnalignable);
        }
    }
    results
}

/// Legacy heuristic kept for compatibility.
///
/// NOTE: Automatic saving of full-sentence style examples is disabled by policy;
/// `style.examples` is preserved for explicitly curated manual examples only.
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
    strip_standalone_fillers_line_with_extra(line, &[])
}

fn strip_standalone_fillers_line_with_extra(
    line: &str,
    extra_protected: &[(usize, usize)],
) -> String {
    if line.is_empty() {
        return String::new();
    }
    let mut protected = find_protected_spans(line);
    protected.extend_from_slice(extra_protected);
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

fn is_sentence_start_before(text: &str, byte_idx: usize) -> bool {
    let prefix = text[..byte_idx].trim_end_matches([' ', '\t']);
    if prefix.is_empty() {
        return true;
    }
    matches!(
        prefix.chars().next_back(),
        Some('\n' | '。' | '！' | '？' | '；' | '!' | '?' | ';')
    )
}

/// Conservative, context-gated cleanup for **explicitly adopted** P2.2 filler words.
/// Runs over the FULL text (preserving multi-line quotes and inline backtick code spans).
///
/// Clear distinction across all 3 adopted tiers:
/// - `0 = Light` (保守清理): collapses immediate duplicate `我觉得，我觉得` / `我觉得我觉得`
///   (ONLY when `dedupe_repetition = true`), and removes **stacked** sentence-initial
///   fillers (2+ consecutive fillers like `就是，那个，...`). Keeps isolated single fillers.
/// - `1 = Medium` (适中清理): everything in `Light`, PLUS strips an **isolated**
///   sentence-initial filler followed by `，`/`、` (still keeps mid-sentence fillers and
///   sequential `然后`).
/// - `2 = Strong` (积极清理): everything in `Medium`, PLUS strips isolated **mid-sentence
///   comma-bounded** pure hesitation fillers (e.g. `这个功能，那个，先看看。` ->
///   `这个功能，先看看。`), still strictly preserving sequential `然后` (`先保存，然后，重启。`),
///   emphasis (`这个就是我要的功能`), quotes, backticks, fences, negation, self-corrections,
///   and unresolved alternatives.
fn clean_adopted_fillers_text(
    text: &str,
    adapted: &[(String, u8)],
    dedupe_repetition: bool,
) -> String {
    if text.is_empty() || adapted.is_empty() {
        return text.to_owned();
    }
    let mut sorted: Vec<(&str, u8)> = adapted
        .iter()
        .map(|(w, lvl)| (w.trim(), (*lvl).min(2)))
        .filter(|(w, _)| !w.is_empty() && is_adoptable_filler(w))
        .collect();
    sorted.sort_by_key(|(w, _)| std::cmp::Reverse(w.chars().count()));
    if sorted.is_empty() {
        return text.to_owned();
    }

    let mut protected = find_structural_protected_spans(text);
    let mut line_off = 0usize;
    for part in text.split('\n') {
        for (ps, pe) in find_protected_spans(part) {
            protected.push((line_off + ps, line_off + pe));
        }
        line_off += part.len() + 1;
    }

    let match_filler_at = |pos: usize| -> Option<(&str, u8, usize)> {
        for &(word, lvl) in &sorted {
            if word == "我觉得" {
                continue;
            }
            if text[pos..].starts_with(word) {
                let mut end = pos + word.len();
                let sep_start = end;
                while end < text.len() {
                    let next = text[end..].chars().next().unwrap();
                    if is_filler_pause_sep(next) {
                        end += next.len_utf8();
                    } else {
                        break;
                    }
                }
                if end > sep_start {
                    return Some((word, lvl, end));
                }
            }
        }
        None
    };

    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut changed = false;

    while i < text.len() {
        if let Some(&(_, p_end)) = protected.iter().find(|&&(s, e)| i >= s && i < e) {
            out.push_str(&text[i..p_end]);
            i = p_end;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();

        // Collapse immediate duplicate `我觉得` only when both adopted AND `dedupe_repetition = true`.
        if dedupe_repetition
            && sorted.iter().any(|&(w, _)| w == "我觉得")
            && text[i..].starts_with("我觉得")
            && is_clause_boundary_before_marker(text, i)
        {
            let mut end = i + "我觉得".len();
            while end < text.len() {
                let next = text[end..].chars().next().unwrap();
                if is_filler_pause_sep(next) {
                    end += next.len_utf8();
                } else {
                    break;
                }
            }
            if text[end..].starts_with("我觉得") {
                i = end;
                changed = true;
                continue;
            }
        }

        // Sentence-initial filler chain check (NEVER after a comma, so `先保存，然后，重启。` is safe!).
        if is_sentence_start_before(text, i)
            && let Some((_, first_lvl, first_end)) = match_filler_at(i)
        {
            let mut scan = first_end;
            let mut run_len = 1usize;
            while let Some((_, _, next_end)) = match_filler_at(scan) {
                scan = next_end;
                run_len += 1;
            }
            // Light (0): stacked only (>=2). Medium (1) & Strong (2): also isolated sentence-initial.
            let allow_strip = run_len >= 2 || first_lvl >= 1;
            let rest_on_line = text[scan..].split('\n').next().unwrap_or("");
            let mut rest_stripped = rest_on_line.trim();
            loop {
                let mut advanced = false;
                for &(word, _) in &sorted {
                    if let Some(after) = rest_stripped.strip_prefix(word) {
                        rest_stripped =
                            after.trim_start_matches(|c: char| is_filler_pause_sep(c) || c == '。');
                        advanced = true;
                        break;
                    }
                }
                if !advanced {
                    break;
                }
            }
            if allow_strip && has_substantive_content(rest_stripped) {
                i = scan;
                changed = true;
                continue;
            }
        }

        // Strong (2) ONLY: strip isolated mid-sentence comma-bounded pure hesitation fillers
        // (e.g. `这个功能，那个，先看看。` -> `这个功能，先看看。`), strictly skipping:
        // - copula / emphasis / sequential / contrast / subjective markers (`就是`, `然后`,
        //   `其实`, `反正`, `我觉得`, `对吧`, `是吧`)
        // - demonstrative contrasts (`不是，那个，是这个。`)
        // - negations, constraints, self-corrections, unresolved choices, and quotes.
        if !is_sentence_start_before(text, i)
            && is_clause_boundary_before_marker(text, i)
            && let Some((word, lvl, end)) = match_filler_at(i)
            && lvl >= 2
            && matches!(word, "呃" | "嗯" | "额" | "怎么说呢" | "那个什么")
        {
            let rest_on_line = text[end..].split('\n').next().unwrap_or("");
            let mut rest_stripped = rest_on_line.trim();
            loop {
                let mut advanced = false;
                for &(w, _) in &sorted {
                    if let Some(after) = rest_stripped.strip_prefix(w) {
                        rest_stripped =
                            after.trim_start_matches(|c: char| is_filler_pause_sep(c) || c == '。');
                        advanced = true;
                        break;
                    }
                }
                if !advanced {
                    break;
                }
            }
            if !has_substantive_content(rest_stripped) {
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }
            let before_trimmed = text[..i]
                .trim_end_matches(|c: char| is_filler_pause_sep(c) || c == '，' || c == ',');
            let after_trim = text[end..].trim_start();
            let prev_is_contrast = before_trimmed.ends_with("不是")
                || before_trimmed.ends_with("要")
                || before_trimmed.ends_with("选")
                || before_trimmed.ends_with("换")
                || before_trimmed.ends_with("比");
            let next_is_protected = after_trim.starts_with("不")
                || after_trim.starts_with("别")
                || after_trim.starts_with("没")
                || after_trim.starts_with("是")
                || after_trim.starts_with("这")
                || after_trim.starts_with("那")
                || after_trim.starts_with("还是")
                || after_trim.starts_with("先别")
                || after_trim.starts_with("不要")
                || after_trim.starts_with("不能");
            if !prev_is_contrast && !next_is_protected {
                i = end;
                changed = true;
                continue;
            }
        }

        out.push(ch);
        i += ch.len_utf8();
    }

    if !changed {
        return text.to_owned();
    }
    if !has_substantive_content(&out) {
        text.to_owned()
    } else {
        out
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
    format_explicit_lists_line_with_extra(line, &[])
}

fn format_explicit_lists_line_with_extra(line: &str, extra_protected: &[(usize, usize)]) -> String {
    if line.is_empty() {
        return String::new();
    }
    let mut protected = find_protected_spans(line);
    protected.extend_from_slice(extra_protected);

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
            ..Default::default()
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
        // Existing quoted filler and emphasis word must be preserved verbatim.
        assert_eq!(
            apply_layer1("这个就是我要的功能。他说：“嗯，先别动。”", &g).text,
            "这个就是我要的功能。他说：“嗯，先别动。”"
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

    #[test]
    fn is_safe_auto_alias_blocks_english_term_swaps_and_keeps_unambiguous_repairs() {
        let empty: Vec<String> = Vec::new();
        let with_terms = vec!["Hyprland".to_owned(), "llama.cpp".to_owned()];

        // Reject substitutions between valid English words/phrases, separators, and CJK->CJK.
        assert!(!is_safe_auto_alias("code", "tool call", &empty));
        assert!(!is_safe_auto_alias("tool call", "code", &empty));
        assert!(!is_safe_auto_alias("Code", "Tool Call", &empty));
        assert!(!is_safe_auto_alias("call", "tool call", &empty));
        assert!(!is_safe_auto_alias("code", "code block", &empty));
        assert!(!is_safe_auto_alias("code", "node", &empty));
        assert!(!is_safe_auto_alias("connect", "context", &empty));
        assert!(!is_safe_auto_alias("request", "require", &empty));
        assert!(!is_safe_auto_alias("release", "replace", &empty));
        assert!(!is_safe_auto_alias("C++", "C#", &empty));
        assert!(!is_safe_auto_alias("C#", "C++", &empty));
        assert!(!is_safe_auto_alias("foo.bar", "foo_bar", &empty));
        assert!(!is_safe_auto_alias("foo.bar", "foo-bar", &empty));
        assert!(!is_safe_auto_alias("foo.bar", "foobar", &empty));
        assert!(!is_safe_auto_alias("foo.bar", "foo bar", &empty));
        assert!(!is_safe_auto_alias("foo_bar", "foo-bar", &empty));
        assert!(!is_safe_auto_alias("llama cpp", "llama.cpp", &empty));
        assert!(!is_safe_auto_alias("API", "SDK", &empty));
        assert!(!is_safe_auto_alias("foo", "bar", &empty));
        assert!(!is_safe_auto_alias("start", "stop", &empty));
        assert!(!is_safe_auto_alias("internal", "external", &empty));
        assert!(!is_safe_auto_alias("include", "exclude", &empty));
        assert!(!is_safe_auto_alias("timeout", "timeouts", &empty));
        assert!(!is_safe_auto_alias("v1", "v2", &empty));
        assert!(!is_safe_auto_alias("code", "代码", &empty));
        assert!(!is_safe_auto_alias("code", "Code", &empty));
        assert!(!is_safe_auto_alias("code", "CODE", &empty));
        assert!(!is_safe_auto_alias("hyprland", "Hyprland", &empty));
        assert!(!is_safe_auto_alias("明天发布", "下周发布", &empty));
        assert!(!is_safe_auto_alias("15秒", "50秒", &empty));
        assert!(!is_safe_auto_alias("15秒", "50s", &empty));
        // No edit-distance guessing for auto-learning between English words.
        assert!(!is_safe_auto_alias("Typelise", "Typeless", &empty));
        assert!(!is_safe_auto_alias("Hyperland", "Hyprland", &empty));
        assert!(!is_safe_auto_alias("my_servce", "my_service", &empty));

        // Preserve unambiguous CJK->ASCII mishearings, acronyms, casing to existing terms,
        // space-only normalization, declared space->dot, and strict ALL-CAPS->dotted skeleton.
        assert!(is_safe_auto_alias("海普兰", "Hyprland", &empty));
        assert!(is_safe_auto_alias("维瓦多", "Vivado", &empty));
        assert!(is_safe_auto_alias("昆山", "Qwen3", &empty));
        assert!(is_safe_auto_alias("昆山四B", "Qwen3-4B", &empty));
        assert!(is_safe_auto_alias("踢三代码", "T3 Code", &empty));
        assert!(is_safe_auto_alias("LMMCP", "llama.cpp", &empty));
        assert!(is_safe_auto_alias("xdc", "XDC", &empty));
        assert!(is_safe_auto_alias(
            "system verilog",
            "SystemVerilog",
            &empty
        ));
        assert!(is_safe_auto_alias("t3code", "T3 Code", &empty));
        assert!(is_safe_auto_alias("hyprland", "Hyprland", &with_terms));
        assert!(is_safe_auto_alias("llama cpp", "llama.cpp", &with_terms));

        // Manual draft-bar suggestion allows TitleCase proper-noun typo prompt
        // (never auto-written) while still blocking lowercase English swaps & CJK->CJK.
        assert!(is_safe_manual_alias_suggestion(
            "Typelise", "Typeless", &empty
        ));
        assert!(!is_safe_manual_alias_suggestion(
            "connect", "context", &empty
        ));
        assert!(!is_safe_manual_alias_suggestion(
            "release", "replace", &empty
        ));
        assert!(!is_safe_manual_alias_suggestion(
            "code",
            "tool call",
            &empty
        ));
        assert!(!is_safe_manual_alias_suggestion("C++", "C#", &empty));
        assert!(!is_safe_manual_alias_suggestion(
            "foo.bar", "foo_bar", &empty
        ));
        assert!(!is_safe_manual_alias_suggestion(
            "明天发布",
            "下周发布",
            &empty
        ));
        assert!(!is_safe_manual_alias_suggestion("15秒", "50秒", &empty));
    }

    #[test]
    fn legacy_code_alias_never_corrupts_canonical_t3_code_term() {
        let mut g = GlossaryConfig {
            terms: vec!["T3 Code".to_owned(), "tool call".to_owned()],
            ..Default::default()
        };
        g.aliases.insert("code".to_owned(), "tool call".to_owned());

        let out = apply_layer1("T3 Code 里这段 code 有三个 tool call", &g);
        // Multi-word canonical `T3 Code` is strictly protected; standalone `code` honors explicit manual alias.
        assert_eq!(out.text, "T3 Code 里这段 tool call 有三个 tool call");

        // Also protect scene built-in multi-word terms even when personal `terms` is empty!
        let mut empty_terms_ai = GlossaryConfig {
            scene: crate::scene::DictationScene::AiCoding,
            ..Default::default()
        };
        empty_terms_ai
            .aliases
            .insert("code".to_owned(), "tool call".to_owned());
        let out_ai = apply_layer1("T3 Code 里这段 code 有三个 tool call。", &empty_terms_ai);
        assert_eq!(out_ai.text, "T3 Code 里这段 tool call 有三个 tool call。");
    }

    #[test]
    fn extract_learned_aliases_preserves_multi_word_replacements_bidirectionally() {
        assert_eq!(
            extract_learned_aliases("请检查 code 日志", "请检查 tool call 日志"),
            vec![("code".to_owned(), "tool call".to_owned())]
        );
        assert_eq!(
            extract_learned_aliases("请检查 tool call 日志", "请检查 code 日志"),
            vec![("tool call".to_owned(), "code".to_owned())]
        );
        // Unrelated sentences aligned only by ASCII spaces must be skipped conservatively.
        assert!(extract_learned_aliases("alpha beta gamma", "one two three").is_empty());
    }

    #[test]
    fn p13_blocks_meaning_and_sensitive_cjk_to_ascii_and_classifies_in_order() {
        let empty = GlossaryConfig::default();

        // Peer-reproduced unsafe CJK -> ASCII edits must ALL be blocked.
        for (src, dst) in [
            ("明天", "Friday"),
            ("十五秒", "50s"),
            ("密码", "FakeExample"),
            ("取消", "Confirm"),
            ("明天发布", "Release"),
            ("code", "tool call"),
        ] {
            assert!(
                !is_safe_auto_alias(src, dst, &empty.terms),
                "expected {src} -> {dst} to be rejected"
            );
        }
        assert!(is_safe_auto_alias("海普兰", "Hyprland", &empty.terms));

        // Standalone and in-sentence `海普兰 -> Hyprland` classify as SpellingCorrection
        // (must NOT be blocked by `RiskKind::IdentifierChanged`).
        assert_eq!(
            classify_edit_changes("海普兰", "Hyprland", &empty, false),
            vec![EditCategory::SpellingCorrection {
                from: "海普兰".to_owned(),
                to: "Hyprland".to_owned(),
            }]
        );
        assert_eq!(
            classify_edit_changes("打开 海普兰", "打开 Hyprland", &empty, false),
            vec![EditCategory::SpellingCorrection {
                from: "海普兰".to_owned(),
                to: "Hyprland".to_owned(),
            }]
        );
        assert_eq!(
            classify_edit_changes("打开 海普兰", "打开 Hyprland", &empty, true),
            vec![EditCategory::SpellingCorrection {
                from: "海普兰".to_owned(),
                to: "Hyprland".to_owned(),
            }]
        );

        // Ambiguous edits surface as AmbiguousCandidate (never auto-promoted).
        assert_eq!(
            classify_edit_changes("请检查 code 日志", "请检查 tool call 日志", &empty, false),
            vec![EditCategory::AmbiguousCandidate {
                from: "code".to_owned(),
                to: "tool call".to_owned(),
            }]
        );

        // Sensitive contexts skip everything (including filler/layout stats).
        assert_eq!(
            classify_edit_changes(
                "密码：sk-123456 就是这样",
                "密码：sk-654321 这样",
                &empty,
                false
            ),
            vec![EditCategory::SkippedSensitive]
        );
        assert!(is_sensitive_text("发送邮件到 alice@example.com"));
        assert!(is_sensitive_text("验证码 849201"));

        // Negation and number/unit edits classify as SkippedMeaningChange.
        assert_eq!(
            classify_edit_changes("超时改成 15 秒", "超时改成 50 秒", &empty, false),
            vec![EditCategory::SkippedMeaningChange]
        );
        assert_eq!(
            classify_edit_changes("不要修改配置", "要修改配置", &empty, false),
            vec![EditCategory::SkippedMeaningChange]
        );

        // Layout preference extraction detects list/paragraph/quote adjustments for stats only.
        assert_eq!(
            extract_layout_preferences("第一项。第二项。", "1. 第一项。\n2. 第二项。"),
            vec!["format_list"]
        );
        assert_eq!(
            extract_layout_preferences("第一句。第二句。", "第一句。\n第二句。"),
            vec!["split_paragraph"]
        );
        assert_eq!(
            extract_layout_preferences("日志写着 timeout", "日志写着“timeout”"),
            vec!["add_quotes"]
        );
    }
}
