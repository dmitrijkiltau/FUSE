use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use fuse_rt::error::{ValidationError, ValidationField};
use fuse_rt::json;

use crate::ast::{Item, TypeRefKind};
use crate::diag::Diag;
use crate::interp::{Interpreter, MigrationJob, TestJob, TestOutcome};
use crate::manifest::{find_workspace_manifests, find_workspace_root_for_entry, parse_manifest};
use crate::{load_program_with_modules, load_program_with_modules_and_deps};

const USAGE: &str = "usage: fusec [--dump-ast] [--check] [--workspace] [--fmt] [--openapi] [--run] [--migrate] [--test] [--filter PATTERN] [--strict-architecture] [--diagnostics json|text] [--backend ast|native] [--app NAME] <file>";

#[derive(Copy, Clone)]
enum Backend {
    Ast,
    Native,
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum DiagnosticFormat {
    Text,
    Json,
}

impl DiagnosticFormat {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "json" => Some(Self::Json),
            "text" => Some(Self::Text),
            _ => None,
        }
    }
}

pub fn run<I>(args: I) -> i32
where
    I: IntoIterator<Item = String>,
{
    run_with_deps(args, None)
}

pub fn run_with_deps<I>(args: I, deps: Option<&HashMap<String, PathBuf>>) -> i32
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut dump_ast = false;
    let mut check = false;
    let mut run = false;
    let mut fmt = false;
    let mut openapi = false;
    let mut program_args: Vec<String> = Vec::new();
    let mut backend = Backend::Ast;
    let mut backend_forced = false;
    let mut app_name: Option<String> = None;
    let mut migrate = false;
    let mut test = false;
    let mut test_filter: Option<String> = None;
    let mut strict_architecture = false;
    let mut diagnostics_format = diagnostics_format_from_env();
    let mut path = None;
    let mut workspace_mode = false;

    while let Some(arg) = args.next() {
        if arg == "--" {
            program_args.extend(args);
            break;
        }
        if arg == "--dump-ast" {
            dump_ast = true;
            continue;
        }
        if arg == "--check" {
            check = true;
            continue;
        }
        if arg == "--workspace" {
            workspace_mode = true;
            check = true;
            continue;
        }
        if arg == "--fmt" {
            fmt = true;
            continue;
        }
        if arg == "--openapi" {
            openapi = true;
            continue;
        }
        if arg == "--run" {
            run = true;
            continue;
        }
        if arg == "--migrate" {
            migrate = true;
            continue;
        }
        if arg == "--test" {
            test = true;
            continue;
        }
        if arg == "--filter" {
            if let Some(pattern) = args.next() {
                test_filter = Some(pattern);
            } else {
                eprintln!("--filter expects a pattern");
                eprintln!("{USAGE}");
                return 1;
            }
            continue;
        }
        if let Some(pattern) = arg.strip_prefix("--filter=") {
            test_filter = Some(pattern.to_string());
            continue;
        }
        if arg == "--strict-architecture" {
            strict_architecture = true;
            continue;
        }
        if arg == "--diagnostics" {
            if let Some(mode) = args.next() {
                diagnostics_format = match DiagnosticFormat::parse(&mode) {
                    Some(mode) => mode,
                    None => {
                        eprintln!("invalid --diagnostics value: {mode} (expected json|text)");
                        eprintln!("{USAGE}");
                        return 1;
                    }
                };
            } else {
                eprintln!("--diagnostics expects json|text");
                eprintln!("{USAGE}");
                return 1;
            }
            continue;
        }
        if let Some(mode) = arg.strip_prefix("--diagnostics=") {
            diagnostics_format = match DiagnosticFormat::parse(mode) {
                Some(mode) => mode,
                None => {
                    eprintln!("invalid --diagnostics value: {mode} (expected json|text)");
                    eprintln!("{USAGE}");
                    return 1;
                }
            };
            continue;
        }
        if arg == "--backend" {
            if let Some(name) = args.next() {
                backend_forced = true;
                backend = match name.as_str() {
                    "ast" => Backend::Ast,
                    "native" => Backend::Native,
                    _ => {
                        eprintln!("unknown backend: {name}");
                        eprintln!("{USAGE}");
                        return 1;
                    }
                };
            } else {
                eprintln!("--backend expects a name");
                eprintln!("{USAGE}");
                return 1;
            }
            continue;
        }
        if arg == "--app" {
            if let Some(name) = args.next() {
                app_name = Some(name);
            } else {
                eprintln!("--app expects a name");
                eprintln!("{USAGE}");
                return 1;
            }
            continue;
        }
        if path.is_none() {
            path = Some(arg);
        } else {
            program_args.push(arg);
        }
    }

    // --workspace does not require a file argument; dispatch and return early.
    if workspace_mode {
        let root = match path.as_deref() {
            Some(p) => PathBuf::from(p),
            None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        };
        return run_workspace_check(&root, strict_architecture, diagnostics_format, deps);
    }

    let path = match path {
        Some(p) => p,
        None => {
            eprintln!("{USAGE}");
            return 1;
        }
    };

    if test_filter.is_some() && !test {
        eprintln!("--filter is only supported with --test");
        eprintln!("{USAGE}");
        return 1;
    }

    let src = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("failed to read {path}: {err}");
            return 1;
        }
    };

    if fmt {
        let formatted = crate::format::format_source(&src);
        if formatted != src {
            if let Err(err) = fs::write(&path, formatted) {
                eprintln!("failed to write {path}: {err}");
                return 1;
            }
        }
        return 0;
    }

    let (registry, diags) = match deps {
        Some(deps) => load_program_with_modules_and_deps(Path::new(&path), &src, deps),
        None => load_program_with_modules(Path::new(&path), &src),
    };
    if !diags.is_empty() {
        emit_diags(&diags, diagnostics_format, Some((Path::new(&path), &src)));
        return 1;
    }
    let root = match registry.root() {
        Some(root) => root,
        None => {
            eprintln!("no root module loaded");
            return 1;
        }
    };
    let program = &root.program;
    let sema_options = crate::sema::AnalyzeOptions {
        strict_architecture,
    };

    if openapi {
        match crate::openapi::generate_openapi(&registry) {
            Ok(json) => {
                println!("{json}");
                return 0;
            }
            Err(err) => {
                eprintln!("openapi error: {err}");
                return 1;
            }
        }
    }

    if check {
        // Timestamp cache: only used for pure check invocations (no run/test/migrate/fmt).
        let check_only = !run && !migrate && !test && !fmt && !openapi && !dump_ast;
        let entry_path = Path::new(&path);
        if check_only {
            if let Some(cache) = CheckCache::load(entry_path) {
                if cache.is_valid(&registry) {
                    if matches!(diagnostics_format, DiagnosticFormat::Json) {
                        // Emit a machine-readable cache-hit event.
                        eprintln!("{{\"event\":\"check.cached\",\"entry\":\"{path}\"}}");
                    } else {
                        eprintln!("check: ok (cached, no changes)");
                    }
                    return 0;
                }
            }
        }
        let (_analysis, diags) =
            crate::sema::analyze_registry_with_options(&registry, sema_options);
        if !diags.is_empty() {
            // Invalidate stale cache on error.
            if check_only {
                CheckCache::invalidate(entry_path);
            }
            emit_diags(&diags, diagnostics_format, Some((entry_path, &src)));
            return 1;
        }
        if check_only {
            CheckCache::save(entry_path, &registry);
        }
        if !run && !migrate && !test && !fmt && !openapi && !dump_ast {
            return 0;
        }
    }

    if migrate {
        // Migrations always use the AST interpreter: migration bodies are AST
        // blocks not lowered to IR, and migrations are one-shot operations where
        // native performance provides no benefit.
        if backend_forced && !matches!(backend, Backend::Ast) {
            eprintln!("note: --backend is ignored for --migrate (always uses AST interpreter)");
        }
        let (_analysis, diags) =
            crate::sema::analyze_registry_with_options(&registry, sema_options);
        if !diags.is_empty() {
            emit_diags(&diags, diagnostics_format, Some((Path::new(&path), &src)));
            return 1;
        }
        let migrations = match collect_migrations(&registry) {
            Ok(migrations) => migrations,
            Err(err) => {
                eprintln!("migration error: {err}");
                return 1;
            }
        };
        if !migrations.is_empty() {
            let mut interp = Interpreter::with_registry(&registry);
            if let Err(err) = interp.run_migrations(&migrations) {
                eprintln!("migration error: {err}");
                return 1;
            }
        }
        if !run {
            return 0;
        }
    }

    if test {
        // Tests always use the AST interpreter: test bodies are AST blocks not
        // lowered to IR, and test execution is a one-shot validation pass where
        // native performance provides no benefit. Since all backends must produce
        // identical semantics (governance/IDENTITY_CHARTER.md), testing via AST
        // is sufficient.
        if backend_forced && !matches!(backend, Backend::Ast) {
            eprintln!("note: --backend is ignored for --test (always uses AST interpreter)");
        }
        let (_analysis, diags) =
            crate::sema::analyze_registry_with_options(&registry, sema_options);
        if !diags.is_empty() {
            emit_diags(&diags, diagnostics_format, Some((Path::new(&path), &src)));
            return 1;
        }
        let mut tests = match collect_tests(&registry) {
            Ok(tests) => tests,
            Err(err) => {
                eprintln!("test error: {err}");
                return 1;
            }
        };
        if let Some(pattern) = test_filter.as_deref() {
            tests.retain(|test| test.name.contains(pattern));
        }
        let mut interp = Interpreter::with_registry(&registry);
        let outcomes = match interp.run_tests(&tests) {
            Ok(outcomes) => outcomes,
            Err(err) => {
                eprintln!("test error: {err}");
                return 1;
            }
        };
        let failed = report_tests(&outcomes);
        if failed > 0 {
            return 1;
        }
        if !run {
            return 0;
        }
    }

    if run {
        if !backend_forced {
            backend = if !program_args.is_empty() {
                Backend::Ast
            } else {
                Backend::Native
            };
        }
        let app = app_name.as_deref();
        if !program_args.is_empty() {
            let main_decl = program.items.iter().find_map(|item| match item {
                Item::Fn(decl) if decl.name.name == "main" => Some(decl),
                _ => None,
            });
            let main_decl = match main_decl {
                Some(decl) => decl,
                None => {
                    eprintln!("no root fn main found for CLI binding");
                    return 1;
                }
            };
            let raw = match parse_program_args(&program_args) {
                Ok(raw) => raw,
                Err(err) => {
                    emit_validation_error("$", "invalid_args", &err);
                    return 2;
                }
            };
            let mut interp = Interpreter::with_registry(&registry);
            let mut args_map = HashMap::new();
            let mut errors = Vec::new();
            let param_names: HashSet<String> = main_decl
                .params
                .iter()
                .map(|param| param.name.name.clone())
                .collect();
            for (name, _) in raw.values.iter() {
                if !param_names.contains(name) {
                    errors.push(ValidationField {
                        path: name.clone(),
                        code: "unknown_flag".to_string(),
                        message: "unknown flag".to_string(),
                    });
                }
            }
            for (name, _) in raw.bools.iter() {
                if !param_names.contains(name) {
                    errors.push(ValidationField {
                        path: name.clone(),
                        code: "unknown_flag".to_string(),
                        message: "unknown flag".to_string(),
                    });
                }
            }
            for param in &main_decl.params {
                let name = &param.name.name;
                if let Some(flag) = raw.bools.get(name) {
                    if !is_bool_type(&param.ty) {
                        errors.push(ValidationField {
                            path: name.clone(),
                            code: "invalid_type".to_string(),
                            message: "expected Bool flag".to_string(),
                        });
                        continue;
                    }
                    args_map.insert(name.clone(), crate::interp::Value::Bool(*flag));
                    continue;
                }
                if let Some(values) = raw.values.get(name) {
                    if values.len() != 1 {
                        errors.push(ValidationField {
                            path: name.clone(),
                            code: "invalid_type".to_string(),
                            message: "multiple values not supported".to_string(),
                        });
                        continue;
                    }
                    match interp.parse_cli_value(&param.ty, &values[0]) {
                        Ok(value) => {
                            args_map.insert(name.clone(), value);
                        }
                        Err(msg) => {
                            errors.push(ValidationField {
                                path: name.clone(),
                                code: "invalid_value".to_string(),
                                message: msg,
                            });
                        }
                    }
                    continue;
                }
                if param.default.is_none() && !is_optional(&param.ty) {
                    errors.push(ValidationField {
                        path: name.clone(),
                        code: "missing_field".to_string(),
                        message: "missing flag".to_string(),
                    });
                }
            }
            if !errors.is_empty() {
                emit_validation_error_fields(errors);
                return 2;
            }
            match backend {
                Backend::Ast => match interp.call_function_with_named_args("main", &args_map) {
                    Ok(_) => {}
                    Err(err) => {
                        emit_error_json(&err);
                        return 2;
                    }
                },
                Backend::Native => {
                    let args = match interp.prepare_call_with_named_args("main", &args_map) {
                        Ok(args) => args,
                        Err(err) => {
                            emit_error_json(&err);
                            return 2;
                        }
                    };
                    let entry_name =
                        crate::ir::lower::canonical_function_name(registry.root, "main");
                    let native = match crate::native::compile_registry(&registry) {
                        Ok(native) => native,
                        Err(errors) => {
                            for error in errors {
                                eprintln!("lowering error: {error}");
                            }
                            return 1;
                        }
                    };
                    let mut vm = crate::native::NativeVm::new(&native);
                    match vm.call_function(&entry_name, args) {
                        Ok(_) => {}
                        Err(err) => {
                            emit_error_json(&err);
                            return 2;
                        }
                    }
                }
            }
        } else {
            match backend {
                Backend::Ast => {
                    let mut interp = Interpreter::with_registry(&registry);
                    if let Err(err) = interp.run_app(app) {
                        if matches!(diagnostics_format, DiagnosticFormat::Json) {
                            emit_error_json(&err);
                            return 1;
                        }
                        eprintln!("run error: {err}");
                        return 1;
                    }
                }
                Backend::Native => {
                    let native = match crate::native::compile_registry(&registry) {
                        Ok(native) => native,
                        Err(errors) => {
                            for error in errors {
                                eprintln!("lowering error: {error}");
                            }
                            return 1;
                        }
                    };
                    let mut vm = crate::native::NativeVm::new(&native);
                    if let Err(err) = vm.run_app(app) {
                        if matches!(diagnostics_format, DiagnosticFormat::Json) {
                            emit_error_json(&err);
                            return 1;
                        }
                        eprintln!("run error: {err}");
                        return 1;
                    }
                }
            }
        }
    }

    if run {
        let snap = crate::concurrency_metrics::snapshot();
        crate::observability::emit_concurrency_metrics(
            &snap,
            diagnostics_format == DiagnosticFormat::Json,
        );
    }

    if dump_ast {
        println!("{:#?}", program);
    }

    0
}

