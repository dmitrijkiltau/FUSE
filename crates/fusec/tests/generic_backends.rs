//! Generic functions, components and `impl` methods, with inferred or explicit type arguments, must run the
//! same on every backend, including across modules.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const LIB: &str = r#"
interface Named:
  fn label() -> String

fn show<T>(item: T) -> String where T: Named:
  return item.label()

fn all<T>(items: List<T>) -> String where T: Named:
  var out = ""
  for item in items:
    out = out + show(item) + ";"
  return out

component Badge<T>(item: T) where T: Named:
  return span(attrs):
    html.text(item.label())
    children

component Panel<T>(item: T) where T: Named:
  slot other: T
  slot head: Html = html.raw("")
  return div():
    slot.head
    html.text(slot.other.label())
    Badge(item=item)

component Plain:
  slot mark: Html = html.raw("-")
  return b():
    slot.mark
"#;

const TYPES: &str = r#"
import { Named } from "./lib"

type Team:
  title: String

impl Named for Team:
  fn label() -> String:
    return self.title
"#;

const MAIN: &str = r#"
import { Named, show, all, Badge, Panel, Plain } from "./lib"
import Lib from "./lib"
import { Team } from "./types"

type User:
  name: String

impl Named for User:
  fn label() -> String:
    return self.name

component Local(item: User):
  return i():
    html.text(item.label())

fn view() -> Html:
  let u = User(name="ann")
  return div():
    Badge(item=u class="c")
    Badge<Team>(item=Team(title="ops")):
      "!"
    Lib.Badge(item=u)
    Lib.Badge(item=Team(title="qa"))
    Panel(item=u):
      other: User(name="bo")
      head: html.raw("<hr>")
    Plain()

app "t":
  print(html.render(view()))
  print(show(User(name="x")))
  print(Lib.show(Team(title="y")))
  print(all([User(name="a"), User(name="b")]))
  print(html.render(Local(item=User(name="ann"))))
"#;

const EXPECTED: &str = concat!(
    r#"<div><span class="c">ann</span><span>ops!</span><span>ann</span><span>qa</span>"#,
    r#"<div><hr>bo<span>ann</span></div><b>-</b></div>"#,
    "\nx\ny\na;b;\n<i>ann</i>",
);

fn project(label: &str, main: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("fuse_generics_{}_{label}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    std::fs::write(dir.join("lib.fuse"), LIB).expect("write lib");
    std::fs::write(dir.join("types.fuse"), TYPES).expect("write types");
    let path = dir.join("main.fuse");
    std::fs::write(&path, main).expect("write main");
    (dir, path)
}

fn fusec(args: &[&str], path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fusec"))
        .args(args)
        .arg(path)
        .output()
        .expect("run fusec")
}

#[test]
fn generics_render_the_same_on_ast_and_native() {
    let (dir, path) = project("run", MAIN);
    let check = fusec(&["--check"], &path);
    assert!(
        check.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    for backend in ["ast", "native"] {
        let output = fusec(&["--run", "--backend", backend], &path);
        assert!(
            output.status.success(),
            "{backend} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim_end(),
            EXPECTED,
            "{backend}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_generic_calls_are_reported_inside_builtin_arguments() {
    let cases = [
        (
            "bound",
            "  print(show(Plain(n=1)))",
            "type Plain does not satisfy Named",
        ),
        (
            "component_bound",
            "  print(html.render(Badge(item=Plain(n=1))))",
            "type Plain does not satisfy Named",
        ),
    ];
    for (label, body, expected) in cases {
        let main = format!(
            "import {{ Named, show, Badge }} from \"./lib\"\n\n\
             type Plain:\n  n: Int\n\n\
             app \"t\":\n{body}\n"
        );
        let (dir, path) = project(label, &main);
        let output = fusec(&["--check"], &path);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{label}: check passed");
        assert!(stderr.contains(expected), "{label}: {stderr}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn generic_slot_fills_are_checked_against_the_bound_type() {
    let main = MAIN.replace(r#"other: User(name="bo")"#, r#"other: Team(title="bad")"#);
    let (dir, path) = project("slot_type", &main);
    let output = fusec(&["--check"], &path);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "check passed");
    assert!(
        stderr.contains("slot `other` expects User, got Team"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn builtin_arguments_accept_mixed_type_literals() {
    let main = "app \"t\":\n  print(json.encode({\"arr\": [1, \"a\"], \"ok\": true}))\n";
    let (dir, path) = project("mixed", main);
    let check = fusec(&["--check"], &path);
    assert!(
        check.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

const METHODS_LIB: &str = r#"
interface Show:
  fn show() -> String

interface Tools:
  fn label<T>(value: T) -> String
  fn twice<T>(value: T) -> String
  fn make<T>(value: T) -> List<T>
  fn loud<T>(value: T) -> String where T: Show

type Box:
  name: String

impl Tools for Box:
  fn label<T>(value: T) -> String:
    return "${self.name}=${value}"
  fn twice<T>(value: T) -> String:
    return "${self.label(value)}|${self.label<T>(value)}|${wrap(value)}"
  fn make<T>(value: T) -> List<T>:
    return [value, value]
  fn loud<T>(value: T) -> String where T: Show:
    return "${value.show()}!"

fn wrap<T>(value: T) -> String:
  return "(${value})"

fn via<T>(tool: T) -> String where T: Tools:
  return tool.label(7)
"#;

const METHODS_TYPES: &str = r#"
import { Show } from "./lib"

type Item:
  title: String

impl Show for Item:
  fn show() -> String:
    return "item ${self.title}"
"#;

const METHODS_MAIN: &str = r#"
import { Box, via } from "./lib"
import { Item } from "./types"
import types from "./types"

app "t":
  let b = Box(name="b")
  print(b.twice(1))
  print(b.twice("s"))
  print(Box.make(2))
  print(Box.make<String>("z"))
  print(via(b))
  print(Box.loud(Item(title="one")))
  print(Box.loud<types.Item>(Item(title="two")))
"#;

#[test]
fn generic_impl_methods_run_the_same_on_ast_and_native() {
    let (dir, path) = project("methods", METHODS_MAIN);
    std::fs::write(dir.join("lib.fuse"), METHODS_LIB).expect("write lib");
    std::fs::write(dir.join("types.fuse"), METHODS_TYPES).expect("write types");
    let check = fusec(&["--check"], &path);
    assert!(
        check.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    for backend in ["ast", "native"] {
        let output = fusec(&["--run", "--backend", backend], &path);
        assert!(
            output.status.success(),
            "{backend} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim_end(),
            "b=1|b=1|(1)\nb=s|b=s|(s)\n[2, 2]\n[z, z]\nb=7\nitem one!\nitem two!",
            "{backend}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
