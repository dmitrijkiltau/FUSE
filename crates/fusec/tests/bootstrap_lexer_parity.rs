//! RFC 0017: the FUSE lexer (`bootstrap/lexer/`) must print the same canonical token dump as
//! `lexer.rs`, on the AST and native backends (AOT: `crates/fuse/tests/bootstrap_lexer_aot.rs`).
//!
//! Levels (RFC section 7): 1 = checked-in `.fuse` files, 2 = `corpus/` plus the source snippets
//! in `parser_fixtures.rs` and `sema_golden.rs`, 3 = deterministic mutants (`#[ignore]`d in the
//! default run; `scripts/bootstrap_lexer_check.sh` runs it). The `q01`..`q15` tests pin the
//! behavior of `lexer.rs` itself, so a regression in both lexers at once is still caught.

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use support::token_dump::dump;

const BACKENDS: [&str; 2] = ["ast", "native"];
const CORPUS: &str = "bootstrap/lexer/corpus";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn scratch_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "fuse_bootstrap_lexer_{tag}_{}_{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// Every `.fuse` file in the repository, tracked or not yet added.
fn repo_fuse_files(root: &Path) -> Vec<PathBuf> {
    let output = Command::new("git")
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "*.fuse",
        ])
        .current_dir(root)
        .output()
        .expect("run git ls-files");
    assert!(output.status.success(), "git ls-files failed");
    String::from_utf8(output.stdout)
        .expect("utf-8 paths")
        .lines()
        .map(PathBuf::from)
        .collect()
}

fn corpus_files(root: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(root.join(CORPUS))
        .expect("corpus directory")
        .map(|entry| Path::new(CORPUS).join(entry.expect("entry").file_name()))
        .collect();
    files.sort();
    files
}

fn run_dump(root: &Path, backend: &str, arg: String) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fusec"))
        .args([
            "--run",
            "--backend",
            backend,
            "bootstrap/lexer/dump.fuse",
            "--",
        ])
        .arg(arg)
        .current_dir(root)
        .output()
        .expect("run fusec");
    assert!(
        output.status.success(),
        "{backend}: {}\n{}",
        String::from_utf8_lossy(&output.stdout)
            .chars()
            .take(400)
            .collect::<String>(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 dump")
}

/// `None` when equal, else the first divergence with 3 preceding lines of each side.
fn first_divergence(rust: &str, fuse: &str) -> Option<String> {
    if rust == fuse {
        return None;
    }
    let rust_lines: Vec<&str> = rust.lines().collect();
    let fuse_lines: Vec<&str> = fuse.lines().collect();
    let at = (0..rust_lines.len().max(fuse_lines.len()))
        .find(|&i| rust_lines.get(i) != fuse_lines.get(i))
        .unwrap_or(0);
    let context = |lines: &[&str]| {
        let to = (at + 1).min(lines.len());
        lines[at.saturating_sub(3).min(to)..to].join("\n    ")
    };
    Some(format!(
        "line {at}: rust={:?} fuse={:?}\n  rust context:\n    {}\n  fuse context:\n    {}",
        rust_lines.get(at),
        fuse_lines.get(at),
        context(&rust_lines),
        context(&fuse_lines)
    ))
}

/// Each case is `(path relative to the repo root or absolute, source)`. One FUSE process lexes
/// all of them (`dump.fuse --files=`); returns one failure message per divergent case.
fn compare_batch(root: &Path, backend: &str, cases: &[(String, String)]) -> Vec<String> {
    let dir = scratch_dir("batch");
    let list = dir.join("files.txt");
    let listing: String = cases.iter().map(|(path, _)| format!("{path}\n")).collect();
    fs::write(&list, listing).expect("write list");
    let fuse = run_dump(root, backend, format!("--files={}", list.display()));
    let _ = fs::remove_dir_all(&dir);

    let mut fuse_by_case: BTreeMap<&str, String> = BTreeMap::new();
    let mut current: Option<&str> = None;
    for line in fuse.lines() {
        if let Some(path) = line.strip_prefix("=== ") {
            current = Some(path);
            fuse_by_case.entry(path).or_default();
        } else if let Some(path) = current {
            let body = fuse_by_case.get_mut(path).expect("case");
            body.push_str(line);
            body.push('\n');
        }
    }
    let mut failures = Vec::new();
    for (path, src) in cases {
        let rust = dump(src);
        let got = fuse_by_case.get(path.as_str()).cloned().unwrap_or_default();
        if let Some(divergence) = first_divergence(&rust, &got) {
            failures.push(format!("{backend} {path}: {divergence}"));
        }
    }
    failures
}

fn read_cases(root: &Path, files: &[PathBuf]) -> Vec<(String, String)> {
    files
        .iter()
        .map(|file| {
            let src = fs::read_to_string(root.join(file)).expect("read source");
            (file.display().to_string(), src)
        })
        .collect()
}

fn assert_no_failures(failures: Vec<String>) {
    assert!(
        failures.is_empty(),
        "{} divergences, first 5:\n{}",
        failures.len(),
        failures
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n\n")
    );
}

/// Level 1: the checked-in programs, including the lexer's own source.
#[test]
fn level1_repository_files() {
    let root = repo_root();
    let cases = read_cases(&root, &repo_fuse_files(&root));
    assert!(cases.len() >= 66, "expected the repository's .fuse files");
    assert!(
        cases
            .iter()
            .any(|(path, _)| path == "crates/fusec/src/lexer.fuse"),
        "the lexer must lex its own source"
    );
    for backend in BACKENDS {
        assert_no_failures(compare_batch(&root, backend, &cases));
    }
}

/// Source text of every raw string literal (`r"…"`, `r#"…"#`) in a Rust file.
fn raw_strings(rust: &str) -> Vec<String> {
    let bytes = rust.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let is_start = bytes[i] == b'r'
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'));
        if is_start {
            let mut hashes = 0;
            let mut j = i + 1;
            while bytes.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if bytes.get(j) == Some(&b'"') {
                let close = format!("\"{}", "#".repeat(hashes));
                if let Some(len) = rust[j + 1..].find(&close) {
                    found.push(rust[j + 1..j + 1 + len].to_string());
                    i = j + 1 + len + close.len();
                    continue;
                }
            }
        }
        i += 1;
    }
    found
}

