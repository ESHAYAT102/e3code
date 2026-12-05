use crate::state::{strval, values};
use crate::{Citation, Draft, ResponseRef, Segment};
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::LazyLock;

const BOOTSTRAP: &str = "[User attached one or more files without additional text. Respond using the conversation context and the attached files.]";
const CONTEXT_PREFIX: &str = "t3-context://v1/";
const LEGACY_PREFIX: &str = "t3-citation://v1/";
static LINKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(!?)\[([^\[\]\n]{0,512})\]\((t3-(?:context|citation)://v1/[^\s)]+)\)").unwrap()
});

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn selector_whitespace(ch: char) -> bool {
    ch == '\u{feff}' || (ch != '\u{85}' && ch.is_whitespace())
}

fn selector_chars(text: &str, mut in_whitespace: bool) -> impl Iterator<Item = char> + '_ {
    text.chars().filter_map(move |ch| {
        let whitespace = selector_whitespace(ch);
        let repeated = std::mem::replace(&mut in_whitespace, whitespace) && whitespace;
        (!repeated).then_some(if whitespace { ' ' } else { ch })
    })
}

fn clip(text: &str, max: usize) -> &str {
    let mut count = 0;
    for (index, ch) in text.char_indices() {
        count += ch.len_utf16();
        if count > max {
            return &text[..index];
        }
    }
    text
}

