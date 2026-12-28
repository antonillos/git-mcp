use super::{NAME, Registration, Result, SYMLINK, check_parents, symlink};
use serde_json::{Value, value::RawValue};
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

const DUPLICATE: &str = "Duplicate git-mcp registrations. Keep the entry in one OpenCode file.";

pub(super) fn select(directory: &Path) -> Result<PathBuf> {
    check_parents(directory)?;
    let json = directory.join("opencode.json");
    let jsonc = directory.join("opencode.jsonc");
    match (json.exists(), jsonc.exists()) {
        (true, true) => select_owner(json, jsonc),
        (false, true) => Ok(jsonc),
        _ => Ok(json),
    }
}

fn select_owner(json: PathBuf, jsonc: PathBuf) -> Result<PathBuf> {
    match (owns(&json)?, owns(&jsonc)?) {
        (true, true) => Err(DUPLICATE.into()),
        (false, true) => Ok(jsonc),
        _ => Ok(json),
    }
}

fn owns(path: &Path) -> Result<bool> {
    if symlink(path) {
        return Err(SYMLINK.into());
    }
    let text = std::fs::read_to_string(path)?;
    if text.trim().is_empty() {
        return Ok(false);
    }
    let (_, data) = parse(&text)
        .map_err(|error| format!("Invalid OpenCode configuration {}: {error}", path.display()))?;
    Ok(location(&data)?.is_some())
}

fn quoted_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 1;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b'"' => return index + 1,
            b'\\' => index += 2,
            _ => index += 1,
        }
    }
    bytes.len()
}

fn comment_end(bytes: &[u8], start: usize) -> Option<usize> {
    match bytes.get(start + 1)? {
        b'/' => Some(
            bytes[start..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(bytes.len(), |offset| start + offset),
        ),
        b'*' => bytes[start + 2..]
            .windows(2)
            .position(|pair| pair == b"*/")
            .map(|offset| start + offset + 4),
        _ => None,
    }
}

fn mask_comments(bytes: &mut [u8]) {
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => index = quoted_end(bytes, index),
            b'/' => index = mask_comment(bytes, index),
            _ => index += 1,
        }
    }
}

fn mask_comment(bytes: &mut [u8], start: usize) -> usize {
    let Some(end) = comment_end(bytes, start) else {
        return start + 1;
    };
    for byte in &mut bytes[start..end] {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
    end
}

fn mask_commas(bytes: &mut [u8]) {
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                index = quoted_end(bytes, index);
                continue;
            }
            b',' if trailing(&bytes[index + 1..]) => bytes[index] = b' ',
            _ => (),
        }
        index += 1;
    }
}

fn trailing(bytes: &[u8]) -> bool {
    matches!(
        bytes.iter().find(|b| !b.is_ascii_whitespace()),
        Some(b'}' | b']')
    )
}

fn parse(text: &str) -> Result<(String, Value)> {
    let mut bytes = text.as_bytes().to_vec();
    mask_comments(&mut bytes);
    mask_commas(&mut bytes);
    let clean = String::from_utf8(bytes)?;
    let data = serde_json::from_str(&clean).map_err(json_location)?;
    validate_unique(clean.trim()).map_err(sanitize)?;
    Ok((clean, data))
}

fn json_location(error: serde_json::Error) -> String {
    format!("line {}, column {}", error.line(), error.column())
}

fn sanitize(error: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
    match error.downcast::<serde_json::Error>() {
        Ok(error) => json_location(*error).into(),
        Err(error) => error,
    }
}

fn raw_span(clean: &str, offset: usize) -> Result<Range<usize>> {
    let rest = clean[offset..].trim_start();
    let start = clean.len() - rest.len();
    let raw = serde_json::Deserializer::from_str(rest)
        .into_iter::<&RawValue>()
        .next()
        .ok_or("Expected a JSON object")??;
    Ok(start..start + raw.get().len())
}

fn validate_unique(clean: &str) -> Result<()> {
    match clean.as_bytes().first() {
        Some(b'{') => validate_object(clean),
        Some(b'[') => validate_array(clean),
        _ => Ok(()),
    }
}

fn validate_object(clean: &str) -> Result<()> {
    let mut seen = HashSet::new();
    let mut offset = 1;
    while let Some((name, span)) = member(clean, offset)? {
        if !seen.insert(name) {
            return Err("Duplicate JSON key".into());
        }
        validate_unique(&clean[span.clone()])?;
        offset = next_member(clean, span.end);
    }
    Ok(())
}

fn validate_array(mut clean: &str) -> Result<()> {
    clean = clean[1..].trim_start();
    while !clean.starts_with(']') {
        let span = raw_span(clean, 0)?;
        validate_unique(&clean[span.clone()])?;
        clean = &clean[next_member(clean, span.end)..];
    }
    Ok(())
}

