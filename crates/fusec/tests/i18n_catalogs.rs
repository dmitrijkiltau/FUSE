//! Typed message catalogs, `import X from "i18n:<name>"` (RFC 0020, stage 2).

use std::path::{Path, PathBuf};
use std::process::Command;

use fusec::{diag::Diag, loader, sema};

// ── fixtures ──────────────────────────────────────────────────────────────────

const MANIFEST: &str = r#"
[package]
entry = "main.fuse"

[i18n]
default = "en"
locales = ["en", "de", "es", "ja"]

[i18n.catalogs]
app = "i18n/app"
"#;

const EN: &str = r#"{
  "greeting": "Hello ${name}!",
  "inbox": {"one": "${count} message", "other": "${count} messages"},
  "save": "Save",
  "price": "Costs $$5 ${a}${b} \"q\" <b>",
  "files": {"one": "One file", "other": "${count} files"},
  "empty": ""
}"#;
const DE: &str = r#"{
  "greeting": "Hallo ${name}!",
  "inbox": {"one": "${count} Nachricht", "other": "${count} Nachrichten"},
  "save": "Größe speichern",
  "price": "Kostet $$5 ${a}${b}",
  "files": {"one": "Eine Datei", "other": "${count} Dateien"},
  "empty": ""
}"#;
const ES: &str = r#"{
  "greeting": "Hola ${name}!",
  "inbox": {"one": "${count} mensaje", "many": "${count} de mensajes", "other": "${count} mensajes"},
  "save": "Guardar",
  "price": "Cuesta $$5 ${a}${b}",
  "files": {"one": "Un archivo", "many": "${count} de archivos", "other": "${count} archivos"},
  "empty": ""
}"#;
const JA: &str = r#"{
  "greeting": "${name}さん",
  "inbox": {"other": "${count}件"},
  "save": "保存",
  "price": "$$5 ${a}${b}",
  "files": {"other": "${count}個"},
  "empty": ""
}"#;

/// A project with the catalogs above; `edit` may change any of them before it is returned.
fn project(name: &str, edit: impl FnOnce(&mut [(&str, String); 4])) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("i18n_catalogs_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("i18n/app")).expect("create catalog dir");
    std::fs::write(dir.join("fuse.toml"), MANIFEST).expect("write fuse.toml");
    let mut files = [
        ("en", EN.to_string()),
        ("de", DE.to_string()),
        ("es", ES.to_string()),
        ("ja", JA.to_string()),
    ];
    edit(&mut files);
    for (locale, text) in files {
        std::fs::write(dir.join(format!("i18n/app/{locale}.json")), text).expect("write catalog");
    }
    dir
}

fn load(dir: &Path, src: &str) -> (loader::ModuleRegistry, Vec<Diag>) {
    loader::load_program_with_modules(&dir.join("main.fuse"), src)
}

fn codes(diags: &[Diag]) -> Vec<String> {
    let mut out: Vec<String> = diags.iter().filter_map(|d| d.code.clone()).collect();
    out.sort();
    out
}

/// Codes of the loader diagnostics, or of sema's when loading is clean.
fn analyze_codes(dir: &Path, src: &str) -> Vec<String> {
    let (registry, diags) = load(dir, src);
    if !diags.is_empty() {
        return codes(&diags);
    }
    codes(&sema::analyze_registry(&registry).1)
}

fn sema_messages(dir: &Path, src: &str) -> Vec<String> {
    let (registry, diags) = load(dir, src);
    assert!(diags.is_empty(), "{diags:?}");
    sema::analyze_registry(&registry)
        .1
        .into_iter()
        .map(|d| d.message)
        .collect()
}

const USE: &str = r#"
import I18n from "std:i18n"
import App from "i18n:app"

app "t":
  print(App.save(I18n.default()))
"#;