fn context_id(kind: &str, producer: &str) -> String {
    let value = format!("{kind}_{producer}");
    let allowed = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_');
    if value.len() <= 128 && value.chars().all(allowed) {
        return value;
    }
    let mut slug = String::new();
    for ch in value.chars() {
        if allowed(ch) {
            slug.push(ch);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let hash = |units: &mut dyn Iterator<Item = u16>, seed: u32| {
        units.fold(seed, |hash, unit| {
            (hash ^ u32::from(unit)).wrapping_mul(0x01000193)
        })
    };
    let units: Vec<_> = value.encode_utf16().collect();
    let forward = hash(&mut units.iter().copied(), 0x811c9dc5);
    let reverse = hash(&mut units.iter().rev().copied(), 0x9dc5811c);
    format!(
        "{}-{forward:08x}{reverse:08x}",
        clip(slug.trim_matches('-'), 48)
    )
}

pub(crate) fn label(text: &str, fallback: &str, limit: usize) -> String {
    let clean = normalize(&text.replace(['[', ']', '\\'], " "));
    if clean.is_empty() {
        fallback.into()
    } else {
        clip(&clean, limit).to_owned()
    }
}

fn wire_citation(citation: &Citation, environment: &str) -> Result<Value, String> {
    let selected = normalize(&citation.quote);
    if selected.is_empty() || citation.thread_id.is_empty() || citation.message_id.is_empty() {
        return Err("A citation needs selected text and a source message".into());
    }
    let markdown = normalize(&citation.message_text);
    let rendered = normalize(
        &Parser::new(&citation.message_text)
            .filter_map(|event| match event {
                Event::Text(text) | Event::Code(text) => Some(text.into_string()),
                Event::SoftBreak
                | Event::HardBreak
                | Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::Heading(_)) => {
                    Some(" ".into())
                }
                _ => None,
            })
            .collect::<String>(),
    );
    // Terminal selections can span wrapped lines or omit markdown delimiters.
    let source = if markdown.contains(&selected) {
        &markdown
    } else {
        &rendered
    };
    let found = source.find(&selected);
    let (before, after) = found
        .map(|start| (&source[..start], &source[start + selected.len()..]))
        .unwrap_or(("", ""));
    let text = clip(&selected, 8000);
    let start = before.encode_utf16().count();
    let end = start + text.encode_utf16().count();
    let prefix_start = before
        .char_indices()
        .rev()
        .take_while({
            let mut count = 0;
            move |(_, ch)| {
                count += ch.len_utf16();
                count <= 32
            }
        })
        .last()
        .map_or(before.len(), |(index, _)| index);
    let mut result = json!({"version":1, "environmentId":environment, "threadId":citation.thread_id,
        "messageId":citation.message_id, "text":text, "start":start, "end":end,
        "prefix":&before[prefix_start..], "suffix": if text == selected { clip(after, 32) } else { "" }});
    if let Some(comment) = citation
        .comment
        .as_deref()
        .map(str::trim)
        .filter(|comment| !comment.is_empty())
    {
        result["comment"] = json!(clip(comment, 8000));
    }
    Ok(result)
}

pub(crate) struct Message {
    pub text: String,
    pub attachments: Vec<Value>,
    pub context: Option<Value>,
}

pub(crate) type ResponseSubagents = HashMap<String, Vec<Value>>;

#[derive(Default)]
struct InlineAttachments {
    replacements: Vec<(Range<usize>, String)>,
}

impl InlineAttachments {
    fn place(&mut self, prompt: &str, name: &str, reference: &str) -> bool {
        let token = format!("[{name}]");
        // Search the original prompt. Generated labels and appended references cannot
        // become placeholders for a later attachment, even when filenames are shared.
        let Some((start, _)) = prompt.match_indices(&token).find(|(start, _)| {
            let end = *start + token.len();
            !prompt[end..].starts_with("(t3-context:")
                && self
                    .replacements
                    .iter()
                    .all(|(range, _)| *start >= range.end || end <= range.start)
        }) else {
            return false;
        };
        self.replacements
            .push((start..start + token.len(), reference.to_owned()));
        true
    }

    fn apply(mut self, text: &mut String, offset: usize) {
        self.replacements
            .sort_unstable_by_key(|(range, _)| range.start);
        for (range, reference) in self.replacements.into_iter().rev() {
            text.replace_range(offset + range.start..offset + range.end, &reference);
        }
    }
}

fn attachment_reference(kind: &str, label: &str, id: &str) -> String {
    let image = if kind == "image" { "!" } else { "" };
    format!("{image}[{label}]({CONTEXT_PREFIX}{kind}/{id})")
}

fn attachment_record(
    attachment: &Value,
    kind: &str,
    attachment_id: &str,
    id: &str,
    label: &str,
) -> Result<Value, String> {
    let mut record = attachment.clone();
    let fields = record
        .as_object_mut()
        .ok_or("Invalid attachment reference")?;
    fields.remove("type");
    fields.remove("id");
    record["version"] = json!(1);
    record["kind"] = json!(kind);
    record["contextId"] = json!(id);
    record["label"] = json!(label);
    record["attachmentId"] = json!(attachment_id);
    Ok(record)
}

fn response_opening(response: &ResponseRef, environment: &str) -> Result<Value, String> {
    // Follow the web client's raw Markdown fallback for a response without a DOM text source.
    let markdown = &response.message_text;
    let trimmed_start = markdown.trim_start_matches(selector_whitespace);
    let opening = clip(trimmed_start.trim_end_matches(selector_whitespace), 300);
    if opening.is_empty() || response.thread_id.is_empty() || response.message_id.is_empty() {
        return Err("A reply needs text and a source message".into());
    }
    // The selector preserves whitespace in the quote and collapses it for the offsets.
    let prefix = if markdown.len() > trimmed_start.len() {
        " "
    } else {
        ""
    };
    let end = prefix.len()
        + selector_chars(opening, false)
            .map(char::len_utf16)
            .sum::<usize>();
    let suffix: String = selector_chars(
        &trimmed_start[opening.len()..],
        opening.ends_with(selector_whitespace),
    )
    .take(32)
    .collect();
    Ok(
        json!({"version":1, "environmentId":environment, "threadId":response.thread_id,
        "messageId":response.message_id, "text":opening, "start":prefix.len(), "end":end,
        "prefix":prefix, "suffix":clip(&suffix, 32)}),
    )
}

pub(crate) fn compose(
    draft: Draft,
    environment: &str,
    subagents: &ResponseSubagents,
) -> Result<Message, String> {
    let prompt = draft.text.trim();
    let mut records = Vec::new();
    let mut ids = HashSet::new();
    let mut replies = Vec::new();
    let existing: HashSet<_> = if draft.responses.is_empty() || !prompt.contains("](t3-context:") {
        HashSet::new()
    } else {
        context_links(prompt)
            .map(|link| link.get(3).unwrap().as_str())
            .collect()
    };
    for response in &draft.responses {
        let id = context_id("response", &response.message_id);
        if !ids.insert(id.clone()) {
            continue;
        }
        let citation = response_opening(response, environment)?;
        let label = label(clip(strval(&citation["text"]), 64), "response", 64);
        let href = format!("{CONTEXT_PREFIX}response/{id}");
        if !existing.contains(href.as_str()) {
            replies.push(format!("[{label}]({href})"));
        }
        let mut record = json!({"version":1, "kind":"response", "contextId":id,
            "label":label, "citation":citation, "itemId":response.item_id});
        if let Some(children) = subagents.get(&response.message_id) {
            record["subagents"] = json!(children);
        }
        records.push(record);
    }
    let mut text = replies.join(" ");
    if !prompt.is_empty() && !text.is_empty() {
        text.push(' ');
    }
    let prompt_offset = text.len();
    text.push_str(prompt);
    for citation in &draft.citations {
        let wire = wire_citation(citation, environment)?;
        let id = context_id("response", &citation.message_id);
        let label = label(
            clip(wire["text"].as_str().unwrap_or_default(), 64),
            "response",
            64,
        );
        let reference = if ids.insert(id.clone()) {
            records.push(json!({"version":1, "kind":"response", "contextId":id,
                "label":label, "citation":wire, "itemId":citation.item_id}));
            format!("[{label}]({CONTEXT_PREFIX}response/{id})")
        } else {
            legacy_reference(&wire)
        };
        append(&mut text, &reference);
    }
    let mut inline = InlineAttachments::default();
    let mut attachments = Vec::with_capacity(draft.attachments.len());
    for uploaded in draft.attachments {
        let attachment = uploaded.wire;
        let kind = attachment["type"].as_str().unwrap_or("file");
        let attachment_id = attachment["id"]
            .as_str()
            .ok_or("Invalid attachment reference")?;
        let id = context_id(kind, attachment_id);
        let name = attachment["name"].as_str().unwrap_or("Attachment");
        let label = label(name, kind, 120);
        if ids.insert(id.clone()) {
            records.push(attachment_record(
                &attachment,
                kind,
                attachment_id,
                &id,
                &label,
            )?);
        }
        let reference = attachment_reference(kind, &label, &id);
        if !inline.place(prompt, &uploaded.name, &reference) {
            append(&mut text, &reference);
        }
        attachments.push(attachment);
    }
    inline.apply(&mut text, prompt_offset);
    if text.is_empty() {
        return Err("Write a message or attach a file before sending".into());
    }
    if records.len() > 200 {
        return Err("A message can contain at most 200 context records".into());
    }
    let context = (!records.is_empty()).then(|| json!({"version":1, "records":records}));
    Ok(Message {
        text,
        attachments,
        context,
    })
}

/// Queued edits keep the existing uploads. Resolve placeholders against those uploads
/// and preserve their context IDs, including IDs assigned by another client.
pub(crate) fn queued_edit(mut text: String, message: &Value) -> Result<Value, String> {
    let mut inline = InlineAttachments::default();
    let mut added = Vec::new();
    let mut trailing = Vec::new();
    for attachment in values(&message["attachments"]) {
        let Some(name) = attachment["name"].as_str() else {
            continue;
        };
        let Some(attachment_id) = attachment["id"].as_str() else {
            continue;
        };
        let kind = attachment["type"].as_str().unwrap_or("file");
        let existing = values(&message["context"]["records"])
            .find(|record| record["kind"] == kind && record["attachmentId"] == attachment_id);
        let id = existing
            .and_then(|record| record["contextId"].as_str())
            .map_or_else(|| context_id(kind, attachment_id), str::to_owned);
        let label = label(
            existing
                .and_then(|record| record["label"].as_str())
                .unwrap_or(name),
            kind,
            120,
        );
        let reference = attachment_reference(kind, &label, &id);
        if !inline.place(&text, name, &reference)
            && !text.contains(&format!("]({CONTEXT_PREFIX}{kind}/{id})"))
        {
            trailing.push(reference);
        }
        if existing.is_none() {
            added.push(attachment_record(
                attachment,
                kind,
                attachment_id,
                &id,
                &label,
            )?);
        }
    }
    inline.apply(&mut text, 0);
    for reference in trailing {
        append(&mut text, &reference);
    }
    let mut payload = json!({"text":text});
    if !added.is_empty() {
        let mut context = message["context"].clone();
        let records: Vec<_> = values(&context["records"]).cloned().chain(added).collect();
        if records.len() > 200 {
            return Err("A message can contain at most 200 context records".into());
        }
        context["version"] = json!(1);
        context["records"] = json!(records);
        payload["context"] = context;
    }
    Ok(payload)
}

fn append(text: &mut String, part: &str) {
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str(part);
}

fn legacy_reference(citation: &Value) -> String {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
    const ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    let path = ["environmentId", "threadId", "messageId"]
        .map(|key| {
            utf8_percent_encode(citation[key].as_str().unwrap_or_default(), ESCAPE).to_string()
        })
        .join("/");
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for key in ["text", "start", "end", "prefix", "suffix", "comment"] {
        if let Some(value) = citation.get(key) {
            let formatted;
            let text = if let Some(text) = value.as_str() {
                text
            } else {
                formatted = value.to_string();
                &formatted
            };
            query.append_pair(key, text);
        }
    }
    format!(
        "[Assistant quote]({LEGACY_PREFIX}{path}?{})",
        query.finish()
    )
}

fn context_links(text: &str) -> impl Iterator<Item = regex::Captures<'_>> {
    let mut ranges = Vec::new();
    let mut fence = None;
    for (event, range) in Parser::new(text).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))) => fence = Some(range.start),
            Event::End(TagEnd::CodeBlock) => {
                if let Some(start) = fence.take() {
                    let block = &text[start..range.end];
                    let opener = block.trim_start().chars().next().unwrap_or_default();
                    if let Some((_, last)) = block.trim_end().rsplit_once('\n')
                        && last.trim().starts_with(&opener.to_string().repeat(3))
                    {
                        ranges.push(start..range.end);
                    }
                }
            }
            _ => {}
        }
    }
    let mut next = ranges.into_iter().peekable();
    LINKS.captures_iter(text).filter(move |link| {
        let whole = link.get(0).unwrap();
        while next.peek().is_some_and(|range| range.end <= whole.start()) {
            next.next();
        }
        !next.peek().is_some_and(|range| whole.end() > range.start)
    })
}

