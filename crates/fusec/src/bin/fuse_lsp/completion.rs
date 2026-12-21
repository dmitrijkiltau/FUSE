use std::collections::{BTreeMap, HashMap, HashSet};

use fuse_rt::json::JsonValue;
use fusec::ast::{
    Block, CallArg, Expr, ExprKind, ImplDecl, Item, Program, Stmt, StmtKind, TypeRef, TypeRefKind,
};
use fusec::parse_source;
use fusec::span::Span;

use super::super::{
    COMPLETION_BUILTIN_FUNCTIONS, COMPLETION_BUILTIN_RECEIVERS, COMPLETION_BUILTIN_TYPES,
    COMPLETION_KEYWORDS, LspState, SymbolDef, SymbolKind, WorkspaceDef, WorkspaceIndex,
    build_workspace_index_cached, extract_position, is_callable_def_kind, is_exported_def_kind,
    line_col_to_offset, line_offsets, offset_to_line_col, span_contains, uri_to_path,
};
use super::interface_support::{
    render_impl_method_param_labels, render_impl_method_signature,
    render_interface_member_signature, render_interface_member_stub, resolve_interface_decl,
};
use super::tokens::{load_text_for_uri, parse_fn_parameter_labels};
use super::workspace::web_asset_import_detail;

/// Common `hx-*` attribute names (using `_` normalisation, matching Fuse's `_`→`-` rule).
/// Offered as suggestions in HTML attribute position; no validation or diagnostics.
const HX_ATTRS: &[&str] = &[
    "hx_get",
    "hx_post",
    "hx_put",
    "hx_delete",
    "hx_patch",
    "hx_target",
    "hx_swap",
    "hx_push_url",
    "hx_trigger",
    "hx_boost",
    "hx_confirm",
    "hx_indicator",
    "hx_select",
    "hx_vals",
    "hx_headers",
];

/// Valid annotations that can appear after `@` in route declaration position.
const ROUTE_ANNOTATIONS: &[&str] = &["no_openapi"];

struct SignatureInfo {
    label: String,
    params: Vec<String>,
    documentation: Option<String>,
}

#[derive(Clone)]
enum SignatureTarget {
    Ident {
        name: String,
        span: Span,
    },
    Member {
        base: Option<String>,
        base_span: Option<Span>,
        name: String,
        span: Span,
    },
    Other {
        span: Span,
    },
}

#[derive(Clone)]
struct CallContext {
    span: Span,
    target: SignatureTarget,
    active_arg: usize,
    args: Vec<ArgInfo>,
}

/// One argument of a call as written: its name (`name = value`), where it is, and whether its
/// value is a bare identifier (what an argument looks like while it is being typed).
#[derive(Clone)]
struct ArgInfo {
    name: Option<String>,
    span: Span,
    value_is_ident: bool,
}

impl CallContext {
    /// Name of the argument the cursor is in, when that argument is written `name = value`.
    fn active_name(&self, cursor: usize) -> Option<&str> {
        self.args
            .iter()
            .find(|arg| arg.span.start <= cursor && cursor <= arg.span.end)
            .and_then(|arg| arg.name.as_deref())
    }
}

fn call_args_info(args: &[CallArg]) -> Vec<ArgInfo> {
    args.iter()
        .map(|arg| ArgInfo {
            name: arg.name.as_ref().map(|name| name.name.clone()),
            span: arg.span,
            value_is_ident: matches!(arg.value.kind, ExprKind::Ident(_)),
        })
        .collect()
}

/// A call with only named arguments is parsed as a struct literal until canonicalization
/// resolves the name, so editors see it as one. Treat it as a call to the named function.
fn struct_lit_call_target(name: &fusec::ast::Ident) -> SignatureTarget {
    match name.name.rsplit_once('.') {
        Some((base, item)) if !base.contains('.') => SignatureTarget::Member {
            base: Some(base.to_string()),
            base_span: Some(Span {
                start: name.span.start,
                end: name.span.start + base.len(),
            }),
            name: item.to_string(),
            span: Span {
                start: name.span.end.saturating_sub(item.len()),
                end: name.span.end,
            },
        },
        _ => SignatureTarget::Ident {
            name: name.name.clone(),
            span: name.span,
        },
    }
}