fn run(backend: &str, dir: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .arg("--run")
        .arg("--backend")
        .arg(backend)
        .arg(dir.join("main.fuse"))
        .output()
        .expect("run fusec");
    assert!(
        output.status.success(),
        "{backend} failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

// ── one failing fixture per FUSE_I18N_* catalog code ──────────────────────────

#[test]
fn clean_catalogs_have_no_diagnostics() {
    let dir = project("clean", |_| {});
    assert_eq!(analyze_codes(&dir, USE), Vec::<String>::new());
}

#[test]
fn unknown_catalog_name() {
    let dir = project("unknown", |_| {});
    let src = "import X from \"i18n:nope\"\napp \"t\":\n  print(\"x\")\n";
    assert_eq!(analyze_codes(&dir, src), ["FUSE_I18N_CATALOG_UNKNOWN"]);
}

#[test]
fn missing_locale_file() {
    let dir = project("missing_file", |_| {});
    std::fs::remove_file(dir.join("i18n/app/ja.json")).unwrap();
    assert_eq!(analyze_codes(&dir, USE), ["FUSE_I18N_CATALOG_MISSING"]);
}

#[test]
fn key_missing_in_a_locale() {
    let dir = project("key_missing", |files| {
        files[1].1 = DE.replace("  \"save\": \"Größe speichern\",\n", "");
    });
    assert_eq!(analyze_codes(&dir, USE), ["FUSE_I18N_KEY_MISSING"]);
}

#[test]
fn key_missing_in_the_default_locale() {
    let dir = project("key_extra", |files| {
        files[1].1 = DE.replace("\"empty\": \"\"", "\"empty\": \"\", \"extra\": \"x\"");
    });
    assert_eq!(analyze_codes(&dir, USE), ["FUSE_I18N_KEY_MISSING"]);
}

#[test]
fn placeholder_mismatch() {
    let dir = project("mismatch", |files| {
        files[1].1 = DE.replace("Hallo ${name}!", "Hallo ${who}!");
    });
    assert_eq!(analyze_codes(&dir, USE), ["FUSE_I18N_PLACEHOLDER_MISMATCH"]);
}

#[test]
fn plural_form_errors() {
    // `few` is never produced for `de`.
    let dir = project("plural_never", |files| {
        files[1].1 = DE.replace("\"one\": \"Eine Datei\"", "\"few\": \"Eine Datei\"");
    });
    assert_eq!(analyze_codes(&dir, USE), ["FUSE_I18N_PLURAL_FORM"]);
    // Missing `other`.
    let dir = project("plural_other", |files| {
        files[0].1 = EN.replace("\"other\": \"${count} files\"", "\"two\": \"2 files\"");
    });
    assert!(analyze_codes(&dir, USE).contains(&"FUSE_I18N_PLURAL_FORM".to_string()));
    // Nested plural.
    let dir = project("plural_nested", |files| {
        files[0].1 = EN.replace(
            "\"other\": \"${count} files\"",
            "\"other\": {\"other\": \"x\"}",
        );
    });
    assert!(analyze_codes(&dir, USE).contains(&"FUSE_I18N_PLURAL_FORM".to_string()));
    // Plural in one locale, plain in another.
    let dir = project("plural_plain", |files| {
        files[1].1 = DE.replace(
            "\"files\": {\"one\": \"Eine Datei\", \"other\": \"${count} Dateien\"}",
            "\"files\": \"Dateien\"",
        );
    });
    assert_eq!(analyze_codes(&dir, USE), ["FUSE_I18N_PLURAL_FORM"]);
}

#[test]
fn syntax_errors() {
    for (name, edit) in [
        ("brace", EN.replace("Hello ${name}!", "Hello ${name")),
        ("bad_name", EN.replace("Hello ${name}!", "Hello ${na me}!")),
        ("number", EN.replace("\"Save\"", "5")),
        ("bad_key", EN.replace("\"save\"", "\"sa ve\"")),
    ] {
        let dir = project(name, |files| files[0].1 = edit);
        let found = analyze_codes(&dir, USE);
        assert!(
            found.contains(&"FUSE_I18N_SYNTAX".to_string()),
            "{name}: {found:?}"
        );
    }
    let dir = project("not_json", |files| files[0].1 = "{".to_string());
    assert!(analyze_codes(&dir, USE).contains(&"FUSE_I18N_SYNTAX".to_string()));
}

#[test]
fn diagnostics_point_at_the_catalog_key() {
    let dir = project("span", |files| {
        files[1].1 = DE.replace("Hallo ${name}!", "Hallo ${who}!");
    });
    let (_, diags) = load(&dir, USE);
    let diag = diags
        .iter()
        .find(|d| d.code.as_deref() == Some("FUSE_I18N_PLACEHOLDER_MISMATCH"))
        .expect("diagnostic");
    let path = diag.path.as_ref().expect("catalog path");
    assert!(path.ends_with("i18n/app/de.json"), "{path:?}");
    let text = std::fs::read_to_string(path).unwrap();
    assert_eq!(&text[diag.span.start..diag.span.end], "\"greeting\"");
}

#[test]
fn a_catalog_problem_does_not_cascade_into_the_importer() {
    let dir = project("no_cascade", |files| {
        files[1].1 = DE.replace("Hallo ${name}!", "Hallo ${who}!");
    });
    let (_, diags) = load(&dir, USE);
    assert_eq!(codes(&diags), ["FUSE_I18N_PLACEHOLDER_MISMATCH"]);
}

// ── typing at the call site ───────────────────────────────────────────────────

#[test]
fn signatures_come_from_the_default_locale() {
    let dir = project("types", |_| {});
    let ok = r#"
import I18n from "std:i18n"
import App from "i18n:app"

fn labels(l: I18n.Locale) -> String:
  let a: String = App.greeting(l, "Ann")
  let b: String = App.inbox(l, 3)
  let c: String = App.price(l, "x", "y")
  return a + b + c + App.save(l) + App.empty(l) + App.files(l, 0)

app "t":
  print(labels(I18n.default()))
"#;
    assert_eq!(sema_messages(&dir, ok), Vec::<String>::new());

    let bad = |body: &str| {
        let src = format!(
            "import I18n from \"std:i18n\"\nimport App from \"i18n:app\"\n\napp \"t\":\n  let l = I18n.default()\n  print({body})\n"
        );
        sema_messages(&dir, &src)
    };
    assert!(!bad("App.greeting(l)").is_empty(), "missing placeholder");
    assert!(
        !bad("App.greeting(l, 5)").is_empty(),
        "placeholder is a String"
    );
    assert!(!bad("App.inbox(l, \"3\")").is_empty(), "count is an Int");
    assert!(
        !bad("App.save(\"en\")").is_empty(),
        "first parameter is a Locale"
    );
    assert!(!bad("App.save(l, \"x\")").is_empty(), "too many arguments");
    assert!(!bad("App.nope(l)").is_empty(), "unknown key");
}

#[test]
fn placeholders_after_count_are_sorted_by_name() {
    let dir = project("order", |files| {
        files[0].1 =
            r#"{"m": {"one": "${zed} ${alpha} one", "other": "${zed} ${alpha} ${count}"}}"#
                .to_string();
        files[1].1 =
            r#"{"m": {"one": "${alpha} ${zed}", "other": "${alpha} ${zed} ${count}"}}"#.to_string();
        files[2].1 = r#"{"m": {"other": "${alpha} ${zed} ${count}"}}"#.to_string();
        files[3].1 = r#"{"m": {"other": "${count}${alpha}${zed}"}}"#.to_string();
    });
    let messages = sema_messages(
        &dir,
        r#"
import I18n from "std:i18n"
import App from "i18n:app"

app "t":
  print(App.m(I18n.default(), "A", 1, "Z"))
"#,
    );
    assert!(
        !messages.is_empty(),
        "count must come right after the locale"
    );
    let ok = r#"
import I18n from "std:i18n"
import App from "i18n:app"

app "t":
  print(App.m(I18n.default(), 1, "A", "Z"))
"#;
    assert_eq!(sema_messages(&dir, ok), Vec::<String>::new());
}

#[test]
fn catalog_functions_accept_placeholders_by_name() {
    let dir = project("named", |_| {});
    let src = r#"
import I18n from "std:i18n"
import App from "i18n:app"

app "t":
  let l = I18n.default()
  print(App.greeting(l, name = "Ann"))
  print(App.inbox(count = 5, locale = l))
  print(App.price(l, b = "B", a = "A"))
  print(App.inbox(l, 1))
"#;
    std::fs::write(dir.join("main.fuse"), src).unwrap();
    let expected = "Hello Ann!\n5 messages\nCosts $5 AB \"q\" <b>\n1 message\n";
    assert_eq!(run("ast", &dir), expected);
    assert_eq!(run("native", &dir), expected);
}

// ── substitution at run time ──────────────────────────────────────────────────

const RUN: &str = r#"
import I18n from "std:i18n"
import App from "i18n:app"

fn show(l: I18n.Locale):
  let tricky = "\${x} $$ \${y}"
  let hello = App.greeting(l, "Ann")
  let one = App.inbox(l, 1)
  let five = App.inbox(l, 5)
  let neg = App.inbox(l, -1)
  let zero = App.inbox(l, 0)
  let million = App.inbox(l, 2000000)
  let price = App.price(l, "", tricky)
  let files = App.files(l, 1000000)
  print("${I18n.tag(l)}|${hello}|${one}|${five}|${neg}|${zero}|${million}|${App.save(l)}|${price}|${files}|[${App.empty(l)}]")

app "t":
  for l in I18n.locales():
    show(l)
"#;

const EXPECTED: &str = "\
en|Hello Ann!|1 message|5 messages|-1 message|0 messages|2000000 messages|Save|Costs $5 ${x} $$ ${y} \"q\" <b>|1000000 files|[]
de|Hallo Ann!|1 Nachricht|5 Nachrichten|-1 Nachricht|0 Nachrichten|2000000 Nachrichten|Größe speichern|Kostet $5 ${x} $$ ${y}|1000000 Dateien|[]
es|Hola Ann!|1 mensaje|5 mensajes|-1 mensaje|0 mensajes|2000000 de mensajes|Guardar|Cuesta $5 ${x} $$ ${y}|1000000 de archivos|[]
ja|Annさん|1件|5件|-1件|0件|2000000件|保存|$5 ${x} $$ ${y}|1000000個|[]
";

#[test]
fn substitution_is_literal_and_plurals_follow_cldr_on_both_backends() {
    let dir = project("run", |_| {});
    std::fs::write(dir.join("main.fuse"), RUN).unwrap();
    let ast = run("ast", &dir);
    let native = run("native", &dir);
    assert_eq!(ast, EXPECTED);
    assert_eq!(native, ast);
}

#[test]
fn messages_are_escaped_by_html_rendering() {
    let dir = project("html", |_| {});
    let src = r#"
import I18n from "std:i18n"
import App from "i18n:app"

app "t":
  let page = div(): html.text(App.price(I18n.default(), "<i>", "&"))
  print(html.render(page))
"#;
    std::fs::write(dir.join("main.fuse"), src).unwrap();
    let ast = run("ast", &dir);
    assert_eq!(
        ast.trim(),
        "<div>Costs $5 &lt;i&gt;&amp; &quot;q&quot; &lt;b&gt;</div>"
    );
    assert_eq!(run("native", &dir), ast);
}

#[test]
fn two_catalogs_and_a_directory_per_name() {
    let dir = project("two", |_| {});
    std::fs::create_dir_all(dir.join("i18n/admin")).unwrap();
    for locale in ["en", "de", "es", "ja"] {
        std::fs::write(
            dir.join(format!("i18n/admin/{locale}.json")),
            r#"{"save": "Admin"}"#,
        )
        .unwrap();
    }
    let manifest = format!("{MANIFEST}admin = \"i18n/admin\"\n");
    std::fs::write(dir.join("fuse.toml"), manifest).unwrap();
    let src = r#"
import I18n from "std:i18n"
import App from "i18n:app"
import Admin from "i18n:admin"

app "t":
  print(App.save(I18n.default()) + "/" + Admin.save(I18n.default()))
"#;
    std::fs::write(dir.join("main.fuse"), src).unwrap();
    assert_eq!(run("ast", &dir).trim(), "Save/Admin");
}

// ── examples/notes-htmx ───────────────────────────────────────────────────────

fn notes_example() -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.push("examples/notes-htmx");
    path
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn notes_htmx_builds_in_two_locales_and_fails_when_a_key_is_removed() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("i18n_catalogs_notes");
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&notes_example(), &dir);
    let entry = dir.join("src/main.fuse");
    let src = std::fs::read_to_string(&entry).unwrap();

    let (registry, diags) = loader::load_program_with_modules(&entry, &src);
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(
        codes(&sema::analyze_registry(&registry).1),
        Vec::<String>::new()
    );

    let de = dir.join("i18n/ui/de.json");
    let text = std::fs::read_to_string(&de).unwrap();
    std::fs::write(&de, text.replace("  \"remove\": \"Löschen\",\n", "")).unwrap();
    let (_, diags) = loader::load_program_with_modules(&entry, &src);
    assert_eq!(codes(&diags), ["FUSE_I18N_KEY_MISSING"]);
}
