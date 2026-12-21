use std::collections::{BTreeMap, HashMap};

use fuse_rt::{bytes as rt_bytes, config as rt_config, json as rt_json, validate as rt_validate};

use crate::ast::{Expr, TypeRef, TypeRefKind};
use crate::interp::Value;

pub(crate) trait RuntimeTypeHost {
    type Error;

    fn runtime_error(&self, message: String) -> Self::Error;
    fn validation_error(&self, path: &str, code: &str, message: String) -> Self::Error;

    fn has_struct_type(&self, name: &str) -> bool;
    fn has_enum_type(&self, name: &str) -> bool;

    fn decode_struct_type_json(
        &mut self,
        json: &rt_json::JsonValue,
        name: &str,
        path: &str,
    ) -> Result<Value, Self::Error>;

    fn decode_enum_type_json(
        &mut self,
        json: &rt_json::JsonValue,
        name: &str,
        path: &str,
    ) -> Result<Value, Self::Error>;

    fn check_refined_value(
        &mut self,
        value: &Value,
        base: &str,
        args: &[Expr],
        path: &str,
    ) -> Result<(), Self::Error>;
}

/// The type of a route parameter written `{name: <ty_name>}`. `Locale(en|de)` is how the
/// compiler spells `std:i18n`'s `Locale` in a path (see `frontend::locale_desugar`).
pub fn route_param_type_ref(ty_name: &str) -> TypeRef {
    if let Some(tags) = ty_name
        .strip_prefix("Locale(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let tags: Vec<String> = tags.split('|').map(str::to_string).collect();
        return crate::i18n::locale_type_ref(&tags);
    }
    TypeRef {
        kind: TypeRefKind::Simple(crate::ast::Ident {
            name: ty_name.to_string(),
            span: crate::span::Span::default(),
        }),
        span: crate::span::Span::default(),
    }
}

/// The validation message for a value rejected by `regex(pattern)`. A pattern that is only a list
/// of literal alternatives, `^(en|de)$` (what `Locale` becomes, RFC 0022), names them instead.
pub fn regex_mismatch_message(pattern: &str) -> String {
    let alternatives = pattern
        .strip_prefix("^(")
        .and_then(|rest| rest.strip_suffix(")$"))
        .filter(|inner| {
            !inner.is_empty()
                && inner.split('|').all(|alt| {
                    !alt.is_empty()
                        && alt
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                })
        });
    match alternatives {
        Some(inner) => format!("value must be one of: {}", inner.replace('|', ", ")),
        None => format!("value does not match regex {pattern}"),
    }
}

pub fn split_type_name(name: &str) -> (Option<&str>, &str) {
    if name.starts_with("std.") {
        return (None, name);
    }
    match name.split_once('.') {
        Some((module, rest)) if !module.is_empty() && !rest.is_empty() => (Some(module), rest),
        _ => (None, name),
    }
}

pub fn value_type_name(value: &Value) -> String {
    match value.unboxed() {
        Value::Unit => "Unit".to_string(),
        Value::Int(_) => "Int".to_string(),
        Value::Float(_) => "Float".to_string(),
        Value::Bool(_) => "Bool".to_string(),
        Value::String(_) => "String".to_string(),
        Value::Bytes(_) => "Bytes".to_string(),
        Value::Html(_) => "Html".to_string(),
        Value::Null => "Null".to_string(),
        Value::List(_) => "List".to_string(),
        Value::Map(_) => "Map".to_string(),
        Value::Query(_) => "Query".to_string(),
        Value::Task(_) => "Task".to_string(),
        Value::Iterator(_) => "Iterator".to_string(),
        Value::Struct { name, .. } => name.clone(),
        Value::Enum { name, .. } => name.clone(),
        Value::EnumCtor { name, .. } => name.clone(),
        Value::ResultOk(_) | Value::ResultErr(_) => "Result".to_string(),
        Value::Config(_) => "Config".to_string(),
        Value::Function(_) => "Function".to_string(),
        Value::Builtin(_) => "Builtin".to_string(),
        Value::Boxed(_) => "Box".to_string(),
    }
}

