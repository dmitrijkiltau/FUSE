//! Typed message catalogs (RFC 0020, stage 2): parsing, cross-locale validation, and the generated
//! module source behind `import X from "i18n:<name>"`.
//!
//! A catalog directory holds one `<locale>.json` per configured locale. The default locale's file
//! defines the signature of every message; the module exports one function per key.

use std::collections::{BTreeMap, BTreeSet};

use fuse_rt::json::{self, JsonValue};

use crate::i18n::{
    FUSE_I18N_KEY_MISSING, FUSE_I18N_PLACEHOLDER_MISMATCH, FUSE_I18N_PLURAL_FORM, FUSE_I18N_SYNTAX,
    I18nConfig, PluralCategory, plural_categories,
};
use crate::token::Keyword;

/// Names the generated functions use for their own variables, so a key or placeholder cannot take
/// them.
const RESERVED: [&str; 5] = ["i18n", "I18n", "locale", "locale_tag", "category"];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Piece {
    Text(String),
    Placeholder(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Message {
    Text(Vec<Piece>),
    /// Forms by CLDR category (always has `other`).
    Plural(BTreeMap<PluralKey, Vec<Piece>>),
}

/// `PluralCategory` in CLDR order, so generated code is stable.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PluralKey(u8);

impl PluralKey {
    fn new(category: PluralCategory) -> Self {
        PluralKey(match category {
            PluralCategory::Zero => 0,
            PluralCategory::One => 1,
            PluralCategory::Two => 2,
            PluralCategory::Few => 3,
            PluralCategory::Many => 4,
            PluralCategory::Other => 5,
        })
    }

    pub fn category(self) -> PluralCategory {
        match self.0 {
            0 => PluralCategory::Zero,
            1 => PluralCategory::One,
            2 => PluralCategory::Two,
            3 => PluralCategory::Few,
            4 => PluralCategory::Many,
            _ => PluralCategory::Other,
        }
    }
}

impl Message {
    pub fn is_plural(&self) -> bool {
        matches!(self, Message::Plural(_))
    }

    /// Placeholders other than the plural `count`.
    pub fn placeholders(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut add = |pieces: &Vec<Piece>| {
            for piece in pieces {
                if let Piece::Placeholder(name) = piece {
                    out.insert(name.clone());
                }
            }
        };
        match self {
            Message::Text(pieces) => add(pieces),
            Message::Plural(forms) => forms.values().for_each(&mut add),
        }
        if self.is_plural() {
            out.remove("count");
        }
        out
    }
}

/// One locale's messages by key.
pub type Catalog = BTreeMap<String, Message>;

/// A problem found in a catalog file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogProblem {
    pub code: &'static str,
    pub message: String,
    /// The locale whose file the problem is in.
    pub locale: String,
    /// The key to point at, when there is one.
    pub key: Option<String>,
}

fn problem(code: &'static str, locale: &str, key: Option<&str>, message: String) -> CatalogProblem {
    CatalogProblem {
        code,
        message,
        locale: locale.to_string(),
        key: key.map(str::to_string),
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_reserved(name: &str) -> bool {
    Keyword::from_str(name).is_some()
        || matches!(name, "true" | "false" | "null")
        || RESERVED.contains(&name)
}

/// `$$` is `$`, `${ident}` is a placeholder, any other `$` is itself. An unterminated `${` or an
/// invalid placeholder name is an error.
pub fn parse_pieces(text: &str) -> Result<Vec<Piece>, String> {
    let mut pieces = Vec::new();
    let mut literal = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            literal.push(c);
            continue;
        }
        match chars.peek() {
            Some('$') => {
                chars.next();
                literal.push('$');
            }
            Some('{') => {
                chars.next();
                let mut name = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '}' {
                        closed = true;
                        break;
                    }
                    name.push(c);
                }
                if !closed {
                    return Err("unterminated `${`".to_string());
                }
                if !is_identifier(&name) {
                    return Err(format!("invalid placeholder `${{{name}}}`"));
                }
                if is_reserved(&name) {
                    return Err(format!("`{name}` cannot be used as a placeholder name"));
                }
                if !literal.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut literal)));
                }
                pieces.push(Piece::Placeholder(name));
            }
            _ => literal.push('$'),
        }
    }
    if !literal.is_empty() {
        pieces.push(Piece::Text(literal));
    }
    Ok(pieces)
}

