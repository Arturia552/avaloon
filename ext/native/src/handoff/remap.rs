use crate::repo;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::HashMap;

pub(super) fn remap_watermark(old_watermark: i64, id_map: &HashMap<i64, i64>) -> i64 {
    if old_watermark <= 0 {
        return 0;
    }
    if let Some(&exact) = id_map.get(&old_watermark) {
        return exact;
    }
    id_map
        .iter()
        .filter(|&(&old_id, _)| old_id <= old_watermark)
        .max_by_key(|&(&old_id, _)| old_id)
        .map_or(0, |(_, &new_id)| new_id)
}

fn parse_prefixed_id<'a>(raw: &'a str, prefixes: &[&'a str]) -> Option<(&'a str, i64, &'a str)> {
    for &prefix in prefixes {
        if let Some(rest) = raw.strip_prefix(prefix) {
            let digits_end = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits_end == 0 {
                continue;
            }
            let suffix = &rest[digits_end..];
            if !suffix.is_empty() && !suffix.starts_with([':', '/', '#']) {
                continue;
            }
            if let Ok(parsed) = rest[..digits_end].parse::<i64>() {
                return Some((prefix, parsed, suffix));
            }
        }
    }
    None
}

pub(super) fn parse_board_post_ref_id(raw: Option<&str>) -> Option<i64> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((_, post_id, _)) = parse_prefixed_id(
        trimmed,
        &["post:", "board_post:", "board:", "post#", "board#"],
    ) {
        return Some(post_id);
    }
    trimmed.parse::<i64>().ok()
}

pub(super) fn remap_observation_source_ref(
    source_type: repo::capsule::ObservationSourceType,
    raw: Option<&str>,
    message_ids: &HashMap<i64, i64>,
    board_post_ids: &HashMap<i64, i64>,
    timeline_ids: &HashMap<i64, i64>,
) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((prefix, old_id, suffix)) = parse_prefixed_id(
        trimmed,
        &["post:", "board_post:", "board:", "post#", "board#"],
    ) {
        return board_post_ids
            .get(&old_id)
            .map(|new_id| format!("{prefix}{new_id}{suffix}"));
    }
    if let Some((prefix, old_id, suffix)) =
        parse_prefixed_id(trimmed, &["message:", "msg:", "message#", "msg#"])
    {
        return message_ids
            .get(&old_id)
            .map(|new_id| format!("{prefix}{new_id}{suffix}"));
    }
    if let Some((prefix, old_id, suffix)) =
        parse_prefixed_id(trimmed, &["timeline:", "tl:", "timeline#", "tl#"])
    {
        return timeline_ids
            .get(&old_id)
            .map(|new_id| format!("{prefix}{new_id}{suffix}"));
    }
    if let Ok(old_id) = trimmed.parse::<i64>() {
        return match source_type {
            repo::capsule::ObservationSourceType::BoardPost => {
                board_post_ids.get(&old_id).map(i64::to_string)
            }
            repo::capsule::ObservationSourceType::Message => {
                message_ids.get(&old_id).map(i64::to_string)
            }
            repo::capsule::ObservationSourceType::Verification => {
                timeline_ids.get(&old_id).map(i64::to_string)
            }
            repo::capsule::ObservationSourceType::Task
            | repo::capsule::ObservationSourceType::Capsule
            | repo::capsule::ObservationSourceType::Manual => Some(trimmed.to_owned()),
        };
    }
    Some(trimmed.to_owned())
}

pub(super) fn remap_inline_refs(
    text: &str,
    message_ids: &HashMap<i64, i64>,
    board_post_ids: &HashMap<i64, i64>,
    timeline_ids: &HashMap<i64, i64>,
) -> String {
    if !text.contains('[')
        || (message_ids.is_empty() && board_post_ids.is_empty() && timeline_ids.is_empty())
    {
        return text.to_owned();
    }
    let tags: [(&str, &HashMap<i64, i64>); 3] = [
        ("[board#", board_post_ids),
        ("[msg#", message_ids),
        ("[tl#", timeline_ids),
    ];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open_idx) = rest.find('[') {
        out.push_str(&rest[..open_idx]);
        let candidate = &rest[open_idx..];
        let mut matched = false;
        for (tag, id_map) in tags {
            if let Some(after_tag) = candidate.strip_prefix(tag) {
                let digits_len = after_tag.bytes().take_while(u8::is_ascii_digit).count();
                if digits_len > 0 {
                    let after_digits = &after_tag[digits_len..];
                    if (after_digits.is_empty() || after_digits.starts_with([' ', ']']))
                        && let Ok(old_id) = after_tag[..digits_len].parse::<i64>()
                        && let Some(&new_id) = id_map.get(&old_id)
                    {
                        out.push_str(tag);
                        out.push_str(&new_id.to_string());
                        rest = after_digits;
                        matched = true;
                        break;
                    }
                }
            }
        }
        if !matched {
            out.push('[');
            rest = &candidate[1..];
        }
    }
    out.push_str(rest);
    out
}

pub(super) fn remap_capsule_inline_refs(
    capsule: &mut repo::capsule::SessionCapsule,
    message_ids: &HashMap<i64, i64>,
    board_post_ids: &HashMap<i64, i64>,
    timeline_ids: &HashMap<i64, i64>,
) {
    capsule.goal = remap_inline_refs(&capsule.goal, message_ids, board_post_ids, timeline_ids);
    for bucket in [
        &mut capsule.decisions,
        &mut capsule.constraints,
        &mut capsule.verified_facts,
        &mut capsule.acceptance_criteria,
        &mut capsule.progress,
        &mut capsule.pitfalls,
        &mut capsule.open_items,
    ] {
        for item in bucket.iter_mut() {
            *item = remap_inline_refs(item, message_ids, board_post_ids, timeline_ids);
        }
    }
}

pub(super) fn remap_sources(record: &mut Value, ids: &HashMap<i64, i64>) -> Result<()> {
    if let Some(sources) = record
        .get_mut("sourceMessages")
        .and_then(Value::as_array_mut)
    {
        for source in sources {
            *source = json!(
                source
                    .as_i64()
                    .and_then(|id| ids.get(&id))
                    .context("缺少澄清来源消息")?
            );
        }
    }
    Ok(())
}