fn collect_migrations<'a>(
    registry: &'a crate::ModuleRegistry,
) -> Result<Vec<MigrationJob<'a>>, String> {
    let mut jobs = Vec::new();
    let mut seen: HashMap<(String, String), String> = HashMap::new();
    let mut package_cache: HashMap<PathBuf, String> = HashMap::new();
    for (id, unit) in &registry.modules {
        let module_path = unit.path.display().to_string();
        let package = migration_package_name(&unit.path, &mut package_cache);
        for item in &unit.program.items {
            if let Item::Migration(decl) = item {
                if decl.name.trim().is_empty() {
                    return Err("migration name cannot be empty".to_string());
                }
                let key = (package.clone(), decl.name.clone());
                if let Some(prev) = seen.insert(key, module_path.clone()) {
                    let package_label = if package.is_empty() {
                        "<default>"
                    } else {
                        package.as_str()
                    };
                    return Err(format!(
                        "duplicate migration {} in package {} (also declared in {})",
                        decl.name, package_label, prev
                    ));
                }
                jobs.push((
                    decl.name.clone(),
                    package.clone(),
                    module_path.clone(),
                    *id,
                    decl,
                ));
            }
        }
    }
    jobs.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    Ok(jobs
        .into_iter()
        .map(|(id, package, _path, module_id, decl)| MigrationJob {
            package,
            id,
            module_id,
            decl,
        })
        .collect())
}