pub fn is_optional_type(ty: &TypeRef) -> bool {
    match &ty.kind {
        TypeRefKind::Optional(_) => true,
        TypeRefKind::Generic { base, .. } => base.name == "Option",
        _ => false,
    }
}

pub fn emit_config_env_name_hints(config_name: &str, field_names: &[String]) {
    for hint in config_env_name_hints(config_name, field_names) {
        eprintln!(
            "config hint: env var {} is ignored; did you mean {} for {}?",
            hint.provided, hint.expected, hint.path
        );
    }
}

pub fn parse_simple_env(name: &str, raw: &str) -> Result<Value, String> {
    match name {
        "Int" => raw
            .parse::<i64>()
            .map(Value::Int)
            .map_err(|_| format!("invalid Int: {raw}")),
        "Float" => raw
            .parse::<f64>()
            .map(Value::Float)
            .map_err(|_| format!("invalid Float: {raw}")),
        "Bool" => match raw.to_ascii_lowercase().as_str() {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(format!("invalid Bool: {raw}")),
        },
        "String" | "Id" | "Email" => Ok(Value::String(raw.to_string())),
        "Bytes" => {
            let bytes = rt_bytes::decode_base64(raw)
                .map_err(|msg| format!("invalid Bytes (base64): {msg}"))?;
            Ok(Value::Bytes(bytes))
        }
        _ => Err(format!("env override not supported for type {name}")),
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct ConfigEnvHint {
    provided: String,
    expected: String,
    path: String,
}

fn config_env_name_hints(config_name: &str, field_names: &[String]) -> Vec<ConfigEnvHint> {
    if field_names.is_empty() {
        return Vec::new();
    }
    let mut expected: HashMap<String, String> = HashMap::new();
    let mut normalized: HashMap<String, (String, String)> = HashMap::new();
    for field in field_names {
        let key = rt_config::env_key(config_name, field);
        let path = format!("{config_name}.{field}");
        expected.insert(key.clone(), path.clone());
        normalized
            .entry(normalize_env_key(&key))
            .or_insert_with(|| (key, path));
    }

    let prefix = rt_config::env_prefix(config_name);
    let mut hints = Vec::new();
    for (provided, _) in std::env::vars() {
        if !provided.starts_with(&prefix) || expected.contains_key(&provided) {
            continue;
        }
        let normalized_key = normalize_env_key(&provided);
        let Some((expected_key, path)) = normalized.get(&normalized_key) else {
            continue;
        };
        hints.push(ConfigEnvHint {
            provided,
            expected: expected_key.clone(),
            path: path.clone(),
        });
    }
    hints.sort();
    hints.dedup();
    hints
}

fn normalize_env_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for ch in key.chars() {
        if ch == '_' {
            continue;
        }
        out.push(ch.to_ascii_uppercase());
    }
    out
}

pub(crate) fn parse_env_value<H: RuntimeTypeHost>(
    host: &mut H,
    ty: &TypeRef,
    raw: &str,
) -> Result<Value, H::Error> {
    let raw = raw.trim();
    match &ty.kind {
        TypeRefKind::Optional(inner) => {
            if raw.eq_ignore_ascii_case("null") || raw.is_empty() {
                Ok(Value::Null)
            } else {
                parse_env_value(host, inner, raw)
            }
        }
        TypeRefKind::Refined { base, .. } => {
            let (_, simple_name) = split_type_name(&base.name);
            parse_simple_env(simple_name, raw).map_err(|msg| host.runtime_error(msg))
        }
        TypeRefKind::Simple(ident) => {
            let (_, simple_name) = split_type_name(&ident.name);
            match simple_name {
                "Int" | "Float" | "Bool" | "String" | "Id" | "Email" | "Bytes" | "Html" => {
                    parse_simple_env(simple_name, raw).map_err(|msg| host.runtime_error(msg))
                }
                _ => {
                    let json = rt_json::decode(raw)
                        .map_err(|msg| host.runtime_error(format!("invalid JSON value: {msg}")))?;
                    decode_json_value(host, &json, ty, "$")
                }
            }
        }
        TypeRefKind::Result { .. } => {
            Err(host.runtime_error("Result is not supported for config env overrides".to_string()))
        }
        TypeRefKind::Generic { base, args } => match base.name.as_str() {
            "Option" => {
                if args.len() != 1 {
                    return Err(host.runtime_error("Option expects 1 type argument".to_string()));
                }
                if raw.eq_ignore_ascii_case("null") || raw.is_empty() {
                    Ok(Value::Null)
                } else {
                    parse_env_value(host, &args[0], raw)
                }
            }
            "Result" => {
                Err(host
                    .runtime_error("Result is not supported for config env overrides".to_string()))
            }
            _ => {
                let json = rt_json::decode(raw)
                    .map_err(|msg| host.runtime_error(format!("invalid JSON value: {msg}")))?;
                decode_json_value(host, &json, ty, "$")
            }
        },
    }
}

/// Lists up to this long are validated in full every time; longer ones remember the prefix
/// that already passed.
const LIST_MEMO_MIN: usize = 32;

pub(crate) fn validate_value<H: RuntimeTypeHost>(
    host: &mut H,
    value: &Value,
    ty: &TypeRef,
    path: &str,
) -> Result<(), H::Error> {
    let value = value.unboxed();
    match &ty.kind {
        TypeRefKind::Optional(inner) => {
            if matches!(value, Value::Null) {
                Ok(())
            } else {
                validate_value(host, &value, inner, path)
            }
        }
        TypeRefKind::Result { ok, err } => match value {
            Value::ResultOk(inner) => validate_value(host, &inner, ok, path),
            Value::ResultErr(inner) => {
                if let Some(err_ty) = err {
                    validate_value(host, &inner, err_ty, path)
                } else {
                    Ok(())
                }
            }
            _ => Err(host.validation_error(
                path,
                "type_mismatch",
                format!("expected Result, got {}", value_type_name(&value)),
            )),
        },
        TypeRefKind::Refined { base, args } => {
            validate_simple_value(host, &value, &base.name, path)?;
            host.check_refined_value(&value, &base.name, args, path)
        }
        TypeRefKind::Simple(ident) => validate_simple_value(host, &value, &ident.name, path),
        TypeRefKind::Generic { base, args } => match base.name.as_str() {
            "Option" => {
                if args.len() != 1 {
                    return Err(host.runtime_error("Option expects 1 type argument".to_string()));
                }
                if matches!(value, Value::Null) {
                    Ok(())
                } else {
                    validate_value(host, &value, &args[0], path)
                }
            }
            "Result" => {
                if args.len() != 2 {
                    return Err(host.runtime_error("Result expects 2 type arguments".to_string()));
                }
                match value {
                    Value::ResultOk(inner) => validate_value(host, &inner, &args[0], path),
                    Value::ResultErr(inner) => validate_value(host, &inner, &args[1], path),
                    _ => Err(host.validation_error(
                        path,
                        "type_mismatch",
                        format!("expected Result, got {}", value_type_name(&value)),
                    )),
                }
            }
            "List" => {
                if args.len() != 1 {
                    return Err(host.runtime_error("List expects 1 type argument".to_string()));
                }
                match value {
                    Value::List(items) => {
                        // A list built by appends is re-validated on every struct literal that
                        // holds it; elements already validated against this type are skipped.
                        let memo_key =
                            (items.len() > LIST_MEMO_MIN).then(|| format!("{:?}", args[0]));
                        let start = memo_key
                            .as_deref()
                            .map_or(0, |key| items.validated_len(key));
                        for (idx, item) in items.iter().enumerate().skip(start) {
                            let item_path = format!("{path}[{idx}]");
                            validate_value(host, item, &args[0], &item_path)?;
                        }
                        if let Some(key) = memo_key.as_deref() {
                            items.mark_validated(key, items.len());
                        }
                        Ok(())
                    }
                    _ => Err(host.validation_error(
                        path,
                        "type_mismatch",
                        format!("expected List, got {}", value_type_name(&value)),
                    )),
                }
            }
            "Map" => {
                if args.len() != 2 {
                    return Err(host.runtime_error("Map expects 2 type arguments".to_string()));
                }
                match value {
                    Value::Map(items) => {
                        for (key, val) in items.iter() {
                            let key_value = Value::String(key.clone());
                            let key_path = format!("{path}.{key}");
                            validate_value(host, &key_value, &args[0], &key_path)?;
                            validate_value(host, val, &args[1], &key_path)?;
                        }
                        Ok(())
                    }
                    _ => Err(host.validation_error(
                        path,
                        "type_mismatch",
                        format!("expected Map, got {}", value_type_name(&value)),
                    )),
                }
            }
            _ => Err(host.runtime_error(format!("validation not supported for {}", base.name))),
        },
    }
}

pub(crate) fn decode_json_value<H: RuntimeTypeHost>(
    host: &mut H,
    json: &rt_json::JsonValue,
    ty: &TypeRef,
    path: &str,
) -> Result<Value, H::Error> {
    let value = match &ty.kind {
        TypeRefKind::Optional(inner) => {
            if matches!(json, rt_json::JsonValue::Null) {
                Value::Null
            } else {
                decode_json_value(host, json, inner, path)?
            }
        }
        TypeRefKind::Refined { base, .. } => {
            let base_ty = TypeRef {
                kind: TypeRefKind::Simple(base.clone()),
                span: ty.span,
            };
            let value = decode_json_value(host, json, &base_ty, path)?;
            validate_value(host, &value, ty, path)?;
            return Ok(value);
        }
        TypeRefKind::Simple(ident) => {
            let (module, simple_name) = split_type_name(&ident.name);
            if module.is_none() {
                if let Some(value) = decode_simple_json(host, json, simple_name, path)? {
                    value
                } else if host.has_struct_type(simple_name) {
                    host.decode_struct_type_json(json, simple_name, path)?
                } else if host.has_enum_type(simple_name) {
                    host.decode_enum_type_json(json, simple_name, path)?
                } else {
                    return Err(host.validation_error(
                        path,
                        "type_mismatch",
                        format!("unknown type {}", ident.name),
                    ));
                }
            } else if host.has_struct_type(simple_name) {
                host.decode_struct_type_json(json, simple_name, path)?
            } else if host.has_enum_type(simple_name) {
                host.decode_enum_type_json(json, simple_name, path)?
            } else {
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    format!("unknown type {}", ident.name),
                ));
            }
        }
        TypeRefKind::Result { ok, err } => {
            return decode_json_result_value(host, json, ok, err.as_deref(), path);
        }
        TypeRefKind::Generic { base, args } => match base.name.as_str() {
            "Option" => {
                if args.len() != 1 {
                    return Err(host.runtime_error("Option expects 1 type argument".to_string()));
                }
                if matches!(json, rt_json::JsonValue::Null) {
                    Value::Null
                } else {
                    decode_json_value(host, json, &args[0], path)?
                }
            }
            "Result" => {
                if args.len() != 2 {
                    return Err(host.runtime_error("Result expects 2 type arguments".to_string()));
                }
                return decode_json_result_value(host, json, &args[0], Some(&args[1]), path);
            }
            "List" => {
                if args.len() != 1 {
                    return Err(host.runtime_error("List expects 1 type argument".to_string()));
                }
                let rt_json::JsonValue::Array(items) = json else {
                    return Err(host.validation_error(
                        path,
                        "type_mismatch",
                        "expected List".to_string(),
                    ));
                };
                let mut values = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let item_path = format!("{path}[{idx}]");
                    values.push(decode_json_value(host, item, &args[0], &item_path)?);
                }
                Value::list(values)
            }
            "Map" => {
                if args.len() != 2 {
                    return Err(host.runtime_error("Map expects 2 type arguments".to_string()));
                }
                let rt_json::JsonValue::Object(items) = json else {
                    return Err(host.validation_error(
                        path,
                        "type_mismatch",
                        "expected Map".to_string(),
                    ));
                };
                let mut values = HashMap::new();
                for (key, item) in items.iter() {
                    let key_value = Value::String(key.clone());
                    let key_path = format!("{path}.{key}");
                    validate_value(host, &key_value, &args[0], &key_path)?;
                    let value = decode_json_value(host, item, &args[1], &key_path)?;
                    values.insert(key.clone(), value);
                }
                Value::map(values)
            }
            _ => {
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    format!("unsupported type {}", base.name),
                ));
            }
        },
    };
    validate_value(host, &value, ty, path)?;
    Ok(value)
}

