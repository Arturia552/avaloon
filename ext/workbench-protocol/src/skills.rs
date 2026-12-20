//! Single-pass linear skill mention lexer and helpers aligned with `shared/skills.ts`
//! and `desktop/WorkbenchUI.tsx`, using UTF-16 code-unit offsets for JS compatibility.

use crate::{
    deserialize_null_default,
    search::{is_js_whitespace, to_lowercase_cow, utf16_len},
};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

/// Workflow sub-command metadata attached to a [`ChatSkill`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SkillWorkflow {
    /// Workflow name.
    pub name: String,
    /// Human-readable description.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    /// Whether this workflow is deprecated.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub deprecated: bool,
}

/// Skill catalog entry matching `shared/skills.ts` (`ChatSkill`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ChatSkill {
    /// Canonical skill name (referenced via `$name`).
    pub name: String,
    /// Short description displayed in picker and outgoing message chips.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    /// Optional sub-workflows exposed by the skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflows: Option<Vec<SkillWorkflow>>,
}

/// A parsed `$skill` mention with UTF-16 code-unit offsets matching JS `String` indices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SkillMention {
    /// Normalized skill name with trailing `.` and `:` stripped.
    pub name: String,
    /// Inclusive UTF-16 code-unit start offset of `$name`.
    pub start: usize,
    /// Exclusive UTF-16 code-unit end offset of `$name` (excluding trailing `.` or `:`).
    pub end: usize,
}

/// Active `$query` token at a collapsed caret position, using UTF-16 code-unit offsets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SkillCaretMatch {
    /// Inclusive UTF-16 code-unit start offset of the `$` prefix.
    pub start: usize,
    /// Exclusive UTF-16 code-unit end offset spanning trailing name characters after the caret.
    pub end: usize,
    /// Substring typed between `$` and the caret.
    pub query: String,
}

/// Result of splitting leading known `$skill` tokens from a composer input.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct LeadingSkills {
    /// Unique known skills extracted from the leading prefix in order of first appearance.
    pub skills: Vec<ChatSkill>,
    /// Exact leading substring consumed from the original input.
    pub prefix: String,
    /// Remaining input body after [`Self::prefix`].
    pub body: String,
}

/// Single placeholder replacement produced by [`prepare_outgoing_skills`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OutgoingSkillHit {
    /// Placeholder token embedded into [`PreparedOutgoingSkills::markdown`].
    pub token: String,
    /// Matched skill metadata.
    pub skill: ChatSkill,
    /// Inclusive UTF-16 code-unit start offset in the original message body.
    pub start: usize,
}

/// Markdown inline extension descriptor matching `desktop/ui` `MarkdownExtension`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct MarkdownExtension {
    /// Extension name (`"skill-mention"`).
    pub name: String,
    /// Regex pattern matching all generated placeholder tokens.
    pub pattern: String,
}

/// Outgoing message markdown with known `$skill` mentions replaced by collision-free tokens.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PreparedOutgoingSkills {
    /// Rewritten markdown text containing placeholder tokens.
    pub markdown: String,
    /// Ordered placeholder entries in appearance order.
    pub tokens: Vec<OutgoingSkillHit>,
    /// Markdown extension patterns matching [`Self::tokens`].
    pub extensions: Vec<MarkdownExtension>,
}

impl PreparedOutgoingSkills {
    /// Looks up the [`OutgoingSkillHit`] corresponding to a placeholder `token`.
    #[must_use]
    pub fn find_token(&self, token: &str) -> Option<&OutgoingSkillHit> {
        self.tokens.iter().find(|hit| hit.token == token)
    }
}

/// Scans `text` in a single linear pass and returns all `$skill` mentions outside fenced code
/// blocks, inline code spans, and escaped/identifier-adjacent literals.
///
/// Returned `start`/`end` offsets are UTF-16 code-unit indices matching JavaScript strings.
#[must_use]
pub fn skill_mentions(text: &str) -> Vec<SkillMention> {
    scan_mentions(text)
        .into_iter()
        .map(|raw| SkillMention {
            name: raw.name.to_owned(),
            start: raw.utf16_start,
            end: raw.utf16_end,
        })
        .collect()
}

/// Returns unique `$skill` mention names in order of first appearance.
#[must_use]
pub fn mentioned_skill_names(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for mention in scan_mentions(text) {
        if seen.insert(mention.name) {
            names.push(mention.name.to_owned());
        }
    }
    names
}

