//! `std:i18n` (RFC 0020): locale tags, `Accept-Language` negotiation, cardinal plural rules, and
//! the generated `std:i18n` module source.
//!
//! Everything observable lives here so the AST and native backends share it: both reach it only
//! through the `i18n.parse` / `i18n.negotiate` builtins in `runtime_tooling.rs`.

/// CLDR release the plural table below was taken from (`cldr-core/supplemental/plurals.json`).
pub const CLDR_VERSION: &str = "49";

pub const FUSE_I18N_CONFIG: &str = "FUSE_I18N_CONFIG";
pub const FUSE_I18N_LOCALE_UNSUPPORTED: &str = "FUSE_I18N_LOCALE_UNSUPPORTED";
pub const FUSE_I18N_WRONG_CONTEXT: &str = "FUSE_I18N_WRONG_CONTEXT";
pub const FUSE_I18N_INTERNAL: &str = "FUSE_I18N_INTERNAL";
pub const FUSE_I18N_CATALOG_UNKNOWN: &str = "FUSE_I18N_CATALOG_UNKNOWN";
pub const FUSE_I18N_CATALOG_MISSING: &str = "FUSE_I18N_CATALOG_MISSING";
pub const FUSE_I18N_KEY_MISSING: &str = "FUSE_I18N_KEY_MISSING";
pub const FUSE_I18N_PLACEHOLDER_MISMATCH: &str = "FUSE_I18N_PLACEHOLDER_MISMATCH";
pub const FUSE_I18N_PLURAL_FORM: &str = "FUSE_I18N_PLURAL_FORM";
pub const FUSE_I18N_SYNTAX: &str = "FUSE_I18N_SYNTAX";

pub const DEFAULT_COOKIE: &str = "lang";

/// CLDR cardinal plural categories.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PluralCategory {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl PluralCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            PluralCategory::Zero => "zero",
            PluralCategory::One => "one",
            PluralCategory::Two => "two",
            PluralCategory::Few => "few",
            PluralCategory::Many => "many",
            PluralCategory::Other => "other",
        }
    }
}

impl PluralCategory {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "zero" => PluralCategory::Zero,
            "one" => PluralCategory::One,
            "two" => PluralCategory::Two,
            "few" => PluralCategory::Few,
            "many" => PluralCategory::Many,
            "other" => PluralCategory::Other,
            _ => return None,
        })
    }
}

/// The categories a language's rule can produce for an integer operand. Empty when the language
/// has no entry in the table.
pub fn plural_categories(tag: &str) -> &'static [PluralCategory] {
    use PluralCategory::*;
    match language_of(tag).as_str() {
        "en" | "de" | "nl" => &[One, Other],
        "es" | "it" => &[One, Many, Other],
        "ja" | "ko" | "zh" => &[Other],
        _ => &[],
    }
}

pub fn plural_supported(tag: &str) -> bool {
    !plural_categories(tag).is_empty()
}

/// Cardinal plural category of integer `n` (CLDR operands `i = |n|`, `v = 0`, `e = 0`).
/// `None` when the language has no entry. Regions inherit the language rule.
pub fn plural_category(tag: &str, n: i64) -> Option<PluralCategory> {
    let abs = n.unsigned_abs();
    let category = match language_of(tag).as_str() {
        "en" | "de" | "nl" | "it" if abs == 1 => PluralCategory::One,
        "es" if abs == 1 => PluralCategory::One,
        "es" | "it" if abs != 0 && abs.is_multiple_of(1_000_000) => PluralCategory::Many,
        "en" | "de" | "nl" | "es" | "it" | "ja" | "ko" | "zh" => PluralCategory::Other,
        _ => return None,
    };
    Some(category)
}

fn language_of(tag: &str) -> String {
    tag.split('-').next().unwrap_or("").to_ascii_lowercase()
}