fn validate_simple_value<H: RuntimeTypeHost>(
    host: &H,
    value: &Value,
    name: &str,
    path: &str,
) -> Result<(), H::Error> {
    let value = value.unboxed();
    let type_name = value_type_name(&value);
    let (module, simple_name) = split_type_name(name);
    if module.is_none() {
        match simple_name {
            "Int" => {
                if matches!(value, Value::Int(_)) {
                    return Ok(());
                }
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    format!("expected Int, got {type_name}"),
                ));
            }
            "Float" => {
                if matches!(value, Value::Float(_)) {
                    return Ok(());
                }
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    format!("expected Float, got {type_name}"),
                ));
            }
            "Bool" => {
                if matches!(value, Value::Bool(_)) {
                    return Ok(());
                }
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    format!("expected Bool, got {type_name}"),
                ));
            }
            "String" => {
                if matches!(value, Value::String(_)) {
                    return Ok(());
                }
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    format!("expected String, got {type_name}"),
                ));
            }
            "Id" => match value {
                Value::String(s) if !s.is_empty() => return Ok(()),
                Value::String(_) => {
                    return Err(host.validation_error(
                        path,
                        "invalid_value",
                        "expected non-empty Id".to_string(),
                    ));
                }
                _ => {
                    return Err(host.validation_error(
                        path,
                        "type_mismatch",
                        format!("expected Id, got {type_name}"),
                    ));
                }
            },
            "Email" => match value {
                Value::String(s) if rt_validate::is_email(&s) => return Ok(()),
                Value::String(_) => {
                    return Err(host.validation_error(
                        path,
                        "invalid_value",
                        "invalid email address".to_string(),
                    ));
                }
                _ => {
                    return Err(host.validation_error(
                        path,
                        "type_mismatch",
                        format!("expected Email, got {type_name}"),
                    ));
                }
            },
            "Bytes" => {
                if matches!(value, Value::Bytes(_)) {
                    return Ok(());
                }
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    format!("expected Bytes, got {type_name}"),
                ));
            }
            "Html" => {
                if matches!(value, Value::Html(_)) {
                    return Ok(());
                }
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    format!("expected Html, got {type_name}"),
                ));
            }
            _ => {}
        }
    }
    match value {
        Value::Struct {
            name: struct_name, ..
        } if struct_name == simple_name => Ok(()),
        Value::Enum {
            name: enum_name, ..
        } if enum_name == simple_name => Ok(()),
        _ => Err(host.validation_error(
            path,
            "type_mismatch",
            format!("expected {name}, got {type_name}"),
        )),
    }
}

