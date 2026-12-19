use fusec::interp::Value;
use fusec::native::NativeVm;

const SRC: &str = r#"
fn is_slug(value: String) -> Bool:
  return value != ""

type Slug:
  value: String(predicate(is_slug))

fn run(n: Int) -> String:
  let keep = "keep-${n}"
  let s = Slug(value="abc")
  let other = "other-${n}"
  let more = "more-${n}"
  return keep
"#;

#[test]
fn native_gc_keeps_live_locals_across_predicate() {
    let path = std::path::PathBuf::from("native_gc_predicate.fuse");
    let (registry, diags) = fusec::load_program_with_modules(&path, SRC);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    let native = fusec::native::compile_registry(&registry).expect("native compile failed");
    let mut vm = NativeVm::new(&native);
    match vm
        .call_function("run", vec![Value::Int(7)])
        .expect("run failed")
    {
        Value::String(text) => assert_eq!(text, "keep-7"),
        other => panic!("unexpected value: {other:?}"),
    }
}