struct RankedSignature {
    rank: u8,
    uri: String,
    span_start: usize,
    def_id: Option<usize>,
    info: SignatureInfo,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImplMethodKind {
    Instance,
    Associated,
}

pub(crate) fn handle_signature_help(
    state: &mut LspState,
    obj: &BTreeMap<String, JsonValue>,
) -> JsonValue {
    let Some((uri, line, character)) = extract_position(obj) else {
        return JsonValue::Null;
    };
    let Some(text) = load_text_for_uri(state, &uri) else {
        return JsonValue::Null;
    };
    let offsets = line_offsets(&text);
    let cursor = line_col_to_offset(&text, &offsets, line, character);
    let (program, _parse_diags) = parse_source(&text);
    let calls = find_call_contexts(&program, cursor);
    let index = build_workspace_index_cached(state, &uri);
    // A struct literal inside a call is also a candidate (it may be a call written with names
    // only), so keep going outwards until some call has a signature.
    for call in &calls {
        let mut signatures = interface_signature_candidates_for_target(
            index,
            &uri,
            &text,
            &program,
            cursor,
            &call.target,
        );
        let fallback = signature_candidates_for_target(index, &uri, &offsets, &call.target);
        for signature in fallback {
            if signatures
                .iter()
                .any(|existing| existing.label == signature.label)
            {
                continue;
            }
            signatures.push(signature);
        }
        if signatures.is_empty() {
            continue;
        }
        signatures.truncate(4);
        return signature_help_json(&signatures, call.active_arg, call.active_name(cursor));
    }
    JsonValue::Null
}

/// Name part of a parameter label such as `count: Int` or `d: Int = 1`.
fn signature_param_name(label: &str) -> &str {
    label.split(':').next().unwrap_or(label).trim()
}

fn signature_help_json(
    signatures: &[SignatureInfo],
    active_arg: usize,
    active_name: Option<&str>,
) -> JsonValue {
    let signatures_json = signatures
        .iter()
        .map(|signature| {
            let mut signature_obj = BTreeMap::new();
            signature_obj.insert(
                "label".to_string(),
                JsonValue::String(signature.label.clone()),
            );
            let params = signature
                .params
                .iter()
                .map(|label| {
                    let mut param = BTreeMap::new();
                    param.insert("label".to_string(), JsonValue::String(label.clone()));
                    JsonValue::Object(param)
                })
                .collect();
            signature_obj.insert("parameters".to_string(), JsonValue::Array(params));
            if let Some(doc) = &signature.documentation {
                if !doc.trim().is_empty() {
                    signature_obj
                        .insert("documentation".to_string(), JsonValue::String(doc.clone()));
                }
            }
            JsonValue::Object(signature_obj)
        })
        .collect();

    let active_signature = 0usize;
    let selected = &signatures[active_signature];
    let by_name = active_name.and_then(|name| {
        selected
            .params
            .iter()
            .position(|label| signature_param_name(label) == name)
    });
    let active_param = if selected.params.is_empty() {
        0usize
    } else {
        by_name.unwrap_or_else(|| active_arg.min(selected.params.len().saturating_sub(1)))
    };

    let mut out = BTreeMap::new();
    out.insert("signatures".to_string(), JsonValue::Array(signatures_json));
    out.insert(
        "activeSignature".to_string(),
        JsonValue::Number(active_signature as f64),
    );
    out.insert(
        "activeParameter".to_string(),
        JsonValue::Number(active_param as f64),
    );
    JsonValue::Object(out)
}

fn signature_candidates_for_target(
    index: Option<&WorkspaceIndex>,
    uri: &str,
    offsets: &[usize],
    target: &SignatureTarget,
) -> Vec<SignatureInfo> {
    let mut ranked = Vec::new();

    match target {
        SignatureTarget::Ident { name, span } => {
            if let Some(def) = signature_def_for_symbol_ref(index, uri, offsets, *span) {
                push_workspace_signature(&mut ranked, 0, &def);
            }
            if let Some(index) = index {
                push_named_workspace_signatures(&mut ranked, index, uri, name, 1);
            }
            if let Some(signature) = builtin_signature_info(name) {
                ranked.push(RankedSignature {
                    rank: 4,
                    uri: String::new(),
                    span_start: 0,
                    def_id: None,
                    info: signature,
                });
            }
        }
        SignatureTarget::Member {
            base,
            base_span: _,
            name,
            span,
        } => {
            if let Some(def) = signature_def_for_symbol_ref(index, uri, offsets, *span) {
                push_workspace_signature(&mut ranked, 0, &def);
            }
            if let Some(base) = base.as_deref() {
                if let Some(signature) = builtin_member_signature_info(base, name) {
                    ranked.push(RankedSignature {
                        rank: 1,
                        uri: String::new(),
                        span_start: 0,
                        def_id: None,
                        info: signature,
                    });
                }
            }
            if let Some(index) = index {
                push_named_workspace_signatures(&mut ranked, index, uri, name, 2);
            }
            if let Some(signature) = builtin_signature_info(name) {
                ranked.push(RankedSignature {
                    rank: 5,
                    uri: String::new(),
                    span_start: 0,
                    def_id: None,
                    info: signature,
                });
            }
            if let Some(base) = base.as_deref() {
                if let Some(signature) = builtin_signature_info(base) {
                    ranked.push(RankedSignature {
                        rank: 6,
                        uri: String::new(),
                        span_start: 0,
                        def_id: None,
                        info: signature,
                    });
                }
            }
        }
        SignatureTarget::Other { span } => {
            if let Some(def) = signature_def_for_symbol_ref(index, uri, offsets, *span) {
                push_workspace_signature(&mut ranked, 0, &def);
            }
        }
    }

    ranked.sort_by(|left, right| {
        left.rank
            .cmp(&right.rank)
            .then_with(|| left.uri.cmp(&right.uri))
            .then_with(|| left.span_start.cmp(&right.span_start))
            .then_with(|| {
                left.info
                    .label
                    .to_lowercase()
                    .cmp(&right.info.label.to_lowercase())
            })
            .then_with(|| left.info.label.cmp(&right.info.label))
    });

    let mut seen_defs = HashSet::new();
    let mut seen_labels = HashSet::new();
    let mut out = Vec::new();
    for candidate in ranked {
        if let Some(def_id) = candidate.def_id {
            if !seen_defs.insert(def_id) {
                continue;
            }
        }
        if !seen_labels.insert(candidate.info.label.clone()) {
            continue;
        }
        out.push(candidate.info);
    }
    out.truncate(4);
    out
}

fn push_workspace_signature(ranked: &mut Vec<RankedSignature>, rank: u8, def: &WorkspaceDef) {
    let Some(info) = signature_info_from_workspace_def(def) else {
        return;
    };
    ranked.push(RankedSignature {
        rank,
        uri: def.uri.clone(),
        span_start: def.def.span.start,
        def_id: Some(def.id),
        info,
    });
}

fn push_named_workspace_signatures(
    ranked: &mut Vec<RankedSignature>,
    index: &WorkspaceIndex,
    uri: &str,
    name: &str,
    same_file_rank: u8,
) {
    let depth_map = index.transitive_import_depth.get(uri);
    let directly_imported = index.imported_module_uris.get(uri);
    for def in &index.defs {
        if def.def.kind != SymbolKind::Function || def.def.name != name {
            continue;
        }
        let locality = if def.uri == uri {
            0
        } else if let Some(&depth) = depth_map.and_then(|m| m.get(&def.uri)) {
            depth.min(6).saturating_add(1)
        } else if directly_imported.is_some_and(|set| set.contains(&def.uri)) {
            1
        } else {
            7
        };
        push_workspace_signature(ranked, same_file_rank.saturating_add(locality), def);
    }
}

fn signature_def_for_symbol_ref(
    index: Option<&WorkspaceIndex>,
    uri: &str,
    offsets: &[usize],
    span: Span,
) -> Option<WorkspaceDef> {
    let index = index?;
    let (line, col) = offset_to_line_col(offsets, span.start);
    index.definition_at(uri, line, col)
}

fn signature_info_from_workspace_def(def: &WorkspaceDef) -> Option<SignatureInfo> {
    if def.def.kind != SymbolKind::Function {
        return None;
    }
    signature_info_from_function_detail(&def.def.detail, def.def.doc.as_deref())
}

fn signature_target_rank(target: &SignatureTarget) -> u8 {
    match target {
        SignatureTarget::Ident { .. } => 0,
        SignatureTarget::Member { .. } => 1,
        SignatureTarget::Other { .. } => 2,
    }
}

fn signature_target_name(target: &SignatureTarget) -> String {
    match target {
        SignatureTarget::Ident { name, .. } => name.clone(),
        SignatureTarget::Member { name, .. } => name.clone(),
        SignatureTarget::Other { .. } => String::new(),
    }
}

fn signature_target_span(target: &SignatureTarget) -> Span {
    match target {
        SignatureTarget::Ident { span, .. } => *span,
        SignatureTarget::Member { span, .. } => *span,
        SignatureTarget::Other { span } => *span,
    }
}

fn signature_info_from_function_detail(detail: &str, doc: Option<&str>) -> Option<SignatureInfo> {
    let params = parse_fn_parameter_labels(detail)?;
    Some(SignatureInfo {
        label: detail.trim().to_string(),
        params,
        documentation: doc.map(|value| value.trim().to_string()),
    })
}

/// The signature of `namespace.member` when it is a builtin that takes named arguments.
fn builtin_named_signature(target: &SignatureTarget) -> Option<SignatureInfo> {
    let SignatureTarget::Member {
        base: Some(base),
        name,
        ..
    } = target
    else {
        return None;
    };
    fusec::builtin_sigs::builtin_params(&format!("{base}.{name}"))?;
    builtin_member_signature_info(base, name)
}

fn builtin_signature_info(name: &str) -> Option<SignatureInfo> {
    match name {
        "print" => Some(SignatureInfo {
            label: "fn print(value)".to_string(),
            params: vec!["value".to_string()],
            documentation: Some("Prints a value to stdout.".to_string()),
        }),
        "log" => Some(SignatureInfo {
            label: "fn log(level_or_message, message?, data?)".to_string(),
            params: vec![
                "level_or_message".to_string(),
                "message".to_string(),
                "data".to_string(),
            ],
            documentation: Some("Writes structured log output.".to_string()),
        }),
        "env" => Some(SignatureInfo {
            label: "fn env(name: String) -> String?".to_string(),
            params: vec!["name: String".to_string()],
            documentation: Some("Returns an environment variable value or null.".to_string()),
        }),
        "env_int" => Some(SignatureInfo {
            label: "fn env_int(name: String) -> Int?".to_string(),
            params: vec!["name: String".to_string()],
            documentation: Some(
                "Returns an environment variable parsed as Int, or null when unset.".to_string(),
            ),
        }),
        "env_float" => Some(SignatureInfo {
            label: "fn env_float(name: String) -> Float?".to_string(),
            params: vec!["name: String".to_string()],
            documentation: Some(
                "Returns an environment variable parsed as Float, or null when unset.".to_string(),
            ),
        }),
        "env_bool" => Some(SignatureInfo {
            label: "fn env_bool(name: String) -> Bool?".to_string(),
            params: vec!["name: String".to_string()],
            documentation: Some(
                "Returns an environment variable parsed as Bool, or null when unset.".to_string(),
            ),
        }),
        "serve" => Some(SignatureInfo {
            label: "fn serve(port: Int)".to_string(),
            params: vec!["port: Int".to_string()],
            documentation: Some("Starts HTTP server on the given port.".to_string()),
        }),
        "assert" => Some(SignatureInfo {
            label: "fn assert(cond: Bool, message?)".to_string(),
            params: vec!["cond: Bool".to_string(), "message".to_string()],
            documentation: Some("Raises runtime error when condition is false.".to_string()),
        }),
        "asset" => Some(SignatureInfo {
            label: "fn asset(path: String) -> String".to_string(),
            params: vec!["path: String".to_string()],
            documentation: Some("Resolves logical asset path to public URL.".to_string()),
        }),
        _ => None,
    }
}

fn builtin_member_signature_info(base: &str, member: &str) -> Option<SignatureInfo> {
    match (base, member) {
        ("svg", "inline") => Some(SignatureInfo {
            label: "fn svg.inline(path: String) -> Html".to_string(),
            params: vec!["path: String".to_string()],
            documentation: Some(
                "Loads an SVG by logical name and returns inline Html.".to_string(),
            ),
        }),
        ("request", "header") => Some(SignatureInfo {
            label: "fn request.header(name: String) -> String?".to_string(),
            params: vec!["name: String".to_string()],
            documentation: Some(
                "Reads an inbound HTTP request header (case-insensitive), or null.".to_string(),
            ),
        }),
        ("request", "cookie") => Some(SignatureInfo {
            label: "fn request.cookie(name: String) -> String?".to_string(),
            params: vec!["name: String".to_string()],
            documentation: Some(
                "Reads an inbound HTTP cookie value by name, or null.".to_string(),
            ),
        }),
        ("response", "header") => Some(SignatureInfo {
            label: "fn response.header(name: String, value: String) -> Unit".to_string(),
            params: vec!["name: String".to_string(), "value: String".to_string()],
            documentation: Some(
                "Appends an HTTP response header for the current route response.".to_string(),
            ),
        }),
        ("response", "cookie") => Some(SignatureInfo {
            label: "fn response.cookie(name: String, value: String) -> Unit".to_string(),
            params: vec!["name: String".to_string(), "value: String".to_string()],
            documentation: Some("Appends a Set-Cookie response header.".to_string()),
        }),
        ("response", "delete_cookie") => Some(SignatureInfo {
            label: "fn response.delete_cookie(name: String) -> Unit".to_string(),
            params: vec!["name: String".to_string()],
            documentation: Some("Expires a response cookie by name.".to_string()),
        }),
        ("http", "request") => Some(SignatureInfo {
            label: "fn http.request(method: String, url: String, body?: String, headers?: Map<String, String>, timeout_ms?: Int) -> http.response!http.error".to_string(),
            params: vec![
                "method: String".to_string(),
                "url: String".to_string(),
                "body: String".to_string(),
                "headers: Map<String, String>".to_string(),
                "timeout_ms: Int".to_string(),
            ],
            documentation: Some(
                "Performs an outbound HTTP request over http:// or validated https:// and returns Err on transport failures or non-2xx responses.".to_string(),
            ),
        }),
        ("http", "get") => Some(SignatureInfo {
            label: "fn http.get(url: String, headers?: Map<String, String>, timeout_ms?: Int) -> http.response!http.error".to_string(),
            params: vec![
                "url: String".to_string(),
                "headers: Map<String, String>".to_string(),
                "timeout_ms: Int".to_string(),
            ],
            documentation: Some(
                "Performs an outbound HTTP GET over http:// or validated https:// and returns Err on transport failures or non-2xx responses.".to_string(),
            ),
        }),
        ("http", "post") => Some(SignatureInfo {
            label: "fn http.post(url: String, body: String, headers?: Map<String, String>, timeout_ms?: Int) -> http.response!http.error".to_string(),
            params: vec![
                "url: String".to_string(),
                "body: String".to_string(),
                "headers: Map<String, String>".to_string(),
                "timeout_ms: Int".to_string(),
            ],
            documentation: Some(
                "Performs an outbound HTTP POST over http:// or validated https:// and returns Err on transport failures or non-2xx responses.".to_string(),
            ),
        }),
        ("time", "format") => Some(SignatureInfo {
            label: "fn time.format(epoch: Int, fmt: String) -> String".to_string(),
            params: vec!["epoch: Int".to_string(), "fmt: String".to_string()],
            documentation: Some(
                "Formats Unix epoch milliseconds using a strftime-style format string.".to_string(),
            ),
        }),
        ("time", "now") => Some(SignatureInfo {
            label: "fn time.now() -> Int".to_string(),
            params: vec![],
            documentation: Some("Returns Unix epoch milliseconds.".to_string()),
        }),
        ("time", "sleep") => Some(SignatureInfo {
            label: "fn time.sleep(ms: Int) -> Unit".to_string(),
            params: vec!["ms: Int".to_string()],
            documentation: Some("Sleeps the current runtime thread for the given duration.".to_string()),
        }),
        ("time", "parse") => Some(SignatureInfo {
            label: "fn time.parse(text: String, fmt: String) -> Int!Error".to_string(),
            params: vec!["text: String".to_string(), "fmt: String".to_string()],
            documentation: Some("Parses text into Unix epoch milliseconds.".to_string()),
        }),
        ("crypto", "hash") => Some(SignatureInfo {
            label: "fn crypto.hash(algo: String, data: Bytes) -> Bytes".to_string(),
            params: vec!["algo: String".to_string(), "data: Bytes".to_string()],
            documentation: Some("Computes a cryptographic digest (sha256/sha512).".to_string()),
        }),
        ("crypto", "hmac") => Some(SignatureInfo {
            label: "fn crypto.hmac(algo: String, key: Bytes, data: Bytes) -> Bytes".to_string(),
            params: vec![
                "algo: String".to_string(),
                "key: Bytes".to_string(),
                "data: Bytes".to_string(),
            ],
            documentation: Some("Computes an HMAC digest (sha256/sha512).".to_string()),
        }),
        ("crypto", "random_bytes") => Some(SignatureInfo {
            label: "fn crypto.random_bytes(n: Int) -> Bytes".to_string(),
            params: vec!["n: Int".to_string()],
            documentation: Some("Returns cryptographically secure random bytes.".to_string()),
        }),
        ("crypto", "constant_time_eq") => Some(SignatureInfo {
            label: "fn crypto.constant_time_eq(a: Bytes, b: Bytes) -> Bool".to_string(),
            params: vec!["a: Bytes".to_string(), "b: Bytes".to_string()],
            documentation: Some("Compares two byte sequences in constant time.".to_string()),
        }),
        ("text", "len") => Some(SignatureInfo {
            label: "fn text.len(s: String) -> Int".to_string(),
            params: vec!["s: String".to_string()],
            documentation: Some("Returns the number of Unicode scalar values.".to_string()),
        }),
        ("text", "byte_len") => Some(SignatureInfo {
            label: "fn text.byte_len(s: String) -> Int".to_string(),
            params: vec!["s: String".to_string()],
            documentation: Some("Returns the length in UTF-8 bytes.".to_string()),
        }),
        ("text", "chars") => Some(SignatureInfo {
            label: "fn text.chars(s: String) -> List<String>".to_string(),
            params: vec!["s: String".to_string()],
            documentation: Some("Returns one string per Unicode scalar value.".to_string()),
        }),
        ("text", "slice") => Some(SignatureInfo {
            label: "fn text.slice(s: String, start: Int, count: Int) -> String".to_string(),
            params: vec!["s: String".to_string(), "start: Int".to_string(), "count: Int".to_string()],
            documentation: Some("Returns `count` scalar values from `start`; a runtime error if out of range.".to_string()),
        }),
        ("text", "to_int") => Some(SignatureInfo {
            label: "fn text.to_int(s: String) -> Int?".to_string(),
            params: vec!["s: String".to_string()],
            documentation: Some("Parses `[+-]?[0-9]+` as an `Int`; `null` if malformed or out of range.".to_string()),
        }),
        ("text", "to_float") => Some(SignatureInfo {
            label: "fn text.to_float(s: String) -> Float?".to_string(),
            params: vec!["s: String".to_string()],
            documentation: Some("Parses a decimal `Float` (no `inf`/`nan`, no underscores); `null` if malformed.".to_string()),
        }),
        ("list", "len") => Some(SignatureInfo {
            label: "fn list.len(xs: List<T>) -> Int".to_string(),
            params: vec!["xs: List<T>".to_string()],
            documentation: Some("Returns the element count.".to_string()),
        }),
        ("fs", "read") => Some(SignatureInfo {
            label: "fn fs.read(path: String) -> String!fs.error".to_string(),
            params: vec!["path: String".to_string()],
            documentation: Some("Reads a whole file as UTF-8. Requires `requires fs`.".to_string()),
        }),
        ("fs", "write") => Some(SignatureInfo {
            label: "fn fs.write(path: String, contents: String) -> Unit!fs.error".to_string(),
            params: vec!["path: String".to_string(), "contents: String".to_string()],
            documentation: Some("Creates or truncates a file. Requires `requires fs`.".to_string()),
        }),
        ("process", "exit") => Some(SignatureInfo {
            label: "fn process.exit(code: Int)".to_string(),
            params: vec!["code: Int".to_string()],
            documentation: Some("Flushes output and ends the process with `code` (0..255).".to_string()),
        }),
        ("json", "encode") => Some(SignatureInfo {
            label: "fn json.encode(value) -> String".to_string(),
            params: vec!["value".to_string()],
            documentation: Some("Encodes a value as JSON text.".to_string()),
        }),
        ("json", "decode") => Some(SignatureInfo {
            label: "fn json.decode(text: String) -> Any".to_string(),
            params: vec!["text: String".to_string()],
            documentation: Some("Decodes JSON text into a runtime value.".to_string()),
        }),
        ("html", "text") => Some(SignatureInfo {
            label: "fn html.text(value: String) -> Html".to_string(),
            params: vec!["value: String".to_string()],
            documentation: Some("Escapes text into an Html node.".to_string()),
        }),
        ("html", "raw") => Some(SignatureInfo {
            label: "fn html.raw(value: String) -> Html".to_string(),
            params: vec!["value: String".to_string()],
            documentation: Some("Injects raw HTML without escaping.".to_string()),
        }),
        ("html", "node") => Some(SignatureInfo {
            label: "fn html.node(name: String, attrs: Map<String, String>, children: List<Html>) -> Html".to_string(),
            params: vec![
                "name: String".to_string(),
                "attrs: Map<String, String>".to_string(),
                "children: List<Html>".to_string(),
            ],
            documentation: Some("Builds an Html element node.".to_string()),
        }),
        ("html", "render") => Some(SignatureInfo {
            label: "fn html.render(value: Html) -> String".to_string(),
            params: vec!["value: Html".to_string()],
            documentation: Some("Renders Html to a string.".to_string()),
        }),
        (_, "sum") => Some(SignatureInfo {
            label: "fn .sum(field: String) -> Int | Float".to_string(),
            params: vec!["field: String".to_string()],
            documentation: Some(
                "Aggregates the numeric column `field` and returns its sum. \
                 Return type is `Int` if the column is integer-typed, `Float` otherwise."
                    .to_string(),
            ),
        }),
        (_, "avg") => Some(SignatureInfo {
            label: "fn .avg(field: String) -> Float".to_string(),
            params: vec!["field: String".to_string()],
            documentation: Some(
                "Aggregates the numeric column `field` and returns its average as `Float`."
                    .to_string(),
            ),
        }),
        ("I18n", "default") => Some(SignatureInfo {
            label: "fn I18n.default() -> Locale".to_string(),
            params: vec![],
            documentation: Some("The configured default locale (`[i18n] default`).".to_string()),
        }),
        ("I18n", "parse") => Some(SignatureInfo {
            label: "fn I18n.parse(tag: String) -> Locale?".to_string(),
            params: vec!["tag: String".to_string()],
            documentation: Some(
                "Matches `tag` case-insensitively against the configured locales; `null` if it is not configured."
                    .to_string(),
            ),
        }),
        ("I18n", "tag") => Some(SignatureInfo {
            label: "fn I18n.tag(l: Locale) -> String".to_string(),
            params: vec!["l: Locale".to_string()],
            documentation: Some(
                "The canonical tag (`de`, `de-AT`), for `<html lang>` and cookies.".to_string(),
            ),
        }),
        ("I18n", "negotiate") => Some(SignatureInfo {
            label: "fn I18n.negotiate(header: String?) -> Locale".to_string(),
            params: vec!["header: String?".to_string()],
            documentation: Some(
                "Picks a configured locale from an `Accept-Language` value; the default if none matches. Pure."
                    .to_string(),
            ),
        }),
        ("I18n", "from_request") => Some(SignatureInfo {
            label: "fn I18n.from_request() -> Locale".to_string(),
            params: vec![],
            documentation: Some(
                "Route handlers only (`requires network`): the `lang` cookie, then `Accept-Language`, then the default."
                    .to_string(),
            ),
        }),
        ("I18n", "locales") => Some(SignatureInfo {
            label: "fn I18n.locales() -> List<Locale>".to_string(),
            params: vec![],
            documentation: Some("The configured locales, in configured order.".to_string()),
        }),
        ("Htmx", "is_request") => Some(SignatureInfo {
            label: "fn Htmx.is_request() -> Bool".to_string(),
            params: vec![],
            documentation: Some(
                "Returns true when the inbound request carries the `HX-Request: true` header."
                    .to_string(),
            ),
        }),
        ("Htmx", "is_boosted") => Some(SignatureInfo {
            label: "fn Htmx.is_boosted() -> Bool".to_string(),
            params: vec![],
            documentation: Some(
                "Returns true when the request was triggered by `hx-boost`. Reads `HX-Boosted`."
                    .to_string(),
            ),
        }),
        ("Htmx", "target") => Some(SignatureInfo {
            label: "fn Htmx.target() -> String?".to_string(),
            params: vec![],
            documentation: Some(
                "Returns the id of the target element, or null. Reads `HX-Target`.".to_string(),
            ),
        }),
        ("Htmx", "trigger_id") => Some(SignatureInfo {
            label: "fn Htmx.trigger_id() -> String?".to_string(),
            params: vec![],
            documentation: Some(
                "Returns the id of the triggering element, or null. Reads `HX-Trigger`."
                    .to_string(),
            ),
        }),
        ("Htmx", "trigger_name") => Some(SignatureInfo {
            label: "fn Htmx.trigger_name() -> String?".to_string(),
            params: vec![],
            documentation: Some(
                "Returns the name of the triggering element, or null. Reads `HX-Trigger-Name`."
                    .to_string(),
            ),
        }),
        ("Htmx", "current_url") => Some(SignatureInfo {
            label: "fn Htmx.current_url() -> String?".to_string(),
            params: vec![],
            documentation: Some(
                "Returns the current URL of the browser, or null. Reads `HX-Current-URL`."
                    .to_string(),
            ),
        }),
        ("Htmx", "trigger") => Some(SignatureInfo {
            label: "fn Htmx.trigger(event: String) -> Unit".to_string(),
            params: vec!["event: String".to_string()],
            documentation: Some(
                "Emits `HX-Trigger` response header, causing the browser to trigger the named event."
                    .to_string(),
            ),
        }),
        ("Htmx", "trigger_with") => Some(SignatureInfo {
            label: "fn Htmx.trigger_with(event: String, payload: String) -> Unit".to_string(),
            params: vec!["event: String".to_string(), "payload: String".to_string()],
            documentation: Some(
                "Emits `HX-Trigger` with a JSON payload. No-op with a warning if `payload` is not valid JSON."
                    .to_string(),
            ),
        }),
        ("Htmx", "redirect") => Some(SignatureInfo {
            label: "fn Htmx.redirect(url: String) -> Unit".to_string(),
            params: vec!["url: String".to_string()],
            documentation: Some(
                "Emits `HX-Redirect` header, causing the client to perform a full-page redirect."
                    .to_string(),
            ),
        }),
        ("Htmx", "push_url") => Some(SignatureInfo {
            label: "fn Htmx.push_url(url: String) -> Unit".to_string(),
            params: vec!["url: String".to_string()],
            documentation: Some(
                "Emits `HX-Push-Url`, pushing the given URL onto the browser history stack."
                    .to_string(),
            ),
        }),
        ("Htmx", "replace_url") => Some(SignatureInfo {
            label: "fn Htmx.replace_url(url: String) -> Unit".to_string(),
            params: vec!["url: String".to_string()],
            documentation: Some(
                "Emits `HX-Replace-Url`, replacing the current history entry with the given URL."
                    .to_string(),
            ),
        }),
        ("Htmx", "refresh") => Some(SignatureInfo {
            label: "fn Htmx.refresh() -> Unit".to_string(),
            params: vec![],
            documentation: Some(
                "Emits `HX-Refresh: true`, causing the browser to perform a full page refresh."
                    .to_string(),
            ),
        }),
        ("Htmx", "retarget") => Some(SignatureInfo {
            label: "fn Htmx.retarget(selector: String) -> Unit".to_string(),
            params: vec!["selector: String".to_string()],
            documentation: Some(
                "Emits `HX-Retarget`, overriding the swap target with the given CSS selector."
                    .to_string(),
            ),
        }),
        ("Htmx", "reswap") => Some(SignatureInfo {
            label: "fn Htmx.reswap(mode: String) -> Unit".to_string(),
            params: vec!["mode: String".to_string()],
            documentation: Some(
                "Emits `HX-Reswap`, overriding the swap mode (e.g. `outerHTML`, `innerHTML`)."
                    .to_string(),
            ),
        }),
        _ => None,
    }
}

fn interface_signature_candidates_for_target(
    index: Option<&WorkspaceIndex>,
    uri: &str,
    text: &str,
    program: &Program,
    cursor: usize,
    target: &SignatureTarget,
) -> Vec<SignatureInfo> {
    let SignatureTarget::Member {
        base,
        base_span,
        name,
        ..
    } = target
    else {
        return Vec::new();
    };
    let Some((target_name, method_kind)) = resolve_impl_member_target(
        index,
        uri,
        text,
        program,
        cursor,
        base.as_deref(),
        *base_span,
    ) else {
        return Vec::new();
    };

    let mut ranked: Vec<(u8, String, usize, SignatureInfo)> = Vec::new();
    if let Some(index) = index {
        for file in &index.files {
            let (file_program, _parse_diags) = parse_source(&file.text);
            collect_impl_signatures_from_program(
                &mut ranked,
                uri,
                &file.uri,
                &file.text,
                &file_program,
                name,
                &target_name,
                method_kind,
            );
        }
    } else {
        collect_impl_signatures_from_program(
            &mut ranked,
            uri,
            uri,
            text,
            program,
            name,
            &target_name,
            method_kind,
        );
    }

    ranked.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(&right.2))
            .then_with(|| {
                left.3
                    .label
                    .to_lowercase()
                    .cmp(&right.3.label.to_lowercase())
            })
            .then_with(|| left.3.label.cmp(&right.3.label))
    });

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, _, _, info) in ranked {
        if !seen.insert(info.label.clone()) {
            continue;
        }
        out.push(info);
    }
    out.truncate(4);
    out
}

