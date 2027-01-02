//! Layer 3: Ordered-span diff risk hint checker.
//!
//! IMPORTANT: This is a *risk hint* mechanism, not a proof that semantics are
//! preserved. An ASR omission (such as failing to transcribe a negation word)
//! cannot be detected by comparing ASR output against polished text.
//!
//! Guarantees:
//! - Preserves span multiplicity (duplicate counts).
//! - Preserves number + unit bindings (e.g. `15 s`, `50 s`).
//! - Preserves relative ordering and entity-value associations
//!   (catches `staging 15 s, prod 50 s` <-> `staging 50 s, prod 15 s`).
//! - Preserves negation, constraint, and unresolved-alternative markers.
//! - Preserves URLs, file paths, versions, and identifiers.
//! - Allows clearly equivalent normalizations (e.g. `十五秒` <-> `15 秒`,
//!   `二零二五点二` <-> `2025.2`).

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Category of detected difference between original and candidate text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiskKind {
    NegationChanged,
    NumberOrUnitChanged,
    VersionChanged,
    PathOrUrlChanged,
    IdentifierChanged,
    Reordered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeDirection {
    Removed,
    Added,
    Reordered,
}

/// Human-readable risk finding attached to a flagged draft.
///
/// `Debug` omits raw span texts to prevent accidental transcript leakage in logs;
/// use the accessor methods when displaying comparisons in the UI or eval tool.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskFinding {
    pub kind: RiskKind,
    pub direction: ChangeDirection,
    summary: String,
    original_span: Option<String>,
    candidate_span: Option<String>,
}

impl RiskFinding {
    /// Construct a privacy-safe warning finding without embedding raw transcript spans.
    pub fn custom_warning(kind: RiskKind, summary: impl Into<String>) -> Self {
        Self {
            kind,
            direction: ChangeDirection::Added,
            summary: summary.into(),
            original_span: None,
            candidate_span: None,
        }
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub fn original_span(&self) -> Option<&str> {
        self.original_span.as_deref()
    }

    pub fn candidate_span(&self) -> Option<&str> {
        self.candidate_span.as_deref()
    }
}

impl fmt::Debug for RiskFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RiskFinding")
            .field("kind", &self.kind)
            .field("direction", &self.direction)
            .field("has_original_span", &self.original_span.is_some())
            .field("has_candidate_span", &self.candidate_span.is_some())
            .finish()
    }
}

/// Output of Layer 3 ordered-span risk comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskAssessment {
    Clear,
    Flagged(Vec<RiskFinding>),
}

impl RiskAssessment {
    pub fn is_flagged(&self) -> bool {
        matches!(self, Self::Flagged(_))
    }