fn migration_package_name(path: &Path, cache: &mut HashMap<PathBuf, String>) -> String {
    let root = find_workspace_root_for_entry(path);
    if !root.join("fuse.toml").exists() {
        return String::new();
    }
    if let Some(existing) = cache.get(&root) {
        return existing.clone();
    }
    let package = parse_manifest(&root)
        .and_then(|manifest| manifest.package_name)
        .unwrap_or_default();
    cache.insert(root, package.clone());
    package
}

fn collect_tests<'a>(registry: &'a crate::ModuleRegistry) -> Result<Vec<TestJob<'a>>, String> {
    let mut jobs = Vec::new();
    let mut seen: HashMap<String, String> = HashMap::new();
    for (id, unit) in &registry.modules {
        let module_path = unit.path.display().to_string();
        for item in &unit.program.items {
            if let Item::Test(decl) = item {
                if decl.name.value.trim().is_empty() {
                    return Err("test name cannot be empty".to_string());
                }
                if let Some(prev) = seen.insert(decl.name.value.clone(), module_path.clone()) {
                    return Err(format!(
                        "duplicate test {} (also declared in {})",
                        decl.name.value, prev
                    ));
                }
                jobs.push((decl.name.value.clone(), module_path.clone(), *id, decl));
            }
        }
    }
    jobs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(jobs
        .into_iter()
        .map(|(name, _path, module_id, decl)| TestJob {
            name,
            module_id,
            decl,
        })
        .collect())
}