fn resolve_impl_member_target(
    index: Option<&WorkspaceIndex>,
    uri: &str,
    text: &str,
    program: &Program,
    cursor: usize,
    base: Option<&str>,
    base_span: Option<Span>,
) -> Option<(String, ImplMethodKind)> {
    let base = base?;
    let current_impl_target = current_impl_target_at_cursor(program, cursor);
    if base == "self" {
        return current_impl_target.map(|target| (target, ImplMethodKind::Instance));
    }
    if base == "Self" {
        return current_impl_target.map(|target| (target, ImplMethodKind::Associated));
    }
    if let (Some(index), Some(base_span)) = (index, base_span) {
        let offsets = line_offsets(text);
        let (line, character) = offset_to_line_col(&offsets, base_span.start);
        if let Some(def) = index.definition_at(uri, line, character) {
            match def.def.kind {
                SymbolKind::Type | SymbolKind::Enum => {
                    return Some((def.def.name, ImplMethodKind::Associated));
                }
                SymbolKind::Param | SymbolKind::Variable => {
                    if let Some(ty) = infer_local_ident_type(
                        program,
                        cursor,
                        base,
                        current_impl_target.as_deref(),
                    ) {
                        return Some((ty, ImplMethodKind::Instance));
                    }
                }
                _ => {}
            }
        }
    }
    infer_local_ident_type(program, cursor, base, current_impl_target.as_deref())
        .map(|ty| (ty, ImplMethodKind::Instance))
}

fn current_impl_target_at_cursor(program: &Program, cursor: usize) -> Option<String> {
    for item in &program.items {
        let Item::Impl(decl) = item else {
            continue;
        };
        for method in &decl.methods {
            if span_contains(method.body.span, cursor) {
                return Some(decl.target.name.clone());
            }
        }
    }
    None
}

fn infer_local_ident_type(
    program: &Program,
    cursor: usize,
    name: &str,
    current_impl_target: Option<&str>,
) -> Option<String> {
    for item in &program.items {
        match item {
            Item::Fn(decl) => {
                if !span_contains(decl.body.span, cursor) {
                    continue;
                }
                let mut env = HashMap::new();
                for param in &decl.params {
                    if let Some(ty_name) = simple_type_name(&param.ty) {
                        env.insert(param.name.name.clone(), ty_name);
                    }
                }
                return infer_ident_type_in_block(
                    &decl.body,
                    cursor,
                    name,
                    current_impl_target,
                    &mut env,
                );
            }
            Item::Impl(decl) => {
                for method in &decl.methods {
                    if !span_contains(method.body.span, cursor) {
                        continue;
                    }
                    let mut env = HashMap::new();
                    for param in &method.params {
                        if let Some(ty_name) = simple_type_name(&param.ty) {
                            env.insert(param.name.name.clone(), ty_name);
                        }
                    }
                    env.insert("self".to_string(), decl.target.name.clone());
                    return infer_ident_type_in_block(
                        &method.body,
                        cursor,
                        name,
                        Some(decl.target.name.as_str()),
                        &mut env,
                    );
                }
            }
            _ => {}
        }
    }
    None
}

fn infer_ident_type_in_block(
    block: &Block,
    cursor: usize,
    target: &str,
    current_impl_target: Option<&str>,
    env: &mut HashMap<String, String>,
) -> Option<String> {
    if !span_contains(block.span, cursor) {
        return None;
    }
    for stmt in &block.stmts {
        if stmt.span.start > cursor {
            break;
        }
        if stmt.span.end <= cursor {
            record_stmt_binding(stmt, env, current_impl_target);
            continue;
        }
        match &stmt.kind {
            StmtKind::If {
                then_block,
                else_if,
                else_block,
                ..
            } => {
                if span_contains(then_block.span, cursor) {
                    return infer_ident_type_in_block(
                        then_block,
                        cursor,
                        target,
                        current_impl_target,
                        env,
                    )
                    .or_else(|| env.get(target).cloned());
                }
                for (_, block) in else_if {
                    if span_contains(block.span, cursor) {
                        return infer_ident_type_in_block(
                            block,
                            cursor,
                            target,
                            current_impl_target,
                            env,
                        )
                        .or_else(|| env.get(target).cloned());
                    }
                }
                if let Some(block) = else_block {
                    if span_contains(block.span, cursor) {
                        return infer_ident_type_in_block(
                            block,
                            cursor,
                            target,
                            current_impl_target,
                            env,
                        )
                        .or_else(|| env.get(target).cloned());
                    }
                }
            }
            StmtKind::Match { cases, .. } => {
                for (_, block) in cases {
                    if span_contains(block.span, cursor) {
                        return infer_ident_type_in_block(
                            block,
                            cursor,
                            target,
                            current_impl_target,
                            env,
                        )
                        .or_else(|| env.get(target).cloned());
                    }
                }
            }
            StmtKind::For { block, .. }
            | StmtKind::While { block, .. }
            | StmtKind::Transaction { block } => {
                if span_contains(block.span, cursor) {
                    return infer_ident_type_in_block(
                        block,
                        cursor,
                        target,
                        current_impl_target,
                        env,
                    )
                    .or_else(|| env.get(target).cloned());
                }
            }
            _ => {}
        }
        break;
    }
    env.get(target).cloned()
}