/// The level-2 inputs: corpus files and the snippets embedded in the Rust fixtures.
fn level2_cases(root: &Path) -> Vec<(String, String)> {
    let mut cases = read_cases(root, &corpus_files(root));
    let dir = scratch_dir("snippets");
    for fixture in ["parser_fixtures.rs", "sema_golden.rs"] {
        let rust = fs::read_to_string(root.join("crates/fusec/tests").join(fixture))
            .expect("read fixture file");
        for (index, snippet) in raw_strings(&rust).into_iter().enumerate() {
            let path = dir.join(format!("{fixture}_{index}.fuse"));
            fs::write(&path, &snippet).expect("write snippet");
            cases.push((path.display().to_string(), snippet));
        }
    }
    cases
}

#[test]
fn level2_corpus_and_fixture_snippets() {
    let root = repo_root();
    let cases = level2_cases(&root);
    assert!(
        cases.len() >= 100,
        "expected the corpus plus the fixture snippets, got {}",
        cases.len()
    );
    for backend in BACKENDS {
        assert_no_failures(compare_batch(&root, backend, &cases));
    }
}

/// Characters substituted by level-3 replacement mutants.
const REPLACEMENTS: [char; 8] = ['"', '$', '{', '}', '\\', '\t', '\u{00A0}', '\u{00E9}'];
/// Level-3 inputs larger than this are cut to a line-aligned excerpt: a mutant costs a full
/// lex of its input, so whole files would make the level quadratic (RFC section 7).
const EXCERPT_BYTES: usize = 400;

/// About `EXCERPT_BYTES` of `src` in whole lines, taken from the middle.
fn excerpt(src: &str) -> &str {
    if src.len() <= EXCERPT_BYTES {
        return src;
    }
    let boundary = |mut at: usize| {
        while !src.is_char_boundary(at) {
            at += 1;
        }
        at
    };
    let mid = boundary(src.len() / 2 - EXCERPT_BYTES / 2);
    let from = src[mid..].find('\n').map_or(src.len(), |at| mid + at + 1);
    let target = boundary((from + EXCERPT_BYTES).min(src.len()));
    let to = src[target..]
        .find('\n')
        .map_or(src.len(), |at| target + at + 1);
    &src[from.min(to)..to]
}

/// Deterministic mutants of `src`: truncation at every 17th byte (on a scalar boundary),
/// deletion of every 31st scalar, replacement of every 29th scalar (cycling `REPLACEMENTS`).
fn mutants(src: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut last_cut = 0;
    for target in (17..src.len()).step_by(17) {
        let mut cut = target;
        while !src.is_char_boundary(cut) {
            cut -= 1;
        }
        if cut != last_cut {
            out.push((format!("trunc{target}"), src[..cut].to_string()));
            last_cut = cut;
        }
    }
    let scalars: Vec<(usize, char)> = src.char_indices().collect();
    for index in (30..scalars.len()).step_by(31) {
        let (at, ch) = scalars[index];
        let mut mutant = src.to_string();
        mutant.replace_range(at..at + ch.len_utf8(), "");
        out.push((format!("del{index}"), mutant));
    }
    for (n, index) in (28..scalars.len()).step_by(29).enumerate() {
        let (at, ch) = scalars[index];
        let mut mutant = src.to_string();
        mutant.replace_range(at..at + ch.len_utf8(), &REPLACEMENTS[n % 8].to_string());
        out.push((format!("rep{index}"), mutant));
    }
    out
}