fn report_tests(outcomes: &[TestOutcome]) -> usize {
    if outcomes.is_empty() {
        println!("0 tests");
        return 0;
    }
    let mut failed = 0usize;
    for outcome in outcomes {
        if outcome.ok {
            println!("ok {}", outcome.name);
        } else {
            failed += 1;
            if let Some(message) = &outcome.message {
                println!("FAILED {}: {}", outcome.name, message);
            } else {
                println!("FAILED {}", outcome.name);
            }
        }
    }
    if failed == 0 {
        println!("ok ({} tests)", outcomes.len());
    } else {
        println!("FAILED ({} failed of {} tests)", failed, outcomes.len());
    }
    failed
}

struct RawArgs {
    values: HashMap<String, Vec<String>>,
    bools: HashMap<String, bool>,
}

fn parse_program_args(args: &[String]) -> Result<RawArgs, String> {
    let mut values: HashMap<String, Vec<String>> = HashMap::new();
    let mut bools: HashMap<String, bool> = HashMap::new();
    let mut idx = 0;
    while idx < args.len() {
        let arg = &args[idx];
        if !arg.starts_with("--") {
            return Err(format!("unexpected argument: {arg}"));
        }
        if let Some((name, val)) = arg.strip_prefix("--").and_then(|s| s.split_once('=')) {
            values
                .entry(name.to_string())
                .or_default()
                .push(val.to_string());
            idx += 1;
            continue;
        }
        if let Some(name) = arg.strip_prefix("--no-") {
            bools.insert(name.to_string(), false);
            idx += 1;
            continue;
        }
        let name = arg.trim_start_matches("--");
        if idx + 1 < args.len() && !args[idx + 1].starts_with("--") {
            values
                .entry(name.to_string())
                .or_default()
                .push(args[idx + 1].clone());
            idx += 2;
        } else {
            bools.insert(name.to_string(), true);
            idx += 1;
        }
    }
    Ok(RawArgs { values, bools })
}