fn record_stmt_binding(
    stmt: &Stmt,
    env: &mut HashMap<String, String>,
    current_impl_target: Option<&str>,
) {
    match &stmt.kind {
        StmtKind::Let { name, ty, expr } | StmtKind::Var { name, ty, expr } => {
            if let Some(binding_ty) =
                infer_binding_type(ty.as_ref(), expr, env, current_impl_target)
            {
                env.insert(name.name.clone(), binding_ty);
            }
        }
        _ => {}
    }
}

fn infer_binding_type(
    ty: Option<&TypeRef>,
    expr: &Expr,
    env: &HashMap<String, String>,
    current_impl_target: Option<&str>,
) -> Option<String> {
    ty.and_then(simple_type_name)
        .or_else(|| infer_expr_type(expr, env, current_impl_target))
}

fn infer_expr_type(
    expr: &Expr,
    env: &HashMap<String, String>,
    current_impl_target: Option<&str>,
) -> Option<String> {
    match &expr.kind {
        ExprKind::StructLit { name, .. } => Some(name.name.clone()),
        ExprKind::Ident(ident) if ident.name == "self" => current_impl_target.map(str::to_string),
        ExprKind::Ident(ident) => env.get(&ident.name).cloned(),
        ExprKind::BangChain { expr, .. } | ExprKind::Await { expr } | ExprKind::Box { expr } => {
            infer_expr_type(expr, env, current_impl_target)
        }
        ExprKind::Coalesce { left, right } => infer_expr_type(left, env, current_impl_target)
            .or_else(|| infer_expr_type(right, env, current_impl_target)),
        _ => None,
    }
}

fn simple_type_name(ty: &TypeRef) -> Option<String> {
    match &ty.kind {
        TypeRefKind::Simple(name) => Some(name.name.clone()),
        TypeRefKind::Optional(inner) => simple_type_name(inner),
        TypeRefKind::Result { ok, .. } => simple_type_name(ok),
        _ => None,
    }
}

fn collect_impl_signatures_from_program(
    out: &mut Vec<(u8, String, usize, SignatureInfo)>,
    current_uri: &str,
    file_uri: &str,
    text: &str,
    program: &Program,
    method_name: &str,
    target_name: &str,
    method_kind: ImplMethodKind,
) {
    for item in &program.items {
        let Item::Impl(decl) = item else {
            continue;
        };
        if decl.target.name != target_name {
            continue;
        }
        for method in &decl.methods {
            if method.name.name != method_name || impl_method_kind(method) != method_kind {
                continue;
            }
            out.push((
                if file_uri == current_uri { 0 } else { 1 },
                file_uri.to_string(),
                method.span.start,
                signature_info_from_impl_method(method, text),
            ));
        }
    }
}

fn impl_method_kind(method: &fusec::ast::FnDecl) -> ImplMethodKind {
    if fn_decl_uses_ident(method, "self") {
        ImplMethodKind::Instance
    } else {
        ImplMethodKind::Associated
    }
}

fn fn_decl_uses_ident(decl: &fusec::ast::FnDecl, ident: &str) -> bool {
    decl.params
        .iter()
        .filter_map(|param| param.default.as_ref())
        .any(|expr| expr_uses_ident(expr, ident))
        || block_uses_ident(&decl.body, ident)
}

fn block_uses_ident(block: &Block, ident: &str) -> bool {
    block.stmts.iter().any(|stmt| stmt_uses_ident(stmt, ident))
}

fn stmt_uses_ident(stmt: &Stmt, ident: &str) -> bool {
    match &stmt.kind {
        StmtKind::Let { expr, .. } | StmtKind::Var { expr, .. } | StmtKind::Expr(expr) => {
            expr_uses_ident(expr, ident)
        }
        StmtKind::Assign { target, expr } => {
            expr_uses_ident(target, ident) || expr_uses_ident(expr, ident)
        }
        StmtKind::Return { expr } => expr
            .as_ref()
            .is_some_and(|expr| expr_uses_ident(expr, ident)),
        StmtKind::If {
            cond,
            then_block,
            else_if,
            else_block,
        } => {
            expr_uses_ident(cond, ident)
                || block_uses_ident(then_block, ident)
                || else_if.iter().any(|(cond, block)| {
                    expr_uses_ident(cond, ident) || block_uses_ident(block, ident)
                })
                || else_block
                    .as_ref()
                    .is_some_and(|block| block_uses_ident(block, ident))
        }
        StmtKind::Match { expr, cases } => {
            expr_uses_ident(expr, ident)
                || cases
                    .iter()
                    .any(|(_, block)| block_uses_ident(block, ident))
        }
        StmtKind::For { iter, block, .. } => {
            expr_uses_ident(iter, ident) || block_uses_ident(block, ident)
        }
        StmtKind::While { cond, block } => {
            expr_uses_ident(cond, ident) || block_uses_ident(block, ident)
        }
        StmtKind::Transaction { block } => block_uses_ident(block, ident),
        StmtKind::Break | StmtKind::Continue => false,
    }
}

fn expr_uses_ident(expr: &Expr, ident: &str) -> bool {
    match &expr.kind {
        ExprKind::Ident(name) => name.name == ident,
        ExprKind::Binary { left, right, .. } => {
            expr_uses_ident(left, ident) || expr_uses_ident(right, ident)
        }
        ExprKind::Unary { expr, .. } | ExprKind::Await { expr } | ExprKind::Box { expr } => {
            expr_uses_ident(expr, ident)
        }
        ExprKind::Call { callee, args, .. } => {
            expr_uses_ident(callee, ident)
                || args.iter().any(|arg| expr_uses_ident(&arg.value, ident))
        }
        ExprKind::Member { base, .. }
        | ExprKind::OptionalMember { base, .. }
        | ExprKind::Index { base, .. }
        | ExprKind::OptionalIndex { base, .. } => expr_uses_ident(base, ident),
        ExprKind::StructLit { fields, .. } => fields
            .iter()
            .any(|field| expr_uses_ident(&field.value, ident)),
        ExprKind::ListLit(items) => items.iter().any(|item| expr_uses_ident(item, ident)),
        ExprKind::MapLit(items) => items
            .iter()
            .any(|(key, value)| expr_uses_ident(key, ident) || expr_uses_ident(value, ident)),
        ExprKind::InterpString(parts) => parts.iter().any(|part| match part {
            fusec::ast::InterpPart::Expr(expr) => expr_uses_ident(expr, ident),
            _ => false,
        }),
        ExprKind::Coalesce { left, right } => {
            expr_uses_ident(left, ident) || expr_uses_ident(right, ident)
        }
        ExprKind::BangChain { expr, error } => {
            expr_uses_ident(expr, ident)
                || error
                    .as_ref()
                    .is_some_and(|error| expr_uses_ident(error, ident))
        }
        ExprKind::Spawn { block } => block_uses_ident(block, ident),
        ExprKind::HtmlIf {
            cond,
            then_children,
            else_if,
            else_children,
        } => {
            expr_uses_ident(cond, ident)
                || then_children
                    .iter()
                    .any(|child| expr_uses_ident(child, ident))
                || else_if.iter().any(|(cond, children)| {
                    expr_uses_ident(cond, ident)
                        || children.iter().any(|child| expr_uses_ident(child, ident))
                })
                || else_children
                    .iter()
                    .any(|child| expr_uses_ident(child, ident))
        }
        ExprKind::HtmlFor {
            iter,
            body_children,
            ..
        } => {
            expr_uses_ident(iter, ident)
                || body_children
                    .iter()
                    .any(|child| expr_uses_ident(child, ident))
        }
        ExprKind::Literal(_) => false,
    }
}

fn signature_info_from_impl_method(method: &fusec::ast::FnDecl, text: &str) -> SignatureInfo {
    SignatureInfo {
        label: render_impl_method_signature(method, text),
        params: render_impl_method_param_labels(method, text),
        documentation: method.doc.clone().map(|doc| doc.trim().to_string()),
    }
}

fn interface_stub_candidates(
    index: Option<&WorkspaceIndex>,
    uri: &str,
    text: &str,
    program: &Program,
    cursor: usize,
) -> Vec<(String, String, String)> {
    let Some(decl) = impl_decl_for_stub_completion(program, cursor) else {
        return Vec::new();
    };
    let Some(interface) = resolve_interface_decl(index, uri, text, program, &decl.interface) else {
        return Vec::new();
    };
    let implemented: HashSet<&str> = decl
        .methods
        .iter()
        .map(|method| method.name.name.as_str())
        .collect();
    interface
        .decl
        .members
        .iter()
        .filter(|member| !implemented.contains(member.name.name.as_str()))
        .map(|member| {
            (
                member.name.name.clone(),
                render_interface_member_signature(member, &interface.text),
                render_interface_member_stub(member, &interface.text, ""),
            )
        })
        .collect()
}

fn impl_decl_for_stub_completion(program: &Program, cursor: usize) -> Option<&ImplDecl> {
    let mut best: Option<(&ImplDecl, usize)> = None;
    for item in &program.items {
        let Item::Impl(decl) = item else {
            continue;
        };
        if !span_contains(decl.span, cursor)
            || decl
                .methods
                .iter()
                .any(|method| span_contains(method.body.span, cursor))
        {
            continue;
        }
        let size = decl.span.end.saturating_sub(decl.span.start);
        if best.map_or(true, |(_, best_size)| size < best_size) {
            best = Some((decl, size));
        }
    }
    best.map(|(decl, _)| decl)
}

/// Every call around the cursor, innermost first.
fn find_call_contexts(program: &Program, cursor: usize) -> Vec<CallContext> {
    let mut all = Vec::new();
    for item in &program.items {
        collect_call_context_item(item, cursor, &mut all);
    }
    all.sort_by(compare_call_contexts);
    all
}

fn collect_call_context_item(item: &Item, cursor: usize, best: &mut Vec<CallContext>) {
    match item {
        Item::Import(_) => {}
        Item::Type(decl) => {
            for field in &decl.fields {
                collect_call_context_type_ref(&field.ty, cursor, best);
                if let Some(default) = &field.default {
                    collect_call_context_expr(default, cursor, best);
                }
            }
        }
        Item::Enum(decl) => {
            for variant in &decl.variants {
                for ty in &variant.payload {
                    collect_call_context_type_ref(ty, cursor, best);
                }
            }
        }
        Item::Fn(decl) => {
            for param in &decl.params {
                collect_call_context_type_ref(&param.ty, cursor, best);
                if let Some(default) = &param.default {
                    collect_call_context_expr(default, cursor, best);
                }
            }
            if let Some(ret) = &decl.ret {
                collect_call_context_type_ref(ret, cursor, best);
            }
            collect_call_context_block(&decl.body, cursor, best);
        }
        Item::Service(decl) => {
            for route in &decl.routes {
                collect_call_context_type_ref(&route.ret_type, cursor, best);
                if let Some(body_ty) = &route.body_type {
                    collect_call_context_type_ref(body_ty, cursor, best);
                }
                if let Some(form_ty) = &route.form_type {
                    collect_call_context_type_ref(form_ty, cursor, best);
                }
                collect_call_context_block(&route.body, cursor, best);
            }
        }
        Item::Config(decl) => {
            for field in &decl.fields {
                collect_call_context_type_ref(&field.ty, cursor, best);
                collect_call_context_expr(&field.value, cursor, best);
            }
        }
        Item::Component(decl) => collect_call_context_block(&decl.body, cursor, best),
        Item::App(decl) => collect_call_context_block(&decl.body, cursor, best),
        Item::Migration(decl) => collect_call_context_block(&decl.body, cursor, best),
        Item::Test(decl) => collect_call_context_block(&decl.body, cursor, best),
        Item::Interface(_) | Item::Impl(_) => {}
    }
}

fn collect_call_context_block(block: &Block, cursor: usize, best: &mut Vec<CallContext>) {
    if !span_contains(block.span, cursor) {
        return;
    }
    for stmt in &block.stmts {
        collect_call_context_stmt(stmt, cursor, best);
    }
}