fn decode_simple_json<H: RuntimeTypeHost>(
    host: &H,
    json: &rt_json::JsonValue,
    name: &str,
    path: &str,
) -> Result<Option<Value>, H::Error> {
    let value = match name {
        "Int" => match json {
            rt_json::JsonValue::Number(n) if n.fract() == 0.0 => Value::Int(*n as i64),
            rt_json::JsonValue::Int(n) => Value::Int(*n),
            _ => {
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    "expected Int".to_string(),
                ));
            }
        },
        "Float" => match json {
            rt_json::JsonValue::Number(n) => Value::Float(*n),
            rt_json::JsonValue::Int(n) => Value::Float(*n as f64),
            _ => {
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    "expected Float".to_string(),
                ));
            }
        },
        "Bool" => match json {
            rt_json::JsonValue::Bool(v) => Value::Bool(*v),
            _ => {
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    "expected Bool".to_string(),
                ));
            }
        },
        "String" | "Id" | "Email" => match json {
            rt_json::JsonValue::String(v) => Value::String(v.clone()),
            _ => {
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    "expected String".to_string(),
                ));
            }
        },
        "Bytes" => match json {
            rt_json::JsonValue::String(v) => {
                let bytes = rt_bytes::decode_base64(v).map_err(|msg| {
                    host.validation_error(
                        path,
                        "invalid_value",
                        format!("invalid Bytes (base64): {msg}"),
                    )
                })?;
                Value::Bytes(bytes)
            }
            _ => {
                return Err(host.validation_error(
                    path,
                    "type_mismatch",
                    "expected String".to_string(),
                ));
            }
        },
        "Html" => {
            return Err(host.validation_error(path, "type_mismatch", "expected Html".to_string()));
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

fn decode_json_result_value<H: RuntimeTypeHost>(
    host: &mut H,
    json: &rt_json::JsonValue,
    ok_ty: &TypeRef,
    err_ty: Option<&TypeRef>,
    path: &str,
) -> Result<Value, H::Error> {
    let rt_json::JsonValue::Object(map) = json else {
        return Err(host.validation_error(
            path,
            "type_mismatch",
            "expected Result object".to_string(),
        ));
    };
    let tag = map.get("type").ok_or_else(|| {
        host.validation_error(path, "missing_field", "missing Result tag".to_string())
    })?;
    let rt_json::JsonValue::String(tag) = tag else {
        return Err(host.validation_error(
            &format!("{path}.type"),
            "type_mismatch",
            "expected Result tag string".to_string(),
        ));
    };
    let data = map.get("data").ok_or_else(|| {
        host.validation_error(path, "missing_field", "missing Result data".to_string())
    })?;
    match tag.as_str() {
        "Ok" => {
            let value = decode_json_value(host, data, ok_ty, &format!("{path}.data"))?;
            Ok(Value::ResultOk(Box::new(value)))
        }
        "Err" => {
            let value = if let Some(err_ty) = err_ty {
                decode_json_value(host, data, err_ty, &format!("{path}.data"))?
            } else {
                json_to_value(data)
            };
            Ok(Value::ResultErr(Box::new(value)))
        }
        _ => Err(host.validation_error(
            &format!("{path}.type"),
            "invalid_value",
            format!("unknown Result variant {tag}"),
        )),
    }
}

pub fn value_to_json(value: &Value) -> rt_json::JsonValue {
    match value.unboxed() {
        Value::Unit => rt_json::JsonValue::Null,
        Value::Int(v) => rt_json::JsonValue::from_i64(v),
        Value::Float(v) => rt_json::JsonValue::Number(v),
        Value::Bool(v) => rt_json::JsonValue::Bool(v),
        Value::String(v) => rt_json::JsonValue::String(v.clone()),
        Value::Bytes(v) => rt_json::JsonValue::String(rt_bytes::encode_base64(&v)),
        Value::Html(node) => rt_json::JsonValue::String(node.render_to_string()),
        Value::Null => rt_json::JsonValue::Null,
        Value::List(items) => rt_json::JsonValue::Array(items.iter().map(value_to_json).collect()),
        Value::Map(items) => {
            let mut out = BTreeMap::new();
            for (key, value) in items.iter() {
                out.insert(key.clone(), value_to_json(&value));
            }
            rt_json::JsonValue::Object(out)
        }
        Value::Boxed(_) => rt_json::JsonValue::String("<box>".to_string()),
        Value::Query(_) => rt_json::JsonValue::String("<query>".to_string()),
        Value::Task(_) => rt_json::JsonValue::String("<task>".to_string()),
        Value::Iterator(_) => rt_json::JsonValue::String("<iterator>".to_string()),
        Value::Struct { fields, .. } => {
            let mut out = BTreeMap::new();
            for (key, value) in fields {
                out.insert(key.clone(), value_to_json(&value));
            }
            rt_json::JsonValue::Object(out)
        }
        Value::Enum {
            variant, payload, ..
        } => {
            let mut out = BTreeMap::new();
            out.insert(
                "type".to_string(),
                rt_json::JsonValue::String(variant.clone()),
            );
            match payload.len() {
                0 => {}
                1 => {
                    out.insert("data".to_string(), value_to_json(&payload[0]));
                }
                _ => {
                    let items = payload.iter().map(value_to_json).collect();
                    out.insert("data".to_string(), rt_json::JsonValue::Array(items));
                }
            }
            rt_json::JsonValue::Object(out)
        }
        Value::ResultOk(value) => value_to_json(value.as_ref()),
        Value::ResultErr(value) => value_to_json(value.as_ref()),
        Value::Config(name) => rt_json::JsonValue::String(name.clone()),
        Value::Function(func) => {
            rt_json::JsonValue::String(format!("{}::{}", func.module_id, func.name))
        }
        Value::Builtin(name) => rt_json::JsonValue::String(name.clone()),
        Value::EnumCtor { name, variant } => {
            rt_json::JsonValue::String(format!("{name}.{variant}"))
        }
    }
}

pub fn json_to_value(json: &rt_json::JsonValue) -> Value {
    match json {
        rt_json::JsonValue::Null => Value::Null,
        rt_json::JsonValue::Bool(v) => Value::Bool(*v),
        rt_json::JsonValue::Int(n) => Value::Int(*n),
        rt_json::JsonValue::Number(n) => {
            if n.fract() == 0.0 {
                Value::Int(*n as i64)
            } else {
                Value::Float(*n)
            }
        }
        rt_json::JsonValue::String(v) => Value::String(v.clone()),
        rt_json::JsonValue::Array(items) => {
            Value::List(items.iter().map(json_to_value).collect::<Vec<_>>().into())
        }
        rt_json::JsonValue::Object(items) => {
            let mut out = HashMap::new();
            for (key, value) in items {
                out.insert(key.clone(), json_to_value(value));
            }
            Value::map(out)
        }
    }
}

pub fn validation_field_value(path: &str, code: &str, message: impl Into<String>) -> Value {
    let mut fields = HashMap::new();
    fields.insert("path".to_string(), Value::String(path.to_string()));
    fields.insert("code".to_string(), Value::String(code.to_string()));
    fields.insert("message".to_string(), Value::String(message.into()));
    Value::Struct {
        name: "ValidationField".to_string(),
        fields,
    }
}

pub fn validation_error_value(path: &str, code: &str, message: impl Into<String>) -> Value {
    let field = validation_field_value(path, code, message);
    let mut fields = HashMap::new();
    fields.insert(
        "message".to_string(),
        Value::String("validation failed".to_string()),
    );
    fields.insert("fields".to_string(), Value::list(vec![field]));
    Value::Struct {
        name: "std.Error.Validation".to_string(),
        fields,
    }
}

/// Coerce a raw form string into the expected scalar type, returning a
/// validation-error `Value` (not a runtime error) on failure so that
/// coercion failures produce HTTP 400, not HTTP 500.
pub fn coerce_form_field(field_path: &str, ty: &TypeRef, raw: &str) -> Result<Value, Value> {
    fn coerce_inner(field_path: &str, ty: &TypeRef, raw: &str) -> Result<Value, Value> {
        match &ty.kind {
            TypeRefKind::Optional(inner) => {
                if raw.trim().is_empty() || raw.eq_ignore_ascii_case("null") {
                    Ok(Value::Null)
                } else {
                    coerce_inner(field_path, inner, raw)
                }
            }
            TypeRefKind::Refined { base, .. } => {
                let (_, simple_name) = split_type_name(&base.name);
                parse_simple_env(simple_name, raw)
                    .map_err(|msg| validation_error_value(field_path, "coercion_failed", msg))
            }
            TypeRefKind::Simple(ident) => {
                let (_, simple_name) = split_type_name(&ident.name);
                parse_simple_env(simple_name, raw)
                    .map_err(|msg| validation_error_value(field_path, "coercion_failed", msg))
            }
            _ => Err(validation_error_value(
                field_path,
                "type_mismatch",
                "unsupported form field type",
            )),
        }
    }

    coerce_inner(field_path, ty, raw)
}

/// Parse an `application/x-www-form-urlencoded` body into (key, value) pairs.
/// Both keys and values are percent-decoded and `+` is mapped to space.
pub fn parse_urlencoded(body: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    if body.trim().is_empty() {
        return pairs;
    }
    for part in body.split('&') {
        let (raw_key, raw_val) = match part.find('=') {
            Some(pos) => (&part[..pos], &part[pos + 1..]),
            None => (part, ""),
        };
        let key = percent_decode(raw_key);
        let val = percent_decode(raw_val);
        if !key.is_empty() {
            pairs.push((key, val));
        }
    }
    pairs
}

/// Percent-decode a URL component, mapping `+` to space. Decoded bytes are read as UTF-8.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(hi << 4 | lo);
                i += 3;
            } else {
                out.push(b'%');
                i += 1;
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