/// Parses one catalog file. Every problem is collected; the catalog holds the keys that parsed.
pub fn parse_catalog(locale: &str, text: &str) -> (Catalog, Vec<CatalogProblem>) {
    let mut problems = Vec::new();
    let mut catalog = Catalog::new();
    let value = match json::decode(text) {
        Ok(value) => value,
        Err(err) => {
            problems.push(problem(
                FUSE_I18N_SYNTAX,
                locale,
                None,
                format!("invalid JSON: {err}"),
            ));
            return (catalog, problems);
        }
    };
    let JsonValue::Object(entries) = value else {
        problems.push(problem(
            FUSE_I18N_SYNTAX,
            locale,
            None,
            "a catalog must be a JSON object".to_string(),
        ));
        return (catalog, problems);
    };
    for (key, value) in entries {
        if !is_identifier(&key) || is_reserved(&key) {
            problems.push(problem(
                FUSE_I18N_SYNTAX,
                locale,
                Some(&key),
                format!(
                    "key `{key}` must be a function name (letters, digits, `_`; not a keyword)"
                ),
            ));
            continue;
        }
        match parse_message(locale, &key, &value) {
            Ok(message) => {
                catalog.insert(key, message);
            }
            Err(found) => problems.extend(found),
        }
    }
    (catalog, problems)
}

fn parse_message(
    locale: &str,
    key: &str,
    value: &JsonValue,
) -> Result<Message, Vec<CatalogProblem>> {
    match value {
        JsonValue::String(text) => parse_pieces(text).map(Message::Text).map_err(|msg| {
            vec![problem(
                FUSE_I18N_SYNTAX,
                locale,
                Some(key),
                format!("{key}: {msg}"),
            )]
        }),
        JsonValue::Object(forms) => {
            let mut problems = Vec::new();
            let mut parsed = BTreeMap::new();
            for (name, form) in forms {
                let Some(category) = PluralCategory::from_name(name) else {
                    problems.push(problem(
                        FUSE_I18N_PLURAL_FORM,
                        locale,
                        Some(key),
                        format!("{key}: `{name}` is not a plural category (zero, one, two, few, many, other)"),
                    ));
                    continue;
                };
                match form {
                    JsonValue::String(text) => match parse_pieces(text) {
                        Ok(pieces) => {
                            parsed.insert(PluralKey::new(category), pieces);
                        }
                        Err(msg) => problems.push(problem(
                            FUSE_I18N_SYNTAX,
                            locale,
                            Some(key),
                            format!("{key}.{name}: {msg}"),
                        )),
                    },
                    JsonValue::Object(_) => problems.push(problem(
                        FUSE_I18N_PLURAL_FORM,
                        locale,
                        Some(key),
                        format!("{key}.{name}: nested plurals are not supported"),
                    )),
                    _ => problems.push(problem(
                        FUSE_I18N_SYNTAX,
                        locale,
                        Some(key),
                        format!("{key}.{name}: a plural form must be a string"),
                    )),
                }
            }
            // An `other` form that failed to parse was already reported.
            if !forms.contains_key("other") {
                problems.push(problem(
                    FUSE_I18N_PLURAL_FORM,
                    locale,
                    Some(key),
                    format!("{key}: a plural needs an `other` form"),
                ));
            }
            if problems.is_empty() {
                Ok(Message::Plural(parsed))
            } else {
                Err(problems)
            }
        }
        _ => Err(vec![problem(
            FUSE_I18N_SYNTAX,
            locale,
            Some(key),
            format!("{key}: a message must be a string or a plural object"),
        )]),
    }
}