fn collect_call_context_stmt(stmt: &Stmt, cursor: usize, best: &mut Vec<CallContext>) {
    if !span_contains(stmt.span, cursor) {
        return;
    }
    match &stmt.kind {
        StmtKind::Let { ty, expr, .. } | StmtKind::Var { ty, expr, .. } => {
            if let Some(ty) = ty {
                collect_call_context_type_ref(ty, cursor, best);
            }
            collect_call_context_expr(expr, cursor, best);
        }
        StmtKind::Assign { target, expr } => {
            collect_call_context_expr(target, cursor, best);
            collect_call_context_expr(expr, cursor, best);
        }
        StmtKind::Return { expr } => {
            if let Some(expr) = expr {
                collect_call_context_expr(expr, cursor, best);
            }
        }
        StmtKind::If {
            cond,
            then_block,
            else_if,
            else_block,
        } => {
            collect_call_context_expr(cond, cursor, best);
            collect_call_context_block(then_block, cursor, best);
            for (cond, block) in else_if {
                collect_call_context_expr(cond, cursor, best);
                collect_call_context_block(block, cursor, best);
            }
            if let Some(block) = else_block {
                collect_call_context_block(block, cursor, best);
            }
        }
        StmtKind::Match { expr, cases } => {
            collect_call_context_expr(expr, cursor, best);
            for (_, block) in cases {
                collect_call_context_block(block, cursor, best);
            }
        }
        StmtKind::For { iter, block, .. } => {
            collect_call_context_expr(iter, cursor, best);
            collect_call_context_block(block, cursor, best);
        }
        StmtKind::While { cond, block } => {
            collect_call_context_expr(cond, cursor, best);
            collect_call_context_block(block, cursor, best);
        }
        StmtKind::Transaction { block } => collect_call_context_block(block, cursor, best),
        StmtKind::Expr(expr) => collect_call_context_expr(expr, cursor, best),
        StmtKind::Break | StmtKind::Continue => {}
    }
}

fn collect_call_context_expr(expr: &Expr, cursor: usize, best: &mut Vec<CallContext>) {
    if !span_contains(expr.span, cursor) {
        return;
    }
    match &expr.kind {
        ExprKind::Call { callee, args, .. } => {
            consider_call_context(best, expr.span, callee, args, cursor);
            collect_call_context_expr(callee, cursor, best);
            for arg in args {
                collect_call_context_expr(&arg.value, cursor, best);
            }
        }
        ExprKind::Binary { left, right, .. } => {
            collect_call_context_expr(left, cursor, best);
            collect_call_context_expr(right, cursor, best);
        }
        ExprKind::Unary { expr, .. } | ExprKind::Await { expr } | ExprKind::Box { expr } => {
            collect_call_context_expr(expr, cursor, best);
        }
        ExprKind::Member { base, .. } | ExprKind::OptionalMember { base, .. } => {
            collect_call_context_expr(base, cursor, best);
        }
        ExprKind::Index { base, index } | ExprKind::OptionalIndex { base, index } => {
            collect_call_context_expr(base, cursor, best);
            collect_call_context_expr(index, cursor, best);
        }
        ExprKind::StructLit { name, fields } => {
            let args = fields
                .iter()
                .map(|field| ArgInfo {
                    name: Some(field.name.name.clone()),
                    span: field.span,
                    value_is_ident: false,
                })
                .collect();
            consider_call_target(best, expr.span, struct_lit_call_target(name), args, cursor);
            for field in fields {
                collect_call_context_expr(&field.value, cursor, best);
            }
        }
        ExprKind::ListLit(items) => {
            for item in items {
                collect_call_context_expr(item, cursor, best);
            }
        }
        ExprKind::MapLit(items) => {
            for (key, value) in items {
                collect_call_context_expr(key, cursor, best);
                collect_call_context_expr(value, cursor, best);
            }
        }
        ExprKind::InterpString(parts) => {
            for part in parts {
                if let fusec::ast::InterpPart::Expr(expr) = part {
                    collect_call_context_expr(expr, cursor, best);
                }
            }
        }
        ExprKind::Coalesce { left, right } => {
            collect_call_context_expr(left, cursor, best);
            collect_call_context_expr(right, cursor, best);
        }
        ExprKind::BangChain { expr, error } => {
            collect_call_context_expr(expr, cursor, best);
            if let Some(error) = error {
                collect_call_context_expr(error, cursor, best);
            }
        }
        ExprKind::Spawn { block } => collect_call_context_block(block, cursor, best),
        ExprKind::HtmlIf {
            cond,
            then_children,
            else_if,
            else_children,
        } => {
            collect_call_context_expr(cond, cursor, best);
            for child in then_children {
                collect_call_context_expr(child, cursor, best);
            }
            for (branch_cond, branch_children) in else_if {
                collect_call_context_expr(branch_cond, cursor, best);
                for child in branch_children {
                    collect_call_context_expr(child, cursor, best);
                }
            }
            for child in else_children {
                collect_call_context_expr(child, cursor, best);
            }
        }
        ExprKind::HtmlFor {
            iter,
            body_children,
            ..
        } => {
            collect_call_context_expr(iter, cursor, best);
            for child in body_children {
                collect_call_context_expr(child, cursor, best);
            }
        }
        ExprKind::Literal(_) | ExprKind::Ident(_) => {}
    }
}

fn collect_call_context_type_ref(ty: &TypeRef, cursor: usize, best: &mut Vec<CallContext>) {
    if !span_contains(ty.span, cursor) {
        return;
    }
    match &ty.kind {
        TypeRefKind::Simple(_) => {}
        TypeRefKind::Generic { args, .. } => {
            for arg in args {
                collect_call_context_type_ref(arg, cursor, best);
            }
        }
        TypeRefKind::Optional(inner) => collect_call_context_type_ref(inner, cursor, best),
        TypeRefKind::Result { ok, err } => {
            collect_call_context_type_ref(ok, cursor, best);
            if let Some(err) = err {
                collect_call_context_type_ref(err, cursor, best);
            }
        }
        TypeRefKind::Refined { args, .. } => {
            for arg in args {
                collect_call_context_expr(arg, cursor, best);
            }
        }
    }
}

fn consider_call_context(
    best: &mut Vec<CallContext>,
    span: Span,
    callee: &Expr,
    args: &[CallArg],
    cursor: usize,
) {
    let target = match &callee.kind {
        ExprKind::Ident(ident) => SignatureTarget::Ident {
            name: ident.name.clone(),
            span: ident.span,
        },
        ExprKind::Member { base, name } | ExprKind::OptionalMember { base, name } => {
            let (base, base_span) = match &base.kind {
                ExprKind::Ident(base_ident) => {
                    (Some(base_ident.name.clone()), Some(base_ident.span))
                }
                _ => (None, None),
            };
            SignatureTarget::Member {
                base,
                base_span,
                name: name.name.clone(),
                span: name.span,
            }
        }
        _ => SignatureTarget::Other { span: callee.span },
    };
    consider_call_target(best, span, target, call_args_info(args), cursor);
}

fn consider_call_target(
    best: &mut Vec<CallContext>,
    span: Span,
    target: SignatureTarget,
    args: Vec<ArgInfo>,
    cursor: usize,
) {
    best.push(CallContext {
        span,
        target,
        active_arg: call_active_argument(&args, cursor),
        args,
    });
}

/// Orders call contexts so the most specific one comes first: the smallest call, then the
/// simpler target, then the shorter and alphabetically earlier name.
fn compare_call_contexts(candidate: &CallContext, current: &CallContext) -> std::cmp::Ordering {
    let span_len = |ctx: &CallContext| ctx.span.end.saturating_sub(ctx.span.start);
    let target_len = |ctx: &CallContext| {
        let span = signature_target_span(&ctx.target);
        span.end.saturating_sub(span.start)
    };
    span_len(candidate)
        .cmp(&span_len(current))
        .then_with(|| {
            signature_target_rank(&candidate.target).cmp(&signature_target_rank(&current.target))
        })
        .then_with(|| target_len(candidate).cmp(&target_len(current)))
        .then_with(|| {
            signature_target_name(&candidate.target)
                .to_lowercase()
                .cmp(&signature_target_name(&current.target).to_lowercase())
        })
}

fn call_active_argument(args: &[ArgInfo], cursor: usize) -> usize {
    if args.is_empty() {
        return 0;
    }
    if cursor <= args[0].span.start {
        return 0;
    }
    for (idx, arg) in args.iter().enumerate() {
        if cursor <= arg.span.end {
            return idx;
        }
        if let Some(next) = args.get(idx + 1) {
            if cursor < next.span.start {
                return idx + 1;
            }
        }
    }
    args.len()
}

#[derive(Clone)]
struct CompletionCandidate {
    kind: u32,
    detail: Option<String>,
    insert_text: Option<String>,
    sort_group: u8,
    /// Sub-rank within sort_group 2 (external workspace symbols):
    /// 0 = symbol is in a module directly imported by the current file (locality-adjacent),
    /// 1 = symbol is only transitively reachable (not directly imported).
    /// Always 0 for other sort groups.
    locality: u8,
}