pub(crate) fn segments(text: &str, context: &Value) -> Vec<Segment> {
    let prompt = text.strip_prefix("Ultrathink:").unwrap_or(text);
    if prompt.trim() == BOOTSTRAP {
        return Vec::new();
    }
    if !text.contains("](t3-") {
        return vec![Segment::Text(text.to_owned())];
    }
    let records = context["records"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut segments = Vec::new();
    let mut offset = 0;
    for link in context_links(text) {
        let whole = link.get(0).unwrap();
        let href = &link[3];
        let segment = if let Some(path) = href.strip_prefix(CONTEXT_PREFIX) {
            let Some((kind, id)) = path.split_once('/') else {
                continue;
            };
            let valid = !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            if !valid
                || !kind
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                continue;
            }
            let record = records
                .iter()
                .find(|record| record["contextId"] == id && record["kind"] == kind);
            if let Some(citation) = record
                .filter(|_| kind == "response")
                .and_then(|record| record.get("citation"))
                && let Some(quote) = citation["text"].as_str()
            {
                Segment::Citation {
                    quote: quote.into(),
                    comment: citation["comment"].as_str().map(str::to_owned),
                }
            } else {
                Segment::Chip(
                    record
                        .and_then(|record| record["label"].as_str())
                        .unwrap_or(&link[2])
                        .to_owned(),
                )
            }
        } else {
            if &link[2] != "Assistant quote" {
                continue;
            }
            let Ok(url) = url::Url::parse(href) else {
                continue;
            };
            let mut fields = url.query_pairs();
            let Some((_, quote)) = fields.find(|(key, _)| key == "text") else {
                continue;
            };
            let comment = url
                .query_pairs()
                .find_map(|(key, value)| (key == "comment").then(|| value.into_owned()));
            Segment::Citation {
                quote: quote.into_owned(),
                comment,
            }
        };
        if offset < whole.start() {
            segments.push(Segment::Text(text[offset..whole.start()].to_owned()));
        }
        segments.push(segment);
        offset = whole.end();
    }
    if offset < text.len() {
        segments.push(Segment::Text(text[offset..].to_owned()));
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Attachment;

    #[test]
    fn attachments_replace_the_first_matching_placeholder_and_append_unplaced_files() {
        let image = json!({"type":"image","id":"inline","name":"preview.png"});
        let fallback = json!({"type":"file","id":"extra","name":"notes.txt"});
        let message = compose(
            Draft {
                text: "Compare [paste.png] with [paste.png].".into(),
                attachments: vec![
                    Attachment {
                        name: "notes.txt".into(),
                        wire: fallback.clone(),
                    },
                    Attachment {
                        name: "paste.png".into(),
                        wire: image.clone(),
                    },
                ],
                ..Draft::default()
            },
            "host",
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(
            message.text,
            "Compare ![preview.png](t3-context://v1/image/image_inline) with [paste.png].\n\n[notes.txt](t3-context://v1/file/file_extra)"
        );
        assert_eq!(message.attachments, vec![fallback, image]);
        assert_eq!(
            message.context.unwrap()["records"][1],
            json!({"version":1,"kind":"image","contextId":"image_inline",
                "attachmentId":"inline","name":"preview.png","label":"preview.png"})
        );
    }

    #[test]
    fn queued_edit_keeps_existing_attachment_context_and_adds_missing_records() {
        let mut message = json!({
            "attachments":[
                {"type":"image","id":"inline","name":"paste.png"},
                {"type":"file","id":"extra","name":"notes.txt"}
            ],
            "context":{"version":1,"records":[
                {"kind":"image","attachmentId":"inline","label":"paste.png","contextId":"app_id"}
            ]}
        });
        let payload = queued_edit("Compare [paste.png] with the file.".into(), &message).unwrap();
        assert_eq!(
            payload["text"],
            "Compare ![paste.png](t3-context://v1/image/app_id) with the file.\n\n[notes.txt](t3-context://v1/file/file_extra)"
        );
        assert_eq!(
            payload["context"]["records"][0],
            message["context"]["records"][0]
        );
        assert_eq!(payload["context"]["records"][1]["attachmentId"], "extra");
        assert!(payload.get("attachments").is_none());
        message["context"] = payload["context"].clone();
        let text = payload["text"].as_str().unwrap();
        assert_eq!(
            queued_edit(text.into(), &message).unwrap(),
            json!({"text":text})
        );
    }

    #[test]
    fn round_trip_web_context_and_utf16_offsets() {
        let message = compose(
            Draft {
                text: "Reply".into(),
                citations: vec![Citation {
                    thread_id: "thread".into(),
                    message_id: "message".into(),
                    item_id: "item".into(),
                    message_text: "🙂  hello world past".into(),
                    quote: "hello\nworld".into(),
                    comment: Some(" why? ".into()),
                }],
                ..Draft::default()
            },
            "host",
            &HashMap::new(),
        )
        .unwrap();
        let context = message.context.unwrap();
        assert_eq!(context["records"][0]["citation"]["start"], 3);
        assert_eq!(context["records"][0]["citation"]["end"], 14);
        assert!(
            message
                .text
                .contains("t3-context://v1/response/response_message")
        );
        assert!(matches!(&segments(&message.text, &context)[1],
            Segment::Citation { quote, comment: Some(comment) } if quote == "hello world" && comment == "why?"));
    }

    #[test]
    fn reply_opening_preserves_text_and_uses_normalized_utf16_offsets() {
        let response = ResponseRef {
            thread_id: "source-thread".into(),
            message_id: "source-message".into(),
            item_id: "source-item".into(),
            message_text: format!("  {}\n🙂tail  ", "a".repeat(299)),
        };
        let child = json!({"threadId":"child","title":"Test agent"});
        let children = HashMap::from([(response.message_id.clone(), vec![child.clone()])]);
        let draft = Draft {
            text: "  Follow up  ".into(),
            responses: vec![response.clone(), response.clone()],
            ..Draft::default()
        };
        let message = compose(draft, "host", &children).unwrap();
        let context = message.context.unwrap();
        assert_eq!(context["records"].as_array().unwrap().len(), 1);
        let record = &context["records"][0];
        assert_eq!(record["contextId"], "response_source-message");
        assert_eq!(record["itemId"], "source-item");
        assert_eq!(record["subagents"][0], child);
        assert_eq!(record["citation"]["threadId"], "source-thread");
        assert_eq!(record["citation"]["start"], 1);
        assert_eq!(record["citation"]["end"], 301);
        assert_eq!(record["citation"]["prefix"], " ");
        assert_eq!(record["citation"]["suffix"], "🙂tail ");
        assert_eq!(record["citation"]["text"], format!("{}\n", "a".repeat(299)));
        assert!(matches!(
            segments(&message.text, &context).as_slice(),
            [Segment::Citation { comment: None, .. }, Segment::Text(text)] if text == " Follow up"
        ));
        let existing = compose(
            Draft {
                text: message.text.clone(),
                responses: vec![response],
                ..Draft::default()
            },
            "host",
            &children,
        )
        .unwrap();
        assert_eq!(existing.text, message.text);
    }

    #[test]
    fn response_only_draft_round_trips_through_stash_serialization() {
        let old: Draft = serde_json::from_value(json!({
            "text":"older stash entry", "attachments":[], "citations":[]
        }))
        .unwrap();
        assert!(old.responses.is_empty());
        let draft = Draft {
            responses: vec![ResponseRef {
                thread_id: "thread".into(),
                message_id: "message".into(),
                item_id: "item".into(),
                message_text: "Response opening".into(),
            }],
            ..Draft::default()
        };
        let saved = serde_json::to_vec(&draft).unwrap();
        let restored = serde_json::from_slice(&saved).unwrap();
        let message = compose(restored, "host", &HashMap::new()).unwrap();
        assert_eq!(
            message.text,
            "[Response opening](t3-context://v1/response/response_message)"
        );
    }

    #[test]
    fn skips_fenced_examples_and_reads_legacy() {
        let text = "~~~\n[label](t3-context://v1/file/file_x)\n~~~\n[Assistant quote](t3-citation://v1/a/b/c?text=hi&start=0&end=2&prefix=&suffix=)";
        assert!(
            matches!(&segments(text, &Value::Null)[1], Segment::Citation { quote, .. } if quote == "hi")
        );
    }
}