/// Detects an active `$query` skill mention at a collapsed UTF-16 caret position `(start, end)`.
///
/// Uses the same code-block, inline-code, and literal boundary rules as [`skill_mentions`],
/// including a just-typed bare `$`.
#[must_use]
pub fn skill_at_caret(text: &str, start: usize, end: usize) -> Option<SkillCaretMatch> {
    if start != end {
        return None;
    }
    let caret_byte = utf16_offset_to_byte(text, start)?;
    let bytes = text.as_bytes();

    let mut name_start = caret_byte;
    while name_start > 0 && is_skill_name_char(bytes[name_start - 1]) {
        name_start -= 1;
    }
    if name_start == 0 || bytes[name_start - 1] != b'$' {
        return None;
    }
    let dollar_byte = name_start - 1;
    if dollar_byte > 0 && is_mention_prev_blocked(bytes[dollar_byte - 1]) {
        return None;
    }

    let query = &text[name_start..caret_byte];
    if !query.is_empty() && !query.as_bytes()[0].is_ascii_alphanumeric() {
        return None;
    }
    if !is_in_normal_context(&text[..caret_byte], dollar_byte) {
        return None;
    }

    let tail_len = bytes[caret_byte..]
        .iter()
        .take_while(|&&b| is_skill_name_char(b))
        .count();
    let start_utf16 = start - 1 - query.len();
    let end_utf16 = start + tail_len;
    Some(SkillCaretMatch {
        start: start_utf16,
        end: end_utf16,
        query: query.to_owned(),
    })
}

/// Index-based result of splitting leading known `$skill` tokens from a composer input.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct LeadingSkillIndices {
    /// Unique matched catalog indices in order of first appearance.
    pub indices: Vec<usize>,
    /// Exact leading substring consumed from the original input.
    pub prefix: String,
    /// Remaining input body after [`Self::prefix`].
    pub body: String,
}

/// Index-based placeholder replacement produced by [`prepare_outgoing_skill_indices`] and
/// [`SkillCatalog::prepare_outgoing_skills`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OutgoingSkillIndexHit {
    /// Placeholder token embedded into `markdown`.
    pub token: String,
    /// Index into the caller's skill slice.
    pub skill_index: usize,
    /// Inclusive UTF-16 code-unit start offset in the original message body.
    pub start: usize,
}

/// Outgoing message markdown paired with caller skill indices instead of cloned metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PreparedOutgoingSkillIndices {
    /// Rewritten markdown text containing placeholder tokens.
    pub markdown: String,
    /// Ordered placeholder entries in appearance order.
    pub tokens: Vec<OutgoingSkillIndexHit>,
    /// Markdown extension patterns matching [`Self::tokens`].
    pub extensions: Vec<MarkdownExtension>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexedSkill {
    name_lower: String,
    description_lower: String,
}

/// Pre-indexed skill catalog for repeated leading-prefix, filtering, and outgoing queries
/// returning lightweight catalog indices without rebuilding temporary maps or lowercasing entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillCatalog {
    entries: Vec<IndexedSkill>,
    by_name: HashMap<String, usize>,
}

impl SkillCatalog {
    /// Builds a [`SkillCatalog`] from a slice of [`ChatSkill`] entries.
    #[must_use]
    pub fn new(skills: &[ChatSkill]) -> Self {
        Self::from_entries(skills, |s| s.name.as_str(), |s| s.description.as_str())
    }

    /// Builds a [`SkillCatalog`] from arbitrary entries via name and description accessors.
    #[must_use]
    pub fn from_entries<T>(
        catalog: &[T],
        name_of: impl Fn(&T) -> &str,
        desc_of: impl Fn(&T) -> &str,
    ) -> Self {
        let mut entries = Vec::with_capacity(catalog.len());
        let mut by_name = HashMap::with_capacity(catalog.len());
        for (idx, skill) in catalog.iter().enumerate() {
            let name = name_of(skill);
            let desc = desc_of(skill);
            by_name.insert(name.to_owned(), idx);
            entries.push(IndexedSkill {
                name_lower: name.to_lowercase(),
                description_lower: desc.to_lowercase(),
            });
        }
        Self { entries, by_name }
    }