/// `language` or `language-REGION` (2–3 ASCII letters, optionally `-` and 2 ASCII letters), in any
/// case, to its canonical form (`de`, `de-AT`). `None` for anything else.
pub fn canonical_tag(raw: &str) -> Option<String> {
    let (language, region) = match raw.split_once('-') {
        Some((language, region)) => (language, Some(region)),
        None => (raw, None),
    };
    let letters = |part: &str, min: usize, max: usize| {
        (min..=max).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphabetic())
    };
    if !letters(language, 2, 3) {
        return None;
    }
    let mut out = language.to_ascii_lowercase();
    if let Some(region) = region {
        if !letters(region, 2, 2) {
            return None;
        }
        out.push('-');
        out.push_str(&region.to_ascii_uppercase());
    }
    Some(out)
}

/// Raw `[i18n]` values from `fuse.toml`, before validation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RawI18nConfig {
    pub default: Option<String>,
    pub locales: Option<Vec<String>>,
    pub cookie: Option<String>,
    /// `[i18n.catalogs]`: catalog name to directory (relative to the directory of `fuse.toml`).
    pub catalogs: Vec<(String, String)>,
}

/// Validated `[i18n]` configuration. Tags are canonical and unique; `default` is one of them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct I18nConfig {
    pub default: String,
    pub locales: Vec<String>,
    pub cookie: String,
    /// Catalog name to directory, in the order written.
    pub catalogs: Vec<(String, String)>,
}

/// A configuration problem: a diagnostic code and its message.
pub type ConfigProblem = (&'static str, String);

impl I18nConfig {
    pub fn validate(raw: Option<&RawI18nConfig>) -> Result<I18nConfig, Vec<ConfigProblem>> {
        let Some(raw) = raw else {
            return Err(vec![(
                FUSE_I18N_CONFIG,
                "`std:i18n` needs an `[i18n]` section in fuse.toml (`default` and `locales`)"
                    .to_string(),
            )]);
        };
        let mut problems: Vec<ConfigProblem> = Vec::new();
        let mut locales: Vec<String> = Vec::new();
        match &raw.locales {
            None => problems.push((FUSE_I18N_CONFIG, "[i18n] is missing `locales`".to_string())),
            Some(tags) if tags.is_empty() => problems.push((
                FUSE_I18N_CONFIG,
                "[i18n] `locales` must not be empty".to_string(),
            )),
            Some(tags) => {
                for tag in tags {
                    let Some(canonical) = canonical_tag(tag) else {
                        problems.push((
                            FUSE_I18N_CONFIG,
                            format!(
                                "invalid locale tag `{tag}`: expected `language` or `language-REGION` (for example `de`, `de-AT`)"
                            ),
                        ));
                        continue;
                    };
                    if locales.contains(&canonical) {
                        problems.push((
                            FUSE_I18N_CONFIG,
                            format!("duplicate locale `{canonical}` in [i18n] `locales`"),
                        ));
                        continue;
                    }
                    if !plural_supported(&canonical) {
                        problems.push((
                            FUSE_I18N_LOCALE_UNSUPPORTED,
                            format!(
                                "locale `{canonical}` has no plural rule (supported languages: en, de, nl, es, it, ja, ko, zh)"
                            ),
                        ));
                    }
                    locales.push(canonical);
                }
            }
        }
        let mut default = String::new();
        match &raw.default {
            None => problems.push((FUSE_I18N_CONFIG, "[i18n] is missing `default`".to_string())),
            Some(tag) => match canonical_tag(tag) {
                Some(canonical) if locales.contains(&canonical) => default = canonical,
                _ => problems.push((
                    FUSE_I18N_CONFIG,
                    format!("[i18n] `default` (`{tag}`) must be one of `locales`"),
                )),
            },
        }
        let cookie = raw
            .cookie
            .clone()
            .unwrap_or_else(|| DEFAULT_COOKIE.to_string());
        if cookie.is_empty()
            || !cookie
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            problems.push((
                FUSE_I18N_CONFIG,
                format!("[i18n] `cookie` (`{cookie}`) must be letters, digits, `_` or `-`"),
            ));
        }
        for (name, dir) in &raw.catalogs {
            let valid_name = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            if !valid_name {
                problems.push((
                    FUSE_I18N_CONFIG,
                    format!("[i18n.catalogs] name `{name}` must be letters, digits, `_` or `-`"),
                ));
            }
            if dir.is_empty() {
                problems.push((
                    FUSE_I18N_CONFIG,
                    format!("[i18n.catalogs] `{name}` needs a directory"),
                ));
            }
        }
        if problems.is_empty() {
            Ok(I18nConfig {
                default,
                locales,
                cookie,
                catalogs: raw.catalogs.clone(),
            })
        } else {
            Err(problems)
        }
    }
}