pub(crate) fn handle_completion(
    state: &mut LspState,
    obj: &BTreeMap<String, JsonValue>,
) -> JsonValue {
    let Some((uri, line, character)) = extract_position(obj) else {
        return completion_list_json(Vec::new());
    };
    let Some(text) = load_text_for_uri(state, &uri) else {
        return completion_list_json(Vec::new());
    };
    let offsets = line_offsets(&text);
    let offset = line_col_to_offset(&text, &offsets, line, character);
    if let Some(items) = import_path_completion_items(&uri, &text, &offsets, offset) {
        return completion_list_json(items);
    }
    let prefix_start = completion_ident_start(&text, offset);
    let prefix = text.get(prefix_start..offset).unwrap_or_default();
    let member_base = completion_member_base(&text, prefix_start);
    let (program, _parse_diags) = parse_source(&text);
    let index = build_workspace_index_cached(state, &uri);
    let current_container = completion_callable_name_at_cursor(&program, offset)
        .or_else(|| index.and_then(|index| completion_container_name(index, &uri, offset)));
    let directly_imported = index.and_then(|idx| idx.imported_module_uris.get(uri.as_str()));
    let transitive_depth = index.and_then(|idx| idx.transitive_import_depth.get(uri.as_str()));
    let in_html_context = cursor_in_html_context(&program, offset);
    let slot_component = component_call_at_cursor(&program, offset);
    let db_string_method = db_string_arg_method_at(&text, offset);
    let after_at = prefix_start > 0 && text.as_bytes().get(prefix_start - 1).copied() == Some(b'@');
    let mut candidates: HashMap<String, CompletionCandidate> = HashMap::new();

    // If cursor is inside a DB method's string argument, offer table or column completions.
    if let Some(method) = db_string_method {
        if method == "join_condition" {
            // Offer "table.column" references for join condition args (2nd/3rd arg).
            let schema = fusec::sema::db_schema::DbSchema::from_programs(std::iter::once(&program));
            for table in schema.table_names() {
                for col in schema.columns_for_table(table) {
                    let col_ref = format!("{}.{}", table, col.name);
                    upsert_completion_candidate(
                        &mut candidates,
                        &col_ref,
                        9,
                        Some("column ref".to_string()),
                        0,
                        0,
                    );
                }
            }
            // Fallback: if schema has no column info, offer bare table names.
            if !schema.is_populated() {
                let tables = collect_db_table_names(&program);
                for table in &tables {
                    upsert_completion_candidate(
                        &mut candidates,
                        table,
                        9,
                        Some("table".to_string()),
                        0,
                        0,
                    );
                }
            }
        } else {
            let tables = collect_db_table_names(&program);
            for table in &tables {
                upsert_completion_candidate(
                    &mut candidates,
                    table,
                    9,
                    Some("db table".to_string()),
                    0,
                    0,
                );
            }
        }
    }

    // Inside a call's argument list, offer `name = ` for the parameters not yet given.
    if member_base.is_none() {
        for (name, detail) in
            named_argument_candidates(index, &uri, &text, &program, &offsets, offset, prefix_start)
        {
            upsert_completion_candidate_with_insert(
                &mut candidates,
                &format!("{name} ="),
                5,
                Some(detail),
                Some(format!("{name} = ")),
                0,
                0,
            );
        }
    }

    // If cursor is in a slot-fill context, offer slot names with ": " insert suffix.
    if let Some(ref comp_name) = slot_component {
        let slots = slot_decls_for_component(&program, comp_name);
        for (slot_name, slot_ty) in &slots {
            let detail = slot_ty
                .as_deref()
                .map(|t| format!("slot {t}"))
                .unwrap_or_else(|| "slot".to_string());
            let insert = format!("{slot_name}: ");
            upsert_completion_candidate_with_insert(
                &mut candidates,
                slot_name,
                5,
                Some(detail),
                Some(insert),
                0,
                0,
            );
        }
    }

    if let Some(base) = member_base {
        if let Some(index) = index {
            // A web asset import (RFC 0024) has three `String` fields.
            let asset_detail = web_asset_import_detail(&base);
            if index
                .defs
                .iter()
                .any(|def| def.uri == uri && def.def.name == base && def.def.detail == asset_detail)
            {
                for field in ["url", "integrity", "text"] {
                    upsert_completion_candidate(
                        &mut candidates,
                        field,
                        5,
                        Some("String".to_string()),
                        0,
                        0,
                    );
                }
            }
            for name in index.alias_exports_for_module(&uri, &base) {
                let mut kind = 3u32;
                let mut detail = None;
                if let Some(def) = index
                    .defs
                    .iter()
                    .find(|def| def.def.name == name && is_exported_def_kind(def.def.kind))
                {
                    kind = completion_kind_for_symbol_kind(def.def.kind);
                    if !def.def.detail.is_empty() {
                        detail = Some(def.def.detail.clone());
                    }
                }
                upsert_completion_candidate(&mut candidates, &name, kind, detail, 0, 0);
            }
        }
        for method in builtin_receiver_methods(&base) {
            upsert_completion_candidate(
                &mut candidates,
                method,
                2,
                Some(format!("{base} builtin")),
                0,
                0,
            );
        }
    } else {
        if let Some(index) = index {
            for def in &index.defs {
                // Skip import-binding defs in external files: the original def in the
                // source module will be iterated separately and carries the correct
                // locality.  Keeping the external import def would give a misleadingly
                // low locality (0) because the intermediary file is directly imported,
                // masking the fact that the true origin is only transitively reachable.
                if def.uri != uri && def.def.detail.starts_with("import ") {
                    continue;
                }
                let (sort_group, locality) = completion_symbol_sort_group(
                    def,
                    &uri,
                    current_container.as_deref(),
                    directly_imported,
                    transitive_depth,
                );
                let kind = completion_kind_for_symbol_kind(def.def.kind);
                let detail = if def.def.detail.is_empty() {
                    None
                } else {
                    Some(def.def.detail.clone())
                };
                upsert_completion_candidate(
                    &mut candidates,
                    &def.def.name,
                    kind,
                    detail,
                    sort_group,
                    locality,
                );
            }
        }
        for (label, detail, insert_text) in
            interface_stub_candidates(index, &uri, &text, &program, offset)
        {
            upsert_completion_candidate_with_insert(
                &mut candidates,
                &label,
                3,
                Some(detail),
                Some(insert_text),
                0,
                0,
            );
        }
        for builtin in COMPLETION_BUILTIN_RECEIVERS {
            upsert_completion_candidate(
                &mut candidates,
                builtin,
                9,
                Some("builtin namespace".to_string()),
                3,
                0,
            );
        }
        for builtin in COMPLETION_BUILTIN_FUNCTIONS {
            upsert_completion_candidate(
                &mut candidates,
                builtin,
                3,
                Some("builtin function".to_string()),
                3,
                0,
            );
        }
        for builtin in COMPLETION_BUILTIN_TYPES {
            upsert_completion_candidate(
                &mut candidates,
                builtin,
                22,
                Some("builtin type".to_string()),
                3,
                0,
            );
        }
        if in_html_context {
            for tag in fusec::html_tags::all_html_tags() {
                upsert_completion_candidate(
                    &mut candidates,
                    tag,
                    3,
                    Some("html tag builtin".to_string()),
                    3,
                    0,
                );
            }
            for attr in HX_ATTRS {
                upsert_completion_candidate(
                    &mut candidates,
                    attr,
                    10,
                    Some("htmx attribute".to_string()),
                    3,
                    0,
                );
            }
        }
        if after_at {
            for ann in ROUTE_ANNOTATIONS {
                upsert_completion_candidate(
                    &mut candidates,
                    ann,
                    14,
                    Some("route annotation".to_string()),
                    0,
                    0,
                );
            }
        }
        for keyword in COMPLETION_KEYWORDS {
            upsert_completion_candidate(&mut candidates, keyword, 14, None, 4, 0);
        }
        // `Ok(x)` / `Err(x)` build a `Result` (RFC 0019).
        for literal in ["true", "false", "null", "Ok", "Err"] {
            upsert_completion_candidate(&mut candidates, literal, 14, None, 4, 0);
        }
    }

    let mut entries: Vec<(String, CompletionCandidate)> = candidates
        .into_iter()
        .filter_map(|(label, mut candidate)| {
            let quality = completion_label_matches(&label, prefix)?;
            if quality > 0 {
                // Subsequence-only match: push to bottom of sort order.
                candidate.sort_group = candidate.sort_group.max(2);
                candidate.locality = 7;
            }
            Some((label, candidate))
        })
        .collect();
    entries.sort_by(|(left_label, left), (right_label, right)| {
        left.sort_group
            .cmp(&right.sort_group)
            .then_with(|| left.locality.cmp(&right.locality))
            .then_with(|| left_label.to_lowercase().cmp(&right_label.to_lowercase()))
            .then_with(|| left_label.cmp(right_label))
    });
    if entries.len() > 256 {
        entries.truncate(256);
    }
    let items = entries
        .into_iter()
        .map(|(label, candidate)| {
            completion_item_json(
                &label,
                candidate.kind,
                candidate.detail.as_deref(),
                candidate.insert_text.as_deref(),
                candidate.sort_group,
                candidate.locality,
            )
        })
        .collect();
    completion_list_json(items)
}

/// Parameters that a call may still name at the cursor, as `(name, "name: Type")`. Calls to a
/// function written in FUSE qualify, and so do builtins listed in `builtin_sigs.rs` (RFC 0023);
/// other builtins take positional arguments only.
fn named_argument_candidates(
    index: Option<&WorkspaceIndex>,
    uri: &str,
    text: &str,
    program: &Program,
    offsets: &[usize],
    offset: usize,
    prefix_start: usize,
) -> Vec<(String, String)> {
    let Some(call) = find_call_contexts(program, offset).into_iter().next() else {
        return Vec::new();
    };
    let target_end = signature_target_span(&call.target).end;
    let inside_parens = offset < call.span.end
        && text
            .get(target_end..offset)
            .is_some_and(|between| between.contains('('));
    if !inside_parens {
        return Vec::new();
    }
    // The cursor must be where a new argument could start, or in the bare identifier being typed.
    let enclosing = call
        .args
        .iter()
        .position(|arg| arg.span.start <= offset && offset <= arg.span.end);
    if let Some(pos) = enclosing {
        let arg = &call.args[pos];
        if arg.name.is_some() || !arg.value_is_ident || arg.span.end != offset {
            return Vec::new();
        }
    }
    let signature =
        interface_signature_candidates_for_target(index, uri, text, program, offset, &call.target)
            .into_iter()
            .next()
            .or_else(|| {
                signature_def_for_symbol_ref(
                    index,
                    uri,
                    offsets,
                    signature_target_span(&call.target),
                )
                .and_then(|def| signature_info_from_workspace_def(&def))
            })
            .or_else(|| builtin_named_signature(&call.target));
    let Some(signature) = signature else {
        return Vec::new();
    };
    let given: HashSet<&str> = call
        .args
        .iter()
        .filter_map(|arg| arg.name.as_deref())
        .collect();
    let positional = call
        .args
        .iter()
        .enumerate()
        .filter(|(pos, arg)| {
            arg.name.is_none() && arg.span.end <= prefix_start && Some(*pos) != enclosing
        })
        .count();
    signature
        .params
        .iter()
        .skip(positional)
        .map(|label| (signature_param_name(label).to_string(), label.clone()))
        .filter(|(name, _)| name != "self" && !given.contains(name.as_str()))
        .collect()
}

/// Completes the path of `import Name from "<cursor>"` from the files next to the importing file
/// (relative paths only): module files without their extension, directories, and the asset kinds
/// an import accepts (`.md`, `.json`, `.css`, `.js`, `.mjs`, `.svg`). `None` when the cursor is not
/// in such a path, so ordinary completion applies.
fn import_path_completion_items(
    uri: &str,
    text: &str,
    offsets: &[usize],
    offset: usize,
) -> Option<Vec<JsonValue>> {
    let line_start = text.get(..offset)?.rfind('\n').map_or(0, |pos| pos + 1);
    let before = text.get(line_start..offset)?;
    if !before.trim_start().starts_with("import ") {
        return None;
    }
    let quote = before.rfind('"')?;
    if !before[..quote].trim_end().ends_with(" from") {
        return None;
    }
    let typed = &before[quote + 1..];
    let (dir_part, name_prefix) = match typed.rfind('/') {
        Some(pos) => (&typed[..=pos], &typed[pos + 1..]),
        None => ("", typed),
    };
    let name_start = offset - name_prefix.len();
    let (start_line, start_col) = offset_to_line_col(offsets, name_start);
    let (end_line, end_col) = offset_to_line_col(offsets, offset);
    let range = {
        let position = |line: usize, col: usize| {
            let mut map = BTreeMap::new();
            map.insert("line".to_string(), JsonValue::Number(line as f64));
            map.insert("character".to_string(), JsonValue::Number(col as f64));
            JsonValue::Object(map)
        };
        let mut map = BTreeMap::new();
        map.insert("start".to_string(), position(start_line, start_col));
        map.insert("end".to_string(), position(end_line, end_col));
        JsonValue::Object(map)
    };
    let item = |label: &str, new_text: &str, kind: u32, detail: &str| {
        let mut map = BTreeMap::new();
        map.insert("label".to_string(), JsonValue::String(label.to_string()));
        map.insert("kind".to_string(), JsonValue::Number(kind as f64));
        map.insert("detail".to_string(), JsonValue::String(detail.to_string()));
        map.insert(
            "sortText".to_string(),
            JsonValue::String(format!("{}_{label}", if kind == 19 { 0 } else { 1 })),
        );
        let mut edit = BTreeMap::new();
        edit.insert("range".to_string(), range.clone());
        edit.insert(
            "newText".to_string(),
            JsonValue::String(new_text.to_string()),
        );
        map.insert("textEdit".to_string(), JsonValue::Object(edit));
        JsonValue::Object(map)
    };
    if dir_part.is_empty() {
        // Only relative paths are completed; start one with `./`.
        if name_prefix.is_empty() || name_prefix.starts_with('.') {
            return Some(vec![item("./", "./", 19, "directory")]);
        }
        return None;
    }
    if !(dir_part.starts_with("./") || dir_part.starts_with("../")) {
        return None;
    }
    let importer = uri_to_path(uri)?;
    let dir = importer.parent()?.join(dir_part);
    let mut items = Vec::new();
    for entry in std::fs::read_dir(&dir).ok()?.flatten() {
        let path = entry.path();
        let file_name = entry.file_name().to_string_lossy().to_string();
        if file_name.starts_with('.') || !file_name.starts_with(name_prefix) {
            continue;
        }
        if path.is_dir() {
            if matches!(file_name.as_str(), "target" | "node_modules") {
                continue;
            }
            let with_slash = format!("{file_name}/");
            items.push(item(&with_slash, &with_slash, 19, "directory"));
            continue;
        }
        if path == importer {
            continue;
        }
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("fuse") => {
                let stem = path.file_stem()?.to_string_lossy().to_string();
                if stem.starts_with(name_prefix) {
                    items.push(item(&stem, &stem, 9, "module"));
                }
            }
            Some("md" | "json" | "css" | "js" | "mjs" | "svg") => {
                items.push(item(&file_name, &file_name, 17, "asset"));
            }
            _ => {}
        }
    }
    items.sort_by_key(|item| match item {
        JsonValue::Object(map) => match map.get("sortText") {
            Some(JsonValue::String(text)) => text.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    });
    Some(items)
}

fn completion_item_json(
    label: &str,
    kind: u32,
    detail: Option<&str>,
    insert_text: Option<&str>,
    sort_group: u8,
    locality: u8,
) -> JsonValue {
    let mut item = BTreeMap::new();
    item.insert("label".to_string(), JsonValue::String(label.to_string()));
    item.insert("kind".to_string(), JsonValue::Number(kind as f64));
    if let Some(detail) = detail {
        item.insert("detail".to_string(), JsonValue::String(detail.to_string()));
    }
    if let Some(insert_text) = insert_text {
        item.insert(
            "insertText".to_string(),
            JsonValue::String(insert_text.to_string()),
        );
    }
    // For external workspace symbols (group 02), embed the locality sub-rank so that
    // symbols from directly-imported modules ("02_0_…") sort before symbols from
    // transitively-imported modules ("02_1_…"), while both still start with "02_".
    let sort_text = if sort_group == 2 {
        format!("02_{locality}_{}", label.to_lowercase())
    } else {
        format!("{sort_group:02}_{}", label.to_lowercase())
    };
    item.insert("sortText".to_string(), JsonValue::String(sort_text));
    JsonValue::Object(item)
}

fn completion_list_json(items: Vec<JsonValue>) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("isIncomplete".to_string(), JsonValue::Bool(false));
    out.insert("items".to_string(), JsonValue::Array(items));
    JsonValue::Object(out)
}