    /// Builds a [`SkillCatalog`] from owned `(name, description)` pairs.
    #[must_use]
    pub fn from_owned_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        let iter = pairs.into_iter();
        let (lower, _) = iter.size_hint();
        let mut entries = Vec::with_capacity(lower);
        let mut by_name = HashMap::with_capacity(lower);
        for (idx, (name, description)) in iter.enumerate() {
            let name_lower = name.to_lowercase();
            let description_lower = description.to_lowercase();
            by_name.insert(name, idx);
            entries.push(IndexedSkill {
                name_lower,
                description_lower,
            });
        }
        Self { entries, by_name }
    }

    /// Returns the number of indexed skills in this catalog.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns whether this catalog contains no skills.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Splits consecutive leading known `$skill` tokens from `text`, returning catalog indices.
    #[must_use]
    pub fn split_leading_skills(&self, text: &str) -> LeadingSkillIndices {
        if self.by_name.is_empty() {
            return LeadingSkillIndices {
                indices: Vec::new(),
                prefix: String::new(),
                body: text.to_owned(),
            };
        }
        let (indices, pos) =
            split_leading_with_lookup(text, |name| self.by_name.get(name).copied());
        LeadingSkillIndices {
            indices,
            prefix: text[..pos].to_owned(),
            body: text[pos..].to_owned(),
        }
    }

    /// Filters and stably ranks catalog entries against `query`, returning matching catalog indices.
    ///
    /// When `query` is blank, returns all indices `0..self.len()` in original order.
    #[must_use]
    pub fn filter_skills(&self, query: &str) -> Vec<usize> {
        let trimmed = query.trim_matches(is_js_whitespace);
        if trimmed.is_empty() {
            return (0..self.entries.len()).collect();
        }
        let q = to_lowercase_cow(trimmed);
        let q_ref = q.as_ref();

        let mut buckets: [Vec<usize>; 5] = Default::default();
        for (idx, entry) in self.entries.iter().enumerate() {
            if let Some(bucket) = skill_match_rank(
                &entry.name_lower,
                || Cow::Borrowed(entry.description_lower.as_str()),
                q_ref,
            ) {
                buckets[bucket].push(idx);
            }
        }

        let total: usize = buckets.iter().map(Vec::len).sum();
        let mut out = Vec::with_capacity(total);
        for bucket in buckets {
            out.extend(bucket);
        }
        out
    }

    /// Rewrites known `$skill` mentions into collision-free tokens paired with catalog indices.
    #[must_use]
    pub fn prepare_outgoing_skills(&self, body: &str) -> Option<PreparedOutgoingSkillIndices> {
        if self.by_name.is_empty() || !body.contains('$') {
            return None;
        }
        let mentions = scan_mentions(body);
        if mentions.is_empty() {
            return None;
        }
        prepare_outgoing_from_mentions(body, mentions, |name| self.by_name.get(name).copied())
    }
}

fn split_leading_with_lookup(
    text: &str,
    lookup: impl Fn(&str) -> Option<usize>,
) -> (Vec<usize>, usize) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    if len < 2 || bytes[0] != b'$' || !bytes[1].is_ascii_alphanumeric() {
        return (Vec::new(), 0);
    }

    let mut indices = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut pos = 0usize;

    while pos < len {
        if bytes[pos] != b'$' || pos + 1 >= len || !bytes[pos + 1].is_ascii_alphanumeric() {
            break;
        }
        let name_start = pos + 1;
        let mut raw_end = name_start + 1;
        while raw_end < len && is_skill_name_char(bytes[raw_end]) {
            raw_end += 1;
        }

        let match_end = if raw_end == len {
            len
        } else {
            let mut ws_end = raw_end;
            for ch in text[raw_end..].chars() {
                if is_js_whitespace(ch) {
                    ws_end += ch.len_utf8();
                } else {
                    break;
                }
            }
            if ws_end == raw_end {
                break;
            }
            ws_end
        };

        let name = text[name_start..raw_end].trim_end_matches(['.', ':']);
        let Some(idx) = lookup(name) else {
            break;
        };
        if match_end - pos == 1 + name.len() && match_end == len {
            break;
        }
        if seen.insert(name) {
            indices.push(idx);
        }
        pos = match_end;
    }

    (indices, pos)
}

/// Splits consecutive leading known `$skill` mentions from `text`, returning unique matched
/// catalog indices (in appearance order) and the byte length of the consumed leading prefix.
#[must_use]
pub fn split_leading_skill_indices<T>(
    text: &str,
    catalog: &[T],
    name_of: impl Fn(&T) -> &str,
) -> (Vec<usize>, usize) {
    let bytes = text.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'$' || !bytes[1].is_ascii_alphanumeric() || catalog.is_empty()
    {
        return (Vec::new(), 0);
    }

    let mut by_name: HashMap<&str, usize> = HashMap::with_capacity(catalog.len());
    for (idx, skill) in catalog.iter().enumerate() {
        by_name.insert(name_of(skill), idx);
    }
    split_leading_with_lookup(text, |name| by_name.get(name).copied())
}