fn is_optional(ty: &crate::ast::TypeRef) -> bool {
    match &ty.kind {
        TypeRefKind::Optional(_) => true,
        TypeRefKind::Generic { base, .. } => base.name == "Option",
        _ => false,
    }
}

fn is_bool_type(ty: &crate::ast::TypeRef) -> bool {
    match &ty.kind {
        TypeRefKind::Simple(ident) => ident.name == "Bool",
        TypeRefKind::Refined { base, .. } => base.name == "Bool",
        TypeRefKind::Optional(inner) => is_bool_type(inner),
        TypeRefKind::Generic { base, args } => {
            if base.name == "Option" && args.len() == 1 {
                is_bool_type(&args[0])
            } else {
                false
            }
        }
        _ => false,
    }
}

fn emit_validation_error(path: &str, code: &str, message: &str) {
    emit_validation_error_fields(vec![ValidationField {
        path: path.to_string(),
        code: code.to_string(),
        message: message.to_string(),
    }]);
}

fn emit_validation_error_fields(fields: Vec<ValidationField>) {
    let err = ValidationError {
        message: "validation failed".to_string(),
        fields,
    };
    let json_value = err.to_json();
    eprintln!("{}", json::encode(&json_value));
}

fn emit_error_json(message: &str) {
    if message.trim_start().starts_with('{') {
        eprintln!("{message}");
        return;
    }
    emit_validation_error("$", classify_runtime_error_code(message), message);
}