fn upsert_completion_candidate(
    candidates: &mut HashMap<String, CompletionCandidate>,
    label: &str,
    kind: u32,
    detail: Option<String>,
    sort_group: u8,
    locality: u8,
) {
    upsert_completion_candidate_with_insert(
        candidates, label, kind, detail, None, sort_group, locality,
    );
}

fn upsert_completion_candidate_with_insert(
    candidates: &mut HashMap<String, CompletionCandidate>,
    label: &str,
    kind: u32,
    detail: Option<String>,
    insert_text: Option<String>,
    sort_group: u8,
    locality: u8,
) {
    use std::collections::hash_map::Entry;
    match candidates.entry(label.to_string()) {
        Entry::Vacant(slot) => {
            slot.insert(CompletionCandidate {
                kind,
                detail,
                insert_text,
                sort_group,
                locality,
            });
        }
        Entry::Occupied(mut slot) => {
            let existing = slot.get();
            let is_better = sort_group < existing.sort_group
                || (sort_group == existing.sort_group && locality < existing.locality);
            if is_better {
                slot.insert(CompletionCandidate {
                    kind,
                    detail,
                    insert_text,
                    sort_group,
                    locality,
                });
                return;
            }
            if sort_group == existing.sort_group && locality == existing.locality {
                let existing = slot.get_mut();
                if existing.detail.is_none() && detail.is_some() {
                    existing.detail = detail;
                    existing.kind = kind;
                }
                if existing.insert_text.is_none() && insert_text.is_some() {
                    existing.insert_text = insert_text;
                }
            }
        }
    }
}

/// Returns `Some(0)` for a prefix match, `Some(1)` for a subsequence-only match,
/// or `None` if the label does not match the prefix at all.
fn completion_label_matches(label: &str, prefix: &str) -> Option<u8> {
    if prefix.is_empty() {
        return Some(0);
    }
    let label_lower = label.to_lowercase();
    let prefix_lower = prefix.to_lowercase();
    if label_lower.starts_with(&prefix_lower) {
        return Some(0);
    }
    // Subsequence fallback: every char of prefix must appear in order in label.
    let mut label_iter = label_lower.chars();
    let mut all_matched = true;
    for pc in prefix_lower.chars() {
        if label_iter.find(|&lc| lc == pc).is_none() {
            all_matched = false;
            break;
        }
    }
    if all_matched { Some(1) } else { None }
}

fn completion_ident_start(text: &str, offset: usize) -> usize {
    let bytes = text.as_bytes();
    let mut pos = offset.min(bytes.len());
    while pos > 0 && is_ident_byte(bytes[pos - 1]) {
        pos -= 1;
    }
    pos
}

fn completion_member_base(text: &str, prefix_start: usize) -> Option<String> {
    if prefix_start == 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let dot = prefix_start - 1;
    if bytes.get(dot).copied() != Some(b'.') {
        return None;
    }
    let mut end = dot;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    completion_receiver_base(text, end)
}

fn is_ident_byte(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphanumeric()
}

fn completion_receiver_base(text: &str, end: usize) -> Option<String> {
    let bytes = text.as_bytes();
    let end = completion_skip_ws_left(bytes, end);
    if end == 0 {
        return None;
    }
    let tail = bytes[end - 1];

    if is_ident_byte(tail) {
        let mut start = end;
        while start > 0 && is_ident_byte(bytes[start - 1]) {
            start -= 1;
        }
        if start == end {
            return None;
        }
        let ident = text[start..end].to_string();
        let left = completion_skip_ws_left(bytes, start);
        if left > 0 && bytes[left - 1] == b'.' {
            return completion_receiver_base(text, left - 1);
        }
        return Some(ident);
    }

    if tail == b')' {
        let open = completion_find_matching_left(bytes, end - 1, b'(', b')')?;
        let callee_end = completion_skip_ws_left(bytes, open);
        if callee_end == 0 {
            return None;
        }
        let mut callee_start = callee_end;
        while callee_start > 0 && is_ident_byte(bytes[callee_start - 1]) {
            callee_start -= 1;
        }
        if callee_start == callee_end {
            return None;
        }
        let left = completion_skip_ws_left(bytes, callee_start);
        if left == 0 || bytes[left - 1] != b'.' {
            return None;
        }
        return completion_receiver_base(text, left - 1);
    }

    if tail == b']' {
        let open = completion_find_matching_left(bytes, end - 1, b'[', b']')?;
        return completion_receiver_base(text, open);
    }

    None
}

fn completion_skip_ws_left(bytes: &[u8], mut pos: usize) -> usize {
    while pos > 0 && bytes[pos - 1].is_ascii_whitespace() {
        pos -= 1;
    }
    pos
}