    pub fn findings(&self) -> &[RiskFinding] {
        match self {
            Self::Clear => &[],
            Self::Flagged(items) => items.as_slice(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SpanKind {
    Url,
    Path,
    Version,
    NumberUnit,
    Number,
    Negation,
    Identifier,
}

impl SpanKind {
    fn risk_kind(self) -> RiskKind {
        match self {
            Self::Url | Self::Path => RiskKind::PathOrUrlChanged,
            Self::Version => RiskKind::VersionChanged,
            Self::NumberUnit | Self::Number => RiskKind::NumberOrUnitChanged,
            Self::Negation => RiskKind::NegationChanged,
            Self::Identifier => RiskKind::IdentifierChanged,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Url => "URL",
            Self::Path => "路径",
            Self::Version => "版本号",
            Self::NumberUnit => "数值与单位",
            Self::Number => "数值",
            Self::Negation => "否定/约束/未决词",
            Self::Identifier => "标识符/术语",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeySpan {
    kind: SpanKind,
    key: String,
    raw: String,
}

/// Compare original transcript and polished candidate using ordered key spans.
pub fn assess_risk(original: &str, candidate: &str) -> RiskAssessment {
    let orig_spans = extract_ordered_spans(original);
    let cand_spans = extract_ordered_spans(candidate);

    let orig_keys: Vec<(SpanKind, &str)> = orig_spans
        .iter()
        .map(|s| (s.kind, s.key.as_str()))
        .collect();
    let cand_keys: Vec<(SpanKind, &str)> = cand_spans
        .iter()
        .map(|s| (s.kind, s.key.as_str()))
        .collect();

    if orig_keys == cand_keys {
        return RiskAssessment::Clear;
    }

    let mut orig_counts: BTreeMap<(SpanKind, &str), (usize, &str)> = BTreeMap::new();
    for span in &orig_spans {
        let entry = orig_counts
            .entry((span.kind, span.key.as_str()))
            .or_insert((0, span.raw.as_str()));
        entry.0 += 1;
    }

    let mut cand_counts: BTreeMap<(SpanKind, &str), (usize, &str)> = BTreeMap::new();
    for span in &cand_spans {
        let entry = cand_counts
            .entry((span.kind, span.key.as_str()))
            .or_insert((0, span.raw.as_str()));
        entry.0 += 1;
    }

    let mut findings = Vec::new();
    let mut removed_count = 0usize;
    let mut added_count = 0usize;

    for (&(kind, key), &(o_cnt, o_raw)) in &orig_counts {
        let c_cnt = cand_counts.get(&(kind, key)).map(|(c, _)| *c).unwrap_or(0);
        if o_cnt > c_cnt {
            let diff = o_cnt - c_cnt;
            removed_count += diff;
            let summary = if c_cnt == 0 {
                format!("疑似删除{}：「{}」", kind.label(), o_raw)
            } else {
                format!(
                    "{}重复次数减少：「{}」（{} → {}）",
                    kind.label(),
                    o_raw,
                    o_cnt,
                    c_cnt
                )
            };
            findings.push(RiskFinding {
                kind: kind.risk_kind(),
                direction: ChangeDirection::Removed,
                summary,
                original_span: Some(o_raw.to_owned()),
                candidate_span: None,
            });
        }
    }

    for (&(kind, key), &(c_cnt, c_raw)) in &cand_counts {
        let o_cnt = orig_counts.get(&(kind, key)).map(|(o, _)| *o).unwrap_or(0);
        if c_cnt > o_cnt {
            let diff = c_cnt - o_cnt;
            added_count += diff;
            let summary = if o_cnt == 0 {
                format!("疑似新增{}：「{}」", kind.label(), c_raw)
            } else {
                format!(
                    "{}重复次数增加：「{}」（{} → {}）",
                    kind.label(),
                    c_raw,
                    o_cnt,
                    c_cnt
                )
            };
            findings.push(RiskFinding {
                kind: kind.risk_kind(),
                direction: ChangeDirection::Added,
                summary,
                original_span: None,
                candidate_span: Some(c_raw.to_owned()),
            });
        }
    }

    // Check order preservation on shared spans (captures entity-value swaps like
    // `staging 15 s, prod 50 s` <-> `staging 50 s, prod 15 s`).
    if removed_count == 0 && added_count == 0 {
        let (orig_desc, cand_desc) = describe_first_mismatch(&orig_spans, &cand_spans);
        findings.push(RiskFinding {
            kind: RiskKind::Reordered,
            direction: ChangeDirection::Reordered,
            summary: format!("关键片段顺序或配对发生变化：「{orig_desc}」→「{cand_desc}」"),
            original_span: Some(orig_desc),
            candidate_span: Some(cand_desc),
        });
    } else if has_common_reordering(&orig_keys, &cand_keys, &orig_counts, &cand_counts) {
        let orig_seq = format_span_preview(&orig_spans);
        let cand_seq = format_span_preview(&cand_spans);
        findings.push(RiskFinding {
            kind: RiskKind::Reordered,
            direction: ChangeDirection::Reordered,
            summary: format!("保留的关键片段顺序发生变化：「{orig_seq}」→「{cand_seq}」"),
            original_span: Some(orig_seq),
            candidate_span: Some(cand_seq),
        });
    }

    if findings.is_empty() {
        RiskAssessment::Clear
    } else {
        RiskAssessment::Flagged(findings)
    }
}

fn describe_first_mismatch(orig: &[KeySpan], cand: &[KeySpan]) -> (String, String) {
    let mut start = 0usize;
    while start < orig.len()
        && start < cand.len()
        && orig[start].kind == cand[start].kind
        && orig[start].key == cand[start].key
    {
        start += 1;
    }
    let mut end_orig = orig.len();
    let mut end_cand = cand.len();
    while end_orig > start
        && end_cand > start
        && orig[end_orig - 1].kind == cand[end_cand - 1].kind
        && orig[end_orig - 1].key == cand[end_cand - 1].key
    {
        end_orig -= 1;
        end_cand -= 1;
    }
    // Include one leading context span when available to show entity-value pairing.
    let ctx_start = start.saturating_sub(1);
    let orig_slice = orig[ctx_start..end_orig]
        .iter()
        .map(|s| s.raw.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let cand_slice = cand[ctx_start..end_cand]
        .iter()
        .map(|s| s.raw.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    (orig_slice, cand_slice)
}

fn format_span_preview(spans: &[KeySpan]) -> String {
    spans
        .iter()
        .take(8)
        .map(|s| s.raw.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn has_common_reordering(
    orig: &[(SpanKind, &str)],
    cand: &[(SpanKind, &str)],
    orig_counts: &BTreeMap<(SpanKind, &str), (usize, &str)>,
    cand_counts: &BTreeMap<(SpanKind, &str), (usize, &str)>,
) -> bool {
    let common_cap: BTreeMap<(SpanKind, &str), usize> = orig_counts
        .iter()
        .filter_map(|(&k, &(o, _))| cand_counts.get(&k).map(|&(c, _)| (k, o.min(c))))
        .collect();

    let mut used_o: BTreeMap<(SpanKind, &str), usize> = BTreeMap::new();
    let orig_common: Vec<(SpanKind, &str)> = orig
        .iter()
        .copied()
        .filter(|k| {
            let cap = common_cap.get(k).copied().unwrap_or(0);
            let used = used_o.entry(*k).or_insert(0);
            if *used < cap {
                *used += 1;
                true
            } else {
                false
            }
        })
        .collect();

    let mut used_c: BTreeMap<(SpanKind, &str), usize> = BTreeMap::new();
    let cand_common: Vec<(SpanKind, &str)> = cand
        .iter()
        .copied()
        .filter(|k| {
            let cap = common_cap.get(k).copied().unwrap_or(0);
            let used = used_c.entry(*k).or_insert(0);
            if *used < cap {
                *used += 1;
                true
            } else {
                false
            }
        })
        .collect();

    orig_common != cand_common
}

/// Normalize fullwidth digits/dot and extract ordered critical spans.
fn extract_ordered_spans(input: &str) -> Vec<KeySpan> {
    let text = normalize_fullwidth_digits(input);
    let mut spans = Vec::new();
    let mut i = 0usize;

    while i < text.len() {
        let rest = &text[i..];

        // 1. URL
        if rest.starts_with("https://") || rest.starts_with("http://") {
            let end = scan_url_end(&text, i);
            if end > i {
                let raw = text[i..end].to_owned();
                spans.push(KeySpan {
                    kind: SpanKind::Url,
                    key: raw.clone(),
                    raw,
                });
                i = end;
                continue;
            }
        }

        // 2. Absolute / home / relative file paths
        if (rest.starts_with("~/")
            || rest.starts_with("./")
            || rest.starts_with("../")
            || (rest.starts_with('/') && rest.len() > 1))
            && is_path_start(&text, i)
            && let Some(end) = scan_path_end(&text, i)
        {
            let raw = text[i..end].to_owned();
            spans.push(KeySpan {
                kind: SpanKind::Path,
                key: raw.clone(),
                raw,
            });
            i = end;
            continue;
        }

        let ch = rest.chars().next().unwrap();

        if ch.is_ascii_alphanumeric() || ch == '_' {
            // 2b. Relative path like `src/main.rs`
            if let Some(end) = scan_relative_path(&text, i) {
                let raw = text[i..end].to_owned();
                spans.push(KeySpan {
                    kind: SpanKind::Path,
                    key: raw.clone(),
                    raw,
                });
                i = end;
                continue;
            }

            // 3. Version like `v2.5.0` / `2.5.0` (or single-dot bare decimal with unit like `3.5 秒` / `3.5ms`).
            if let Some((end, norm_ver, single_dot_bare)) = scan_version(&text, i) {
                if single_dot_bare {
                    let (total_end, unit_opt) = scan_attached_unit(&text, end);
                    if let Some(unit) = unit_opt {
                        let raw = text[i..total_end].trim_end().to_owned();
                        spans.push(KeySpan {
                            kind: SpanKind::NumberUnit,
                            key: format!("{norm_ver} {unit}"),
                            raw,
                        });
                        i = total_end;
                        continue;
                    }
                }
                let raw = text[i..end].to_owned();
                spans.push(KeySpan {
                    kind: SpanKind::Version,
                    key: norm_ver,
                    raw,
                });
                i = end;
                continue;
            }

            // 4. ASCII number (optionally bound to a following unit)
            if ch.is_ascii_digit()
                && let Some((end, num_norm)) = scan_ascii_number(&text, i)
            {
                let (total_end, unit_opt) = scan_attached_unit(&text, end);
                let raw = text[i..total_end].trim_end().to_owned();
                if let Some(unit) = unit_opt {
                    spans.push(KeySpan {
                        kind: SpanKind::NumberUnit,
                        key: format!("{num_norm} {unit}"),
                        raw,
                    });
                } else {
                    spans.push(KeySpan {
                        kind: SpanKind::Number,
                        key: num_norm,
                        raw,
                    });
                }
                i = total_end;
                continue;
            }

            // 5. ASCII identifier / word
            let mut end = i;
            while end < text.len() {
                let b = text.as_bytes()[end];
                if b.is_ascii_alphanumeric() || b == b'_' {
                    end += 1;
                } else {
                    break;
                }
            }
            let raw = text[i..end].to_owned();
            spans.push(KeySpan {
                kind: SpanKind::Identifier,
                key: raw.to_ascii_lowercase(),
                raw,
            });
            i = end;
            continue;
        }

        // 6. Chinese `百分之` + number -> `%`
        if rest.starts_with("百分之")
            && let Some((num_end, num_norm)) = scan_number_after_percent(&text, i + "百分之".len())
        {
            let raw = text[i..num_end].to_owned();
            spans.push(KeySpan {
                kind: SpanKind::NumberUnit,
                key: format!("{num_norm} %"),
                raw,
            });
            i = num_end;
            continue;
        }

        // 7. Chinese negation, constraint, and alternative words (longest-match first).
        if let Some((neg_end, neg_key)) = match_negation_or_constraint(&text, i) {
            let raw = text[i..neg_end].to_owned();
            spans.push(KeySpan {
                kind: SpanKind::Negation,
                key: neg_key.to_owned(),
                raw,
            });
            i = neg_end;
            continue;
        }

        // 8. Chinese numerals (digit-by-digit decimal like 二零二五点二, or positional like 十五/五十).
        if let Some((num_end, num_norm, is_dotted)) = scan_chinese_number(&text, i) {
            let (total_end, unit_opt) = scan_attached_unit(&text, num_end);
            let raw = text[i..total_end].trim_end().to_owned();
            if is_dotted {
                if let Some(unit) = unit_opt {
                    spans.push(KeySpan {
                        kind: SpanKind::NumberUnit,
                        key: format!("{num_norm} {unit}"),
                        raw,
                    });
                } else {
                    spans.push(KeySpan {
                        kind: SpanKind::Version,
                        key: num_norm,
                        raw,
                    });
                }
            } else if let Some(unit) = unit_opt {
                spans.push(KeySpan {
                    kind: SpanKind::NumberUnit,
                    key: format!("{num_norm} {unit}"),
                    raw,
                });
            } else {
                spans.push(KeySpan {
                    kind: SpanKind::Number,
                    key: num_norm,
                    raw,
                });
            }
            i = total_end;
            continue;
        }

        i += ch.len_utf8();
    }

    spans
}

fn normalize_fullwidth_digits(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32).unwrap_or(c),
            '％' => '%',
            _ => c,
        })
        .collect()
}

fn is_path_start(text: &str, start: usize) -> bool {
    if start == 0 {
        return true;
    }
    text[..start].chars().next_back().is_none_or(|prev| {
        prev.is_whitespace()
            || !prev.is_ascii_alphanumeric() && !matches!(prev, '_' | '-' | '/' | '.')
    })
}

fn scan_url_end(text: &str, start: usize) -> usize {
    let mut end = start;
    for ch in text[start..].chars() {
        if ch.is_whitespace()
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
            || ('\u{4E00}'..='\u{9FFF}').contains(&ch)
        {
            break;
        }
        end += ch.len_utf8();
    }
    while end > start
        && matches!(
            text[start..end].chars().next_back(),
            Some('.' | ',' | ';' | '!' | '?')
        )
    {
        end -= 1;
    }
    end
}

fn scan_path_end(text: &str, start: usize) -> Option<usize> {
    let mut end = start;
    let mut saw_slash = false;
    let mut saw_seg = false;
    for ch in text[start..].chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | '~' | '+') {
            if ch == '/' {
                saw_slash = true;
            } else if saw_slash {
                saw_seg = true;
            }
            end += ch.len_utf8();
        } else {
            break;
        }
    }
    while end > start && text[start..end].ends_with('.') {
        end -= 1;
    }
    if saw_slash && saw_seg && end > start + 1 {
        Some(end)
    } else {
        None
    }
}

fn scan_relative_path(text: &str, start: usize) -> Option<usize> {
    if !is_path_start(text, start) {
        return None;
    }
    let mut end = start;
    let mut saw_slash = false;
    let mut before = false;
    let mut after = false;
    for ch in text[start..].chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            if saw_slash {
                after = true;
            } else {
                before = true;
            }
            end += ch.len_utf8();
        } else if ch == '/' && before {
            saw_slash = true;
            end += 1;
        } else {
            break;
        }
    }
    while end > start && text[start..end].ends_with('.') {
        end -= 1;
    }
    if saw_slash && before && after {
        let candidate = &text[start..end];
        let slashes = candidate.bytes().filter(|&b| b == b'/').count();
        let last_seg = candidate.rsplit('/').next().unwrap_or("");
        let has_ext = last_seg.contains('.') && !last_seg.ends_with('.');
        let is_ratio = candidate
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'/' || b == b'.');
        if !is_ratio && (slashes >= 2 || has_ext || last_seg.contains('_')) {
            return Some(end);
        }
    }
    None
}

/// Returns `(end_byte_offset, normalized_value, is_single_dot_bare_decimal)`.
fn scan_version(text: &str, start: usize) -> Option<(usize, String, bool)> {
    let bytes = text.as_bytes();
    let has_v_prefix = (bytes[start] == b'v' || bytes[start] == b'V')
        && start + 1 < bytes.len()
        && bytes[start + 1].is_ascii_digit();

    let digit_start = if has_v_prefix { start + 1 } else { start };
    if digit_start >= bytes.len() || !bytes[digit_start].is_ascii_digit() {
        return None;
    }

    let mut j = digit_start;
    let mut dot_count = 0usize;
    let mut has_prerelease = false;
    while j < bytes.len() {
        let b = bytes[j];
        if b.is_ascii_digit() {
            j += 1;
        } else if b == b'.' && j + 1 < bytes.len() && bytes[j + 1].is_ascii_digit() {
            dot_count += 1;
            j += 1;
        } else if (b == b'-' || b == b'+')
            && dot_count >= 1
            && j + 1 < bytes.len()
            && bytes[j + 1].is_ascii_alphanumeric()
        {
            has_prerelease = true;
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

    let single_dot_bare = !has_v_prefix && dot_count == 1 && !has_prerelease;

    // Do not stop mid-identifier (e.g. `v2beta_foo`), except when a single-dot
    // bare decimal is directly followed by a recognized unit (e.g. `3.5s`, `3.5ms`).
    if j < bytes.len() && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
        let (_, unit_opt) = if single_dot_bare {
            scan_attached_unit(text, j)
        } else {
            (j, None)
        };
        unit_opt?;
    }

    if dot_count >= 1 {
        let norm = if has_v_prefix {
            format!("v{}", text[digit_start..j].to_ascii_lowercase())
        } else {
            text[digit_start..j].to_ascii_lowercase()
        };
        return Some((j, norm, single_dot_bare));
    }
    None
}

fn scan_ascii_number(text: &str, start: usize) -> Option<(usize, String)> {
    let bytes = text.as_bytes();
    if !bytes.get(start)?.is_ascii_digit() {
        return None;
    }
    let mut j = start;
    while j < bytes.len() {
        let b = bytes[j];
        if b.is_ascii_digit() || (b == b',' && j + 1 < bytes.len() && bytes[j + 1].is_ascii_digit())
        {
            j += 1;
        } else {
            break;
        }
    }
    // Keep bare alphanumeric tokens like `T3` as Identifier, not Number + letter.
    if start > 0 && (bytes[start - 1].is_ascii_alphabetic() || bytes[start - 1] == b'_') {
        return None;
    }
    if j < bytes.len() && bytes[j] == b'_' {
        return None;
    }
    let normalized = text[start..j].replace(',', "");
    Some((j, normalized))
}

fn scan_number_after_percent(text: &str, start: usize) -> Option<(usize, String)> {
    if let Some((end, norm)) = scan_ascii_number(text, start) {
        return Some((end, norm));
    }
    if let Some((end, norm, _)) = scan_chinese_number(text, start) {
        return Some((end, norm));
    }
    None
}

fn scan_attached_unit(text: &str, after_num: usize) -> (usize, Option<&'static str>) {
    let mut i = after_num;
    while i < text.len() && matches!(text.as_bytes()[i], b' ' | b'\t') {
        i += 1;
    }
    let rest = &text[i..];

    // Chinese units (longest first)
    const CJK_UNITS: &[(&str, &str)] = &[
        ("毫秒", "ms"),
        ("分钟", "min"),
        ("小时", "h"),
        ("秒钟", "s"),
        ("字节", "B"),
        ("秒", "s"),
        ("天", "d"),
        ("日", "d"),
        ("次", "times"),
    ];
    for &(u, norm) in CJK_UNITS {
        if rest.starts_with(u) {
            return (i + u.len(), Some(norm));
        }
    }

    // Symbol `%`
    if rest.starts_with('%') {
        return (i + 1, Some("%"));
    }

    // ASCII units (require word boundary after unit)
    const ASCII_UNITS: &[(&str, &str)] = &[
        ("milliseconds", "ms"),
        ("millisecond", "ms"),
        ("seconds", "s"),
        ("second", "s"),
        ("minutes", "min"),
        ("minute", "min"),
        ("hours", "h"),
        ("hour", "h"),
        ("days", "d"),
        ("day", "d"),
        ("secs", "s"),
        ("sec", "s"),
        ("msec", "ms"),
        ("mins", "min"),
        ("min", "min"),
        ("hrs", "h"),
        ("hr", "h"),
        ("times", "times"),
        ("ms", "ms"),
        ("kb", "KB"),
        ("mb", "MB"),
        ("gb", "GB"),
        ("tb", "TB"),
        ("s", "s"),
        ("h", "h"),
        ("d", "d"),
    ];
    for &(u, norm) in ASCII_UNITS {
        if rest
            .get(..u.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(u))
            && rest[u.len()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
        {
            return (i + u.len(), Some(norm));
        }
    }

    (after_num, None)
}

/// Match Chinese negation, constraint, and unresolved-alternative markers (longest first).
fn match_negation_or_constraint(text: &str, start: usize) -> Option<(usize, &'static str)> {
    const MARKERS: &[&str] = &[
        "不要再",
        "不能再",
        "还没确定",
        "先不定",
        "不确定",
        "未确定",
        "不要",
        "别碰",
        "别改",
        "别删",
        "别动",
        "禁止",
        "严禁",
        "必须",
        "务必",
        "不能",
        "不可",
        "不会",
        "不用",
        "不是",
        "没有",
        "没法",
        "尚未",
        "还没",
        "还未",
        "除了",
        "仅限",
        "仅仅",
        "只能",
        "或者",
        "还是",
        "别",
        "仅",
        "只",
        "或",
        "未",
        "无",
        "非",
        "不",
        "没",
    ];

    let rest = &text[start..];
    for &marker in MARKERS {
        if !rest.starts_with(marker) {
            continue;
        }
        // Guard common non-negation lexical false positives.
        let after = &rest[marker.len()..];
        let prev = text[..start].chars().next_back();
        if marker == "非" && after.starts_with('常') {
            continue;
        }
        if marker == "或" && after.starts_with('许') {
            continue;
        }
        if marker == "不" && after.starts_with('过') {
            continue;
        }
        if marker == "别"
            && (after.starts_with('人')
                || matches!(
                    prev,
                    Some('特' | '分' | '区' | '级' | '类' | '性' | '告' | '辨' | '识')
                ))
        {
            continue;
        }
        return Some((start + marker.len(), marker));
    }
    None
}

fn cjk_digit(ch: char) -> Option<u64> {
    match ch {
        '零' | '〇' => Some(0),
        '一' => Some(1),
        '二' | '两' => Some(2),
        '三' => Some(3),
        '四' => Some(4),
        '五' => Some(5),
        '六' => Some(6),
        '七' => Some(7),
        '八' => Some(8),
        '九' => Some(9),
        _ => None,
    }
}

fn is_cjk_num_char(ch: char) -> bool {
    cjk_digit(ch).is_some() || matches!(ch, '十' | '百' | '千' | '万' | '亿')
}

/// Returns `(end_byte_offset, normalized_number, is_dotted)`.
fn scan_chinese_number(text: &str, start: usize) -> Option<(usize, String, bool)> {
    let rest = &text[start..];
    let first = rest.chars().next()?;
    if !is_cjk_num_char(first) {
        return None;
    }

    // Collect contiguous Chinese numeral characters (plus `点` only when followed by a digit).
    let mut end = start;
    let mut chars = Vec::new();
    let mut iter = rest.char_indices().peekable();
    while let Some((off, ch)) = iter.next() {
        if is_cjk_num_char(ch)
            || (ch == '点'
                && !chars.is_empty()
                && !chars.contains(&'点')
                && iter
                    .peek()
                    .is_some_and(|&(_, next)| cjk_digit(next).is_some()))
        {
            chars.push(ch);
            end = start + off + ch.len_utf8();
        } else {
            break;
        }
    }

    if chars.is_empty() {
        return None;
    }

    // Case A: contains decimal point `点` (e.g., 二零二五点二 -> 2025.2, 三点五 -> 3.5).
    if let Some(dot_idx) = chars.iter().position(|&c| c == '点') {
        let int_part = &chars[..dot_idx];
        let frac_part = &chars[dot_idx + 1..];
        if frac_part.is_empty() {
            return None;
        }
        let int_str = if int_part.iter().all(|&c| cjk_digit(c).is_some()) {
            int_part
                .iter()
                .map(|&c| char::from_digit(cjk_digit(c).unwrap() as u32, 10).unwrap())
                .collect()
        } else {
            parse_positional_cjk_int(int_part)?.to_string()
        };
        let frac_str: String = frac_part
            .iter()
            .map(|&c| cjk_digit(c).map(|d| char::from_digit(d as u32, 10).unwrap()))
            .collect::<Option<String>>()?;
        return Some((end, format!("{int_str}.{frac_str}"), true));
    }

    // Case B: single char `十` (guard against `十分` meaning "very", unless `十分钟`).
    if chars == ['十'] {
        let after = &text[end..];
        if after.starts_with('分') && !after.starts_with("分钟") {
            return None;
        }
        return Some((end, "10".to_owned(), false));
    }

    // Case C: single bare digit (e.g., 三秒, 两次) -> convert ONLY when followed by a recognized unit.
    if chars.len() == 1 {
        let d = cjk_digit(chars[0])?;
        let (_, unit) = scan_attached_unit(text, end);
        if unit.is_some() {
            return Some((end, d.to_string(), false));
        }
        return None;
    }

    // Case D: pure digit-by-digit sequence (e.g., 二零二五 -> 2025).
    if chars.iter().all(|&c| cjk_digit(c).is_some()) {
        // Avoid converting two-char idioms like `一二`? Only convert if length >= 3 or contains `零`/`〇`.
        if chars.len() >= 3 || chars.contains(&'零') || chars.contains(&'〇') {
            let s: String = chars
                .iter()
                .map(|&c| char::from_digit(cjk_digit(c).unwrap() as u32, 10).unwrap())
                .collect();
            return Some((end, s, false));
        }
        return None;
    }

    // Case E: positional Chinese integer (e.g., 十五 -> 15, 五十 -> 50, 一百二十 -> 120).
    let val = parse_positional_cjk_int(&chars)?;
    Some((end, val.to_string(), false))
}

fn parse_positional_cjk_int(chars: &[char]) -> Option<u64> {
    let mut total = 0u64;
    let mut section = 0u64;
    let mut current = 0u64;
    let mut has_any = false;

    for &ch in chars {
        if let Some(d) = cjk_digit(ch) {
            current = d;
            has_any = true;
        } else {
            let unit = match ch {
                '十' => {
                    has_any = true;
                    let v = if current == 0 { 1 } else { current };
                    section += v * 10;
                    current = 0;
                    continue;
                }
                '百' => 100,
                '千' => 1_000,
                '万' => {
                    section = (section + current).max(1) * 10_000;
                    total += section;
                    section = 0;
                    current = 0;
                    has_any = true;
                    continue;
                }
                '亿' => {
                    section = (section + current).max(1) * 100_000_000;
                    total += section;
                    section = 0;
                    current = 0;
                    has_any = true;
                    continue;
                }
                _ => return None,
            };
            let v = if current == 0 { 1 } else { current };
            section += v * unit;
            current = 0;
            has_any = true;
        }
    }

    if !has_any {
        return None;
    }
    Some(total + section + current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_equivalent_chinese_number_and_unit_normalization() {
        assert_eq!(
            assess_risk("把超时设为十五秒", "把超时设为 15 秒"),
            RiskAssessment::Clear
        );
        assert_eq!(
            assess_risk("升级到二零二五点二版本", "升级到 2025.2 版本"),
            RiskAssessment::Clear
        );
        assert_eq!(
            assess_risk("嗯，那个，把超时改成五十秒", "把超时改成 50 秒"),
            RiskAssessment::Clear
        );
        assert_eq!(
            assess_risk("检查一下 xdc 和 vivado", "检查一下 XDC 和 Vivado"),
            RiskAssessment::Clear
        );
    }

    #[test]
    fn flags_explicit_self_correction_that_drops_number_and_negation() {
        let res = assess_risk("改成 15 秒，不，50 秒", "改为 50 秒");
        assert!(res.is_flagged(), "expected risk flag for dropped 15s / 不");
        assert!(
            res.findings()
                .iter()
                .any(|f| f.kind == RiskKind::NumberOrUnitChanged)
        );
        assert!(
            res.findings()
                .iter()
                .any(|f| f.kind == RiskKind::NegationChanged)
        );
    }

    #[test]
    fn flags_unresolved_alternative_collapsed_to_single_choice() {
        let res = assess_risk("不是 15 秒就是 50 秒，我还没确定", "改为 50 秒");
        assert!(res.is_flagged());
        assert!(
            res.findings()
                .iter()
                .any(|f| f.kind == RiskKind::NegationChanged)
        );
        assert!(
            res.findings()
                .iter()
                .any(|f| f.kind == RiskKind::NumberOrUnitChanged)
        );

        let res2 = assess_risk("15 秒还是 50 秒，先不定", "改为 50 秒");
        assert!(res2.is_flagged());
        assert!(
            res2.findings()
                .iter()
                .any(|f| f.kind == RiskKind::NegationChanged)
        );
    }

    #[test]
    fn flags_entity_value_swap_with_identical_multiset() {
        let res = assess_risk("staging 15 秒，prod 50 秒", "staging 50 秒，prod 15 秒");
        assert!(res.is_flagged(), "must catch entity-value swap");
        assert!(res.findings().iter().any(|f| f.kind == RiskKind::Reordered));
    }

    #[test]
    fn flags_missing_negation_word_before_identifier() {
        let res = assess_risk("不要改 XDC", "改 XDC");
        assert!(res.is_flagged(), "must catch dropped 不要");
        assert!(
            res.findings()
                .iter()
                .any(|f| f.kind == RiskKind::NegationChanged)
        );
    }

    #[test]
    fn flags_multiplicity_change() {
        let res = assess_risk("retry 3 次，然后再 retry 3 次", "retry 3 次");
        assert!(res.is_flagged(), "must catch multiplicity reduction");
        assert!(
            res.findings()
                .iter()
                .any(|f| f.kind == RiskKind::NumberOrUnitChanged)
        );
        assert!(
            res.findings()
                .iter()
                .any(|f| f.kind == RiskKind::IdentifierChanged)
        );
    }

    #[test]
    fn flags_version_and_path_changes() {
        let ver = assess_risk("升级到 v2.5.0", "升级到 v2.5.1");
        assert!(ver.is_flagged());
        assert!(
            ver.findings()
                .iter()
                .any(|f| f.kind == RiskKind::VersionChanged)
        );

        let path = assess_risk("查看 src/main.rs", "查看 src/lib.rs");
        assert!(path.is_flagged());
        assert!(
            path.findings()
                .iter()
                .any(|f| f.kind == RiskKind::PathOrUrlChanged)
        );
    }

    #[test]
    fn skips_non_negation_words_like_special_and_very() {
        assert_eq!(
            assess_risk("这个区别非常明显，特别好", "这个区别非常明显，特别好"),
            RiskAssessment::Clear
        );
        // Dropping non-negation words should not raise a negation finding.
        let res = assess_risk("这个特别好的工具", "这个好的工具");
        assert_eq!(res, RiskAssessment::Clear);

        // `不过` (however/but) must not trigger a negation false positive,
        // while real negations (`不要` / `不能` / `不改`) remain protected.
        assert_eq!(
            assess_risk("不过我觉得还是要改", "我觉得还是要改"),
            RiskAssessment::Clear
        );
        assert!(assess_risk("不要改", "改").is_flagged());
        assert!(assess_risk("不能改", "改").is_flagged());
        assert!(assess_risk("不改", "改").is_flagged());
    }

    #[test]
    fn decimal_with_unit_binds_unit_and_catches_unit_mismatch() {
        assert_eq!(
            assess_risk("超时三点五秒", "超时 3.5 秒"),
            RiskAssessment::Clear
        );
        assert_eq!(
            assess_risk("超时三点五秒", "超时 3.5s"),
            RiskAssessment::Clear
        );

        let mismatch = assess_risk("超时 3.5 秒", "超时 3.5 毫秒");
        assert!(
            mismatch.is_flagged(),
            "must catch 3.5 s vs 3.5 ms unit mismatch"
        );
        assert!(
            mismatch
                .findings()
                .iter()
                .any(|f| f.kind == RiskKind::NumberOrUnitChanged)
        );

        let tight_mismatch = assess_risk("超时 3.5s", "超时 3.5ms");
        assert!(
            tight_mismatch.is_flagged(),
            "must catch 3.5s vs 3.5ms without whitespace"
        );
        assert!(
            tight_mismatch
                .findings()
                .iter()
                .any(|f| f.kind == RiskKind::NumberOrUnitChanged)
        );

        // Multi-dot semver or v-prefixed versions stay classified as Version.
        let ver_change = assess_risk("超时 2.5.0 秒", "超时 2.5.1 秒");
        assert!(ver_change.is_flagged());
        assert!(
            ver_change
                .findings()
                .iter()
                .any(|f| f.kind == RiskKind::VersionChanged)
        );
    }

    #[test]
    fn debug_finding_does_not_leak_span_text() {
        let res = assess_risk("不要改 secret_token", "改 secret_token");
        let dbg = format!("{res:?}");
        assert!(!dbg.contains("secret_token"));
    }
}