fn classify_runtime_error_code(message: &str) -> &'static str {
    let message = message.trim();
    if message.starts_with("invalid JSON value:")
        || message.starts_with("invalid Int:")
        || message.starts_with("invalid Float:")
        || message.starts_with("invalid Bool:")
        || message.starts_with("invalid Bytes")
        || message.starts_with("env override not supported for type ")
        || message.contains("config env overrides")
    {
        return "runtime_config_decode";
    }
    if message == "Option expects 1 type argument"
        || message == "Result expects 2 type arguments"
        || message == "List expects 1 type argument"
        || message == "Map expects 2 type arguments"
        || message.starts_with("validation not supported for ")
    {
        return "runtime_type_spec_error";
    }
    if message == "null access" {
        return "runtime_null_access";
    }
    if message == "index out of bounds" {
        return "runtime_index_bounds";
    }
    if message == "list index must be Int" || message == "map keys must be strings" {
        return "runtime_invalid_index";
    }
    if message.starts_with("field lookup failed:") {
        return "runtime_field_access";
    }
    if message == "assignment target must be an indexable value"
        || message == "assignment target must be a struct field"
    {
        return "runtime_invalid_assignment_target";
    }
    if message == "await expects a Task value" {
        return "runtime_task_expected";
    }
    if message.starts_with("range expects")
        || message.starts_with("text.slice out of range")
        || message.starts_with("process.exit code out of range")
        || message == "range start must be <= end"
        || message == "invalid range bounds"
    {
        return "runtime_range_error";
    }
    if message.starts_with("unsupported comparison")
        || message == "unsupported + operands"
        || message == "cannot iterate over value"
        || message.starts_with("expected iterator, got")
    {
        return "runtime_type_error";
    }
    if message.contains(" expects ") || message.starts_with("expected ") {
        return "runtime_invalid_arguments";
    }
    "runtime_error"
}

fn diagnostics_format_from_env() -> DiagnosticFormat {
    match std::env::var("FUSE_DIAGNOSTICS").ok().as_deref() {
        Some("json") => DiagnosticFormat::Json,
        _ => DiagnosticFormat::Text,
    }
}

fn emit_diags(diags: &[Diag], format: DiagnosticFormat, fallback: Option<(&Path, &str)>) {
    for diag in diags {
        emit_diag(diag, format, fallback);
    }
}