fn completion_find_matching_left(
    bytes: &[u8],
    close_idx: usize,
    open_char: u8,
    close_char: u8,
) -> Option<usize> {
    let mut depth = 0usize;
    let mut idx = close_idx + 1;
    while idx > 0 {
        idx -= 1;
        let ch = bytes[idx];
        if ch == close_char {
            depth += 1;
            continue;
        }
        if ch == open_char {
            if depth == 0 {
                return None;
            }
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn completion_container_name(index: &WorkspaceIndex, uri: &str, offset: usize) -> Option<String> {
    let mut best: Option<(&WorkspaceDef, usize)> = None;
    for def in &index.defs {
        if def.uri != uri || !is_callable_def_kind(def.def.kind) {
            continue;
        }
        if !span_contains(def.def.span, offset) {
            continue;
        }
        let size = def.def.span.end.saturating_sub(def.def.span.start);
        if best.map_or(true, |(_, best_size)| size < best_size) {
            best = Some((def, size));
        }
    }
    best.map(|(def, _)| def.def.name.clone())
}

fn completion_callable_name_at_cursor(program: &Program, cursor: usize) -> Option<String> {
    let mut best: Option<(String, usize)> = None;

    for item in &program.items {
        match item {
            Item::Fn(decl) => {
                if span_contains(decl.body.span, cursor) {
                    let size = decl.body.span.end.saturating_sub(decl.body.span.start);
                    if best
                        .as_ref()
                        .map_or(true, |(_, best_size)| size < *best_size)
                    {
                        best = Some((decl.name.name.clone(), size));
                    }
                }
            }
            Item::Service(decl) => {
                for route in &decl.routes {
                    if span_contains(route.body.span, cursor) {
                        let size = route.body.span.end.saturating_sub(route.body.span.start);
                        if best
                            .as_ref()
                            .map_or(true, |(_, best_size)| size < *best_size)
                        {
                            best = Some((decl.name.name.clone(), size));
                        }
                    }
                }
            }
            Item::App(decl) => {
                if span_contains(decl.body.span, cursor) {
                    let size = decl.body.span.end.saturating_sub(decl.body.span.start);
                    if best
                        .as_ref()
                        .map_or(true, |(_, best_size)| size < *best_size)
                    {
                        best = Some((decl.name.value.clone(), size));
                    }
                }
            }
            Item::Migration(decl) => {
                if span_contains(decl.body.span, cursor) {
                    let size = decl.body.span.end.saturating_sub(decl.body.span.start);
                    if best
                        .as_ref()
                        .map_or(true, |(_, best_size)| size < *best_size)
                    {
                        best = Some((decl.name.clone(), size));
                    }
                }
            }
            Item::Test(decl) => {
                if span_contains(decl.body.span, cursor) {
                    let size = decl.body.span.end.saturating_sub(decl.body.span.start);
                    if best
                        .as_ref()
                        .map_or(true, |(_, best_size)| size < *best_size)
                    {
                        best = Some((decl.name.value.clone(), size));
                    }
                }
            }
            Item::Component(decl) => {
                if span_contains(decl.body.span, cursor) {
                    let size = decl.body.span.end.saturating_sub(decl.body.span.start);
                    if best
                        .as_ref()
                        .map_or(true, |(_, best_size)| size < *best_size)
                    {
                        best = Some((decl.name.name.clone(), size));
                    }
                }
            }
            Item::Import(_)
            | Item::Type(_)
            | Item::Enum(_)
            | Item::Config(_)
            | Item::Interface(_)
            | Item::Impl(_) => {}
        }
    }

    best.map(|(name, _)| name)
}

/// Returns `(sort_group, locality)`.
/// `sort_group` follows the standard 00–04 ranking bands.
/// `locality` is only meaningful when `sort_group == 2`:
///   0 = symbol's module is directly imported by the current file (locality-adjacent),
///   1..=6 = BFS distance through the import graph (clamped at 6),
///   7 = not reachable via the import graph.
fn completion_symbol_sort_group(
    def: &WorkspaceDef,
    uri: &str,
    container: Option<&str>,
    directly_imported: Option<&std::collections::HashSet<String>>,
    transitive_depth: Option<&std::collections::HashMap<String, u8>>,
) -> (u8, u8) {
    if def.uri != uri {
        let locality = if let Some(&depth) = transitive_depth.and_then(|m| m.get(&def.uri)) {
            depth.min(6)
        } else if directly_imported.is_some_and(|set| set.contains(&def.uri)) {
            0
        } else {
            7
        };
        return (2, locality);
    }
    if is_lexical_local_symbol(&def.def) {
        if container.is_some_and(|name| def.def.container.as_deref() == Some(name)) {
            return (0, 0);
        }
        return (1, 0);
    }
    (1, 0)
}

/// Returns true when `cursor` is inside a Component or App body — the contexts where
/// HTML tag names are valid call targets.  Outside these bodies, HTML tag completions
/// add noise without being useful.
fn cursor_in_html_context(program: &Program, cursor: usize) -> bool {
    for item in &program.items {
        match item {
            Item::Component(decl) => {
                if span_contains(decl.body.span, cursor) {
                    return true;
                }
            }
            Item::App(decl) => {
                if span_contains(decl.body.span, cursor) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn is_lexical_local_symbol(def: &SymbolDef) -> bool {
    if !matches!(def.kind, SymbolKind::Param | SymbolKind::Variable) {
        return false;
    }
    def.detail.starts_with("param ")
        || def.detail.starts_with("let ")
        || def.detail.starts_with("var ")
}

fn completion_kind_for_symbol_kind(kind: SymbolKind) -> u32 {
    match kind {
        SymbolKind::Module => 9,
        SymbolKind::Type | SymbolKind::Interface | SymbolKind::Config => 22,
        SymbolKind::Enum => 13,
        SymbolKind::EnumVariant => 20,
        SymbolKind::Function
        | SymbolKind::Service
        | SymbolKind::App
        | SymbolKind::Migration
        | SymbolKind::Test => 3,
        SymbolKind::Param | SymbolKind::Variable => 6,
        SymbolKind::Field => 5,
        SymbolKind::Route => 3,
    }
}

fn builtin_receiver_methods(receiver: &str) -> &'static [&'static str] {
    match receiver {
        "db" => &[
            "exec",
            "query",
            "one",
            "from",
            "select",
            "where",
            "all",
            "first",
            "limit",
            "offset",
            "order_by",
            "insert",
            "upsert",
            "update",
            "delete",
            "set",
            "join",
            "left_join",
            "group_by",
            "having",
            "count",
            "sum",
            "avg",
        ],
        "json" => &["encode", "decode"],
        "html" => &["text", "raw", "node", "render"],
        "svg" => &["inline"],
        "request" => &["header", "cookie"],
        "response" => &["header", "cookie", "delete_cookie"],
        "http" => &["request", "get", "post"],
        "time" => &["now", "sleep", "format", "parse"],
        "crypto" => &["hash", "hmac", "random_bytes", "constant_time_eq"],
        "text" => &["len", "byte_len", "chars", "slice", "to_int", "to_float"],
        "list" => &["len"],
        "fs" => &["read", "write"],
        "process" => &["exit"],
        "I18n" => &[
            "default",
            "parse",
            "tag",
            "negotiate",
            "from_request",
            "locales",
        ],
        "Htmx" => &[
            "is_request",
            "is_boosted",
            "target",
            "trigger_id",
            "trigger_name",
            "current_url",
            "trigger",
            "trigger_with",
            "redirect",
            "push_url",
            "replace_url",
            "refresh",
            "retarget",
            "reswap",
        ],
        _ => &[],
    }
}

/// Returns the component name being called if the cursor is inside the block body
/// of a component call (the indented region where slot fills appear).
pub(crate) fn component_call_at_cursor(program: &Program, cursor: usize) -> Option<String> {
    for item in &program.items {
        if let Some(name) = component_call_in_item(item, cursor) {
            return Some(name);
        }
    }
    None
}

fn component_call_in_item(item: &Item, cursor: usize) -> Option<String> {
    match item {
        Item::Fn(decl) => component_call_in_block(&decl.body, cursor),
        Item::Component(decl) => component_call_in_block(&decl.body, cursor),
        Item::App(decl) => component_call_in_block(&decl.body, cursor),
        _ => None,
    }
}

fn component_call_in_block(block: &Block, cursor: usize) -> Option<String> {
    if !span_contains(block.span, cursor) {
        return None;
    }
    for stmt in &block.stmts {
        if let Some(name) = component_call_in_stmt(stmt, cursor) {
            return Some(name);
        }
    }
    None
}

fn component_call_in_stmt(stmt: &Stmt, cursor: usize) -> Option<String> {
    match &stmt.kind {
        StmtKind::Let { expr, .. } | StmtKind::Var { expr, .. } | StmtKind::Expr(expr) => {
            component_call_in_expr(expr, cursor)
        }
        StmtKind::Return { expr: Some(expr) } => component_call_in_expr(expr, cursor),
        StmtKind::If {
            cond,
            then_block,
            else_if,
            else_block,
        } => component_call_in_expr(cond, cursor)
            .or_else(|| component_call_in_block(then_block, cursor))
            .or_else(|| {
                else_if.iter().find_map(|(c, b)| {
                    component_call_in_expr(c, cursor).or_else(|| component_call_in_block(b, cursor))
                })
            })
            .or_else(|| {
                else_block
                    .as_ref()
                    .and_then(|b| component_call_in_block(b, cursor))
            }),
        StmtKind::For { iter, block, .. } => {
            component_call_in_expr(iter, cursor).or_else(|| component_call_in_block(block, cursor))
        }
        _ => None,
    }
}

fn component_call_in_expr(expr: &Expr, cursor: usize) -> Option<String> {
    if !span_contains(expr.span, cursor) {
        return None;
    }
    match &expr.kind {
        ExprKind::Call {
            callee,
            args,
            slot_fills,
            ..
        } => {
            // Check if cursor is inside a slot-fill area of this component call.
            // This is a component call if the callee is an uppercase-starting identifier.
            if let ExprKind::Ident(ident) = &callee.kind {
                let is_component = ident
                    .name
                    .chars()
                    .next()
                    .map_or(false, |c| c.is_uppercase());
                if is_component && span_contains(expr.span, cursor) {
                    // Check cursor is not inside an arg value or callee span.
                    let in_arg = args.iter().any(|a| span_contains(a.value.span, cursor));
                    let in_fill = slot_fills
                        .iter()
                        .any(|f| span_contains(f.value.span, cursor));
                    if !in_arg && !in_fill && !span_contains(callee.span, cursor) {
                        return Some(ident.name.clone());
                    }
                }
            }
            // Recurse into args and slot fill values.
            for arg in args {
                if let Some(name) = component_call_in_expr(&arg.value, cursor) {
                    return Some(name);
                }
            }
            for fill in slot_fills {
                if let Some(name) = component_call_in_expr(&fill.value, cursor) {
                    return Some(name);
                }
            }
            None
        }
        ExprKind::Member { base, .. } | ExprKind::OptionalMember { base, .. } => {
            component_call_in_expr(base, cursor)
        }
        _ => None,
    }
}

/// Returns the slot declarations for a named component in the given program.
pub(crate) fn slot_decls_for_component(
    program: &Program,
    name: &str,
) -> Vec<(String, Option<String>)> {
    for item in &program.items {
        if let Item::Component(decl) = item {
            if decl.name.name == name {
                return decl
                    .slots
                    .iter()
                    .map(|s| {
                        let ty = s.ty.as_ref().map(|t| format!("{t:?}"));
                        (s.name.name.clone(), ty)
                    })
                    .collect();
            }
        }
    }
    Vec::new()
}

/// Returns the DB method name (`"from"`, `"join"`, `"left_join"`, or `"join_condition"`) if the
/// cursor is inside the first string argument of a DB query builder call at that position.
/// Returns `None` if the cursor is not in such a context.
fn db_string_arg_method_at(text: &str, offset: usize) -> Option<&'static str> {
    // Scan backwards from offset looking for an unclosed `"` that is preceded by
    // `.from(`, `.join(`, or `.left_join(` (optionally with a partial string already typed).
    let before = text.get(..offset)?;
    // Find the last unmatched opening quote.
    let last_dquote = before.rfind('"')?;
    // Content between the quote and offset is the prefix being typed.
    // Check what's before the quote: should be `from(` or `join(` or `left_join(`.
    let before_quote = before.get(..last_dquote)?.trim_end();
    for (method_str, method_name) in &[
        ("from(", "from"),
        (".join(", "join"),
        (".left_join(", "left_join"),
    ] {
        if before_quote.ends_with(method_str) {
            return Some(method_name);
        }
    }
    // Also detect being inside a join condition argument (2nd or 3rd string arg of join/left_join).
    // Look for `join(` or `left_join(` with a first string arg already closed.
    for prefix in &[".join(\"", ".left_join(\""] {
        if let Some(pos) = before_quote.rfind(prefix) {
            let after = &before[pos + prefix.len()..];
            // If there's one complete string literal already, we're in the condition args.
            if after.contains("\",") || after.contains("\", ") {
                return Some("join_condition");
            }
        }
    }
    None
}

/// Collects table names known to the program by scanning:
/// 1. `CREATE TABLE [IF NOT EXISTS] <name>` in migration block `db.exec()` string arguments
/// 2. `db.from("<name>")` calls anywhere in the program
pub(crate) fn collect_db_table_names(program: &Program) -> Vec<String> {
    let mut tables: std::collections::HashSet<String> = std::collections::HashSet::new();
    for item in &program.items {
        match item {
            Item::Migration(decl) => collect_tables_in_block(&decl.body, &mut tables),
            Item::Fn(decl) => collect_from_calls_in_block(&decl.body, &mut tables),
            Item::App(decl) => collect_from_calls_in_block(&decl.body, &mut tables),
            Item::Component(decl) => collect_from_calls_in_block(&decl.body, &mut tables),
            _ => {}
        }
    }
    let mut result: Vec<String> = tables.into_iter().collect();
    result.sort();
    result
}

fn collect_tables_in_block(block: &Block, out: &mut std::collections::HashSet<String>) {
    for stmt in &block.stmts {
        if let StmtKind::Expr(expr) = &stmt.kind {
            collect_create_table_from_exec(expr, out);
        }
    }
}

fn collect_create_table_from_exec(expr: &Expr, out: &mut std::collections::HashSet<String>) {
    if let ExprKind::Call { callee, args, .. } = &expr.kind {
        if let ExprKind::Member { base, name } = &callee.kind {
            if let ExprKind::Ident(base_ident) = &base.kind {
                if base_ident.name == "db" && (name.name == "exec" || name.name == "query") {
                    if let Some(first_arg) = args.first() {
                        if let ExprKind::Literal(fusec::ast::Literal::String(sql)) =
                            &first_arg.value.kind
                        {
                            extract_create_table_names(sql, out);
                        }
                    }
                }
            }
        }
    }
}

fn extract_create_table_names(sql: &str, out: &mut std::collections::HashSet<String>) {
    let sql_lower = sql.to_ascii_lowercase();
    let mut rest = sql_lower.as_str();
    while let Some(pos) = rest.find("create table") {
        rest = &rest[pos + "create table".len()..];
        let rest_trimmed = rest.trim_start();
        let rest_trimmed = if rest_trimmed.starts_with("if not exists") {
            rest_trimmed["if not exists".len()..].trim_start()
        } else {
            rest_trimmed
        };
        // Extract table name (identifier chars).
        let name_end = rest_trimmed
            .find(|c: char| !c.is_alphanumeric() && c != '_')
            .unwrap_or(rest_trimmed.len());
        let name = &rest_trimmed[..name_end];
        if !name.is_empty() {
            out.insert(name.to_string());
        }
    }
}

fn collect_from_calls_in_block(block: &Block, out: &mut std::collections::HashSet<String>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let { expr, .. } | StmtKind::Var { expr, .. } | StmtKind::Expr(expr) => {
                collect_from_calls_in_expr(expr, out)
            }
            StmtKind::Return { expr: Some(expr) } => collect_from_calls_in_expr(expr, out),
            _ => {}
        }
    }
}

fn collect_from_calls_in_expr(expr: &Expr, out: &mut std::collections::HashSet<String>) {
    match &expr.kind {
        ExprKind::Call { callee, args, .. } => {
            if let ExprKind::Member { base, name } = &callee.kind {
                if let ExprKind::Ident(base_ident) = &base.kind {
                    if base_ident.name == "db" && name.name == "from" {
                        if let Some(first_arg) = args.first() {
                            if let ExprKind::Literal(fusec::ast::Literal::String(table)) =
                                &first_arg.value.kind
                            {
                                out.insert(table.clone());
                            }
                        }
                    }
                }
                collect_from_calls_in_expr(base, out);
            }
            for arg in args {
                collect_from_calls_in_expr(&arg.value, out);
            }
        }
        ExprKind::Member { base, .. } | ExprKind::OptionalMember { base, .. } => {
            collect_from_calls_in_expr(base, out);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn builtin_signatures_follow_the_shared_table() {
        // The language server's hand-written signatures and `builtin_sigs.rs` name the same
        // parameters in the same order, and every table entry has a signature (RFC 0023).
        for (qualified, params) in fusec::builtin_sigs::BUILTIN_SIGS {
            let (base, member) = qualified.split_once('.').expect("namespace.member");
            let info = super::builtin_member_signature_info(base, member)
                .unwrap_or_else(|| panic!("no language server signature for {qualified}"));
            let names: Vec<&str> = info
                .params
                .iter()
                .map(|label| super::signature_param_name(label))
                .collect();
            let listed: Vec<&str> = params.iter().map(|param| param.name).collect();
            assert_eq!(names, listed, "{qualified}");
        }
    }
    use super::db_string_arg_method_at;

    #[test]
    fn detects_join_condition_second_arg() {
        // Cursor is right after the opening `"` of the second arg to .join().
        let text = "requires db\n  return db.from(\"posts\")\n    .join(\"users\", \"";
        let offset = text.len(); // cursor at end = inside second arg
        assert_eq!(
            db_string_arg_method_at(text, offset),
            Some("join_condition"),
            "should detect join condition for second arg"
        );
    }

    #[test]
    fn detects_from_first_arg() {
        let text = "db.from(\"";
        let offset = text.len();
        assert_eq!(db_string_arg_method_at(text, offset), Some("from"));
    }

    #[test]
    fn detects_join_first_arg() {
        let text = "db.from(\"t\").join(\"";
        let offset = text.len();
        assert_eq!(db_string_arg_method_at(text, offset), Some("join"));
    }

    #[test]
    fn collect_db_table_names_from_migration_source() {
        let src = "requires db\n\nmigration \"setup\":\n  db.exec(\"create table if not exists posts (id integer primary key, title text not null)\")\n  db.exec(\"create table if not exists users (id integer primary key, email text not null)\")\n\nfn f():\n  db.from(\"\n";
        let (program, _) = fusec::parse_source(src);
        let tables = super::collect_db_table_names(&program);
        assert!(
            tables.contains(&"posts".to_string()),
            "expected posts in tables, got: {tables:?}"
        );
        assert!(
            tables.contains(&"users".to_string()),
            "expected users in tables, got: {tables:?}"
        );
    }

    #[test]
    fn detects_join_condition_with_migration_prefix() {
        // Mirrors the exact main_src and cursor used in lsp_join_condition_string_offers_column_ref_completions.
        let text = "requires db\n\nmigration \"setup\":\n  db.exec(\"create table if not exists posts (id integer primary key, title text not null)\")\n  db.exec(\"create table if not exists users (id integer primary key, email text not null)\")\n\nfn get_posts() -> List<Map<String, String>>:\n  return db.from(\"posts\")\n    .join(\"users\", \"";
        // offset = text.len() = right after the opening `"` of 2nd arg
        let offset = text.len();
        let result = db_string_arg_method_at(text, offset);
        assert_eq!(
            result,
            Some("join_condition"),
            "should detect join_condition; before ends with: {:?}",
            text.get(text.len().saturating_sub(30)..)
        );
    }

    #[test]
    fn schema_populated_from_migration_with_incomplete_source() {
        // Verify that DbSchema correctly parses tables even when the source
        // ends with an incomplete expression (as happens during completion).
        let src = "requires db\n\nmigration \"setup\":\n  db.exec(\"create table if not exists posts (id integer primary key, title text not null)\")\n  db.exec(\"create table if not exists users (id integer primary key, email text not null)\")\n\nfn get_posts() -> List<Map<String, String>>:\n  return db.from(\"posts\")\n    .join(\"users\", \"\n";
        let (program, _) = fusec::parse_source(src);
        let schema = fusec::sema::db_schema::DbSchema::from_programs(std::iter::once(&program));
        assert!(
            schema.is_populated(),
            "schema should be populated from migration"
        );
        let posts_cols: Vec<_> = schema
            .columns_for_table("posts")
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert!(posts_cols.contains(&"id"), "posts should have id column");
        assert!(
            posts_cols.contains(&"title"),
            "posts should have title column"
        );
        let users_cols: Vec<_> = schema
            .columns_for_table("users")
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert!(
            users_cols.contains(&"email"),
            "users should have email column"
        );
    }
}
