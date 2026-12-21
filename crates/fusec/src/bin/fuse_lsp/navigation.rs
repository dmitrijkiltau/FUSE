use std::collections::{BTreeMap, HashSet};

use fuse_rt::json::JsonValue;

use super::super::{
    LspState, SymbolKind, WorkspaceDef, WorkspaceIndex, build_workspace_index_cached,
    extract_include_declaration, extract_position, is_callable_def_kind, is_virtual_uri,
    line_col_to_offset, line_offsets, location_json, materialize_std_module, range_json,
    span_range_json,
};
use super::tokens::load_text_for_uri;

pub(crate) fn handle_definition(
    state: &mut LspState,
    obj: &BTreeMap<String, JsonValue>,
) -> JsonValue {
    let Some((uri, line, character)) = extract_position(obj) else {
        return JsonValue::Null;
    };
    let index = match build_workspace_index_cached(state, &uri) {
        Some(index) => index,
        None => return JsonValue::Null,
    };
    let module_target = index
        .module_ref_target_at(&uri, line, character)
        .or_else(|| index.import_path_target_at(&uri, line, character))
        .map(str::to_string);
    if let Some(target_uri) = module_target {
        if is_virtual_uri(&target_uri) {
            return std_module_location(state, &uri, &target_uri, None);
        }
        return JsonValue::Array(vec![zero_location_json(&target_uri)]);
    }
    let Some(def) = index.definition_at(&uri, line, character) else {
        return JsonValue::Null;
    };
    let Some(def_text) = index.file_text(&def.uri) else {
        return JsonValue::Null;
    };
    if is_virtual_uri(&def.uri) {
        let (def_uri, def_text, span) = (def.uri.clone(), def_text.to_string(), def.def.span);
        return std_module_location(state, &uri, &def_uri, Some((&def_text, span)));
    }
    let location = location_json(&def.uri, def_text, def.def.span);
    JsonValue::Array(vec![location])
}

/// A generated `std:` module has no file; its source is written under `.fuse-cache/std/` so the
/// editor can open it. `member` is the indexed text and span of the definition, or `None` for the
/// module itself.
fn std_module_location(
    state: &mut LspState,
    focus_uri: &str,
    virtual_uri: &str,
    member: Option<(&str, fusec::span::Span)>,
) -> JsonValue {
    let text = match member {
        Some((text, _)) => text.to_string(),
        None => {
            let Some(index) = build_workspace_index_cached(state, focus_uri) else {
                return JsonValue::Null;
            };
            match index.file_text(virtual_uri) {
                Some(text) => text.to_string(),
                None => return JsonValue::Null,
            }
        }
    };
    let Some(file_uri) = materialize_std_module(state, focus_uri, virtual_uri, &text) else {
        return JsonValue::Null;
    };
    match member {
        Some((text, span)) => JsonValue::Array(vec![location_json(&file_uri, text, span)]),
        None => JsonValue::Array(vec![zero_location_json(&file_uri)]),
    }
}

pub(crate) fn handle_hover(state: &mut LspState, obj: &BTreeMap<String, JsonValue>) -> JsonValue {
    let Some((uri, line, character)) = extract_position(obj) else {
        return JsonValue::Null;
    };
    let index = match build_workspace_index_cached(state, &uri) {
        Some(index) => index,
        None => return JsonValue::Null,
    };
    let Some(def) = index.definition_at(&uri, line, character) else {
        // Fallback: provide hover for known DB query builder methods.
        if let Some(hover) = db_query_method_hover(state, &uri, line, character) {
            return hover;
        }
        return JsonValue::Null;
    };
    let mut value = format!(
        "**{}** `{}`\n\n```fuse\n{}\n```",
        def.def.kind.hover_label(),
        def.def.name,
        def.def.detail.trim()
    );
    if def.def.kind == SymbolKind::Module {
        if let Some(target_uri) = index.module_ref_target_at(&uri, line, character) {
            value.push_str("\n\nResolves to ");
            value.push_str(target_uri);
            let exports = index.alias_exports_for_module(&uri, &def.def.name);
            if !exports.is_empty() {
                value.push_str("\n\nExports: ");
                for (idx, export) in exports.iter().enumerate() {
                    if idx > 0 {
                        value.push_str(", ");
                    }
                    value.push('`');
                    value.push_str(export);
                    value.push('`');
                }
            }
        }
    }
    if let Some(doc) = &def.def.doc {
        if !doc.trim().is_empty() {
            value.push_str("\n\n");
            value.push_str(doc.trim());
        }
    }
    let mut contents = BTreeMap::new();
    contents.insert(
        "kind".to_string(),
        JsonValue::String("markdown".to_string()),
    );
    contents.insert("value".to_string(), JsonValue::String(value));
    let mut out = BTreeMap::new();
    out.insert("contents".to_string(), JsonValue::Object(contents));
    if let Some(text) = index.file_text(&def.uri) {
        out.insert("range".to_string(), span_range_json(text, def.def.span));
    }
    JsonValue::Object(out)
}