fn emit_diag(diag: &Diag, format: DiagnosticFormat, fallback: Option<(&Path, &str)>) {
    if matches!(format, DiagnosticFormat::Json) {
        eprintln!(
            "{}",
            json::encode(&crate::diag_render::diagnostic_json_value(diag, fallback))
        );
        return;
    }
    let style = crate::diag_render::TextDiagnosticStyle {
        error_label: "error".to_string(),
        warning_label: "warning".to_string(),
        caret: "^".to_string(),
        include_fallback_path: false,
    };
    crate::diag_render::emit_diag_text(diag, fallback, &style);
}

// ─── Workspace check ─────────────────────────────────────────────────────────

/// Run `fuse check` over every package found under `root`.
///
/// Discovers packages by walking the directory tree for `fuse.toml` files
/// (skipping `target/`, hidden dirs, etc.) and checking each one that has a
/// `[package].entry`.  Results are aggregated and the exit code is non-zero if
/// any package reports errors.
fn run_workspace_check(
    root: &Path,
    strict_architecture: bool,
    diagnostics_format: DiagnosticFormat,
    external_deps: Option<&HashMap<String, PathBuf>>,
) -> i32 {
    let manifest_dirs = find_workspace_manifests(root);
    if manifest_dirs.is_empty() {
        eprintln!(
            "workspace check: no fuse.toml files found under {}",
            root.display()
        );
        return 1;
    }

    let mut total = 0usize;
    let mut failed = 0usize;
    let sema_options = crate::sema::AnalyzeOptions {
        strict_architecture,
    };

    for manifest_dir in &manifest_dirs {
        let manifest = match parse_manifest(manifest_dir) {
            Some(m) => m,
            None => continue,
        };
        let Some(entry_path) = manifest.entry else {
            continue; // no [package].entry — skip utility manifests
        };
        let src = match fs::read_to_string(&entry_path) {
            Ok(s) => s,
            Err(err) => {
                eprintln!(
                    "workspace check: failed to read {} — {err}",
                    entry_path.display()
                );
                failed += 1;
                total += 1;
                continue;
            }
        };

        // Merge manifest deps with any externally provided deps (external takes precedence).
        let mut pkg_deps = manifest.deps.clone();
        if let Some(ext) = external_deps {
            for (k, v) in ext {
                pkg_deps.insert(k.clone(), v.clone());
            }
        }

        // Timestamp cache: skip if unchanged.
        let cache = CheckCache::load(&entry_path);
        let (registry, load_diags) =
            load_program_with_modules_and_deps(&entry_path, &src, &pkg_deps);
        if !load_diags.is_empty() {
            emit_diags(&load_diags, diagnostics_format, Some((&entry_path, &src)));
            CheckCache::invalidate(&entry_path);
            failed += 1;
            total += 1;
            continue;
        }

        if let Some(ref c) = cache {
            if c.is_valid(&registry) {
                if matches!(diagnostics_format, DiagnosticFormat::Json) {
                    eprintln!(
                        "{{\"event\":\"check.cached\",\"package\":\"{}\"}}",
                        manifest_dir.display()
                    );
                } else {
                    eprintln!("check: {} — ok (cached)", manifest_dir.display());
                }
                total += 1;
                continue;
            }
        }

        let (_analysis, sema_diags) =
            crate::sema::analyze_registry_with_options(&registry, sema_options);
        total += 1;
        if !sema_diags.is_empty() {
            emit_diags(&sema_diags, diagnostics_format, Some((&entry_path, &src)));
            CheckCache::invalidate(&entry_path);
            failed += 1;
        } else {
            if matches!(diagnostics_format, DiagnosticFormat::Json) {
                eprintln!(
                    "{{\"event\":\"check.ok\",\"package\":\"{}\"}}",
                    manifest_dir.display()
                );
            } else {
                eprintln!("check: {} — ok", manifest_dir.display());
            }
            CheckCache::save(&entry_path, &registry);
        }
    }

    if !matches!(diagnostics_format, DiagnosticFormat::Json) {
        if failed == 0 {
            eprintln!("workspace check: {total} package(s) — all ok");
        } else {
            eprintln!("workspace check: {failed} of {total} package(s) failed");
        }
    }

    if failed > 0 { 1 } else { 0 }
}