/// Splits consecutive leading known `$skill` mentions from `text`, keeping an unterminated
/// trailing skill token in `body` while the user is still typing.
#[must_use]
pub fn split_leading_skills(text: &str, catalog: &[ChatSkill]) -> LeadingSkills {
    let (indices, pos) = split_leading_skill_indices(text, catalog, |s| s.name.as_str());
    let skills = indices
        .into_iter()
        .map(|idx| catalog[idx].clone())
        .collect();
    LeadingSkills {
        skills,
        prefix: text[..pos].to_owned(),
        body: text[pos..].to_owned(),
    }
}

fn skill_match_rank<'a>(
    name_lower: &str,
    desc_lower: impl FnOnce() -> Cow<'a, str>,
    q_ref: &str,
) -> Option<usize> {
    if name_lower == q_ref {
        Some(0)
    } else if name_lower.starts_with(q_ref) {
        Some(1)
    } else if name_lower
        .split(['-', '_', '.', ':'])
        .any(|part| !part.is_empty() && part.starts_with(q_ref))
    {
        Some(2)
    } else if name_lower.contains(q_ref) {
        Some(3)
    } else if desc_lower().contains(q_ref) {
        Some(4)
    } else {
        None
    }
}

/// Filters and stably ranks `catalog` indices against `query`, returning `None` when `query`
/// is blank so callers can return the original catalog unchanged.
#[must_use]
pub fn filter_skill_indices<T>(
    catalog: &[T],
    query: &str,
    name_of: impl Fn(&T) -> &str,
    desc_of: impl Fn(&T) -> &str,
) -> Option<Vec<usize>> {
    let trimmed = query.trim_matches(is_js_whitespace);
    if trimmed.is_empty() {
        return None;
    }
    let q = to_lowercase_cow(trimmed);
    let q_ref = q.as_ref();

    let mut buckets: [Vec<usize>; 5] = Default::default();
    for (idx, skill) in catalog.iter().enumerate() {
        let name = to_lowercase_cow(name_of(skill));
        if let Some(bucket) =
            skill_match_rank(name.as_ref(), || to_lowercase_cow(desc_of(skill)), q_ref)
        {
            buckets[bucket].push(idx);
        }
    }

    let total: usize = buckets.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    for bucket in buckets {
        out.extend(bucket);
    }
    Some(out)
}

/// Filters and stably ranks `catalog` against `query` using the 5-tier relevance hierarchy
/// from `shared/skills.ts` (`exact` > `prefix` > `segment prefix` > `name contains` > `description`).
#[must_use]
pub fn filter_skills(catalog: &[ChatSkill], query: &str) -> Vec<ChatSkill> {
    let Some(indices) = filter_skill_indices(
        catalog,
        query,
        |s| s.name.as_str(),
        |s| s.description.as_str(),
    ) else {
        return catalog.to_vec();
    };
    indices
        .into_iter()
        .map(|idx| catalog[idx].clone())
        .collect()
}