/// `I18n.parse`: exact, case-insensitive match against the configured tags; returns the canonical
/// configured tag.
pub fn parse_tag(tag: &str, locales: &[&str]) -> Option<String> {
    locales
        .iter()
        .find(|configured| configured.eq_ignore_ascii_case(tag))
        .map(|configured| configured.to_string())
}

/// `I18n.negotiate` (RFC 0020 section 2). `locales` holds canonical tags in configured order.
pub fn negotiate(header: Option<&str>, locales: &[&str], default: &str) -> String {
    let Some(header) = header else {
        return default.to_string();
    };
    let mut entries: Vec<(f64, &str)> = Vec::new();
    for entry in header.split(',') {
        let mut parts = entry.split(';');
        let tag = parts.next().unwrap_or("").trim();
        if tag.is_empty() || tag == "*" {
            continue;
        }
        let mut q = 1.0;
        let mut valid = true;
        for param in parts {
            let param = param.trim();
            let Some((name, value)) = param.split_once('=') else {
                continue;
            };
            if name.trim().eq_ignore_ascii_case("q") {
                match parse_q(value.trim()) {
                    Some(value) => q = value,
                    None => valid = false,
                }
            }
        }
        // `q=0` means "not acceptable" (RFC 9110), so the entry cannot win.
        if valid && q > 0.0 {
            entries.push((q, tag));
        }
    }
    // Stable: equal `q` keeps header order.
    entries.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, tag) in entries {
        if let Some(found) = match_entry(tag, locales) {
            return found;
        }
    }
    default.to_string()
}

/// `0`, `1`, or `0.d`/`1.0` with up to three digits (RFC 9110 qvalue); anything else is `None`.
fn parse_q(value: &str) -> Option<f64> {
    let (whole, frac) = match value.split_once('.') {
        Some((whole, frac)) => (whole, frac),
        None => (value, ""),
    };
    if !matches!(whole, "0" | "1")
        || frac.len() > 3
        || !frac.bytes().all(|b| b.is_ascii_digit())
        || value.ends_with('.')
    {
        return None;
    }
    let q: f64 = value.parse().ok()?;
    (0.0..=1.0).contains(&q).then_some(q)
}

fn match_entry(tag: &str, locales: &[&str]) -> Option<String> {
    if let Some(exact) = locales.iter().find(|l| l.eq_ignore_ascii_case(tag)) {
        return Some(exact.to_string());
    }
    let language = tag.split('-').next().unwrap_or("");
    if language.is_empty() || !language.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    if let Some(bare) = locales.iter().find(|l| l.eq_ignore_ascii_case(language)) {
        return Some(bare.to_string());
    }
    locales
        .iter()
        .find(|l| language_of(l) == language.to_ascii_lowercase())
        .map(|l| l.to_string())
}