// ─── Lightweight file-timestamp cache ────────────────────────────────────────

/// Fingerprint of a successful `fuse check` run: maps each loaded source file
/// path to its last-modified time (nanoseconds since UNIX epoch).
struct CheckCache {
    /// `file_path → mtime_nanos`
    mtimes: HashMap<PathBuf, u64>,
}

/// Identity of the running compiler: version plus the executable's size and
/// mtime, so a rebuild invalidates caches even when the version is unchanged.
fn compiler_fingerprint() -> String {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{}-{mtime}", m.len())
        })
        .unwrap_or_default();
    format!("fusec {} {exe}", env!("CARGO_PKG_VERSION"))
}

impl CheckCache {
    /// Try to load a saved fingerprint for `entry`.
    fn load(entry: &Path) -> Option<Self> {
        let cache_path = Self::cache_path(entry)?;
        let text = fs::read_to_string(&cache_path).ok()?;
        let mut lines = text.lines();
        if lines.next()? != compiler_fingerprint() {
            return None; // written by a different compiler build
        }
        let mut mtimes = HashMap::new();
        for line in lines {
            let (mtime_str, path_str) = line.split_once('\t')?;
            let mtime: u64 = mtime_str.parse().ok()?;
            mtimes.insert(PathBuf::from(path_str), mtime);
        }
        Some(Self { mtimes })
    }

    /// Write a new fingerprint from `registry` for the given `entry`.
    fn save(entry: &Path, registry: &crate::ModuleRegistry) {
        let Some(cache_path) = Self::cache_path(entry) else {
            return;
        };
        if let Some(parent) = cache_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut lines = Vec::new();
        for unit in registry.modules.values() {
            if unit.path.to_string_lossy().starts_with('<') {
                continue; // virtual modules (std.Error)
            }
            if let Ok(meta) = fs::metadata(&unit.path) {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                lines.push(format!("{}\t{}", mtime, unit.path.display()));
            }
        }
        lines.sort(); // deterministic output
        lines.insert(0, compiler_fingerprint());
        let _ = fs::write(&cache_path, lines.join("\n"));
    }

    /// Remove the fingerprint file (e.g. after a check error).
    fn invalidate(entry: &Path) {
        if let Some(cache_path) = Self::cache_path(entry) {
            let _ = fs::remove_file(cache_path);
        }
    }

    /// Returns `true` if every file in the loaded registry has the same mtime
    /// as was recorded in the cache.
    fn is_valid(&self, registry: &crate::ModuleRegistry) -> bool {
        for unit in registry.modules.values() {
            if unit.path.to_string_lossy().starts_with('<') {
                continue;
            }
            let recorded = match self.mtimes.get(&unit.path) {
                Some(m) => *m,
                None => return false,
            };
            let current = fs::metadata(&unit.path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            if current != recorded {
                return false;
            }
        }
        // Also make sure the cache covers exactly the same set of files.
        let live_paths: HashSet<&PathBuf> = registry
            .modules
            .values()
            .filter(|u| !u.path.to_string_lossy().starts_with('<'))
            .map(|u| &u.path)
            .collect();
        let cached_paths: HashSet<&PathBuf> = self.mtimes.keys().collect();
        live_paths == cached_paths
    }

    fn cache_path(entry: &Path) -> Option<PathBuf> {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let entry_abs = entry.canonicalize().unwrap_or_else(|_| entry.to_path_buf());
        let mut hasher = DefaultHasher::new();
        entry_abs.hash(&mut hasher);
        let hash = hasher.finish();

        // Place the cache file next to the entry's workspace root.
        let workspace_root = crate::manifest::find_workspace_root_for_entry(&entry_abs);
        Some(
            workspace_root
                .join(".fuse-cache")
                .join(format!("check-{hash:016x}.tsv")),
        )
    }
}