fn prepare_outgoing_from_mentions(
    body: &str,
    mentions: Vec<RawMention<'_>>,
    lookup: impl Fn(&str) -> Option<usize>,
) -> Option<PreparedOutgoingSkillIndices> {
    let mut hits: Vec<(usize, RawMention<'_>)> = Vec::new();
    for mention in mentions {
        if let Some(idx) = lookup(mention.name) {
            hits.push((idx, mention));
        }
    }
    if hits.is_empty() {
        return None;
    }

    let mut prefix = String::from("SKM");
    while body.contains(&prefix) {
        prefix.push('X');
    }

    let mut markdown = String::with_capacity(body.len() + hits.len() * (prefix.len() + 4));
    let mut tokens = Vec::with_capacity(hits.len());
    let mut byte_offset = 0usize;

    for (index, (skill_index, mention)) in hits.into_iter().enumerate() {
        let token = format!("{prefix}{index}Z");
        markdown.push_str(&body[byte_offset..mention.byte_start]);
        markdown.push_str(&token);
        byte_offset = mention.byte_end;
        tokens.push(OutgoingSkillIndexHit {
            token,
            skill_index,
            start: mention.utf16_start,
        });
    }
    markdown.push_str(&body[byte_offset..]);

    let extensions = vec![MarkdownExtension {
        name: "skill-mention".to_owned(),
        pattern: format!("{prefix}[0-9]+Z"),
    }];

    Some(PreparedOutgoingSkillIndices {
        markdown,
        tokens,
        extensions,
    })
}

/// Rewrites known `$skill` mentions into collision-free inline markdown tokens, referencing
/// matches by index into `skills`.
#[must_use]
pub fn prepare_outgoing_skill_indices<T>(
    body: &str,
    skills: &[T],
    name_of: impl Fn(&T) -> &str,
) -> Option<PreparedOutgoingSkillIndices> {
    if skills.is_empty() || !body.contains('$') {
        return None;
    }

    let mentions = scan_mentions(body);
    if mentions.is_empty() {
        return None;
    }

    let mut by_name: HashMap<&str, usize> = HashMap::with_capacity(skills.len());
    for (idx, skill) in skills.iter().enumerate() {
        by_name.insert(name_of(skill), idx);
    }

    prepare_outgoing_from_mentions(body, mentions, |name| by_name.get(name).copied())
}

/// Rewrites known `$skill` mentions in an outgoing message body into collision-free inline
/// markdown extension tokens matching `desktop/WorkbenchUI.tsx` (`prepareOutgoingSkills`).
#[must_use]
pub fn prepare_outgoing_skills(body: &str, skills: &[ChatSkill]) -> Option<PreparedOutgoingSkills> {
    let prepared = prepare_outgoing_skill_indices(body, skills, |s| s.name.as_str())?;
    let tokens = prepared
        .tokens
        .into_iter()
        .map(|hit| OutgoingSkillHit {
            token: hit.token,
            skill: skills[hit.skill_index].clone(),
            start: hit.start,
        })
        .collect();
    Some(PreparedOutgoingSkills {
        markdown: prepared.markdown,
        tokens,
        extensions: prepared.extensions,
    })
}

struct RawMention<'a> {
    name: &'a str,
    byte_start: usize,
    byte_end: usize,
    utf16_start: usize,
    utf16_end: usize,
}

fn skip_code_span(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'`') {
        return None;
    }
    if bytes[start..].starts_with(b"```") {
        let after_open = start + 3;
        return Some(
            text[after_open..]
                .find("```")
                .map_or(bytes.len(), |rel| after_open + rel + 3),
        );
    }
    let mut i = start + 1;
    while i < bytes.len() && bytes[i] != b'`' && bytes[i] != b'\n' {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'`' {
        i += 1;
    }
    Some(i)
}

fn scan_mentions(text: &str) -> Vec<RawMention<'_>> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut utf16 = 0usize;

    while i < len {
        if let Some(next) = skip_code_span(text, i) {
            utf16 += utf16_len(&text[i..next]);
            i = next;
            continue;
        }
        if bytes[i] == b'$' {
            let prev_blocked = i > 0 && is_mention_prev_blocked(bytes[i - 1]);
            if !prev_blocked && i + 1 < len && bytes[i + 1].is_ascii_alphanumeric() {
                let name_start = i + 1;
                let mut raw_end = name_start + 1;
                while raw_end < len && is_skill_name_char(bytes[raw_end]) {
                    raw_end += 1;
                }
                let name = text[name_start..raw_end].trim_end_matches(['.', ':']);
                let byte_end = name_start + name.len();
                let utf16_end = utf16 + 1 + name.len();
                out.push(RawMention {
                    name,
                    byte_start: i,
                    byte_end,
                    utf16_start: utf16,
                    utf16_end,
                });
                utf16 += raw_end - i;
                i = raw_end;
                continue;
            }
        }
        let b = bytes[i];
        utf16 += usize::from((b & 0xC0) != 0x80) + usize::from(b >= 0xF0);
        i += 1;
    }

    out
}

fn is_in_normal_context(before: &str, dollar_byte: usize) -> bool {
    let mut i = 0usize;
    while let Some(rel) = before[i..dollar_byte].find('`') {
        let tick = i + rel;
        let next = skip_code_span(before, tick).expect("slice starts with backtick");
        if next > dollar_byte {
            return false;
        }
        i = next;
    }
    true
}

#[inline]
const fn is_mention_prev_blocked(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'\\')
}

#[inline]
const fn is_skill_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-')
}

fn utf16_offset_to_byte(text: &str, target_utf16: usize) -> Option<usize> {
    if target_utf16 == 0 {
        return Some(0);
    }
    let mut utf16 = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if utf16 == target_utf16 {
            return Some(byte_idx);
        }
        if utf16 > target_utf16 {
            return None;
        }
        utf16 += ch.len_utf16();
    }
    (utf16 == target_utf16).then_some(text.len())
}