/// Source of the `std:i18n` module for a validated configuration. The locale list is embedded as
/// literals, so AST, native and AOT builds carry the configuration with the program.
///
/// `Locale` is a built-in scalar (RFC 0022). The checker maps the name to `Ty::Locale`, and inside
/// this module alone a `String` converts to and from it, which is how the functions below build
/// values. The `type Locale` declaration only carries the configured set (see [`locale_tags`]) and
/// gives the name something to export and resolve; it is dropped before either backend runs.
pub fn module_source(config: &I18nConfig) -> String {
    let joined = config.locales.join(",");
    let list = config
        .locales
        .iter()
        .map(|tag| format!("\"{tag}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let pattern = locale_pattern(&config.locales);
    format!(
        r#"
## A configured locale: a value of `[i18n] locales`, `"de"` on the wire. Obtain one with `parse`, `negotiate`, `from_request`, `default`, or from a route parameter, `body` or `form` field.
type Locale:
  configured: String(regex("{pattern}"))

## The locale from `default` in `[i18n]`.
fn default() -> Locale:
  return "{default}"

## Every configured locale, in `[i18n] locales` order.
fn locales() -> List<Locale>:
  return [{list}]

## Canonical tag of `l`, for `<html lang>` or a cookie.
fn tag(l: Locale) -> String:
  return l

## Match `tag` against the configured locales, ignoring case. `null` when it is not configured.
fn parse(tag: String) -> Locale?:
  let canonical = i18n.parse(tag, "{joined}") ?? ""
  if canonical == "":
    return null
  return canonical

## Pick a locale from an `Accept-Language` value. A missing or unmatched header gives the default.
fn negotiate(header: String?) -> Locale:
  return i18n.negotiate(header, "{joined}", "{default}")

## Locale of the current request: the language cookie, then `Accept-Language`, then the default. Route handlers only (`requires network`).
fn from_request() -> Locale:
  let raw = request.cookie("{cookie}") ?? ""
  let canonical = i18n.parse(raw, "{joined}") ?? ""
  if canonical != "":
    return canonical
  return i18n.negotiate(request.header("accept-language"), "{joined}", "{default}")
"#,
        default = config.default,
        cookie = config.cookie,
    )
}

/// Regex that accepts exactly the configured tags.
fn locale_pattern(locales: &[String]) -> String {
    format!("^({})$", locales.join("|"))
}

/// The configured tags a `std:i18n` module carries in its `type Locale` declaration, in
/// `[i18n] locales` order. `None` when `program` is not that module.
pub fn locale_tags(program: &crate::ast::Program) -> Option<Vec<String>> {
    use crate::ast::{ExprKind, Item, Literal, TypeRefKind};
    let decl = program.items.iter().find_map(|item| match item {
        Item::Type(decl) if decl.name.name == "Locale" => Some(decl),
        _ => None,
    })?;
    let [field] = decl.fields.as_slice() else {
        return None;
    };
    let TypeRefKind::Refined { args, .. } = &field.ty.kind else {
        return None;
    };
    let ExprKind::Call { args, .. } = &args.first()?.kind else {
        return None;
    };
    let ExprKind::Literal(Literal::String(pattern)) = &args.first()?.value.kind else {
        return None;
    };
    let inner = pattern.strip_prefix("^(")?.strip_suffix(")$")?;
    Some(inner.split('|').map(str::to_string).collect())
}

/// `String(regex("^(en|de)$"))`: what a `Locale` is once the checker is done with it.
pub fn locale_type_ref(tags: &[String]) -> crate::ast::TypeRef {
    use crate::ast::{CallArg, Expr, ExprKind, Ident, Literal, TypeRef, TypeRefKind};
    use crate::span::Span;
    let span = Span::default();
    let ident = |name: &str| Ident {
        name: name.to_string(),
        span,
    };
    let pattern = Expr {
        kind: ExprKind::Literal(Literal::String(locale_pattern(tags))),
        span,
    };
    let regex = Expr {
        kind: ExprKind::Call {
            callee: Box::new(Expr {
                kind: ExprKind::Ident(ident("regex")),
                span,
            }),
            args: vec![CallArg {
                name: None,
                value: pattern,
                span,
                comma_before: None,
                is_block_sugar: false,
            }],
            type_args: Vec::new(),
            slot_fills: Vec::new(),
        },
        span,
    };
    TypeRef {
        kind: TypeRefKind::Refined {
            base: ident("String"),
            args: vec![regex],
        },
        span,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EN_DE_AT: [&str; 3] = ["en", "de-AT", "de"];

    #[test]
    fn canonical_tags() {
        assert_eq!(canonical_tag("de").as_deref(), Some("de"));
        assert_eq!(canonical_tag("DE-at").as_deref(), Some("de-AT"));
        assert_eq!(canonical_tag("fil").as_deref(), Some("fil"));
        for bad in [
            "", "d", "deu1", "de-", "de-A", "de-AUT", "de-419", "zh-Hans", "de_AT", " de",
        ] {
            assert_eq!(canonical_tag(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn parse_is_exact_and_canonical() {
        assert_eq!(parse_tag("DE-at", &EN_DE_AT).as_deref(), Some("de-AT"));
        assert_eq!(parse_tag("de", &EN_DE_AT).as_deref(), Some("de"));
        assert_eq!(parse_tag("fr", &EN_DE_AT), None);
        assert_eq!(parse_tag("de-CH", &EN_DE_AT), None);
        assert_eq!(parse_tag("", &EN_DE_AT), None);
    }

    fn neg(header: &str) -> String {
        negotiate(Some(header), &["en", "de"], "en")
    }

    #[test]
    fn negotiate_defaults() {
        assert_eq!(negotiate(None, &["en", "de"], "de"), "de");
        assert_eq!(negotiate(Some(""), &["en", "de"], "de"), "de");
        assert_eq!(negotiate(Some("  "), &["en", "de"], "de"), "de");
        assert_eq!(neg("fr, ja;q=0.9"), "en");
        assert_eq!(neg("*"), "en");
        assert_eq!(neg("*, de;q=0.1"), "de");
    }

    #[test]
    fn negotiate_orders_by_q_then_position() {
        assert_eq!(neg("en;q=0.5, de;q=0.8"), "de");
        assert_eq!(neg("de;q=0.8, en;q=0.8"), "de");
        assert_eq!(neg("en;q=0.8, de;q=0.8"), "en");
        assert_eq!(neg("fr, de;q=0.7, en;q=0.2"), "de");
        assert_eq!(neg("de, en;q=1.0"), "de");
        assert_eq!(neg("en;q=1, de"), "en");
    }

    #[test]
    fn negotiate_malformed_q_drops_the_entry() {
        assert_eq!(neg("de;q=abc, en;q=0.1"), "en");
        assert_eq!(neg("de;q=1.5, en;q=0.1"), "en");
        assert_eq!(neg("de;q=-1, en;q=0.1"), "en");
        assert_eq!(neg("de;q=0.1234, en;q=0.1"), "en");
        assert_eq!(neg("de;q=, en;q=0.1"), "en");
        assert_eq!(neg("de;q=1., en;q=0.1"), "en");
        assert_eq!(neg("de;q=0, en;q=0.1"), "en");
        assert_eq!(neg("de;q=0, fr"), "en");
    }

    #[test]
    fn negotiate_tolerates_spacing_case_and_other_params() {
        assert_eq!(neg("  DE ; Q=0.9 , en;q=0.1"), "de");
        assert_eq!(neg("de;level=1;q=0.9, en;q=0.5"), "de");
        assert_eq!(neg(",,de,,"), "de");
    }

    #[test]
    fn negotiate_matches_region_and_language() {
        let locales = ["en", "de-AT", "de", "pt-BR"];
        let n = |h: &str| negotiate(Some(h), &locales, "en");
        assert_eq!(n("de-AT"), "de-AT");
        assert_eq!(n("de-at"), "de-AT");
        assert_eq!(n("de-CH"), "de");
        assert_eq!(n("de-DE, en;q=0.5"), "de");
        assert_eq!(n("pt"), "pt-BR");
        assert_eq!(n("pt-PT"), "pt-BR");
        assert_eq!(n("zh-Hans-CN, de;q=0.5"), "de");
        // `de` matches the first configured `de-*` when no bare `de` is configured.
        assert_eq!(
            negotiate(Some("de"), &["en", "de-CH", "de-AT"], "en"),
            "de-CH"
        );
        assert_eq!(
            negotiate(Some("de-DE"), &["en", "de-CH", "de-AT"], "en"),
            "de-CH"
        );
        assert_eq!(n("d3"), "en");
        assert_eq!(n("e"), "en");
    }

    #[test]
    fn plural_boundaries() {
        use PluralCategory::*;
        let cases: &[(&str, &[(i64, PluralCategory)])] = &[
            (
                "en",
                &[
                    (0, Other),
                    (1, One),
                    (2, Other),
                    (5, Other),
                    (11, Other),
                    (21, Other),
                    (100, Other),
                    (1_000_001, Other),
                    (-1, One),
                    (-2, Other),
                ],
            ),
            (
                "de-AT",
                &[(0, Other), (1, One), (2, Other), (21, Other), (-1, One)],
            ),
            (
                "nl",
                &[(0, Other), (1, One), (2, Other), (1_000_000, Other)],
            ),
            (
                "es",
                &[
                    (0, Other),
                    (1, One),
                    (2, Other),
                    (11, Other),
                    (100, Other),
                    (1000, Other),
                    (999_999, Other),
                    (1_000_000, Many),
                    (2_000_000, Many),
                    (1_000_001, Other),
                    (-1, One),
                    (-1_000_000, Many),
                ],
            ),
            (
                "it",
                &[
                    (0, Other),
                    (1, One),
                    (21, Other),
                    (1_000_000, Many),
                    (1_000_001, Other),
                    (-1, One),
                ],
            ),
            (
                "ja",
                &[
                    (0, Other),
                    (1, Other),
                    (2, Other),
                    (1_000_000, Other),
                    (-1, Other),
                ],
            ),
            ("ko-KR", &[(0, Other), (1, Other), (-5, Other)]),
            ("zh", &[(0, Other), (1, Other), (100, Other)]),
        ];
        for (tag, expected) in cases {
            for (n, category) in *expected {
                assert_eq!(plural_category(tag, *n), Some(*category), "{tag} {n}");
                assert!(plural_categories(tag).contains(category), "{tag} {n}");
            }
        }
        assert_eq!(plural_category("i64", 0), None);
        assert_eq!(plural_category("fr", 1), None);
        assert_eq!(plural_category("en", i64::MIN), Some(Other));
        assert_eq!(plural_category("es", i64::MIN), Some(Other));
    }

    #[test]
    fn config_validation() {
        let raw = |default: &str, locales: &[&str]| RawI18nConfig {
            default: Some(default.to_string()),
            locales: Some(locales.iter().map(|s| s.to_string()).collect()),
            cookie: None,
            ..RawI18nConfig::default()
        };
        let ok = I18nConfig::validate(Some(&raw("EN", &["en", "de-at"]))).unwrap();
        assert_eq!(ok.locales, ["en", "de-AT"]);
        assert_eq!(ok.default, "en");
        assert_eq!(ok.cookie, "lang");

        let codes = |raw: Option<&RawI18nConfig>| -> Vec<&'static str> {
            I18nConfig::validate(raw)
                .unwrap_err()
                .into_iter()
                .map(|(code, _)| code)
                .collect()
        };
        assert_eq!(codes(None), [FUSE_I18N_CONFIG]);
        assert_eq!(
            codes(Some(&raw("en", &["en", "fr"]))),
            [FUSE_I18N_LOCALE_UNSUPPORTED]
        );
        assert_eq!(codes(Some(&raw("en", &["en", "EN"]))), [FUSE_I18N_CONFIG]);
        assert_eq!(
            codes(Some(&raw("en", &["en", "de_AT"]))),
            [FUSE_I18N_CONFIG]
        );
        assert_eq!(codes(Some(&raw("de", &["en"]))), [FUSE_I18N_CONFIG]);
        assert_eq!(
            codes(Some(&raw("en", &[]))),
            [FUSE_I18N_CONFIG, FUSE_I18N_CONFIG]
        );
        assert_eq!(
            codes(Some(&RawI18nConfig::default())),
            [FUSE_I18N_CONFIG, FUSE_I18N_CONFIG]
        );
        let mut bad_cookie = raw("en", &["en"]);
        bad_cookie.cookie = Some("a b".to_string());
        assert_eq!(codes(Some(&bad_cookie)), [FUSE_I18N_CONFIG]);
    }
}