pub(crate) fn handle_references(
    state: &mut LspState,
    obj: &BTreeMap<String, JsonValue>,
) -> JsonValue {
    let Some((uri, line, character)) = extract_position(obj) else {
        return JsonValue::Null;
    };
    let include_declaration = extract_include_declaration(obj);
    let index = match build_workspace_index_cached(state, &uri) {
        Some(index) => index,
        None => return JsonValue::Null,
    };
    let Some(def) = index.definition_at(&uri, line, character) else {
        return JsonValue::Null;
    };
    // A generated `std:` module has no file, so its declaration is not a location.
    let include_declaration = include_declaration && !is_virtual_uri(&def.uri);
    JsonValue::Array(index.reference_locations(def.id, include_declaration))
}

pub(crate) fn handle_prepare_call_hierarchy(
    state: &mut LspState,
    obj: &BTreeMap<String, JsonValue>,
) -> JsonValue {
    let Some((uri, line, character)) = extract_position(obj) else {
        return JsonValue::Null;
    };
    let index = match build_workspace_index_cached(state, &uri) {
        Some(index) => index,
        None => return JsonValue::Null,
    };
    let Some(def) = index.definition_at(&uri, line, character) else {
        return JsonValue::Null;
    };
    if !is_callable_def_kind(def.def.kind) || is_virtual_uri(&def.uri) {
        return JsonValue::Null;
    }
    let Some(item) = call_hierarchy_item_json(index, &def) else {
        return JsonValue::Null;
    };
    JsonValue::Array(vec![item])
}

pub(crate) fn handle_call_hierarchy_incoming(
    state: &mut LspState,
    obj: &BTreeMap<String, JsonValue>,
) -> JsonValue {
    let Some(index) = build_workspace_index_for_call_hierarchy(state, obj) else {
        return JsonValue::Null;
    };
    let Some(def_id) = call_hierarchy_target_def_id(index, obj) else {
        return JsonValue::Null;
    };
    let mut result = Vec::new();
    for (from_id, sites) in index.incoming_calls(def_id) {
        let Some(from_def) = index.def_for_target(from_id) else {
            continue;
        };
        let Some(from_item) = call_hierarchy_item_json(index, &from_def) else {
            continue;
        };
        let mut ranges = Vec::new();
        let mut seen = HashSet::new();
        for site in sites {
            if !seen.insert((site.span.start, site.span.end)) {
                continue;
            }
            if let Some(range) = index.span_range_json(&site.uri, site.span) {
                ranges.push(range);
            }
        }
        let mut item = BTreeMap::new();
        item.insert("from".to_string(), from_item);
        item.insert("fromRanges".to_string(), JsonValue::Array(ranges));
        result.push(JsonValue::Object(item));
    }
    JsonValue::Array(result)
}

pub(crate) fn handle_call_hierarchy_outgoing(
    state: &mut LspState,
    obj: &BTreeMap<String, JsonValue>,
) -> JsonValue {
    let Some(index) = build_workspace_index_for_call_hierarchy(state, obj) else {
        return JsonValue::Null;
    };
    let Some(def_id) = call_hierarchy_target_def_id(index, obj) else {
        return JsonValue::Null;
    };
    let mut result = Vec::new();
    for (to_id, sites) in index.outgoing_calls(def_id) {
        let Some(to_def) = index.def_for_target(to_id) else {
            continue;
        };
        let Some(to_item) = call_hierarchy_item_json(index, &to_def) else {
            continue;
        };
        let mut ranges = Vec::new();
        let mut seen = HashSet::new();
        for site in sites {
            if !seen.insert((site.span.start, site.span.end)) {
                continue;
            }
            if let Some(range) = index.span_range_json(&site.uri, site.span) {
                ranges.push(range);
            }
        }
        let mut item = BTreeMap::new();
        item.insert("to".to_string(), to_item);
        item.insert("fromRanges".to_string(), JsonValue::Array(ranges));
        result.push(JsonValue::Object(item));
    }
    JsonValue::Array(result)
}

fn build_workspace_index_for_call_hierarchy<'a>(
    state: &'a mut LspState,
    obj: &BTreeMap<String, JsonValue>,
) -> Option<&'a WorkspaceIndex> {
    let params = obj.get("params")?;
    let JsonValue::Object(params) = params else {
        return None;
    };
    let item = params.get("item")?;
    let JsonValue::Object(item) = item else {
        return None;
    };
    let uri = match item.get("uri") {
        Some(JsonValue::String(uri)) => uri.clone(),
        _ => return None,
    };
    build_workspace_index_cached(state, &uri)
}