/// Cross-locale checks. `catalogs` holds every configured locale's parsed catalog, in configured
/// order; the default locale defines each message's signature.
pub fn validate(config: &I18nConfig, catalogs: &[(String, Catalog)]) -> Vec<CatalogProblem> {
    let mut problems = Vec::new();
    let Some((_, default)) = catalogs
        .iter()
        .find(|(locale, _)| *locale == config.default)
    else {
        return problems;
    };
    for (locale, catalog) in catalogs {
        for (key, message) in catalog {
            // A category the locale never produces can never be chosen.
            if let Message::Plural(forms) = message {
                let produced = plural_categories(locale);
                for form in forms.keys() {
                    if !produced.contains(&form.category()) {
                        problems.push(problem(
                            FUSE_I18N_PLURAL_FORM,
                            locale,
                            Some(key),
                            format!(
                                "{key}: `{}` is never produced for `{locale}` (it uses {})",
                                form.category().as_str(),
                                produced
                                    .iter()
                                    .map(|c| c.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                        ));
                    }
                }
            }
        }
        if *locale == config.default {
            continue;
        }
        for (key, expected) in default {
            let Some(found) = catalog.get(key) else {
                problems.push(problem(
                    FUSE_I18N_KEY_MISSING,
                    locale,
                    None,
                    format!(
                        "`{key}` is in `{}` but missing in `{locale}`",
                        config.default
                    ),
                ));
                continue;
            };
            if expected.is_plural() != found.is_plural() {
                problems.push(problem(
                    FUSE_I18N_PLURAL_FORM,
                    locale,
                    Some(key),
                    format!(
                        "{key}: `{}` has a {} message but `{locale}` has a {} one",
                        config.default,
                        if expected.is_plural() {
                            "plural"
                        } else {
                            "plain"
                        },
                        if found.is_plural() { "plural" } else { "plain" },
                    ),
                ));
            } else if expected.placeholders() != found.placeholders() {
                problems.push(problem(
                    FUSE_I18N_PLACEHOLDER_MISMATCH,
                    locale,
                    Some(key),
                    format!(
                        "{key}: placeholders {} in `{}` but {} in `{locale}`",
                        render_set(&expected.placeholders()),
                        config.default,
                        render_set(&found.placeholders()),
                    ),
                ));
            }
        }
        for key in catalog.keys() {
            if !default.contains_key(key) {
                problems.push(problem(
                    FUSE_I18N_KEY_MISSING,
                    locale,
                    Some(key),
                    format!(
                        "`{key}` is in `{locale}` but missing in `{}`",
                        config.default
                    ),
                ));
            }
        }
    }
    problems
}

fn render_set(set: &BTreeSet<String>) -> String {
    format!("{{{}}}", set.iter().cloned().collect::<Vec<_>>().join(", "))
}

fn string_literal(pieces: &[Piece]) -> String {
    let mut out = String::from("\"");
    for piece in pieces {
        match piece {
            Piece::Text(text) => {
                for c in text.chars() {
                    match c {
                        '\\' => out.push_str("\\\\"),
                        '"' => out.push_str("\\\""),
                        '$' => out.push_str("\\$"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        c => out.push(c),
                    }
                }
            }
            Piece::Placeholder(name) => {
                out.push_str("${");
                out.push_str(name);
                out.push('}');
            }
        }
    }
    out.push('"');
    out
}

/// The returns for one locale's message, indented by `indent` spaces.
fn message_body(message: &Message, indent: usize) -> String {
    let pad = " ".repeat(indent);
    match message {
        Message::Text(pieces) => format!("{pad}return {}\n", string_literal(pieces)),
        Message::Plural(forms) => {
            let mut out = String::new();
            let other = PluralKey::new(PluralCategory::Other);
            for (key, pieces) in forms {
                if *key == other {
                    continue;
                }
                out.push_str(&format!(
                    "{pad}if category == \"{}\":\n{pad}  return {}\n",
                    key.category().as_str(),
                    string_literal(pieces)
                ));
            }
            out.push_str(&format!("{pad}return {}\n", string_literal(&forms[&other])));
            out
        }
    }
}

/// The declaration line of the function generated for `key`, without the trailing colon.
pub fn signature(key: &str, message: &Message) -> String {
    let mut params = vec!["locale: I18n.Locale".to_string()];
    if message.is_plural() {
        params.push("count: Int".to_string());
    }
    for name in message.placeholders() {
        params.push(format!("{name}: String"));
    }
    format!("fn {key}({}) -> String", params.join(", "))
}

/// A message as a translator wrote it: placeholders as `${name}`, plural forms as
/// `one: ... | other: ...`. For hover text.
pub fn preview(message: &Message) -> String {
    fn pieces_text(pieces: &[Piece]) -> String {
        pieces
            .iter()
            .map(|piece| match piece {
                Piece::Text(text) => text.replace('$', "$$"),
                Piece::Placeholder(name) => format!("${{{name}}}"),
            })
            .collect()
    }
    match message {
        Message::Text(pieces) => pieces_text(pieces),
        Message::Plural(forms) => forms
            .iter()
            .map(|(key, pieces)| format!("{}: {}", key.category().as_str(), pieces_text(pieces)))
            .collect::<Vec<_>>()
            .join(" | "),
    }
}

/// Byte ranges of the quoted top-level keys of a catalog file, `"key"` included.
pub fn key_spans(text: &str) -> BTreeMap<String, (usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = BTreeMap::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' => {
                let start = i;
                i += 1;
                let mut raw = String::new();
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 1;
                    }
                    raw.push(bytes[i] as char);
                    i += 1;
                }
                let end = (i + 1).min(bytes.len());
                if depth == 1 {
                    let rest = text[end..].trim_start();
                    if rest.starts_with(':') {
                        out.entry(raw).or_insert((start, end));
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Source of the module for a validated set of catalogs: one function per default-locale key.
/// Parameters are `locale`, then `count` for a plural, then the other placeholders sorted by name.
pub fn module_source(config: &I18nConfig, catalogs: &[(String, Catalog)]) -> String {
    let mut out = String::from("import I18n from \"std:i18n\"\n");
    let Some((_, default)) = catalogs
        .iter()
        .find(|(locale, _)| *locale == config.default)
    else {
        return out;
    };
    for (key, message) in default {
        out.push_str(&format!("\n{}:\n", signature(key, message)));
        out.push_str("  let locale_tag = I18n.tag(locale)\n");
        if message.is_plural() {
            out.push_str("  let category = i18n.plural(locale_tag, count)\n");
        }
        for locale in &config.locales {
            if *locale == config.default {
                continue;
            }
            let found = catalogs
                .iter()
                .find(|(name, _)| name == locale)
                .and_then(|(_, catalog)| catalog.get(key));
            if let Some(found) = found {
                out.push_str(&format!("  if locale_tag == \"{locale}\":\n"));
                out.push_str(&message_body(found, 4));
            }
        }
        // Every `Locale` is configured, so what is left is the default locale.
        out.push_str(&message_body(message, 2));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::RawI18nConfig;

    fn config(default: &str, locales: &[&str]) -> I18nConfig {
        I18nConfig::validate(Some(&RawI18nConfig {
            default: Some(default.to_string()),
            locales: Some(locales.iter().map(|s| s.to_string()).collect()),
            cookie: None,
            catalogs: Vec::new(),
        }))
        .unwrap()
    }

    fn catalog(locale: &str, json: &str) -> Catalog {
        let (catalog, problems) = parse_catalog(locale, json);
        assert!(problems.is_empty(), "{problems:?}");
        catalog
    }

    #[test]
    fn pieces() {
        use Piece::*;
        let t = |s: &str| Text(s.to_string());
        let p = |s: &str| Placeholder(s.to_string());
        assert_eq!(parse_pieces("").unwrap(), []);
        assert_eq!(parse_pieces("plain").unwrap(), [t("plain")]);
        assert_eq!(
            parse_pieces("Hi ${name}!").unwrap(),
            [t("Hi "), p("name"), t("!")]
        );
        assert_eq!(parse_pieces("${a}${b}").unwrap(), [p("a"), p("b")]);
        assert_eq!(parse_pieces("$$").unwrap(), [t("$")]);
        assert_eq!(parse_pieces("$${x}").unwrap(), [t("${x}")]);
        assert_eq!(parse_pieces("$$$").unwrap(), [t("$$")]);
        assert_eq!(parse_pieces("cost $5 or $").unwrap(), [t("cost $5 or $")]);
        assert_eq!(parse_pieces("é 😀 ${n}").unwrap(), [t("é 😀 "), p("n")]);
        for bad in [
            "${",
            "${name",
            "${}",
            "${1a}",
            "${a b}",
            "${type}",
            "${locale}",
            "${i18n}",
            "${a-b}",
        ] {
            assert!(parse_pieces(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn catalog_syntax_problems() {
        let codes = |json: &str| -> Vec<&'static str> {
            parse_catalog("en", json)
                .1
                .into_iter()
                .map(|p| p.code)
                .collect()
        };
        assert_eq!(codes("{}"), Vec::<&str>::new());
        assert_eq!(codes("[]"), [FUSE_I18N_SYNTAX]);
        assert_eq!(codes("{"), [FUSE_I18N_SYNTAX]);
        assert_eq!(codes(r#"{"a": 1}"#), [FUSE_I18N_SYNTAX]);
        assert_eq!(codes(r#"{"a": null}"#), [FUSE_I18N_SYNTAX]);
        assert_eq!(codes(r#"{"a": ["x"]}"#), [FUSE_I18N_SYNTAX]);
        assert_eq!(codes(r#"{"a": "${"}"#), [FUSE_I18N_SYNTAX]);
        assert_eq!(codes(r#"{"a b": "x"}"#), [FUSE_I18N_SYNTAX]);
        assert_eq!(codes(r#"{"fn": "x"}"#), [FUSE_I18N_SYNTAX]);
        assert_eq!(codes(r#"{"1a": "x"}"#), [FUSE_I18N_SYNTAX]);
        assert_eq!(codes(r#"{"a": {"other": 1}}"#), [FUSE_I18N_SYNTAX]);
        assert_eq!(codes(r#"{"a": {"one": "x"}}"#), [FUSE_I18N_PLURAL_FORM]);
        assert_eq!(
            codes(r#"{"a": {"other": "x", "some": "y"}}"#),
            [FUSE_I18N_PLURAL_FORM]
        );
        assert_eq!(
            codes(r#"{"a": {"other": {"other": "x"}}}"#),
            [FUSE_I18N_PLURAL_FORM]
        );
        assert_eq!(codes(r#"{"a": {}}"#), [FUSE_I18N_PLURAL_FORM]);
    }

    #[test]
    fn cross_locale_checks() {
        let config = config("en", &["en", "de", "ja"]);
        let en = catalog(
            "en",
            r#"{"hi": "Hi ${name}", "inbox": {"one": "${count} msg", "other": "${count} msgs"}, "save": "Save"}"#,
        );
        let de = catalog(
            "de",
            r#"{"hi": "Hallo ${name}", "inbox": {"one": "${count} Nachricht", "other": "${count} Nachrichten"}, "save": "Speichern"}"#,
        );
        let ja = catalog(
            "ja",
            r#"{"hi": "${name}さん", "inbox": {"other": "${count}件"}, "save": "保存"}"#,
        );
        let all = |de: Catalog, ja: Catalog| {
            validate(
                &config,
                &[
                    ("en".into(), en.clone()),
                    ("de".into(), de),
                    ("ja".into(), ja),
                ],
            )
            .into_iter()
            .map(|p| (p.code, p.locale))
            .collect::<Vec<_>>()
        };
        assert_eq!(all(de.clone(), ja.clone()), []);

        let mut missing = de.clone();
        missing.remove("save");
        assert_eq!(
            all(missing, ja.clone()),
            [(FUSE_I18N_KEY_MISSING, "de".to_string())]
        );

        let mut extra = de.clone();
        extra.insert("bonus".into(), Message::Text(vec![]));
        assert_eq!(
            all(extra, ja.clone()),
            [(FUSE_I18N_KEY_MISSING, "de".to_string())]
        );

        let wrong = catalog(
            "de",
            r#"{"hi": "Hallo", "inbox": {"one": "x", "other": "y"}, "save": "S"}"#,
        );
        assert_eq!(
            all(wrong, ja.clone()),
            [(FUSE_I18N_PLACEHOLDER_MISMATCH, "de".to_string())]
        );

        let more = catalog(
            "de",
            r#"{"hi": "Hallo ${name} ${extra}", "inbox": {"one": "x", "other": "y"}, "save": "S"}"#,
        );
        assert_eq!(
            all(more, ja.clone()),
            [(FUSE_I18N_PLACEHOLDER_MISMATCH, "de".to_string())]
        );

        let plain = catalog("de", r#"{"hi": "H ${name}", "inbox": "x", "save": "S"}"#);
        assert_eq!(
            all(plain, ja.clone()),
            [(FUSE_I18N_PLURAL_FORM, "de".to_string())]
        );

        // `few` is never produced for `de`; `one` never for `ja`.
        let few = catalog(
            "de",
            r#"{"hi": "H ${name}", "inbox": {"few": "x", "other": "y"}, "save": "S"}"#,
        );
        assert_eq!(
            all(few, ja.clone()),
            [(FUSE_I18N_PLURAL_FORM, "de".to_string())]
        );
        let ja_one = catalog(
            "ja",
            r#"{"hi": "${name}", "inbox": {"one": "x", "other": "y"}, "save": "S"}"#,
        );
        assert_eq!(all(de, ja_one), [(FUSE_I18N_PLURAL_FORM, "ja".to_string())]);
    }

    #[test]
    fn plural_forms_may_omit_count_and_placeholders_are_a_union() {
        let config = config("en", &["en"]);
        let en = catalog(
            "en",
            r#"{"left": {"one": "One item for ${who}", "other": "${count} items for ${who}"}}"#,
        );
        assert_eq!(
            en["left"].placeholders().into_iter().collect::<Vec<_>>(),
            ["who"]
        );
        let src = module_source(&config, &[("en".into(), en)]);
        assert!(
            src.contains("fn left(locale: I18n.Locale, count: Int, who: String) -> String:"),
            "{src}"
        );
    }

    #[test]
    fn generated_source_shape() {
        let config = config("en", &["en", "de"]);
        let en = catalog(
            "en",
            r#"{"hi": "Hi ${name}!", "price": "$$5 \"q\" \\ ${a}${b}", "n": {"one": "${count} x", "other": "${count} xs"}}"#,
        );
        let de = catalog(
            "de",
            r#"{"hi": "Hallo ${name}!", "price": "$$6 ${a}${b}", "n": {"one": "${count} y", "other": "${count} ys"}}"#,
        );
        let src = module_source(&config, &[("en".into(), en), ("de".into(), de)]);
        let expected = r#"import I18n from "std:i18n"

fn hi(locale: I18n.Locale, name: String) -> String:
  let locale_tag = I18n.tag(locale)
  if locale_tag == "de":
    return "Hallo ${name}!"
  return "Hi ${name}!"

fn n(locale: I18n.Locale, count: Int) -> String:
  let locale_tag = I18n.tag(locale)
  let category = i18n.plural(locale_tag, count)
  if locale_tag == "de":
    if category == "one":
      return "${count} y"
    return "${count} ys"
  if category == "one":
    return "${count} x"
  return "${count} xs"

fn price(locale: I18n.Locale, a: String, b: String) -> String:
  let locale_tag = I18n.tag(locale)
  if locale_tag == "de":
    return "\$6 ${a}${b}"
  return "\$5 \"q\" \\ ${a}${b}"
"#;
        assert_eq!(src, expected);
    }

    #[test]
    fn key_spans_find_top_level_keys_only() {
        let text = "{\n  \"save\": \"say \\\"inbox\\\": ok\",\n  \"inbox\": {\"one\": \"a\", \"other\": \"b\"},\n  \"label\" : \"inbox\"\n}";
        let spans = key_spans(text);
        let keys: Vec<&str> = spans.keys().map(String::as_str).collect();
        assert_eq!(keys, ["inbox", "label", "save"]);
        for (key, (start, end)) in &spans {
            assert_eq!(&text[*start..*end], format!("\"{key}\""));
        }
        // The key, not the same word inside the `save` value or the `label` value.
        assert_eq!(spans["inbox"].0, text.find("\"inbox\": {").unwrap());
    }

    #[test]
    fn signature_and_preview_describe_a_message() {
        let en = catalog(
            "en",
            r#"{"hi": "Hi ${name}, $$5", "n": {"one": "${count} item", "other": "${count} items"}}"#,
        );
        assert_eq!(
            signature("hi", &en["hi"]),
            "fn hi(locale: I18n.Locale, name: String) -> String"
        );
        assert_eq!(preview(&en["hi"]), "Hi ${name}, $$5");
        assert_eq!(
            signature("n", &en["n"]),
            "fn n(locale: I18n.Locale, count: Int) -> String"
        );
        assert_eq!(
            preview(&en["n"]),
            "one: ${count} item | other: ${count} items"
        );
    }
}