fn next_member(clean: &str, end: usize) -> usize {
    let rest = clean[end..].trim_start();
    clean.len() - rest.strip_prefix(',').unwrap_or(rest).len()
}

fn member(clean: &str, offset: usize) -> Result<Option<(String, Range<usize>)>> {
    let rest = clean[offset..].trim_start();
    if rest.starts_with('}') {
        return Ok(None);
    }
    let start = clean.len() - rest.len();
    let end = quoted_end(clean.as_bytes(), start);
    let name = serde_json::from_str(&clean[start..end])?;
    let colon = clean.len() - clean[end..].trim_start().len();
    Ok(Some((name, raw_span(clean, colon + 1)?)))
}

fn find_member(clean: &str, object: usize, key: &str) -> Result<Option<Range<usize>>> {
    let mut offset = object + 1;
    while let Some((name, span)) = member(clean, offset)? {
        if name == key {
            return Ok(Some(span));
        }
        offset = next_member(clean, span.end);
    }
    Ok(None)
}

#[derive(Clone, Copy)]
enum Layout {
    Flat,
    Nested,
}

fn location(data: &Value) -> Result<Option<Layout>> {
    match (data["mcp"].get(NAME), data["mcp"]["servers"].get(NAME)) {
        (Some(_), Some(_)) => Err(DUPLICATE.into()),
        (Some(_), None) => Ok(Some(Layout::Flat)),
        (None, Some(_)) => Ok(Some(Layout::Nested)),
        (None, None) => Ok(None),
    }
}

fn default_layout(data: &Value) -> Layout {
    if data["mcp"].as_object().is_some_and(|mcp| {
        !mcp.contains_key("servers") && mcp.values().any(|value| value.get("type").is_some())
    }) {
        Layout::Flat
    } else {
        Layout::Nested
    }
}

fn keys(data: &Value) -> Result<&'static [&'static str]> {
    Ok(
        match location(data)?.unwrap_or_else(|| default_layout(data)) {
            Layout::Flat => &["mcp", NAME, "command"],
            Layout::Nested => &["mcp", "servers", NAME, "command"],
        },
    )
}

pub(super) fn merge(text: &str, input: &Registration) -> Result<String> {
    let text = if text.trim().is_empty() { "{}" } else { text };
    let (clean, data) = parse(text)?;
    let start = clean.len() - clean.trim_start().len();
    walk(text, &clean, &data, start, keys(&data)?, input).map_err(sanitize)
}

fn walk(
    text: &str,
    clean: &str,
    data: &Value,
    start: usize,
    keys: &[&str],
    input: &Registration,
) -> Result<String> {
    let object = data.as_object().ok_or("Expected a JSON object")?;
    let key = keys[0];
    let Some(span) = find_member(clean, start, key)? else {
        return insert(text, start + 1, keys, !object.is_empty(), input);
    };
    if key == "command" {
        return replace(text, span, data, input);
    }
    walk(text, clean, &data[key], span.start, &keys[1..], input)
}

fn replace(text: &str, span: Range<usize>, data: &Value, input: &Registration) -> Result<String> {
    if data["type"] != "local" {
        return Err("Expected local OpenCode registration".into());
    }
    let args = data["command"]
        .as_array()
        .ok_or("Expected a command array")?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("Expected command[{index}] to be a string"))
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let (binary, args) = args.split_first().ok_or("Missing command[0] executable")?;
    Ok(splice(text, span, &array(&input.command(binary, args)?)?))
}

fn insert(
    text: &str,
    start: usize,
    keys: &[&str],
    comma: bool,
    input: &Registration,
) -> Result<String> {
    if keys[0] == "command" {
        return Err("Missing OpenCode command".into());
    }
    let command = array(&input.command(&input.binary, &[])?)?;
    let entry = format!(r#"{{"type": "local", "command": {command}}}"#);
    let value = keys[1..keys.len() - 1]
        .iter()
        .rev()
        .fold(entry, |value, key| format!(r#"{{"{key}": {value}}}"#));
    let suffix = if comma { "," } else { "" };
    Ok(splice(
        text,
        start..start,
        &format!(r#""{}": {value}{suffix}"#, keys[0]),
    ))
}

fn array(values: &[String]) -> Result<String> {
    let items = values
        .iter()
        .map(serde_json::to_string)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(format!("[{}]", items.join(", ")))
}

fn splice(text: &str, span: Range<usize>, replacement: &str) -> String {
    format!("{}{replacement}{}", &text[..span.start], &text[span.end..])
}