fn call_hierarchy_target_def_id(
    index: &WorkspaceIndex,
    obj: &BTreeMap<String, JsonValue>,
) -> Option<usize> {
    let params = obj.get("params")?;
    let JsonValue::Object(params) = params else {
        return None;
    };
    let item = params.get("item")?;
    let JsonValue::Object(item) = item else {
        return None;
    };
    if let Some(def_id) = item.get("data").and_then(|value| match value {
        JsonValue::Number(num) if *num >= 0.0 => Some(*num as usize),
        _ => None,
    }) {
        return Some(def_id);
    }
    let uri = match item.get("uri") {
        Some(JsonValue::String(uri)) => uri.clone(),
        _ => return None,
    };
    let selection_range = item.get("selectionRange").or_else(|| item.get("range"))?;
    let JsonValue::Object(selection_range) = selection_range else {
        return None;
    };
    let start = selection_range.get("start")?;
    let JsonValue::Object(start) = start else {
        return None;
    };
    let line = match start.get("line") {
        Some(JsonValue::Number(line)) => *line as usize,
        _ => return None,
    };
    let character = match start.get("character") {
        Some(JsonValue::Number(character)) => *character as usize,
        _ => return None,
    };
    let def = index.definition_at(&uri, line, character)?;
    Some(def.id)
}

fn call_hierarchy_item_json(index: &WorkspaceIndex, def: &WorkspaceDef) -> Option<JsonValue> {
    let text = index.file_text(&def.uri)?;
    let range = span_range_json(text, def.def.span);
    let mut out = BTreeMap::new();
    out.insert("name".to_string(), JsonValue::String(def.def.name.clone()));
    out.insert(
        "kind".to_string(),
        JsonValue::Number(def.def.kind.lsp_kind() as f64),
    );
    out.insert("uri".to_string(), JsonValue::String(def.uri.clone()));
    out.insert("range".to_string(), range.clone());
    out.insert("selectionRange".to_string(), range);
    out.insert("data".to_string(), JsonValue::Number(def.id as f64));
    if !def.def.detail.is_empty() {
        out.insert(
            "detail".to_string(),
            JsonValue::String(def.def.detail.clone()),
        );
    }
    Some(JsonValue::Object(out))
}

fn zero_location_json(uri: &str) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("uri".to_string(), JsonValue::String(uri.to_string()));
    out.insert("range".to_string(), range_json(0, 0, 0, 0));
    JsonValue::Object(out)
}

fn db_query_method_hover(
    state: &mut LspState,
    uri: &str,
    line: usize,
    character: usize,
) -> Option<JsonValue> {
    let text = load_text_for_uri(state, uri)?;
    let offsets = line_offsets(&text);
    let offset = line_col_to_offset(&text, &offsets, line, character);
    // Extract the word at cursor.
    let bytes = text.as_bytes();
    let mut start = offset;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    let mut end = offset;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    let word = text.get(start..end)?;
    let (label, doc): (&str, &str) = match word {
        "sum" => (
            "fn .sum(field: String) -> Int | Float",
            "Aggregates the numeric column `field` and returns its sum. \
             Return type is `Int` if the column is integer-typed, `Float` otherwise.",
        ),
        "avg" => (
            "fn .avg(field: String) -> Float",
            "Aggregates the numeric column `field` and returns its average as `Float`.",
        ),
        "join" => (
            "fn .join(table: String, left_col: String, right_col: String) -> QueryBuilder",
            "Adds an `INNER JOIN` clause to the query.",
        ),
        "left_join" => (
            "fn .left_join(table: String, left_col: String, right_col: String) -> QueryBuilder",
            "Adds a `LEFT JOIN` clause to the query.",
        ),
        "group_by" => (
            "fn .group_by(fields: List<String>) -> QueryBuilder",
            "Adds a `GROUP BY` clause to the query.",
        ),
        "count" => (
            "fn .count() -> Int | List<Map<String, Int>>",
            "Counts rows. After `group_by`, returns `List<Map<String, Int>>`; otherwise `Int`.",
        ),
        _ => return None,
    };
    // Only show hover if preceded by `.` (i.e., it's a method call).
    let before = text.get(..start)?;
    let before_trimmed = before.trim_end();
    if !before_trimmed.ends_with(')')
        && !before_trimmed.ends_with(']')
        && !before_trimmed.ends_with('"')
        && !before_trimmed.ends_with('.')
    {
        return None;
    }
    let value = format!("**DB query builder**\n\n```fuse\n{label}\n```\n\n{doc}");
    let mut contents = BTreeMap::new();
    contents.insert(
        "kind".to_string(),
        JsonValue::String("markdown".to_string()),
    );
    contents.insert("value".to_string(), JsonValue::String(value));
    let mut out = BTreeMap::new();
    out.insert("contents".to_string(), JsonValue::Object(contents));
    Some(JsonValue::Object(out))
}