/// Level 3. Slow (the FUSE lexer lexes about 25 KB/s on AST), so it runs from
/// `scripts/bootstrap_lexer_check.sh` with `--ignored`.
#[test]
#[ignore = "slow; run by scripts/bootstrap_lexer_check.sh"]
fn level3_mutants() {
    let root = repo_root();
    let mut bases = level2_cases(&root);
    bases.extend(read_cases(&root, &repo_fuse_files(&root)));
    let dir = scratch_dir("mutants");
    let mut cases = Vec::new();
    for (name, src) in &bases {
        let stem = Path::new(name)
            .file_name()
            .map_or_else(|| name.clone(), |f| f.to_string_lossy().into_owned());
        for (kind, mutant) in mutants(excerpt(src)) {
            let path = dir.join(format!("{}_{stem}_{kind}.fuse", cases.len()));
            fs::write(&path, &mutant).expect("write mutant");
            cases.push((path.display().to_string(), mutant));
        }
    }
    assert!(cases.len() > 1000, "too few mutants: {}", cases.len());
    eprintln!("level 3: {} mutants", cases.len());
    for backend in BACKENDS {
        assert_no_failures(compare_batch(&root, backend, &cases));
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mutants_are_deterministic_and_stay_valid_utf8() {
    let src = "let caf\u{e9} = \"x${y}\"\n  # \u{1F600}\n".repeat(20);
    let first = mutants(&src);
    assert_eq!(first, mutants(&src));
    assert!(first.len() > 30);
    assert!(first.iter().any(|(kind, _)| kind.starts_with("trunc")));
    assert!(first.iter().any(|(kind, _)| kind.starts_with("del")));
    assert!(first.iter().any(|(kind, _)| kind.starts_with("rep")));
    let cut = excerpt(&src);
    assert!(
        cut.len() >= EXCERPT_BYTES && cut.len() < 2 * EXCERPT_BYTES,
        "{}",
        cut.len()
    );
    assert!(cut.starts_with("let") || cut.starts_with("  #"));
}

// ---------------------------------------------------------------------------------------------
// Section 5 rows. Each pins the *Rust* lexer's dump of its corpus file: the exact diagnostic
// list and a few token lines, so a change to `lexer.rs` breaks a named test.
// ---------------------------------------------------------------------------------------------

fn pin(stem: &str, diags: &[&str], tokens: &[&str]) {
    let root = repo_root();
    let path = root.join(CORPUS).join(format!("{stem}.fuse"));
    let src = fs::read_to_string(&path).expect("read corpus file");
    let dumped = dump(&src);
    let got: Vec<&str> = dumped.lines().filter(|l| l.starts_with("D ")).collect();
    let want: Vec<String> = diags.iter().map(|d| format!("D {d}")).collect();
    assert_eq!(got, want, "{stem}: diagnostics");
    for token in tokens {
        assert!(
            dumped.lines().any(|line| line == format!("T {token}")),
            "{stem}: missing `T {token}` in\n{dumped}"
        );
    }
}

#[test]
fn q01_unicode_whitespace() {
    // NBSP, EM SPACE, IDEOGRAPHIC SPACE, LINE SEPARATOR, NEL, VT and FF separate tokens; at the
    // start of a line they are not indentation columns, so `y` is not indented.
    pin(
        "unicode_whitespace",
        &[],
        &[
            "0..3 Keyword let",
            "5..6 Ident \"x\"",
            "13..14 Int 1",
            "33..34 Ident \"y\"",
        ],
    );
}

#[test]
fn q02_non_ascii_ident() {
    pin(
        "non_ascii_ident",
        &[
            "7..9 \"unexpected character\"",
            "18..20 \"unexpected character\"",
            "35..39 \"unexpected character\"",
        ],
        &["4..7 Ident \"caf\"", "20..23 Ident \"ber\""],
    );
}

#[test]
fn q03_contextual_words() {
    pin(
        "contextual_words",
        &[],
        &[
            "0..3 Keyword get",
            "9..11 Keyword at",
            "12..16 Keyword body",
            "40..44 Bool true",
            "51..55 Null",
            "56..61 Ident \"get_x\"",
        ],
    );
}

#[test]
fn q04_int_overflow() {
    pin(
        "int_overflow",
        &[],
        &[
            "8..27 Int 9223372036854775807",
            "36..55 Int 0",
            "64..87 Int 0",
            "96..102 Int 123",
        ],
    );
}

#[test]
fn q05_number_edges() {
    pin(
        "number_edges",
        &[],
        &[
            "0..1 Int 1",
            "1..3 Punct ..",
            "5..6 Int 1",
            "6..7 Punct .",
            "8..11 Float 1.5",
            "12..13 Int 1",
            "14..16 Ident \"e3\"",
            "32..33 Punct .",
            "58..460 Float inf",
        ],
    );
}

#[test]
fn q06_tab_indent() {
    pin(
        "tab_indent",
        &[
            "8..10 \"tabs are not allowed for indentation\"",
            "11..15 \"tabs are not allowed for indentation\"",
            "18..18 \"inconsistent indentation\"",
        ],
        &["9..9 Indent", "14..14 Indent", "18..18 Dedent"],
    );
}

#[test]
fn q07_comments() {
    pin(
        "comments",
        &[],
        &[
            "8..18 DocComment \"doc one\"",
            "19..31 DocComment \"hashes\"",
            "100..102 DocComment \"\"",
            "66..66 Newline",
        ],
    );
}

#[test]
fn q08_postfix_continuation() {
    pin(
        "postfix_continuation",
        &[],
        &[
            "9..9 Newline",
            "12..13 Punct .",
            "30..32 Punct ?!",
            "44..44 Indent",
            "46..47 Punct .",
        ],
    );
    // No Indent between `a` and `.b`, and `.z` at column 0 does not dedent.
    let dumped = dump(
        &fs::read_to_string(repo_root().join(CORPUS).join("postfix_continuation.fuse")).unwrap(),
    );
    assert_eq!(dumped.matches(" Indent").count(), 1, "{dumped}");
    assert_eq!(dumped.matches(" Dedent").count(), 1, "{dumped}");
}

#[test]
fn q09_crlf() {
    // A `\r` before `\n` belongs to the line: Newline sits after it, and a doc comment keeps it.
    pin(
        "crlf",
        &[],
        &[
            "8..8 Newline",
            "24..31 DocComment \"doc\\r\"",
            "45..45 Newline",
        ],
    );
}

#[test]
fn q10_delimiters() {
    pin(
        "delimiters",
        &[
            "4..5 \"unmatched closing delimiter\"",
            "6..7 \"unmatched closing delimiter\"",
            "8..9 \"unmatched closing delimiter\"",
            "28..28 \"unclosed delimiter\"",
        ],
        &["5..5 Newline", "26..27 Punct [", "28..28 Eof"],
    );
}

#[test]
fn q11_string_escapes() {
    pin(
        "string_escapes",
        &["25..30 \"unterminated string literal\""],
        &[
            "0..24 String \"a\\nb\\tc\\rd\\\\e\\\"f$gqh\"",
            "25..30 String \"end\"",
        ],
    );
}

#[test]
fn q12_multiline_string() {
    pin(
        "multiline_string",
        &[],
        &[
            "8..37 String \"\\nline one\\n  line \\\"two\\\"\\n\"",
            "41..41 Newline",
            "64..72 String \"\\n\\n\"",
            "73..77 Ident \"tail\"",
            "100..109 String \"c\\nd\"",
            "119..127 String \"x\\n\"",
            "127..127 Newline",
        ],
    );
}

#[test]
fn q13_interpolation() {
    pin(
        "interpolation",
        &[],
        &[
            "0..23 InterpString T\"a\" E\"x\"@4 T\"b\" E\"f(\\\"}\\\", {1})\"@9 T\"c\"",
            "39..42 String \"$\"",
            "78..87 InterpString E\"a\\nb\"@81",
        ],
    );
    pin(
        "interpolation_unterminated",
        &[
            "10..28 \"unterminated interpolation\"",
            "10..28 \"unterminated string literal\"",
        ],
        &["10..28 InterpString T\"x\""],
    );
}

#[test]
fn q14_unterminated_string() {
    pin(
        "unterminated_string",
        &[
            "8..13 \"unterminated string literal\"",
            "24..39 \"unterminated string literal\"",
        ],
        &[
            "8..13 String \"oops\"",
            "13..13 Newline",
            "24..39 String \"open\\nforever\"",
        ],
    );
}

#[test]
fn q15_eof_dedents() {
    pin(
        "eof_dedents",
        &[],
        &["21..21 Newline", "21..21 Dedent", "21..21 Eof"],
    );
    let dumped =
        dump(&fs::read_to_string(repo_root().join(CORPUS).join("eof_dedents.fuse")).unwrap());
    assert_eq!(dumped.matches("21..21 Dedent").count(), 2, "{dumped}");
}
