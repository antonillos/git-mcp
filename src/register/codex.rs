use super::{NAME, Registration, Result, UNEXPECTED};
use serde_json::{Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, value};

const HEADER: &str = "[mcp_servers.git-mcp]";

pub(super) fn merge(text: &str, input: &Registration) -> Result<String> {
    let mut expected: Value =
        toml_edit::de::from_str(text).map_err(|error| syntax_location(text, error.span()))?;
    let command = command(&expected, input)?;
    let entry = &expected["mcp_servers"][NAME];
    let generated = if entry.as_object().is_none_or(|object| object.is_empty()) {
        append(text, &command)
    } else {
        edit(text, &command)?
    };
    expected["mcp_servers"][NAME]["command"] = json!(command[0]);
    expected["mcp_servers"][NAME]["args"] = json!(command[1..]);
    check_generated(&generated, &expected)?;
    Ok(generated)
}

fn syntax_location(text: &str, span: Option<std::ops::Range<usize>>) -> String {
    let offset = span.map_or(0, |range| range.start).min(text.len());
    let prefix = &text.as_bytes()[..offset];
    let line = prefix.iter().filter(|byte| **byte == b'\n').count() + 1;
    let column = prefix
        .rsplit(|byte| *byte == b'\n')
        .next()
        .map_or(1, |line| line.len() + 1);
    format!("line {line}, column {column}")
}

fn check_generated(text: &str, expected: &Value) -> Result<()> {
    let error = "Invalid generated Codex registration";
    let actual: Value = toml_edit::de::from_str(text).map_err(|_| error)?;
    if &actual != expected {
        return Err(error.into());
    }
    Ok(())
}

fn command(data: &Value, input: &Registration) -> Result<Vec<String>> {
    require_table(data.get("mcp_servers"))?;
    let entry = &data["mcp_servers"][NAME];
    require_table(data["mcp_servers"].get(NAME))?;
    let binary = entry
        .get("command")
        .map_or(Ok(input.binary.as_str()), |value| {
            value.as_str().ok_or(UNEXPECTED)
        })?;
    let args = entry.get("args").map_or_else(
        || Ok(Vec::new()),
        |value| serde_json::from_value(value.clone()).map_err(|_| UNEXPECTED),
    )?;
    input.command(binary, &args)
}

fn require_table(item: Option<&Value>) -> Result<()> {
    if item.is_some_and(|value| !value.is_object()) {
        return Err("Unsupported Codex table layout".into());
    }
    Ok(())
}

fn append(text: &str, command: &[String]) -> String {
    let mut table = Table::new();
    update(&mut table, command);
    format!("{text}\n{HEADER}\n{table}")
}

fn edit(text: &str, command: &[String]) -> Result<String> {
    if !text
        .lines()
        .any(|line| line.trim_end_matches([' ', '\t']) == HEADER)
    {
        return Err("Unsupported Codex table layout".into());
    }
    let mut document = text
        .parse::<DocumentMut>()
        .map_err(|error| syntax_location(text, error.span()))?;
    let table = document["mcp_servers"][NAME]
        .as_table_mut()
        .ok_or("Unsupported Codex table layout")?;
    update(table, command);
    Ok(document.to_string())
}

fn update(table: &mut Table, command: &[String]) {
    replace(table, "command", value(command[0].as_str()));
    let args: Array = command[1..].iter().map(String::as_str).collect();
    replace(table, "args", value(args));
}

fn replace(table: &mut Table, key: &str, mut item: Item) {
    if let Some(old) = table.get(key).and_then(Item::as_value) {
        *item
            .as_value_mut()
            .expect("replacement is a value")
            .decor_mut() = old.decor().clone();
    }
    table[key] = item;
}
