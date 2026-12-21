use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use fuse_rt::json::JsonValue;
use fusec::ast::{ImportDecl, ImportSpec, Item, Program};
use fusec::diag::{Diag, Level};
use fusec::loader::{
    ImportPathKind, ImportedAsset, ImportedAssetKind, ImportedAssetValue, ModuleExports,
    ModuleLink, ModuleMap, ModuleRegistry, classify_import_path,
    load_program_with_modules_and_deps_and_overrides,
};
use fusec::manifest::{build_transitive_deps, parse_manifest};
use fusec::parse_source;
use fusec::span::Span;

use super::super::{
    CallRef, Index, IndexBuilder, LspState, QualifiedCallRef, STD_ERROR_MODULE_SOURCE, SymbolDef,
    SymbolKind, SymbolRef, collect_qualified_refs, line_col_to_offset, line_offsets, location_json,
    offset_to_line_col, path_to_uri, range_json, span_contains, span_range_json, uri_to_path,
};

pub(crate) struct WorkspaceCache {
    pub(crate) docs_revision: u64,
    pub(crate) workspace_key: String,
    pub(crate) snapshot: WorkspaceSnapshot,
}

pub(crate) struct WorkspaceSnapshot {
    pub(crate) registry: ModuleRegistry,
    pub(crate) overrides: HashMap<PathBuf, String>,
    pub(crate) workspace_root: PathBuf,
    pub(crate) dep_roots: HashMap<String, PathBuf>,
    pub(crate) loader_diags: Vec<Diag>,
    pub(crate) module_ids_by_path: HashMap<PathBuf, usize>,
    pub(crate) index: Option<WorkspaceIndex>,
    /// Mtimes (seconds since UNIX epoch) of every `fuse.toml` contributing to
    /// this snapshot.  Used to detect manifest edits and trigger full rebuilds.
    pub(crate) manifest_mtimes: HashMap<PathBuf, u64>,
}

pub(crate) fn try_incremental_module_update(
    state: &mut LspState,
    uri: &str,
    text: Option<&str>,
) -> bool {
    let Some(cache) = state.workspace_cache.as_mut() else {
        return true;
    };
    cache.docs_revision = state.docs_revision;
    // Check if any watched fuse.toml has changed on disk; if so force full rebuild.
    if any_manifest_changed(&cache.snapshot) {
        return false;
    }
    let Some(path) = uri_to_path(uri) else {
        return true;
    };
    let module_key = normalized_path(path.as_path());
    if let Some(contents) = text {
        cache
            .snapshot
            .overrides
            .insert(module_key.clone(), contents.to_string());
    } else {
        cache.snapshot.overrides.remove(&module_key);
    }
    let Some(module_id) = cache.snapshot.module_ids_by_path.get(&module_key).copied() else {
        let affected = collect_modules_importing_asset(&cache.snapshot, &module_key);
        if affected.is_empty() {
            return true;
        }
        if !try_partial_relink_for_asset_change(&mut cache.snapshot, &module_key, affected) {
            return false;
        }
        cache.snapshot.index = None;
        return true;
    };
    let next_source = if let Some(contents) = text {
        contents.to_string()
    } else {
        match std::fs::read_to_string(&module_key) {
            Ok(contents) => contents,
            Err(_) => return false,
        }
    };
    let (next_program, mut parse_diags) = parse_source(&next_source);
    for diag in &mut parse_diags {
        diag.path = Some(module_key.clone());
    }
    let Some(unit) = cache.snapshot.registry.modules.get(&module_id) else {
        return false;
    };
    let prev_program = unit.program.clone();
    let import_changed =
        module_import_signature(&prev_program) != module_import_signature(&next_program);
    let export_changed =
        module_export_signature(&prev_program) != module_export_signature(&next_program);
    if has_unexpanded_type_derives(&prev_program) || has_unexpanded_type_derives(&next_program) {
        return false;
    }

    if import_changed || export_changed {
        if !try_partial_relink_for_structural_change(
            &mut cache.snapshot,
            module_id,
            &module_key,
            next_program,
            parse_diags,
            export_changed,
        ) {
            return false;
        }
        cache.snapshot.index = None;
        return true;
    }

    let Some(unit) = cache.snapshot.registry.modules.get_mut(&module_id) else {
        return false;
    };
    unit.program = next_program;
    unit.exports = module_exports_from_program(&unit.program);
    fusec::frontend::canonicalize::canonicalize_registry(&mut cache.snapshot.registry);

    let mut module_diags = HashMap::new();
    module_diags.insert(module_key, parse_diags);
    replace_loader_diags_for_paths(&mut cache.snapshot.loader_diags, &module_diags);
    refresh_global_duplicate_symbol_diags(
        &mut cache.snapshot.loader_diags,
        &cache.snapshot.registry,
    );

    cache.snapshot.index = None;
    true
}

fn try_partial_relink_for_structural_change(
    snapshot: &mut WorkspaceSnapshot,
    changed_module_id: usize,
    changed_module_path: &Path,
    changed_program: Program,
    changed_parse_diags: Vec<Diag>,
    export_changed: bool,
) -> bool {
    let mut path_to_id = snapshot.module_ids_by_path.clone();
    let mut affected = collect_modules_for_structural_relink(
        &snapshot.registry,
        &snapshot.workspace_root,
        &snapshot.dep_roots,
        &path_to_id,
        changed_module_id,
        export_changed,
    );
    affected.insert(changed_module_id);

    let mut affected_sorted: Vec<usize> = affected.iter().copied().collect();
    affected_sorted.sort_unstable();

    let mut staged_programs: HashMap<usize, Program> = HashMap::new();
    let mut next_module_diags: HashMap<PathBuf, Vec<Diag>> = HashMap::new();
    next_module_diags.insert(changed_module_path.to_path_buf(), changed_parse_diags);
    for module_id in &affected_sorted {
        let Some(unit) = snapshot.registry.modules.get(module_id) else {
            continue;
        };
        for asset in unit.import_assets.values() {
            next_module_diags
                .entry(normalized_path(asset.path.as_path()))
                .or_default();
        }
    }

    for module_id in &affected_sorted {
        if *module_id == changed_module_id {
            if has_unexpanded_type_derives(&changed_program) {
                return false;
            }
            staged_programs.insert(*module_id, changed_program.clone());
            continue;
        }
        let Some(unit) = snapshot.registry.modules.get(module_id) else {
            return false;
        };
        if unit.path.to_string_lossy().starts_with('<') {
            staged_programs.insert(*module_id, unit.program.clone());
            continue;
        }
        let module_path = normalized_path(unit.path.as_path());
        let source = if let Some(override_text) = snapshot.overrides.get(&module_path) {
            override_text.clone()
        } else {
            match std::fs::read_to_string(&module_path) {
                Ok(text) => text,
                Err(_) => return false,
            }
        };
        let (program, mut parse_diags) = parse_source(&source);
        if has_unexpanded_type_derives(&program) {
            return false;
        }
        for diag in &mut parse_diags {
            diag.path = Some(module_path.clone());
        }
        next_module_diags.insert(module_path, parse_diags);
        staged_programs.insert(*module_id, program);
    }

    for module_id in &affected_sorted {
        let Some(program) = staged_programs.remove(module_id) else {
            return false;
        };
        let Some(unit) = snapshot.registry.modules.get_mut(module_id) else {
            return false;
        };
        unit.program = program;
        unit.exports = module_exports_from_program(&unit.program);
    }

    let mut pending_links: HashMap<
        usize,
        (
            ModuleMap,
            HashMap<String, ModuleLink>,
            HashMap<String, ImportedAsset>,
        ),
    > = HashMap::new();
    let mut relink_queue = affected_sorted.clone();
    let mut queued: HashSet<usize> = relink_queue.iter().copied().collect();
    while let Some(module_id) = relink_queue.pop() {
        let Some((module_map, import_items, import_assets, relink_diags, newly_loaded_ids)) =
            build_module_links_for_registry(
                snapshot,
                module_id,
                &mut path_to_id,
                &mut next_module_diags,
            )
        else {
            return false;
        };
        let Some(path) = snapshot
            .registry
            .modules
            .get(&module_id)
            .map(|unit| unit.path.clone())
        else {
            return false;
        };
        stage_loader_diags(
            &mut next_module_diags,
            normalized_path(path.as_path()),
            relink_diags,
        );
        pending_links.insert(module_id, (module_map, import_items, import_assets));

        for new_id in newly_loaded_ids {
            if queued.insert(new_id) {
                relink_queue.push(new_id);
            }
        }
    }

    for (module_id, (module_map, import_items, import_assets)) in pending_links {
        let Some(unit) = snapshot.registry.modules.get_mut(&module_id) else {
            return false;
        };
        unit.modules = module_map;
        unit.import_items = import_items;
        unit.import_assets = import_assets;
    }

    snapshot.module_ids_by_path = path_to_id;

    if has_import_cycle(&snapshot.registry) {
        return false;
    }

    fusec::frontend::canonicalize::canonicalize_registry(&mut snapshot.registry);
    replace_loader_diags_for_paths(&mut snapshot.loader_diags, &next_module_diags);
    refresh_global_duplicate_symbol_diags(&mut snapshot.loader_diags, &snapshot.registry);
    true
}

fn try_partial_relink_for_asset_change(
    snapshot: &mut WorkspaceSnapshot,
    asset_path: &Path,
    affected: HashSet<usize>,
) -> bool {
    let mut path_to_id = snapshot.module_ids_by_path.clone();
    let mut affected_sorted: Vec<usize> = affected.into_iter().collect();
    affected_sorted.sort_unstable();

    let mut next_path_diags: HashMap<PathBuf, Vec<Diag>> = HashMap::new();
    next_path_diags
        .entry(normalized_path(asset_path))
        .or_default();
    for module_id in &affected_sorted {
        let Some(unit) = snapshot.registry.modules.get(module_id) else {
            continue;
        };
        for asset in unit.import_assets.values() {
            next_path_diags
                .entry(normalized_path(asset.path.as_path()))
                .or_default();
        }
    }
    let mut pending_links: HashMap<
        usize,
        (
            ModuleMap,
            HashMap<String, ModuleLink>,
            HashMap<String, ImportedAsset>,
        ),
    > = HashMap::new();
    let mut relink_queue = affected_sorted.clone();
    let mut queued: HashSet<usize> = relink_queue.iter().copied().collect();
    while let Some(module_id) = relink_queue.pop() {
        let Some((module_map, import_items, import_assets, relink_diags, newly_loaded_ids)) =
            build_module_links_for_registry(
                snapshot,
                module_id,
                &mut path_to_id,
                &mut next_path_diags,
            )
        else {
            return false;
        };
        let Some(path) = snapshot
            .registry
            .modules
            .get(&module_id)
            .map(|unit| unit.path.clone())
        else {
            return false;
        };
        stage_loader_diags(
            &mut next_path_diags,
            normalized_path(path.as_path()),
            relink_diags,
        );
        pending_links.insert(module_id, (module_map, import_items, import_assets));

        for new_id in newly_loaded_ids {
            if queued.insert(new_id) {
                relink_queue.push(new_id);
            }
        }
    }

    for (module_id, (module_map, import_items, import_assets)) in pending_links {
        let Some(unit) = snapshot.registry.modules.get_mut(&module_id) else {
            return false;
        };
        unit.modules = module_map;
        unit.import_items = import_items;
        unit.import_assets = import_assets;
    }

    snapshot.module_ids_by_path = path_to_id;
    fusec::frontend::canonicalize::canonicalize_registry(&mut snapshot.registry);
    replace_loader_diags_for_paths(&mut snapshot.loader_diags, &next_path_diags);
    refresh_global_duplicate_symbol_diags(&mut snapshot.loader_diags, &snapshot.registry);
    true
}

fn collect_modules_importing_asset(
    snapshot: &WorkspaceSnapshot,
    asset_path: &Path,
) -> HashSet<usize> {
    let target = normalized_path(asset_path);
    snapshot
        .registry
        .modules
        .iter()
        .filter_map(|(module_id, unit)| {
            let base_dir = unit
                .path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            unit.program
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Import(ImportDecl {
                        spec: ImportSpec::ModuleFrom { path, .. },
                        ..
                    }) if matches!(classify_import_path(&path.value), ImportPathKind::Asset(_)) => {
                        resolve_asset_import_path(
                            &base_dir,
                            &snapshot.workspace_root,
                            &snapshot.dep_roots,
                            &path.value,
                        )
                    }
                    _ => None,
                })
                .any(|path| path == target)
                .then_some(*module_id)
        })
        .collect()
}

fn stage_loader_diags(
    next_path_diags: &mut HashMap<PathBuf, Vec<Diag>>,
    fallback_path: PathBuf,
    diags: Vec<Diag>,
) {
    for diag in diags {
        let key = diag
            .path
            .clone()
            .map(|path| normalized_path(path.as_path()))
            .unwrap_or_else(|| fallback_path.clone());
        next_path_diags.entry(key).or_default().push(diag);
    }
}

fn collect_modules_for_structural_relink(
    registry: &ModuleRegistry,
    workspace_root: &Path,
    dep_roots: &HashMap<String, PathBuf>,
    path_to_id: &HashMap<PathBuf, usize>,
    changed_module_id: usize,
    export_changed: bool,
) -> HashSet<usize> {
    let mut affected = HashSet::new();
    affected.insert(changed_module_id);
    if !export_changed {
        return affected;
    }
    let reverse = build_reverse_import_graph(registry, workspace_root, dep_roots, path_to_id);
    let mut stack = vec![changed_module_id];
    while let Some(target) = stack.pop() {
        let Some(dependents) = reverse.get(&target) else {
            continue;
        };
        for dependent in dependents {
            if affected.insert(*dependent) {
                stack.push(*dependent);
            }
        }
    }
    affected
}

fn build_reverse_import_graph(
    registry: &ModuleRegistry,
    workspace_root: &Path,
    dep_roots: &HashMap<String, PathBuf>,
    path_to_id: &HashMap<PathBuf, usize>,
) -> HashMap<usize, HashSet<usize>> {
    let mut reverse: HashMap<usize, HashSet<usize>> = HashMap::new();
    let mut ids: Vec<usize> = registry.modules.keys().copied().collect();
    ids.sort_unstable();
    for module_id in ids {
        let Some(unit) = registry.modules.get(&module_id) else {
            continue;
        };
        let base_dir = unit
            .path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        for target in declared_import_targets_for_program(
            &unit.program,
            &base_dir,
            workspace_root,
            dep_roots,
            path_to_id,
        ) {
            reverse.entry(target).or_default().insert(module_id);
        }
    }
    reverse
}

fn declared_import_targets_for_program(
    program: &Program,
    base_dir: &Path,
    workspace_root: &Path,
    dep_roots: &HashMap<String, PathBuf>,
    path_to_id: &HashMap<PathBuf, usize>,
) -> HashSet<usize> {
    let mut out = HashSet::new();
    for item in &program.items {
        let Item::Import(decl) = item else {
            continue;
        };
        if let Some(target) =
            import_target_for_spec(base_dir, workspace_root, dep_roots, &decl.spec, path_to_id)
        {
            out.insert(target);
        }
    }
    out
}

fn import_target_for_spec(
    base_dir: &Path,
    workspace_root: &Path,
    dep_roots: &HashMap<String, PathBuf>,
    spec: &ImportSpec,
    path_to_id: &HashMap<PathBuf, usize>,
) -> Option<usize> {
    match spec {
        ImportSpec::Module { name } => {
            let path = resolve_module_name_import_path(base_dir, &name.name);
            path_to_id.get(&path).copied()
        }
        ImportSpec::ModuleFrom { path, .. }
        | ImportSpec::NamedFrom { path, .. }
        | ImportSpec::AliasFrom { path, .. } => {
            if let Some(path) = resolve_dep_import_path(dep_roots, &path.value) {
                return path_to_id.get(&path).copied();
            }
            resolve_import_path_value(base_dir, workspace_root, &path.value)
                .and_then(|path| path_to_id.get(&path).copied())
        }
    }
}

fn resolve_module_name_import_path(base_dir: &Path, name: &str) -> PathBuf {
    let mut path = base_dir.join(name);
    if path.extension().is_none() {
        path.set_extension("fuse");
    }
    normalized_path(path.as_path())
}

fn resolve_import_path_value(base_dir: &Path, workspace_root: &Path, raw: &str) -> Option<PathBuf> {
    if raw == "std.Error" {
        return Some(PathBuf::from("<std.Error>"));
    }
    if raw.starts_with("dep:") {
        return None;
    }
    if raw.starts_with("root:") {
        let rel = parse_root_import(raw)?;
        return resolve_root_import_path(workspace_root, rel);
    }
    let mut path = PathBuf::from(raw);
    if path.extension().is_none() {
        path.set_extension("fuse");
    }
    if path.is_relative() {
        path = base_dir.join(path);
    }
    Some(normalized_path(path.as_path()))
}

fn parse_dep_import(raw: &str) -> Option<(&str, &str)> {
    let rest = raw.strip_prefix("dep:")?;
    let (dep, rel) = rest.split_once('/')?;
    if dep.is_empty() || rel.is_empty() {
        return None;
    }
    Some((dep, rel))
}

fn parse_root_import(raw: &str) -> Option<&str> {
    let rel = raw.strip_prefix("root:")?;
    if rel.is_empty() {
        return None;
    }
    Some(rel)
}

fn resolve_dep_import_path(dep_roots: &HashMap<String, PathBuf>, raw: &str) -> Option<PathBuf> {
    let (dep, rel) = parse_dep_import(raw)?;
    let dep_root = dep_roots.get(dep)?;
    let mut path = dep_root.join(rel);
    if path.extension().is_none() {
        path.set_extension("fuse");
    }
    Some(normalized_path(path.as_path()))
}

fn resolve_asset_import_path(
    base_dir: &Path,
    workspace_root: &Path,
    dep_roots: &HashMap<String, PathBuf>,
    raw: &str,
) -> Option<PathBuf> {
    if let Some(path) = resolve_dep_import_path(dep_roots, raw) {
        return Some(path);
    }
    resolve_import_path_value(base_dir, workspace_root, raw)
}

fn resolve_root_import_path(workspace_root: &Path, raw: &str) -> Option<PathBuf> {
    let rel = Path::new(raw);
    if rel.is_absolute() {
        return None;
    }
    let mut normalized_rel = PathBuf::new();
    for comp in rel.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(seg) => normalized_rel.push(seg),
            std::path::Component::ParentDir => {
                if !normalized_rel.pop() {
                    return None;
                }
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => return None,
        }
    }
    if normalized_rel.as_os_str().is_empty() {
        return None;
    }
    if normalized_rel.extension().is_none() {
        normalized_rel.set_extension("fuse");
    }
    Some(normalized_path(
        workspace_root.join(normalized_rel).as_path(),
    ))
}

fn asset_import_form_message() -> &'static str {
    "asset imports only support `import Name from \"path.ext\"` in v0.9.7"
}

fn unsupported_import_extension_message(raw: &str) -> String {
    let ext = Path::new(raw)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_else(|| "unknown".to_string());
    format!("unsupported import extension {ext}; only .fuse, .md, and .json are supported")
}

fn build_module_links_for_registry(
    snapshot: &mut WorkspaceSnapshot,
    module_id: usize,
    path_to_id: &mut HashMap<PathBuf, usize>,
    next_module_diags: &mut HashMap<PathBuf, Vec<Diag>>,
) -> Option<(
    ModuleMap,
    HashMap<String, ModuleLink>,
    HashMap<String, ImportedAsset>,
    Vec<Diag>,
    Vec<usize>,
)> {
    let (unit_path, unit_program) = {
        let unit = snapshot.registry.modules.get(&module_id)?;
        (unit.path.clone(), unit.program.clone())
    };
    let base_dir = unit_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let mut module_map = ModuleMap::default();
    let mut import_items = HashMap::new();
    let mut import_assets = HashMap::new();
    let mut import_item_spans: HashMap<String, Span> = HashMap::new();
    let mut diags = Vec::new();
    let mut newly_loaded_ids = Vec::new();

    for item in &unit_program.items {
        let Item::Import(decl) = item else {
            continue;
        };
        match &decl.spec {
            ImportSpec::Module { name } => {
                let target = resolve_module_name_import_path(&base_dir, &name.name);
                let Ok((target_id, loaded_now)) = ensure_module_loaded_for_relink(
                    snapshot,
                    path_to_id,
                    &target,
                    next_module_diags,
                ) else {
                    return None;
                };
                if loaded_now {
                    newly_loaded_ids.push(target_id);
                }
                module_map
                    .modules
                    .entry(name.name.clone())
                    .or_insert_with(|| module_link_for_registry(&snapshot.registry, target_id));
            }
            ImportSpec::ModuleFrom { name, path } => match classify_import_path(&path.value) {
                ImportPathKind::Module => {
                    let target_id = match resolve_import_target_for_relink(
                        &unit_path,
                        &base_dir,
                        &path.value,
                        path.span,
                        snapshot,
                        path_to_id,
                        &mut diags,
                        next_module_diags,
                    ) {
                        Ok(Some((target, loaded_now))) => {
                            if loaded_now {
                                newly_loaded_ids.push(target);
                            }
                            target
                        }
                        Ok(None) => continue,
                        Err(()) => return None,
                    };
                    module_map
                        .modules
                        .entry(name.name.clone())
                        .or_insert_with(|| module_link_for_registry(&snapshot.registry, target_id));
                }
                ImportPathKind::Asset(kind) => {
                    let Some(asset) = load_import_asset_for_relink(
                        snapshot,
                        &unit_path,
                        &base_dir,
                        &path.value,
                        path.span,
                        kind,
                        &mut diags,
                    ) else {
                        continue;
                    };
                    import_assets.entry(name.name.clone()).or_insert(asset);
                }
                ImportPathKind::UnsupportedAssetExtension => diags.push(Diag {
                    level: Level::Error,
                    code: None,
                    message: unsupported_import_extension_message(&path.value),
                    span: path.span,
                    path: Some(unit_path.clone()),
                }),
            },
            ImportSpec::AliasFrom { alias, path, .. } => match classify_import_path(&path.value) {
                ImportPathKind::Module => {
                    let target_id = match resolve_import_target_for_relink(
                        &unit_path,
                        &base_dir,
                        &path.value,
                        path.span,
                        snapshot,
                        path_to_id,
                        &mut diags,
                        next_module_diags,
                    ) {
                        Ok(Some((target, loaded_now))) => {
                            if loaded_now {
                                newly_loaded_ids.push(target);
                            }
                            target
                        }
                        Ok(None) => continue,
                        Err(()) => return None,
                    };
                    module_map
                        .modules
                        .entry(alias.name.clone())
                        .or_insert_with(|| module_link_for_registry(&snapshot.registry, target_id));
                }
                ImportPathKind::Asset(_) => diags.push(Diag {
                    level: Level::Error,
                    code: None,
                    message: asset_import_form_message().to_string(),
                    span: decl.span,
                    path: Some(unit_path.clone()),
                }),
                ImportPathKind::UnsupportedAssetExtension => diags.push(Diag {
                    level: Level::Error,
                    code: None,
                    message: unsupported_import_extension_message(&path.value),
                    span: path.span,
                    path: Some(unit_path.clone()),
                }),
            },
            ImportSpec::NamedFrom { names, path } => match classify_import_path(&path.value) {
                ImportPathKind::Module => {
                    let target_id = match resolve_import_target_for_relink(
                        &unit_path,
                        &base_dir,
                        &path.value,
                        path.span,
                        snapshot,
                        path_to_id,
                        &mut diags,
                        next_module_diags,
                    ) {
                        Ok(Some((target, loaded_now))) => {
                            if loaded_now {
                                newly_loaded_ids.push(target);
                            }
                            target
                        }
                        Ok(None) => continue,
                        Err(()) => return None,
                    };
                    let Some(target_exports) = snapshot
                        .registry
                        .modules
                        .get(&target_id)
                        .map(|unit| &unit.exports)
                    else {
                        return None;
                    };
                    for name in names {
                        if let Some(prev_span) = import_item_spans.get(&name.name).copied() {
                            diags.push(Diag {
                                level: Level::Error,
                                code: None,
                                message: format!("duplicate import {}", name.name),
                                span: name.span,
                                path: Some(unit_path.clone()),
                            });
                            diags.push(Diag {
                                level: Level::Error,
                                code: None,
                                message: format!("previous import of {} here", name.name),
                                span: prev_span,
                                path: Some(unit_path.clone()),
                            });
                            continue;
                        }
                        if !module_exports_contains(target_exports, &name.name) {
                            diags.push(Diag {
                                level: Level::Error,
                                code: None,
                                message: format!("unknown import {} in {}", name.name, path.value),
                                span: name.span,
                                path: Some(unit_path.clone()),
                            });
                            continue;
                        }
                        import_items.insert(
                            name.name.clone(),
                            module_link_for_registry(&snapshot.registry, target_id),
                        );
                        import_item_spans.insert(name.name.clone(), name.span);
                    }
                }
                ImportPathKind::Asset(_) => diags.push(Diag {
                    level: Level::Error,
                    code: None,
                    message: asset_import_form_message().to_string(),
                    span: decl.span,
                    path: Some(unit_path.clone()),
                }),
                ImportPathKind::UnsupportedAssetExtension => diags.push(Diag {
                    level: Level::Error,
                    code: None,
                    message: unsupported_import_extension_message(&path.value),
                    span: path.span,
                    path: Some(unit_path.clone()),
                }),
            },
        }
    }

    newly_loaded_ids.sort_unstable();
    newly_loaded_ids.dedup();
    Some((
        module_map,
        import_items,
        import_assets,
        diags,
        newly_loaded_ids,
    ))
}

fn resolve_import_target_for_relink(
    importer_path: &Path,
    base_dir: &Path,
    raw: &str,
    span: Span,
    snapshot: &mut WorkspaceSnapshot,
    path_to_id: &mut HashMap<PathBuf, usize>,
    diags: &mut Vec<Diag>,
    next_module_diags: &mut HashMap<PathBuf, Vec<Diag>>,
) -> Result<Option<(usize, bool)>, ()> {
    let Some(path) =
        resolve_import_path_for_relink(importer_path, base_dir, raw, span, snapshot, diags)?
    else {
        return Ok(None);
    };
    let (id, loaded_now) =
        ensure_module_loaded_for_relink(snapshot, path_to_id, &path, next_module_diags)?;
    Ok(Some((id, loaded_now)))
}

fn resolve_import_path_for_relink(
    importer_path: &Path,
    base_dir: &Path,
    raw: &str,
    span: Span,
    snapshot: &WorkspaceSnapshot,
    diags: &mut Vec<Diag>,
) -> Result<Option<PathBuf>, ()> {
    if raw.starts_with("dep:") {
        let Some((dep, rel)) = parse_dep_import(raw) else {
            diags.push(Diag {
                level: Level::Error,
                code: None,
                message: "dependency imports require dep:<name>/<path>".to_string(),
                span,
                path: Some(importer_path.to_path_buf()),
            });
            return Ok(None);
        };
        let Some(dep_root) = snapshot.dep_roots.get(dep) else {
            diags.push(Diag {
                level: Level::Error,
                code: None,
                message: format!("unknown dependency {dep}"),
                span,
                path: Some(importer_path.to_path_buf()),
            });
            return Ok(None);
        };
        let mut dep_path = dep_root.join(rel);
        if dep_path.extension().is_none() {
            dep_path.set_extension("fuse");
        }
        return Ok(Some(normalized_path(dep_path.as_path())));
    }
    if raw.starts_with("root:") {
        let Some(rel) = parse_root_import(raw) else {
            diags.push(Diag {
                level: Level::Error,
                code: None,
                message: "root imports require root:<path>".to_string(),
                span,
                path: Some(importer_path.to_path_buf()),
            });
            return Ok(None);
        };
        let Some(path) = resolve_root_import_path(&snapshot.workspace_root, rel) else {
            diags.push(Diag {
                level: Level::Error,
                code: None,
                message: "root import path escapes workspace root".to_string(),
                span,
                path: Some(importer_path.to_path_buf()),
            });
            return Ok(None);
        };
        return Ok(Some(path));
    }
    Ok(resolve_import_path_value(
        base_dir,
        &snapshot.workspace_root,
        raw,
    ))
}

fn load_import_asset_for_relink(
    snapshot: &WorkspaceSnapshot,
    importer_path: &Path,
    base_dir: &Path,
    raw: &str,
    span: Span,
    kind: ImportedAssetKind,
    diags: &mut Vec<Diag>,
) -> Option<ImportedAsset> {
    let path = resolve_import_path_for_relink(importer_path, base_dir, raw, span, snapshot, diags)
        .ok()??;
    let key = normalized_path(path.as_path());
    let bytes = if let Some(override_text) = snapshot.overrides.get(&key) {
        override_text.as_bytes().to_vec()
    } else {
        match std::fs::read(&key) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                diags.push(Diag {
                    level: Level::Error,
                    code: None,
                    message: format!("missing asset file {}", key.display()),
                    span,
                    path: Some(importer_path.to_path_buf()),
                });
                return None;
            }
            Err(err) => {
                diags.push(Diag {
                    level: Level::Error,
                    code: None,
                    message: format!("failed to read asset {}: {err}", key.display()),
                    span,
                    path: Some(importer_path.to_path_buf()),
                });
                return None;
            }
        }
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            diags.push(Diag {
                level: Level::Error,
                code: None,
                message: "asset file is not valid UTF-8".to_string(),
                span: Span::default(),
                path: Some(key.clone()),
            });
            return None;
        }
    };
    let value = match kind {
        ImportedAssetKind::Markdown => ImportedAssetValue::Markdown(text),
        ImportedAssetKind::Web => match fusec::loader::imported_web_asset_value(&key, text) {
            Some(value) => value,
            None => return None,
        },
        ImportedAssetKind::Json => match fuse_rt::json::decode(&text) {
            Ok(json) => ImportedAssetValue::Json(json),
            Err(err) => {
                diags.push(Diag {
                    level: Level::Error,
                    code: None,
                    message: format!("invalid json: {err}"),
                    span: Span::default(),
                    path: Some(key.clone()),
                });
                return None;
            }
        },
    };
    Some(ImportedAsset {
        path: key,
        kind,
        value,
    })
}

fn ensure_module_loaded_for_relink(
    snapshot: &mut WorkspaceSnapshot,
    path_to_id: &mut HashMap<PathBuf, usize>,
    path: &Path,
    next_module_diags: &mut HashMap<PathBuf, Vec<Diag>>,
) -> Result<(usize, bool), ()> {
    let key = normalized_path(path);
    if let Some(id) = path_to_id.get(&key).copied() {
        return Ok((id, false));
    }
    if key.to_string_lossy() == "<std.Error>" {
        let (program, mut parse_diags) = parse_source(STD_ERROR_MODULE_SOURCE);
        if has_unexpanded_type_derives(&program) {
            return Err(());
        }
        for diag in &mut parse_diags {
            diag.path = Some(key.clone());
        }
        let next_id = snapshot
            .registry
            .modules
            .keys()
            .copied()
            .max()
            .map_or(1, |id| id.saturating_add(1));
        let unit = fusec::loader::ModuleUnit {
            id: next_id,
            path: key.clone(),
            program,
            modules: ModuleMap::default(),
            import_items: HashMap::new(),
            import_assets: HashMap::new(),
            exports: ModuleExports::default(),
        };
        snapshot.registry.modules.insert(next_id, unit);
        let Some(unit) = snapshot.registry.modules.get_mut(&next_id) else {
            return Err(());
        };
        unit.exports = module_exports_from_program(&unit.program);
        path_to_id.insert(key.clone(), next_id);
        next_module_diags.insert(key, parse_diags);
        return Ok((next_id, true));
    }
    if key.to_string_lossy().starts_with('<') {
        return Err(());
    }
    let source = if let Some(override_text) = snapshot.overrides.get(&key) {
        override_text.clone()
    } else {
        std::fs::read_to_string(&key).map_err(|_| ())?
    };
    let (program, mut parse_diags) = parse_source(&source);
    if has_unexpanded_type_derives(&program) {
        return Err(());
    }
    for diag in &mut parse_diags {
        diag.path = Some(key.clone());
    }
    let next_id = snapshot
        .registry
        .modules
        .keys()
        .copied()
        .max()
        .map_or(1, |id| id.saturating_add(1));
    let unit = fusec::loader::ModuleUnit {
        id: next_id,
        path: key.clone(),
        program,
        modules: ModuleMap::default(),
        import_items: HashMap::new(),
        import_assets: HashMap::new(),
        exports: ModuleExports::default(),
    };
    snapshot.registry.modules.insert(next_id, unit);
    let Some(unit) = snapshot.registry.modules.get_mut(&next_id) else {
        return Err(());
    };
    unit.exports = module_exports_from_program(&unit.program);
    path_to_id.insert(key.clone(), next_id);
    next_module_diags.insert(key, parse_diags);
    Ok((next_id, true))
}

fn replace_loader_diags_for_paths(
    loader_diags: &mut Vec<Diag>,
    next_by_module: &HashMap<PathBuf, Vec<Diag>>,
) {
    let module_paths: HashSet<PathBuf> = next_by_module.keys().cloned().collect();
    loader_diags.retain(|diag| match diag.path.as_ref() {
        Some(path) => !module_paths.contains(&normalized_path(path.as_path())),
        None => true,
    });
    for diags in next_by_module.values() {
        loader_diags.extend(diags.clone());
    }
}

fn refresh_global_duplicate_symbol_diags(loader_diags: &mut Vec<Diag>, registry: &ModuleRegistry) {
    loader_diags.retain(|diag| !is_global_duplicate_symbol_diag(diag));
    loader_diags.extend(collect_global_duplicate_symbol_diags(registry));
}

fn is_global_duplicate_symbol_diag(diag: &Diag) -> bool {
    diag.message.starts_with("duplicate symbol: ")
        || (diag.message.starts_with("previous definition of ") && diag.message.ends_with(" here"))
}

fn collect_global_duplicate_symbol_diags(registry: &ModuleRegistry) -> Vec<Diag> {
    let mut out = Vec::new();
    let mut ids: Vec<usize> = registry.modules.keys().copied().collect();
    ids.sort_unstable();
    let mut seen: HashMap<String, (usize, PathBuf, Span)> = HashMap::new();
    for module_id in ids {
        let Some(unit) = registry.modules.get(&module_id) else {
            continue;
        };
        if unit.path.to_string_lossy() == "<std.Error>" {
            continue;
        }
        for item in &unit.program.items {
            let symbol = match item {
                Item::Type(decl) => Some((decl.name.name.clone(), decl.name.span)),
                Item::Enum(decl) => Some((decl.name.name.clone(), decl.name.span)),
                Item::Config(decl) => Some((decl.name.name.clone(), decl.name.span)),
                Item::Service(decl) => Some((decl.name.name.clone(), decl.name.span)),
                Item::App(decl) => Some((decl.name.value.clone(), decl.name.span)),
                _ => None,
            };
            let Some((name, span)) = symbol else {
                continue;
            };
            if let Some((prev_id, prev_path, prev_span)) = seen.get(&name) {
                if *prev_id != module_id {
                    out.push(Diag {
                        level: Level::Error,
                        code: None,
                        message: format!("duplicate symbol: {name}"),
                        span,
                        path: Some(unit.path.clone()),
                    });
                    out.push(Diag {
                        level: Level::Error,
                        code: None,
                        message: format!("previous definition of {name} here"),
                        span: *prev_span,
                        path: Some(prev_path.clone()),
                    });
                }
                continue;
            }
            seen.insert(name, (module_id, unit.path.clone(), span));
        }
    }
    out
}

fn has_import_cycle(registry: &ModuleRegistry) -> bool {
    fn visit(
        node: usize,
        registry: &ModuleRegistry,
        active: &mut HashSet<usize>,
        done: &mut HashSet<usize>,
    ) -> bool {
        if done.contains(&node) {
            return false;
        }
        if !active.insert(node) {
            return true;
        }
        let Some(unit) = registry.modules.get(&node) else {
            active.remove(&node);
            done.insert(node);
            return false;
        };
        let mut deps = HashSet::new();
        for link in unit.modules.modules.values() {
            deps.insert(link.id);
        }
        for link in unit.import_items.values() {
            deps.insert(link.id);
        }
        for dep in deps {
            if visit(dep, registry, active, done) {
                return true;
            }
        }
        active.remove(&node);
        done.insert(node);
        false
    }

    let mut active = HashSet::new();
    let mut done = HashSet::new();
    for module_id in registry.modules.keys().copied() {
        if visit(module_id, registry, &mut active, &mut done) {
            return true;
        }
    }
    false
}

fn module_exports_from_program(program: &Program) -> ModuleExports {
    let mut exports = ModuleExports::default();
    for item in &program.items {
        match item {
            Item::Type(decl) => {
                exports.types.insert(decl.name.name.clone());
            }
            Item::Enum(decl) => {
                exports.enums.insert(decl.name.name.clone());
            }
            Item::Interface(decl) => {
                exports.interfaces.insert(decl.name.name.clone());
            }
            Item::Fn(decl) => {
                exports.functions.insert(decl.name.name.clone());
            }
            Item::Config(decl) => {
                exports.configs.insert(decl.name.name.clone());
            }
            Item::Service(decl) => {
                exports.services.insert(decl.name.name.clone());
            }
            Item::App(decl) => {
                exports.apps.insert(decl.name.value.clone());
            }
            _ => {}
        }
    }
    exports
}

fn module_exports_contains(exports: &ModuleExports, name: &str) -> bool {
    exports.types.contains(name)
        || exports.enums.contains(name)
        || exports.interfaces.contains(name)
        || exports.functions.contains(name)
        || exports.configs.contains(name)
        || exports.services.contains(name)
        || exports.apps.contains(name)
}

fn module_link_for_registry(registry: &ModuleRegistry, module_id: usize) -> ModuleLink {
    let exports = registry
        .modules
        .get(&module_id)
        .map(|unit| unit.exports.clone())
        .unwrap_or_default();
    ModuleLink {
        id: module_id,
        exports,
    }
}

fn has_unexpanded_type_derives(program: &Program) -> bool {
    program.items.iter().any(|item| match item {
        Item::Type(decl) => decl.derive.is_some(),
        _ => false,
    })
}

fn module_import_signature(program: &Program) -> Vec<String> {
    let mut imports = Vec::new();
    for item in &program.items {
        let Item::Import(decl) = item else {
            continue;
        };
        imports.push(import_spec_signature(&decl.spec));
    }
    imports.sort();
    imports
}

fn import_spec_signature(spec: &ImportSpec) -> String {
    match spec {
        ImportSpec::Module { name } => format!("module:{}", name.name),
        ImportSpec::ModuleFrom { name, path } => {
            format!("module_from:{}@{}", name.name, path.value)
        }
        ImportSpec::NamedFrom { names, path } => {
            let mut symbols: Vec<String> = names.iter().map(|name| name.name.clone()).collect();
            symbols.sort();
            format!("named_from:{}@{}", symbols.join(","), path.value)
        }
        ImportSpec::AliasFrom { name, alias, path } => {
            format!("alias_from:{}:{}@{}", name.name, alias.name, path.value)
        }
    }
}

fn module_export_signature(program: &Program) -> Vec<String> {
    let mut exports = Vec::new();
    for item in &program.items {
        match item {
            Item::Type(decl) => exports.push(format!("type:{}", decl.name.name)),
            Item::Enum(decl) => exports.push(format!("enum:{}", decl.name.name)),
            Item::Fn(decl) => exports.push(format!("fn:{}", decl.name.name)),
            Item::Config(decl) => exports.push(format!("config:{}", decl.name.name)),
            Item::Service(decl) => exports.push(format!("service:{}", decl.name.name)),
            Item::App(decl) => exports.push(format!("app:{}", decl.name.value)),
            _ => {}
        }
    }
    exports.sort();
    exports
}

fn normalized_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn workspace_stats_result(state: &LspState) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert(
        "docsRevision".to_string(),
        JsonValue::Number(state.docs_revision as f64),
    );
    out.insert(
        "workspaceBuilds".to_string(),
        JsonValue::Number(state.workspace_builds as f64),
    );
    out.insert(
        "cachePresent".to_string(),
        JsonValue::Bool(state.workspace_cache.is_some()),
    );
    out.insert(
        "progressiveBuilds".to_string(),
        JsonValue::Number(state.progressive_builds as f64),
    );
    out.insert(
        "progressiveCachePresent".to_string(),
        JsonValue::Bool(state.progressive_cache.is_some()),
    );
    JsonValue::Object(out)
}

pub(crate) struct WorkspaceIndex {
    pub(crate) files: Vec<WorkspaceFile>,
    pub(crate) file_by_uri: HashMap<String, usize>,
    pub(crate) defs: Vec<WorkspaceDef>,
    pub(crate) refs: Vec<WorkspaceRef>,
    pub(crate) calls: Vec<WorkspaceCall>,
    pub(crate) module_alias_exports: HashMap<String, HashMap<String, HashSet<String>>>,
    pub(crate) redirects: HashMap<usize, usize>,
    pub(crate) module_ref_targets: HashMap<String, Vec<ImportPathTarget>>,
    pub(crate) import_path_targets: HashMap<String, Vec<ImportPathTarget>>,
    /// Maps each file URI to the set of file URIs it directly imports.
    /// Used for completion locality weighting: symbols from directly-imported modules
    /// rank higher within group 02 than symbols from only transitively-imported modules.
    pub(crate) imported_module_uris: HashMap<String, HashSet<String>>,
    /// Maps each file URI to a map of (reachable_uri -> BFS depth from that file).
    /// Depth 0 = directly imported, depth 1 = imported by a direct import, etc.
    /// Clamped at 7. Derived from `imported_module_uris`; not persisted.
    pub(crate) transitive_import_depth: HashMap<String, HashMap<String, u8>>,
    /// `name = value` arguments whose callee resolved to a definition (RFC 0021).
    pub(crate) named_args: Vec<WorkspaceNamedArg>,
    /// Function parameter (global def id) to what declares it.
    pub(crate) param_owners: HashMap<usize, ParamOwner>,
}

/// What declares a parameter. Methods are not definitions in the index, so they are known by
/// name; `unique` says that no other method in the workspace has that name and a parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParamOwner {
    Function(usize),
    Method { name: String, unique: bool },
}

/// A named argument at a call site. `callee` is the definition of the function it calls, when
/// that resolves (a method call does not).
pub(crate) struct WorkspaceNamedArg {
    pub(crate) uri: String,
    pub(crate) name: String,
    pub(crate) span: Span,
    pub(crate) callee: Option<usize>,
    pub(crate) callee_name: String,
    pub(crate) member: bool,
}

pub(crate) struct WorkspaceFile {
    pub(crate) uri: String,
    pub(crate) text: String,
    pub(crate) index: Index,
    pub(crate) def_map: Vec<usize>,
    pub(crate) qualified_refs: Vec<QualifiedRef>,
}

#[derive(Clone)]
pub(crate) struct WorkspaceDef {
    pub(crate) id: usize,
    pub(crate) uri: String,
    pub(crate) def: SymbolDef,
}

pub(crate) struct WorkspaceRef {
    pub(crate) uri: String,
    pub(crate) span: Span,
    pub(crate) target: usize,
}

#[derive(Clone)]
pub(crate) struct WorkspaceCall {
    pub(crate) uri: String,
    pub(crate) span: Span,
    pub(crate) from: usize,
    pub(crate) to: usize,
}

pub(crate) struct QualifiedRef {
    pub(crate) span: Span,
    pub(crate) target: usize,
}

#[derive(Clone)]
pub(crate) struct ImportPathTarget {
    pub(crate) span: Span,
    pub(crate) uri: String,
}

impl WorkspaceIndex {
    pub(crate) fn definition_at(
        &self,
        uri: &str,
        line: usize,
        character: usize,
    ) -> Option<WorkspaceDef> {
        let file_idx = *self.file_by_uri.get(uri)?;
        let file = &self.files[file_idx];
        let offsets = line_offsets(&file.text);
        let offset = line_col_to_offset(&file.text, &offsets, line, character);
        if let Some(target) = best_ref_target(&file.qualified_refs, offset) {
            let def = self.def_for_target(target)?;
            return Some(def);
        }
        let local_def_id = file.index.definition_at(offset)?;
        let mut def_id = *file.def_map.get(local_def_id)?;
        while let Some(next) = self.redirects.get(&def_id) {
            if *next == def_id {
                break;
            }
            def_id = *next;
        }
        let def = self.def_for_target(def_id)?;
        Some(def)
    }

    pub(crate) fn import_path_target_at(
        &self,
        uri: &str,
        line: usize,
        character: usize,
    ) -> Option<&str> {
        let file_idx = *self.file_by_uri.get(uri)?;
        let file = &self.files[file_idx];
        let offsets = line_offsets(&file.text);
        let offset = line_col_to_offset(&file.text, &offsets, line, character);
        self.import_path_targets
            .get(uri)?
            .iter()
            .find(|target| span_contains(target.span, offset))
            .map(|target| target.uri.as_str())
    }

    pub(crate) fn module_ref_target_at(
        &self,
        uri: &str,
        line: usize,
        character: usize,
    ) -> Option<&str> {
        let file_idx = *self.file_by_uri.get(uri)?;
        let file = &self.files[file_idx];
        let offsets = line_offsets(&file.text);
        let offset = line_col_to_offset(&file.text, &offsets, line, character);
        self.module_ref_targets
            .get(uri)?
            .iter()
            .find(|target| span_contains(target.span, offset))
            .map(|target| target.uri.as_str())
    }

    pub(crate) fn rename_edits(
        &self,
        def_id: usize,
        new_name: &str,
    ) -> HashMap<String, Vec<JsonValue>> {
        let related_targets = self.related_targets_for_def(def_id);
        let mut spans_by_uri: HashMap<String, Vec<Span>> = HashMap::new();
        for related_target in &related_targets {
            let Some(def) = self.def_for_target(*related_target) else {
                continue;
            };
            spans_by_uri
                .entry(def.uri.clone())
                .or_default()
                .push(def.def.span);
        }
        for reference in &self.refs {
            if related_targets.contains(&reference.target) {
                spans_by_uri
                    .entry(reference.uri.clone())
                    .or_default()
                    .push(reference.span);
            }
        }
        // A parameter is also written as `name = value` at call sites.
        if let (Some(def), Some(owner)) =
            (self.def_for_target(def_id), self.param_owners.get(&def_id))
        {
            if def.def.kind == SymbolKind::Param {
                let callees = match owner {
                    ParamOwner::Function(function) => self.related_targets_for_def(*function),
                    ParamOwner::Method { .. } => HashSet::new(),
                };
                for site in &self.named_args {
                    if site.name != def.def.name {
                        continue;
                    }
                    let calls_owner = match owner {
                        ParamOwner::Function(_) => {
                            site.callee.is_some_and(|callee| callees.contains(&callee))
                        }
                        // A method call is not resolved to a definition, so go by its name,
                        // when that is unambiguous.
                        ParamOwner::Method { name, unique } => {
                            *unique
                                && site.member
                                && site.callee.is_none()
                                && site.callee_name == *name
                        }
                    };
                    if calls_owner {
                        spans_by_uri
                            .entry(site.uri.clone())
                            .or_default()
                            .push(site.span);
                    }
                }
            }
        }
        let mut edits_by_uri = HashMap::new();
        for (uri, spans) in spans_by_uri {
            let Some(text) = self.file_text(&uri) else {
                continue;
            };
            let offsets = line_offsets(text);
            let mut edits = Vec::new();
            let mut seen = HashSet::new();
            for span in spans {
                if !seen.insert((span.start, span.end)) {
                    continue;
                }
                let (start_line, start_col) = offset_to_line_col(&offsets, span.start);
                let (end_line, end_col) = offset_to_line_col(&offsets, span.end);
                let range = range_json(start_line, start_col, end_line, end_col);
                let mut edit = BTreeMap::new();
                edit.insert("range".to_string(), range);
                edit.insert(
                    "newText".to_string(),
                    JsonValue::String(new_name.to_string()),
                );
                edits.push(JsonValue::Object(edit));
            }
            if !edits.is_empty() {
                edits_by_uri.insert(uri, edits);
            }
        }
        edits_by_uri
    }

    pub(crate) fn reference_locations(
        &self,
        def_id: usize,
        include_declaration: bool,
    ) -> Vec<JsonValue> {
        let related_targets = self.related_targets_for_def(def_id);
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        if include_declaration {
            if let Some(def) = self.def_for_target(def_id) {
                if let Some(text) = self.file_text(&def.uri) {
                    let key = (def.uri.clone(), def.def.span.start, def.def.span.end);
                    if seen.insert(key) {
                        out.push(location_json(&def.uri, text, def.def.span));
                    }
                }
            }
        }
        for reference in &self.refs {
            if !related_targets.contains(&reference.target) {
                continue;
            }
            let key = (
                reference.uri.clone(),
                reference.span.start,
                reference.span.end,
            );
            if !seen.insert(key) {
                continue;
            }
            let Some(text) = self.file_text(&reference.uri) else {
                continue;
            };
            out.push(location_json(&reference.uri, text, reference.span));
        }
        for call in &self.calls {
            if !related_targets.contains(&call.to) {
                continue;
            }
            let key = (call.uri.clone(), call.span.start, call.span.end);
            if !seen.insert(key) {
                continue;
            }
            let Some(text) = self.file_text(&call.uri) else {
                continue;
            };
            out.push(location_json(&call.uri, text, call.span));
        }
        out
    }

    pub(crate) fn span_range_json(&self, uri: &str, span: Span) -> Option<JsonValue> {
        let text = self.file_text(uri)?;
        Some(span_range_json(text, span))
    }

    pub(crate) fn incoming_calls(&self, target: usize) -> Vec<(usize, Vec<WorkspaceCall>)> {
        let related_targets = self.related_targets_for_def(target);
        let mut grouped: HashMap<usize, Vec<WorkspaceCall>> = HashMap::new();
        for call in &self.calls {
            if !related_targets.contains(&call.to) {
                continue;
            }
            grouped.entry(call.from).or_default().push(call.clone());
        }
        let mut out: Vec<(usize, Vec<WorkspaceCall>)> = grouped.into_iter().collect();
        out.sort_by_key(|(id, _)| *id);
        out
    }

    pub(crate) fn outgoing_calls(&self, source: usize) -> Vec<(usize, Vec<WorkspaceCall>)> {
        let mut grouped: HashMap<usize, Vec<WorkspaceCall>> = HashMap::new();
        for call in &self.calls {
            if call.from != source {
                continue;
            }
            grouped.entry(call.to).or_default().push(call.clone());
        }
        let mut out: Vec<(usize, Vec<WorkspaceCall>)> = grouped.into_iter().collect();
        out.sort_by_key(|(id, _)| *id);
        out
    }

    pub(crate) fn alias_modules_for_symbol(&self, uri: &str, symbol: &str) -> Vec<String> {
        let mut out = Vec::new();
        let Some(aliases) = self.module_alias_exports.get(uri) else {
            return out;
        };
        for (alias, exports) in aliases {
            if exports.contains(symbol) {
                out.push(alias.clone());
            }
        }
        out.sort();
        out.dedup();
        out
    }

    pub(crate) fn alias_exports_for_module(&self, uri: &str, alias: &str) -> Vec<String> {
        let mut out = Vec::new();
        let Some(aliases) = self.module_alias_exports.get(uri) else {
            return out;
        };
        let Some(exports) = aliases.get(alias) else {
            return out;
        };
        out.extend(exports.iter().cloned());
        out.sort();
        out.dedup();
        out
    }

    pub(crate) fn def_for_target(&self, target: usize) -> Option<WorkspaceDef> {
        self.defs.get(target).cloned()
    }

    pub(crate) fn file_text(&self, uri: &str) -> Option<&str> {
        let idx = *self.file_by_uri.get(uri)?;
        Some(self.files[idx].text.as_str())
    }

    fn resolve_redirect_target(&self, mut target: usize) -> usize {
        while let Some(next) = self.redirects.get(&target) {
            if *next == target {
                break;
            }
            target = *next;
        }
        target
    }

    fn related_targets_for_def(&self, def_id: usize) -> HashSet<usize> {
        let mut related = HashSet::new();
        related.insert(def_id);
        let Some(def) = self.def_for_target(def_id) else {
            return related;
        };

        for (from, to) in &self.redirects {
            if self.resolve_redirect_target(*to) == def_id {
                related.insert(*from);
            }
        }

        if matches!(
            def.def.kind,
            SymbolKind::Function
                | SymbolKind::Type
                | SymbolKind::Enum
                | SymbolKind::Config
                | SymbolKind::Service
                | SymbolKind::App
                | SymbolKind::Migration
                | SymbolKind::Test
        ) {
            let import_detail = format!("import {}", def.def.name);
            for cand in &self.defs {
                if cand.def.kind == SymbolKind::Variable && cand.def.detail == import_detail {
                    related.insert(cand.id);
                }
            }
        }
        related
    }
}

fn best_ref_target(refs: &[QualifiedRef], offset: usize) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for reference in refs {
        if span_contains(reference.span, offset) {
            let size = reference.span.end.saturating_sub(reference.span.start);
            if best.map_or(true, |(_, best_size)| size <= best_size) {
                best = Some((reference.target, size));
            }
        }
    }
    best.map(|(target, _)| target)
}

pub(crate) fn build_index_with_program(text: &str, program: &Program) -> Index {
    let mut builder = IndexBuilder::new(text);
    builder.collect(program);
    builder.finish()
}

pub(crate) fn workspace_index_key(state: &LspState, focus_uri: &str) -> Option<String> {
    let focus_path = if !focus_uri.is_empty() {
        uri_to_path(focus_uri)
    } else {
        None
    };
    let root_path = state
        .root_uri
        .as_deref()
        .and_then(uri_to_path)
        .or_else(|| focus_path.clone())?;
    let (_workspace_root, entry_path) =
        resolve_workspace_context(&root_path, focus_path.as_deref())?;
    let entry_key = entry_path.canonicalize().unwrap_or(entry_path);
    Some(entry_key.to_string_lossy().to_string())
}

pub(crate) fn build_workspace_snapshot_cached<'a>(
    state: &'a mut LspState,
    focus_uri: &str,
) -> Option<&'a mut WorkspaceSnapshot> {
    let workspace_key = workspace_index_key(state, focus_uri)?;
    let cache_hit = state.workspace_cache.as_ref().is_some_and(|cache| {
        cache.docs_revision == state.docs_revision && cache.workspace_key == workspace_key
    });
    if !cache_hit {
        let snapshot = build_workspace_snapshot(state, focus_uri)?;
        state.workspace_cache = Some(WorkspaceCache {
            docs_revision: state.docs_revision,
            workspace_key,
            snapshot,
        });
        state.workspace_builds = state.workspace_builds.saturating_add(1);
    }
    state
        .workspace_cache
        .as_mut()
        .map(|cache| &mut cache.snapshot)
}

/// Return a cached focus-file-only snapshot, building it if necessary.
///
/// Unlike `build_workspace_snapshot_cached` (which loads the entire workspace
/// from the manifest entry), this only loads the focus file and its transitive
/// imports.  This makes the very first LSP response fast for large workspaces
/// where the full snapshot has not yet been built.
///
/// The progressive cache is keyed by (docs_revision, focus_uri) so it is
/// automatically invalidated on any document change.
pub(crate) fn build_progressive_snapshot_cached<'a>(
    state: &'a mut LspState,
    focus_uri: &str,
) -> Option<&'a WorkspaceSnapshot> {
    let cache_hit = state.progressive_cache.as_ref().is_some_and(|cache| {
        cache.docs_revision == state.docs_revision && cache.workspace_key == focus_uri
    });
    if !cache_hit {
        let snapshot = build_focus_workspace_snapshot(state, focus_uri)?;
        state.progressive_cache = Some(WorkspaceCache {
            docs_revision: state.docs_revision,
            workspace_key: focus_uri.to_string(),
            snapshot,
        });
        state.progressive_builds = state.progressive_builds.saturating_add(1);
    }
    state.progressive_cache.as_ref().map(|c| &c.snapshot)
}

pub(crate) fn build_workspace_index_cached<'a>(
    state: &'a mut LspState,
    focus_uri: &str,
) -> Option<&'a WorkspaceIndex> {
    let snapshot = build_workspace_snapshot_cached(state, focus_uri)?;
    if snapshot.index.is_none() {
        let fingerprint = workspace_fingerprint(snapshot);
        let workspace_root = snapshot.workspace_root.clone();
        if let Some(cached_index) = load_persisted_workspace_index(&workspace_root, &fingerprint) {
            snapshot.index = Some(cached_index);
        } else {
            snapshot.index = build_workspace_from_registry(&snapshot.registry, &snapshot.overrides);
            if let Some(index) = &snapshot.index {
                persist_workspace_index(&workspace_root, &fingerprint, index);
            }
        }
    }
    snapshot.index.as_ref()
}

pub(crate) fn build_workspace_snapshot(
    state: &LspState,
    focus_uri: &str,
) -> Option<WorkspaceSnapshot> {
    let focus_path = if !focus_uri.is_empty() {
        uri_to_path(focus_uri)
    } else {
        None
    };
    let root_path = state
        .root_uri
        .as_deref()
        .and_then(uri_to_path)
        .or_else(|| focus_path.clone())?;
    let (workspace_root, entry_path) =
        resolve_workspace_context(&root_path, focus_path.as_deref())?;
    let overrides = doc_overrides(state);
    build_workspace_snapshot_from_entry(entry_path, workspace_root, overrides)
}

pub(crate) fn build_focus_workspace_snapshot(
    state: &LspState,
    focus_uri: &str,
) -> Option<WorkspaceSnapshot> {
    let focus_path = uri_to_path(focus_uri)?;
    let root_path = state
        .root_uri
        .as_deref()
        .and_then(uri_to_path)
        .or_else(|| Some(focus_path.clone()))?;
    let (workspace_root, _entry_path) = resolve_workspace_context(&root_path, Some(&focus_path))?;
    let overrides = doc_overrides(state);
    build_workspace_snapshot_from_entry(focus_path, workspace_root, overrides)
}

fn build_workspace_snapshot_from_entry(
    entry_path: PathBuf,
    workspace_root: PathBuf,
    overrides: HashMap<PathBuf, String>,
) -> Option<WorkspaceSnapshot> {
    // Use the shared manifest parser for dep resolution (supports transitive deps).
    let direct_deps = parse_manifest(&workspace_root)
        .map(|m| m.deps)
        .unwrap_or_default();
    let (dep_roots, _cycle_errors) = build_transitive_deps(&direct_deps);

    // Record fuse.toml mtimes for manifest-change detection.
    let mut manifest_mtimes: HashMap<PathBuf, u64> = HashMap::new();
    {
        let root_manifest = workspace_root.join("fuse.toml");
        if root_manifest.exists() {
            manifest_mtimes.insert(root_manifest.clone(), manifest_mtime(&root_manifest));
        }
        for dep_root in dep_roots.values() {
            let dep_manifest = dep_root.join("fuse.toml");
            if dep_manifest.exists() {
                manifest_mtimes
                    .entry(dep_manifest.clone())
                    .or_insert_with(|| manifest_mtime(&dep_manifest));
            }
        }
    }

    let entry_key = entry_path
        .canonicalize()
        .unwrap_or_else(|_| entry_path.clone());
    let root_text = overrides
        .get(&entry_key)
        .cloned()
        .or_else(|| std::fs::read_to_string(&entry_path).ok())?;
    let (registry, loader_diags) = load_program_with_modules_and_deps_and_overrides(
        &entry_path,
        &root_text,
        &dep_roots,
        &overrides,
    );
    let mut module_ids_by_path = HashMap::new();
    for (id, unit) in &registry.modules {
        let key = unit
            .path
            .canonicalize()
            .unwrap_or_else(|_| unit.path.clone());
        module_ids_by_path.insert(key, *id);
    }
    Some(WorkspaceSnapshot {
        registry,
        overrides,
        workspace_root,
        dep_roots,
        loader_diags,
        module_ids_by_path,
        index: None,
        manifest_mtimes,
    })
}

fn doc_overrides(state: &LspState) -> HashMap<PathBuf, String> {
    let mut overrides = HashMap::new();
    for (uri, text) in &state.docs {
        if let Some(path) = uri_to_path(uri) {
            let key = path.canonicalize().unwrap_or(path);
            overrides.insert(key, text.clone());
        }
    }
    overrides
}

fn resolve_workspace_context(root_path: &Path, focus: Option<&Path>) -> Option<(PathBuf, PathBuf)> {
    if let Some(path) = focus {
        if path.is_file() || path.is_dir() {
            if let Some(manifest_root) = nearest_manifest_root(path) {
                if let Some(entry_path) = resolve_entry_path(&manifest_root, focus) {
                    return Some((manifest_root, entry_path));
                }
            }
        }
    }
    let entry_path = resolve_entry_path(root_path, focus)?;
    let workspace_root = workspace_root_dir(root_path, &entry_path);
    Some((workspace_root, entry_path))
}

fn nearest_manifest_root(path: &Path) -> Option<PathBuf> {
    let start = if path.is_file() { path.parent()? } else { path };
    for ancestor in start.ancestors() {
        if ancestor.join("fuse.toml").exists() {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

fn workspace_root_dir(root_path: &Path, entry_path: &Path) -> PathBuf {
    if root_path.is_dir() {
        return root_path.to_path_buf();
    }
    if let Some(parent) = entry_path.parent() {
        return parent.to_path_buf();
    }
    root_path.to_path_buf()
}

fn resolve_entry_path(root_path: &Path, focus: Option<&Path>) -> Option<PathBuf> {
    if root_path.is_dir() {
        if let Some(entry) = read_manifest_entry(root_path) {
            return Some(entry);
        }
        if let Some(path) = focus {
            if path.is_file() {
                return Some(path.to_path_buf());
            }
        }
        let candidate = root_path.join("src").join("main.fuse");
        if candidate.exists() {
            return Some(candidate);
        }
        if let Some(first) = find_first_fuse_file(root_path) {
            return Some(first);
        }
    }
    if let Some(path) = focus {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    if root_path.is_file() {
        return Some(root_path.to_path_buf());
    }
    None
}

fn read_manifest_entry(root: &Path) -> Option<PathBuf> {
    parse_manifest(root).and_then(|m| m.entry)
}

/// Compare stored manifest mtimes to current on-disk mtimes.
/// Returns `true` if any manifest has changed (full workspace rebuild needed).
fn any_manifest_changed(snapshot: &WorkspaceSnapshot) -> bool {
    for (path, &stored_mtime) in &snapshot.manifest_mtimes {
        if manifest_mtime(path) != stored_mtime {
            return true;
        }
    }
    false
}

/// Read the last-modified time of a file as nanoseconds since UNIX epoch.
/// Returns 0 on error (missing file treated as mtime 0 → always triggers rebuild).
/// Nanosecond resolution avoids false cache-hits when a file is rewritten within
/// the same wall-clock second.
fn manifest_mtime(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

fn find_first_fuse_file(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    let ignore_dirs = [
        ".git",
        ".fuse",
        "target",
        "tmp",
        "dist",
        "build",
        ".cargo-target",
        ".cargo-tmp",
        "node_modules",
    ];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if ignore_dirs.contains(&name) {
                        continue;
                    }
                }
                stack.push(path);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("fuse") {
                return Some(path);
            }
        }
    }
    None
}

// ─── Index persistence ────────────────────────────────────────────────────────

/// Coarse fingerprint of all source files in the snapshot.
/// Each entry is "<canonical_path>:<mtime_nanos>" sorted lexicographically.
fn workspace_fingerprint(snapshot: &WorkspaceSnapshot) -> String {
    // Imported assets are inputs too: hover shows their URL and digest (RFC 0024).
    let asset_paths = snapshot
        .registry
        .modules
        .values()
        .flat_map(|unit| unit.import_assets.values().map(|asset| &asset.path));
    let mut parts: Vec<String> = snapshot
        .module_ids_by_path
        .keys()
        .chain(asset_paths)
        .map(|path| {
            let mtime = std::fs::metadata(path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            format!("{}:{}", path.to_string_lossy(), mtime)
        })
        .collect();
    parts.push("schema:4".to_string());
    parts.sort();
    parts.dedup();
    parts.join(";")
}

/// FNV-1a 64-bit hash of a string, used to derive the cache file name.
fn fingerprint_hash(fp: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in fp.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn lsp_cache_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".fuse-cache")
}

/// Try to load a previously persisted `WorkspaceIndex` whose fingerprint hash
/// matches the current workspace state.  Returns `None` if no valid cache
/// exists or the cache cannot be decoded.
fn load_persisted_workspace_index(
    workspace_root: &Path,
    fingerprint: &str,
) -> Option<WorkspaceIndex> {
    let hash = fingerprint_hash(fingerprint);
    let path = lsp_cache_dir(workspace_root).join(format!("lsp-index-{hash:016x}.json"));
    let text = std::fs::read_to_string(&path).ok()?;
    deserialize_workspace_index(&text)
}

/// Persist the workspace index to `.fuse-cache/lsp-index-<hash>.json`.
/// Silently ignores I/O errors (persistence is best-effort).
fn persist_workspace_index(workspace_root: &Path, fingerprint: &str, index: &WorkspaceIndex) {
    let hash = fingerprint_hash(fingerprint);
    let cache_dir = lsp_cache_dir(workspace_root);
    if std::fs::create_dir_all(&cache_dir).is_err() {
        return;
    }
    let path = cache_dir.join(format!("lsp-index-{hash:016x}.json"));
    if let Some(json) = serialize_workspace_index(index) {
        let _ = std::fs::write(path, json);
    }
}

// ─── WorkspaceIndex serialization ────────────────────────────────────────────

fn serialize_symbol_def(def: &SymbolDef) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("n".to_string(), JsonValue::String(def.name.clone()));
    m.insert("s".to_string(), JsonValue::Number(def.span.start as f64));
    m.insert("e".to_string(), JsonValue::Number(def.span.end as f64));
    m.insert("k".to_string(), JsonValue::Number(def.kind.to_u8() as f64));
    m.insert("d".to_string(), JsonValue::String(def.detail.clone()));
    m.insert(
        "c".to_string(),
        def.container
            .as_deref()
            .map_or(JsonValue::Null, |c| JsonValue::String(c.to_string())),
    );
    m.insert(
        "doc".to_string(),
        def.doc
            .as_deref()
            .map_or(JsonValue::Null, |d| JsonValue::String(d.to_string())),
    );
    if def.deprecated {
        m.insert("dep".to_string(), JsonValue::Bool(true));
    }
    JsonValue::Object(m)
}

fn deserialize_symbol_def(v: &JsonValue) -> Option<SymbolDef> {
    let JsonValue::Object(m) = v else {
        return None;
    };
    let name = match m.get("n") {
        Some(JsonValue::String(s)) => s.clone(),
        _ => return None,
    };
    let span_start = match m.get("s") {
        Some(JsonValue::Number(n)) => *n as usize,
        _ => return None,
    };
    let span_end = match m.get("e") {
        Some(JsonValue::Number(n)) => *n as usize,
        _ => return None,
    };
    let kind_u8 = match m.get("k") {
        Some(JsonValue::Number(n)) => *n as u8,
        _ => return None,
    };
    let kind = SymbolKind::from_u8(kind_u8)?;
    let detail = match m.get("d") {
        Some(JsonValue::String(s)) => s.clone(),
        _ => String::new(),
    };
    let container = match m.get("c") {
        Some(JsonValue::String(s)) => Some(s.clone()),
        _ => None,
    };
    let doc = match m.get("doc") {
        Some(JsonValue::String(s)) => Some(s.clone()),
        _ => None,
    };
    let deprecated = matches!(m.get("dep"), Some(JsonValue::Bool(true)));
    Some(SymbolDef {
        name,
        span: fusec::span::Span::new(span_start, span_end),
        kind,
        detail,
        container,
        doc,
        deprecated,
    })
}

fn serialize_workspace_index(index: &WorkspaceIndex) -> Option<String> {
    let files_json: Vec<JsonValue> = index
        .files
        .iter()
        .map(|file| {
            let defs_json: Vec<JsonValue> =
                file.index.defs.iter().map(serialize_symbol_def).collect();
            let refs_json: Vec<JsonValue> = file
                .index
                .refs
                .iter()
                .map(|r| {
                    let mut m = BTreeMap::new();
                    m.insert("s".to_string(), JsonValue::Number(r.span.start as f64));
                    m.insert("e".to_string(), JsonValue::Number(r.span.end as f64));
                    m.insert("t".to_string(), JsonValue::Number(r.target as f64));
                    JsonValue::Object(m)
                })
                .collect();
            let calls_json: Vec<JsonValue> = file
                .index
                .calls
                .iter()
                .map(|c| {
                    let mut m = BTreeMap::new();
                    m.insert("s".to_string(), JsonValue::Number(c.span.start as f64));
                    m.insert("e".to_string(), JsonValue::Number(c.span.end as f64));
                    m.insert("from".to_string(), JsonValue::Number(c.caller as f64));
                    m.insert("to".to_string(), JsonValue::Number(c.callee as f64));
                    JsonValue::Object(m)
                })
                .collect();
            let qcalls_json: Vec<JsonValue> = file
                .index
                .qualified_calls
                .iter()
                .map(|q| {
                    let mut m = BTreeMap::new();
                    m.insert("s".to_string(), JsonValue::Number(q.span.start as f64));
                    m.insert("e".to_string(), JsonValue::Number(q.span.end as f64));
                    m.insert("from".to_string(), JsonValue::Number(q.caller as f64));
                    m.insert("mod".to_string(), JsonValue::String(q.module.clone()));
                    m.insert("item".to_string(), JsonValue::String(q.item.clone()));
                    JsonValue::Object(m)
                })
                .collect();
            let def_map_json: Vec<JsonValue> = file
                .def_map
                .iter()
                .map(|&id| JsonValue::Number(id as f64))
                .collect();
            let qrefs_json: Vec<JsonValue> = file
                .qualified_refs
                .iter()
                .map(|q| {
                    let mut m = BTreeMap::new();
                    m.insert("s".to_string(), JsonValue::Number(q.span.start as f64));
                    m.insert("e".to_string(), JsonValue::Number(q.span.end as f64));
                    m.insert("t".to_string(), JsonValue::Number(q.target as f64));
                    JsonValue::Object(m)
                })
                .collect();
            let mut fm = BTreeMap::new();
            fm.insert("uri".to_string(), JsonValue::String(file.uri.clone()));
            fm.insert("text".to_string(), JsonValue::String(file.text.clone()));
            fm.insert("defs".to_string(), JsonValue::Array(defs_json));
            fm.insert("refs".to_string(), JsonValue::Array(refs_json));
            fm.insert("calls".to_string(), JsonValue::Array(calls_json));
            fm.insert("qcalls".to_string(), JsonValue::Array(qcalls_json));
            fm.insert("def_map".to_string(), JsonValue::Array(def_map_json));
            fm.insert("qrefs".to_string(), JsonValue::Array(qrefs_json));
            JsonValue::Object(fm)
        })
        .collect();

    let global_defs_json: Vec<JsonValue> = index
        .defs
        .iter()
        .map(|wd| {
            let mut m = BTreeMap::new();
            m.insert("id".to_string(), JsonValue::Number(wd.id as f64));
            m.insert("uri".to_string(), JsonValue::String(wd.uri.clone()));
            let def_json = match serialize_symbol_def(&wd.def) {
                JsonValue::Object(obj) => obj,
                _ => return JsonValue::Null,
            };
            for (k, v) in def_json {
                m.insert(k, v);
            }
            JsonValue::Object(m)
        })
        .collect();

    let global_refs_json: Vec<JsonValue> = index
        .refs
        .iter()
        .map(|r| {
            let mut m = BTreeMap::new();
            m.insert("uri".to_string(), JsonValue::String(r.uri.clone()));
            m.insert("s".to_string(), JsonValue::Number(r.span.start as f64));
            m.insert("e".to_string(), JsonValue::Number(r.span.end as f64));
            m.insert("t".to_string(), JsonValue::Number(r.target as f64));
            JsonValue::Object(m)
        })
        .collect();

    let global_calls_json: Vec<JsonValue> = index
        .calls
        .iter()
        .map(|c| {
            let mut m = BTreeMap::new();
            m.insert("uri".to_string(), JsonValue::String(c.uri.clone()));
            m.insert("s".to_string(), JsonValue::Number(c.span.start as f64));
            m.insert("e".to_string(), JsonValue::Number(c.span.end as f64));
            m.insert("from".to_string(), JsonValue::Number(c.from as f64));
            m.insert("to".to_string(), JsonValue::Number(c.to as f64));
            JsonValue::Object(m)
        })
        .collect();

    // module_alias_exports: HashMap<String, HashMap<String, HashSet<String>>>
    let mut aliases_obj = BTreeMap::new();
    for (file_uri, alias_map) in &index.module_alias_exports {
        let mut inner = BTreeMap::new();
        for (alias, exports) in alias_map {
            let mut sorted: Vec<String> = exports.iter().cloned().collect();
            sorted.sort();
            inner.insert(
                alias.clone(),
                JsonValue::Array(sorted.into_iter().map(JsonValue::String).collect()),
            );
        }
        aliases_obj.insert(file_uri.clone(), JsonValue::Object(inner));
    }

    let mut module_refs_obj = BTreeMap::new();
    for (file_uri, targets) in &index.module_ref_targets {
        let items: Vec<JsonValue> = targets
            .iter()
            .map(|target| {
                let mut m = BTreeMap::new();
                m.insert("s".to_string(), JsonValue::Number(target.span.start as f64));
                m.insert("e".to_string(), JsonValue::Number(target.span.end as f64));
                m.insert("uri".to_string(), JsonValue::String(target.uri.clone()));
                JsonValue::Object(m)
            })
            .collect();
        module_refs_obj.insert(file_uri.clone(), JsonValue::Array(items));
    }

    let mut import_targets_obj = BTreeMap::new();
    for (file_uri, targets) in &index.import_path_targets {
        let items: Vec<JsonValue> = targets
            .iter()
            .map(|target| {
                let mut m = BTreeMap::new();
                m.insert("s".to_string(), JsonValue::Number(target.span.start as f64));
                m.insert("e".to_string(), JsonValue::Number(target.span.end as f64));
                m.insert("uri".to_string(), JsonValue::String(target.uri.clone()));
                JsonValue::Object(m)
            })
            .collect();
        import_targets_obj.insert(file_uri.clone(), JsonValue::Array(items));
    }

    // imported_module_uris: HashMap<String, HashSet<String>>
    let mut imported_obj = BTreeMap::new();
    for (file_uri, module_uris) in &index.imported_module_uris {
        let mut sorted: Vec<String> = module_uris.iter().cloned().collect();
        sorted.sort();
        imported_obj.insert(
            file_uri.clone(),
            JsonValue::Array(sorted.into_iter().map(JsonValue::String).collect()),
        );
    }

    // redirects: HashMap<usize, usize> — stored as {"<from>": <to>}
    let mut redirects_obj = BTreeMap::new();
    for (from, to) in &index.redirects {
        redirects_obj.insert(format!("{from}"), JsonValue::Number(*to as f64));
    }

    let mut root = BTreeMap::new();
    root.insert("v".to_string(), JsonValue::Number(3.0));
    root.insert(
        "named_args".to_string(),
        JsonValue::Array(
            index
                .named_args
                .iter()
                .map(|site| {
                    let mut m = BTreeMap::new();
                    m.insert("uri".to_string(), JsonValue::String(site.uri.clone()));
                    m.insert("name".to_string(), JsonValue::String(site.name.clone()));
                    m.insert("s".to_string(), JsonValue::Number(site.span.start as f64));
                    m.insert("e".to_string(), JsonValue::Number(site.span.end as f64));
                    if let Some(callee) = site.callee {
                        m.insert("callee".to_string(), JsonValue::Number(callee as f64));
                    }
                    m.insert(
                        "callee_name".to_string(),
                        JsonValue::String(site.callee_name.clone()),
                    );
                    m.insert("member".to_string(), JsonValue::Bool(site.member));
                    JsonValue::Object(m)
                })
                .collect(),
        ),
    );
    let mut owners_obj = BTreeMap::new();
    for (param, owner) in &index.param_owners {
        let value = match owner {
            ParamOwner::Function(function) => JsonValue::Number(*function as f64),
            ParamOwner::Method { name, unique } => {
                let mut m = BTreeMap::new();
                m.insert("method".to_string(), JsonValue::String(name.clone()));
                m.insert("unique".to_string(), JsonValue::Bool(*unique));
                JsonValue::Object(m)
            }
        };
        owners_obj.insert(format!("{param}"), value);
    }
    root.insert("param_owners".to_string(), JsonValue::Object(owners_obj));
    root.insert("files".to_string(), JsonValue::Array(files_json));
    root.insert("defs".to_string(), JsonValue::Array(global_defs_json));
    root.insert("refs".to_string(), JsonValue::Array(global_refs_json));
    root.insert("calls".to_string(), JsonValue::Array(global_calls_json));
    root.insert("aliases".to_string(), JsonValue::Object(aliases_obj));
    root.insert(
        "module_refs".to_string(),
        JsonValue::Object(module_refs_obj),
    );
    root.insert(
        "import_paths".to_string(),
        JsonValue::Object(import_targets_obj),
    );
    root.insert("imported".to_string(), JsonValue::Object(imported_obj));
    root.insert("redirects".to_string(), JsonValue::Object(redirects_obj));

    Some(fuse_rt::json::encode(&JsonValue::Object(root)))
}

fn deserialize_workspace_index(json: &str) -> Option<WorkspaceIndex> {
    let root = fuse_rt::json::decode(json).ok()?;
    let JsonValue::Object(root) = root else {
        return None;
    };
    match root.get("v") {
        Some(JsonValue::Number(v)) if *v as u32 == 3 => {}
        _ => return None,
    }

    let JsonValue::Array(files_arr) = root.get("files")? else {
        return None;
    };
    let mut files = Vec::new();
    let mut file_by_uri = HashMap::new();

    for fv in files_arr {
        let JsonValue::Object(fm) = fv else {
            return None;
        };
        let uri = match fm.get("uri") {
            Some(JsonValue::String(s)) => s.clone(),
            _ => return None,
        };
        let text = match fm.get("text") {
            Some(JsonValue::String(s)) => s.clone(),
            _ => return None,
        };

        let defs: Vec<SymbolDef> = match fm.get("defs") {
            Some(JsonValue::Array(arr)) => arr.iter().filter_map(deserialize_symbol_def).collect(),
            _ => return None,
        };
        let refs: Vec<SymbolRef> = match fm.get("refs") {
            Some(JsonValue::Array(arr)) => arr
                .iter()
                .filter_map(|v| {
                    let JsonValue::Object(m) = v else {
                        return None;
                    };
                    let s = match m.get("s") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    let e = match m.get("e") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    let t = match m.get("t") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    Some(SymbolRef {
                        span: fusec::span::Span::new(s, e),
                        target: t,
                    })
                })
                .collect(),
            _ => return None,
        };
        let calls: Vec<CallRef> = match fm.get("calls") {
            Some(JsonValue::Array(arr)) => arr
                .iter()
                .filter_map(|v| {
                    let JsonValue::Object(m) = v else {
                        return None;
                    };
                    let s = match m.get("s") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    let e = match m.get("e") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    let from = match m.get("from") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    let to = match m.get("to") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    Some(CallRef {
                        caller: from,
                        callee: to,
                        span: fusec::span::Span::new(s, e),
                    })
                })
                .collect(),
            _ => return None,
        };
        let qcalls: Vec<QualifiedCallRef> = match fm.get("qcalls") {
            Some(JsonValue::Array(arr)) => arr
                .iter()
                .filter_map(|v| {
                    let JsonValue::Object(m) = v else {
                        return None;
                    };
                    let s = match m.get("s") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    let e = match m.get("e") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    let from = match m.get("from") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    let module = match m.get("mod") {
                        Some(JsonValue::String(s)) => s.clone(),
                        _ => return None,
                    };
                    let item = match m.get("item") {
                        Some(JsonValue::String(s)) => s.clone(),
                        _ => return None,
                    };
                    Some(QualifiedCallRef {
                        caller: from,
                        module,
                        item,
                        span: fusec::span::Span::new(s, e),
                    })
                })
                .collect(),
            _ => return None,
        };
        let def_map: Vec<usize> = match fm.get("def_map") {
            Some(JsonValue::Array(arr)) => arr
                .iter()
                .filter_map(|v| match v {
                    JsonValue::Number(n) => Some(*n as usize),
                    _ => None,
                })
                .collect(),
            _ => return None,
        };
        let qualified_refs: Vec<QualifiedRef> = match fm.get("qrefs") {
            Some(JsonValue::Array(arr)) => arr
                .iter()
                .filter_map(|v| {
                    let JsonValue::Object(m) = v else {
                        return None;
                    };
                    let s = match m.get("s") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    let e = match m.get("e") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    let t = match m.get("t") {
                        Some(JsonValue::Number(n)) => *n as usize,
                        _ => return None,
                    };
                    Some(QualifiedRef {
                        span: fusec::span::Span::new(s, e),
                        target: t,
                    })
                })
                .collect(),
            _ => return None,
        };
        let file_idx = files.len();
        file_by_uri.insert(uri.clone(), file_idx);
        files.push(WorkspaceFile {
            uri,
            text,
            index: Index {
                defs,
                refs,
                calls,
                qualified_calls: qcalls,
                ..Index::default()
            },
            def_map,
            qualified_refs,
        });
    }

    let JsonValue::Array(defs_arr) = root.get("defs")? else {
        return None;
    };
    let defs: Vec<WorkspaceDef> = defs_arr
        .iter()
        .filter_map(|v| {
            let JsonValue::Object(m) = v else {
                return None;
            };
            let id = match m.get("id") {
                Some(JsonValue::Number(n)) => *n as usize,
                _ => return None,
            };
            let uri = match m.get("uri") {
                Some(JsonValue::String(s)) => s.clone(),
                _ => return None,
            };
            let def = deserialize_symbol_def(v)?;
            Some(WorkspaceDef { id, uri, def })
        })
        .collect();

    let JsonValue::Array(refs_arr) = root.get("refs")? else {
        return None;
    };
    let refs: Vec<WorkspaceRef> = refs_arr
        .iter()
        .filter_map(|v| {
            let JsonValue::Object(m) = v else {
                return None;
            };
            let uri = match m.get("uri") {
                Some(JsonValue::String(s)) => s.clone(),
                _ => return None,
            };
            let s = match m.get("s") {
                Some(JsonValue::Number(n)) => *n as usize,
                _ => return None,
            };
            let e = match m.get("e") {
                Some(JsonValue::Number(n)) => *n as usize,
                _ => return None,
            };
            let t = match m.get("t") {
                Some(JsonValue::Number(n)) => *n as usize,
                _ => return None,
            };
            Some(WorkspaceRef {
                uri,
                span: fusec::span::Span::new(s, e),
                target: t,
            })
        })
        .collect();

    let JsonValue::Array(calls_arr) = root.get("calls")? else {
        return None;
    };
    let calls: Vec<WorkspaceCall> = calls_arr
        .iter()
        .filter_map(|v| {
            let JsonValue::Object(m) = v else {
                return None;
            };
            let uri = match m.get("uri") {
                Some(JsonValue::String(s)) => s.clone(),
                _ => return None,
            };
            let s = match m.get("s") {
                Some(JsonValue::Number(n)) => *n as usize,
                _ => return None,
            };
            let e = match m.get("e") {
                Some(JsonValue::Number(n)) => *n as usize,
                _ => return None,
            };
            let from = match m.get("from") {
                Some(JsonValue::Number(n)) => *n as usize,
                _ => return None,
            };
            let to = match m.get("to") {
                Some(JsonValue::Number(n)) => *n as usize,
                _ => return None,
            };
            Some(WorkspaceCall {
                uri,
                span: fusec::span::Span::new(s, e),
                from,
                to,
            })
        })
        .collect();

    let module_alias_exports: HashMap<String, HashMap<String, HashSet<String>>> =
        match root.get("aliases") {
            Some(JsonValue::Object(outer)) => outer
                .iter()
                .map(|(file_uri, inner_v)| {
                    let inner_map = match inner_v {
                        JsonValue::Object(inner) => inner
                            .iter()
                            .map(|(alias, exports_v)| {
                                let exports: HashSet<String> = match exports_v {
                                    JsonValue::Array(arr) => arr
                                        .iter()
                                        .filter_map(|v| match v {
                                            JsonValue::String(s) => Some(s.clone()),
                                            _ => None,
                                        })
                                        .collect(),
                                    _ => HashSet::new(),
                                };
                                (alias.clone(), exports)
                            })
                            .collect(),
                        _ => HashMap::new(),
                    };
                    (file_uri.clone(), inner_map)
                })
                .collect(),
            _ => HashMap::new(),
        };

    let redirects: HashMap<usize, usize> = match root.get("redirects") {
        Some(JsonValue::Object(m)) => m
            .iter()
            .filter_map(|(k, v)| {
                let from: usize = k.parse().ok()?;
                let to = match v {
                    JsonValue::Number(n) => *n as usize,
                    _ => return None,
                };
                Some((from, to))
            })
            .collect(),
        _ => HashMap::new(),
    };

    let module_ref_targets: HashMap<String, Vec<ImportPathTarget>> = match root.get("module_refs") {
        Some(JsonValue::Object(outer)) => outer
            .iter()
            .filter_map(|(file_uri, arr_v)| {
                let JsonValue::Array(arr) = arr_v else {
                    return None;
                };
                let targets: Vec<ImportPathTarget> = arr
                    .iter()
                    .filter_map(|value| {
                        let JsonValue::Object(m) = value else {
                            return None;
                        };
                        let start = match m.get("s") {
                            Some(JsonValue::Number(n)) => *n as usize,
                            _ => return None,
                        };
                        let end = match m.get("e") {
                            Some(JsonValue::Number(n)) => *n as usize,
                            _ => return None,
                        };
                        let uri = match m.get("uri") {
                            Some(JsonValue::String(uri)) => uri.clone(),
                            _ => return None,
                        };
                        Some(ImportPathTarget {
                            span: fusec::span::Span::new(start, end),
                            uri,
                        })
                    })
                    .collect();
                Some((file_uri.clone(), targets))
            })
            .collect(),
        _ => HashMap::new(),
    };

    let import_path_targets: HashMap<String, Vec<ImportPathTarget>> = match root.get("import_paths")
    {
        Some(JsonValue::Object(outer)) => outer
            .iter()
            .filter_map(|(file_uri, arr_v)| {
                let JsonValue::Array(arr) = arr_v else {
                    return None;
                };
                let targets: Vec<ImportPathTarget> = arr
                    .iter()
                    .filter_map(|value| {
                        let JsonValue::Object(m) = value else {
                            return None;
                        };
                        let start = match m.get("s") {
                            Some(JsonValue::Number(n)) => *n as usize,
                            _ => return None,
                        };
                        let end = match m.get("e") {
                            Some(JsonValue::Number(n)) => *n as usize,
                            _ => return None,
                        };
                        let uri = match m.get("uri") {
                            Some(JsonValue::String(uri)) => uri.clone(),
                            _ => return None,
                        };
                        Some(ImportPathTarget {
                            span: fusec::span::Span::new(start, end),
                            uri,
                        })
                    })
                    .collect();
                Some((file_uri.clone(), targets))
            })
            .collect(),
        _ => HashMap::new(),
    };

    let imported_module_uris: HashMap<String, HashSet<String>> = match root.get("imported") {
        Some(JsonValue::Object(outer)) => outer
            .iter()
            .filter_map(|(file_uri, arr_v)| {
                let JsonValue::Array(arr) = arr_v else {
                    return None;
                };
                let uris: HashSet<String> = arr
                    .iter()
                    .filter_map(|v| match v {
                        JsonValue::String(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                Some((file_uri.clone(), uris))
            })
            .collect(),
        _ => HashMap::new(),
    };

    let named_args: Vec<WorkspaceNamedArg> = match root.get("named_args") {
        Some(JsonValue::Array(arr)) => arr
            .iter()
            .filter_map(|v| {
                let JsonValue::Object(m) = v else {
                    return None;
                };
                let number = |key: &str| match m.get(key) {
                    Some(JsonValue::Number(n)) => Some(*n as usize),
                    _ => None,
                };
                let text = |key: &str| match m.get(key) {
                    Some(JsonValue::String(s)) => Some(s.clone()),
                    _ => None,
                };
                Some(WorkspaceNamedArg {
                    uri: text("uri")?,
                    name: text("name")?,
                    span: fusec::span::Span::new(number("s")?, number("e")?),
                    callee: number("callee"),
                    callee_name: text("callee_name")?,
                    member: matches!(m.get("member"), Some(JsonValue::Bool(true))),
                })
            })
            .collect(),
        _ => return None,
    };
    let param_owners: HashMap<usize, ParamOwner> = match root.get("param_owners") {
        Some(JsonValue::Object(obj)) => obj
            .iter()
            .filter_map(|(param, owner)| {
                let param = param.parse().ok()?;
                match owner {
                    JsonValue::Number(function) => {
                        Some((param, ParamOwner::Function(*function as usize)))
                    }
                    JsonValue::Object(m) => match (m.get("method"), m.get("unique")) {
                        (Some(JsonValue::String(name)), Some(JsonValue::Bool(unique))) => Some((
                            param,
                            ParamOwner::Method {
                                name: name.clone(),
                                unique: *unique,
                            },
                        )),
                        _ => None,
                    },
                    _ => None,
                }
            })
            .collect(),
        _ => return None,
    };

    Some(WorkspaceIndex {
        files,
        file_by_uri,
        defs,
        refs,
        calls,
        module_alias_exports,
        redirects,
        module_ref_targets,
        import_path_targets,
        transitive_import_depth: compute_transitive_import_depth(&imported_module_uris),
        imported_module_uris,
        named_args,
        param_owners,
    })
}

/// URI scheme of indexed text that has no file on disk (generated `std:` modules).
pub(crate) const VIRTUAL_URI_SCHEME: &str = "fuse-std";

/// URI of a generated `std:` module, from its registry path (`<std:i18n>`).
fn std_module_uri(path: &Path) -> String {
    let name = path.to_string_lossy();
    let name = name.trim_start_matches('<').trim_end_matches('>');
    format!("{VIRTUAL_URI_SCHEME}:///{}", name.replace(':', "/"))
}

/// The URI an import path jumps to: a file, or a generated `std:` module's virtual URI.
fn import_target_uri(registry: &ModuleRegistry, target_path: &Path) -> Option<String> {
    if !target_path.to_string_lossy().starts_with('<') {
        return Some(path_to_uri(target_path));
    }
    registry
        .virtual_sources
        .contains_key(target_path)
        .then(|| std_module_uri(target_path))
}

pub(crate) fn is_virtual_uri(uri: &str) -> bool {
    uri.starts_with("fuse-std:")
}

/// Writes the source of a generated `std:` module to `.fuse-cache/std/<name>.fuse` and returns
/// that file's URI, so go-to-definition has something to open. The file is regenerated whenever
/// its text differs; editing it has no effect on the build.
pub(crate) fn materialize_std_module(
    state: &mut LspState,
    focus_uri: &str,
    virtual_uri: &str,
    text: &str,
) -> Option<String> {
    let root = build_workspace_snapshot_cached(state, focus_uri)?
        .workspace_root
        .clone();
    let name = virtual_uri
        .strip_prefix(VIRTUAL_URI_SCHEME)?
        .trim_start_matches(':');
    let name = name.trim_matches('/').replace('/', "-");
    if name.is_empty() || name.contains("..") {
        return None;
    }
    let dir = lsp_cache_dir(&root).join("std");
    let path = dir.join(format!("{name}.fuse"));
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::write(&path, text).ok()?;
    }
    Some(path_to_uri(&path))
}

/// Resolves each file's named-argument sites and parameter owners to global definition ids.
fn collect_named_arg_data(
    files: &[WorkspaceFile],
    refs: &[WorkspaceRef],
) -> (Vec<WorkspaceNamedArg>, HashMap<usize, ParamOwner>) {
    let mut targets: HashMap<(&str, usize, usize), usize> = HashMap::new();
    for reference in refs {
        targets
            .entry((
                reference.uri.as_str(),
                reference.span.start,
                reference.span.end,
            ))
            .or_insert(reference.target);
    }
    // Methods that take parameters, by name: how many distinct declarations there are.
    let mut methods: HashMap<&str, HashSet<(&str, usize)>> = HashMap::new();
    for file in files {
        for owner in file.index.param_owners.iter().filter(|owner| owner.method) {
            methods
                .entry(owner.fn_name.as_str())
                .or_default()
                .insert((file.uri.as_str(), owner.fn_span.start));
        }
    }
    let mut named_args = Vec::new();
    let mut param_owners = HashMap::new();
    for file in files {
        for site in &file.index.named_args {
            let key = (file.uri.as_str(), site.callee.start, site.callee.end);
            named_args.push(WorkspaceNamedArg {
                uri: file.uri.clone(),
                name: site.name.clone(),
                span: site.span,
                callee: targets.get(&key).copied(),
                callee_name: site.callee_name.clone(),
                member: site.member,
            });
        }
        for owner in &file.index.param_owners {
            let Some(param) = file.def_map.get(owner.param) else {
                continue;
            };
            if owner.method {
                let unique = methods
                    .get(owner.fn_name.as_str())
                    .is_some_and(|decls| decls.len() == 1);
                param_owners.insert(
                    *param,
                    ParamOwner::Method {
                        name: owner.fn_name.clone(),
                        unique,
                    },
                );
                continue;
            }
            let function = file
                .index
                .defs
                .iter()
                .position(|def| def.kind == SymbolKind::Function && def.span == owner.fn_span)
                .and_then(|local| file.def_map.get(local));
            if let Some(function) = function {
                param_owners.insert(*param, ParamOwner::Function(*function));
            }
        }
    }
    (named_args, param_owners)
}

fn build_workspace_from_registry(
    registry: &ModuleRegistry,
    overrides: &HashMap<PathBuf, String>,
) -> Option<WorkspaceIndex> {
    let mut files = Vec::new();
    let mut file_by_uri = HashMap::new();
    let mut module_to_file = HashMap::new();
    let mut modules_sorted: Vec<(usize, &fusec::loader::ModuleUnit)> = registry
        .modules
        .iter()
        .map(|(id, unit)| (*id, unit))
        .collect();
    modules_sorted.sort_by_key(|(id, _)| *id);
    for (id, unit) in modules_sorted {
        let path_str = unit.path.to_string_lossy();
        if path_str.starts_with('<') {
            continue;
        }
        let uri = path_to_uri(&unit.path);
        let key = unit
            .path
            .canonicalize()
            .unwrap_or_else(|_| unit.path.clone());
        let text = overrides
            .get(&key)
            .cloned()
            .or_else(|| std::fs::read_to_string(&unit.path).ok())
            .unwrap_or_default();
        let mut index = build_index_with_program(&text, &unit.program);
        describe_web_asset_imports(&mut index, unit);
        let def_map = vec![0; index.defs.len()];
        let file_idx = files.len();
        files.push(WorkspaceFile {
            uri: uri.clone(),
            text,
            index,
            def_map,
            qualified_refs: Vec::new(),
        });
        file_by_uri.insert(uri.clone(), file_idx);
        module_to_file.insert(id, file_idx);
    }

    // An `i18n:` module has no source file; its functions are the keys of the default-locale
    // catalog, so that file stands in for it.
    let mut catalog_modules: Vec<(usize, &fusec::loader::ModuleUnit)> = registry
        .modules
        .iter()
        .filter(|(_, unit)| fusec::loader::is_i18n_catalog_virtual_path(&unit.path))
        .map(|(id, unit)| (*id, unit))
        .collect();
    catalog_modules.sort_by_key(|(id, _)| *id);
    for (id, unit) in catalog_modules {
        let Some(docs) = registry.i18n_catalog_docs.get(&unit.path) else {
            continue;
        };
        let uri = path_to_uri(&docs.file);
        if file_by_uri.contains_key(&uri) {
            continue;
        }
        let defs: Vec<SymbolDef> = docs
            .keys
            .iter()
            .map(|key| {
                let mut doc = String::new();
                for (locale, message) in &key.messages {
                    doc.push_str(&format!("- `{locale}`: {message}\n"));
                }
                SymbolDef {
                    name: key.name.clone(),
                    span: key.span,
                    kind: SymbolKind::Function,
                    detail: key.signature.clone(),
                    doc: Some(doc),
                    container: None,
                    deprecated: false,
                }
            })
            .collect();
        let def_map = vec![0; defs.len()];
        let file_idx = files.len();
        files.push(WorkspaceFile {
            uri: uri.clone(),
            text: docs.text.clone(),
            index: Index {
                defs,
                refs: Vec::new(),
                calls: Vec::new(),
                qualified_calls: Vec::new(),
                ..Index::default()
            },
            def_map,
            qualified_refs: Vec::new(),
        });
        file_by_uri.insert(uri, file_idx);
        module_to_file.insert(id, file_idx);
    }

    // `std:htmx` and `std:i18n` are generated from source held in the registry. Indexing that
    // source lets hover and completion see their members; the URI has no file behind it, so
    // navigation features skip it (`is_virtual_uri`).
    let mut std_modules: Vec<(usize, &fusec::loader::ModuleUnit, &String)> = registry
        .modules
        .iter()
        .filter_map(|(id, unit)| {
            registry
                .virtual_sources
                .get(&unit.path)
                .map(|text| (*id, unit, text))
        })
        .collect();
    std_modules.sort_by_key(|(id, _, _)| *id);
    for (id, unit, text) in std_modules {
        let uri = std_module_uri(&unit.path);
        if file_by_uri.contains_key(&uri) {
            continue;
        }
        let index = build_index_with_program(text, &unit.program);
        let def_map = vec![0; index.defs.len()];
        let file_idx = files.len();
        files.push(WorkspaceFile {
            uri: uri.clone(),
            text: text.clone(),
            index,
            def_map,
            qualified_refs: Vec::new(),
        });
        file_by_uri.insert(uri, file_idx);
        module_to_file.insert(id, file_idx);
    }

    let mut defs = Vec::new();
    for file in files.iter_mut() {
        for (local_id, def) in file.index.defs.iter().enumerate() {
            let global_id = defs.len();
            defs.push(WorkspaceDef {
                id: global_id,
                uri: file.uri.clone(),
                def: def.clone(),
            });
            file.def_map[local_id] = global_id;
        }
    }

    let mut refs = Vec::new();
    for file in &files {
        for reference in &file.index.refs {
            if let Some(global_id) = file.def_map.get(reference.target) {
                refs.push(WorkspaceRef {
                    uri: file.uri.clone(),
                    span: reference.span,
                    target: *global_id,
                });
            }
        }
    }
    let mut calls = Vec::new();
    let mut module_alias_exports = HashMap::new();
    let mut module_ref_targets: HashMap<String, Vec<ImportPathTarget>> = HashMap::new();
    let mut import_path_targets: HashMap<String, Vec<ImportPathTarget>> = HashMap::new();
    let mut imported_module_uris: HashMap<String, HashSet<String>> = HashMap::new();
    // Pre-built to avoid borrow conflicts: file index → URI.
    let file_uri_by_idx: HashMap<usize, String> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (i, f.uri.clone()))
        .collect();

    let mut exports_by_module: HashMap<usize, HashMap<String, usize>> = HashMap::new();
    for (module_id, file_idx) in &module_to_file {
        let file = &files[*file_idx];
        let mut exports = HashMap::new();
        for (local_id, def) in file.index.defs.iter().enumerate() {
            if !is_exported_def_kind(def.kind) {
                continue;
            }
            let global_id = file.def_map[local_id];
            exports.entry(def.name.clone()).or_insert(global_id);
        }
        exports_by_module.insert(*module_id, exports);
    }

    let mut redirects = HashMap::new();
    let mut modules_sorted: Vec<(usize, &fusec::loader::ModuleUnit)> = registry
        .modules
        .iter()
        .map(|(id, unit)| (*id, unit))
        .collect();
    modules_sorted.sort_by_key(|(id, _)| *id);
    for (module_id, unit) in modules_sorted {
        let Some(file_idx) = module_to_file.get(&module_id) else {
            continue;
        };
        let file = &mut files[*file_idx];
        for (name, link) in &unit.import_items {
            let Some(exports) = exports_by_module.get(&link.id) else {
                continue;
            };
            let Some(target) = exports.get(name) else {
                continue;
            };
            if let Some(local_def_id) = find_import_def(&file.index, name) {
                let global_id = file.def_map[local_def_id];
                redirects.insert(global_id, *target);
                refs.push(WorkspaceRef {
                    uri: file.uri.clone(),
                    span: file.index.defs[local_def_id].span,
                    target: *target,
                });
            }
        }

        let module_aliases: HashMap<String, usize> = unit
            .modules
            .modules
            .iter()
            .map(|(name, link)| (name.clone(), link.id))
            .collect();
        let mut alias_exports = HashMap::new();
        for (alias, module_id) in &module_aliases {
            if let Some(exports) = exports_by_module.get(module_id) {
                alias_exports.insert(alias.clone(), exports.keys().cloned().collect());
            } else if let Some(target) = registry.get(*module_id) {
                // Modules generated from `i18n:` catalogs have no file; their functions come
                // straight from the registry.
                if fusec::loader::is_i18n_catalog_virtual_path(&target.path) {
                    alias_exports.insert(
                        alias.clone(),
                        target.exports.functions.iter().cloned().collect(),
                    );
                }
            }
        }
        if !alias_exports.is_empty() {
            module_alias_exports.insert(file.uri.clone(), alias_exports);
        }

        let mut path_targets = Vec::new();
        for item in &unit.program.items {
            let Item::Import(decl) = item else {
                continue;
            };
            let Some((span, target_uri)) = import_path_target_for_decl(registry, unit, decl) else {
                continue;
            };
            path_targets.push(ImportPathTarget {
                span,
                uri: target_uri,
            });
        }
        if !path_targets.is_empty() {
            import_path_targets.insert(file.uri.clone(), path_targets);
        }

        // Collect the set of file URIs directly imported by this file.
        let mut directly_imported: HashSet<String> = HashSet::new();
        for (_name, link) in &unit.import_items {
            if let Some(&dep_idx) = module_to_file.get(&link.id) {
                if let Some(uri) = file_uri_by_idx.get(&dep_idx) {
                    directly_imported.insert(uri.clone());
                }
            }
        }
        for (_alias, mid) in &module_aliases {
            if let Some(&dep_idx) = module_to_file.get(mid) {
                if let Some(uri) = file_uri_by_idx.get(&dep_idx) {
                    directly_imported.insert(uri.clone());
                }
            }
        }
        if !directly_imported.is_empty() {
            let file_uri = file_uri_by_idx[file_idx].clone();
            imported_module_uris.insert(file_uri, directly_imported);
        }

        for call in &file.index.calls {
            let Some(from) = file.def_map.get(call.caller).copied() else {
                continue;
            };
            let Some(to) = file.def_map.get(call.callee).copied() else {
                continue;
            };
            calls.push(WorkspaceCall {
                uri: file.uri.clone(),
                span: call.span,
                from,
                to,
            });
        }

        for call in &file.index.qualified_calls {
            let Some(module_id) = module_aliases.get(&call.module) else {
                continue;
            };
            let Some(exports) = exports_by_module.get(module_id) else {
                continue;
            };
            let Some(target) = exports.get(&call.item) else {
                continue;
            };
            let Some(from) = file.def_map.get(call.caller).copied() else {
                continue;
            };
            calls.push(WorkspaceCall {
                uri: file.uri.clone(),
                span: call.span,
                from,
                to: *target,
            });
        }

        let qualified_refs = collect_qualified_refs(&unit.program);
        for qualified in qualified_refs {
            let Some(module_id) = module_aliases.get(&qualified.module) else {
                continue;
            };
            let Some(exports) = exports_by_module.get(module_id) else {
                continue;
            };
            let Some(target) = exports.get(&qualified.item) else {
                continue;
            };
            file.qualified_refs.push(QualifiedRef {
                span: qualified.span,
                target: *target,
            });
            if let Some(module_span) = qualified.module_span {
                if let Some(local_def_id) = find_module_binding_def(&file.index, &qualified.module)
                {
                    let global_id = file.def_map[local_def_id];
                    refs.push(WorkspaceRef {
                        uri: file.uri.clone(),
                        span: module_span,
                        target: global_id,
                    });
                }
            }
            if let Some(module_span) = qualified.module_span {
                if let Some(target_module) = registry.get(*module_id) {
                    if !target_module.path.to_string_lossy().starts_with('<') {
                        module_ref_targets
                            .entry(file.uri.clone())
                            .or_default()
                            .push(ImportPathTarget {
                                span: module_span,
                                uri: path_to_uri(&target_module.path),
                            });
                    }
                }
            }
            refs.push(WorkspaceRef {
                uri: file.uri.clone(),
                span: qualified.span,
                target: *target,
            });
        }
    }

    for reference in refs.iter_mut() {
        let mut target = reference.target;
        while let Some(next) = redirects.get(&target) {
            if *next == target {
                break;
            }
            target = *next;
        }
        reference.target = target;
    }
    for call in calls.iter_mut() {
        while let Some(next) = redirects.get(&call.from) {
            if *next == call.from {
                break;
            }
            call.from = *next;
        }
        while let Some(next) = redirects.get(&call.to) {
            if *next == call.to {
                break;
            }
            call.to = *next;
        }
        if let Some(to_def) = defs.get(call.to) {
            if to_def.def.kind == SymbolKind::Variable {
                if let Some(import_name) = import_binding_name(&to_def.def.detail) {
                    if let Some(mapped) = unique_callable_target_by_name(&defs, import_name) {
                        call.to = mapped;
                    }
                }
            }
        }
    }
    calls.retain(|call| {
        let Some(from) = defs.get(call.from) else {
            return false;
        };
        let Some(to) = defs.get(call.to) else {
            return false;
        };
        is_callable_def_kind(from.def.kind) && is_callable_def_kind(to.def.kind)
    });

    let (named_args, param_owners) = collect_named_arg_data(&files, &refs);

    Some(WorkspaceIndex {
        files,
        file_by_uri,
        defs,
        refs,
        calls,
        module_alias_exports,
        redirects,
        module_ref_targets,
        import_path_targets,
        transitive_import_depth: compute_transitive_import_depth(&imported_module_uris),
        imported_module_uris,
        named_args,
        param_owners,
    })
}

/// Computes the BFS transitive import depth from each file to every reachable file.
/// Returned as `HashMap<origin_uri, HashMap<target_uri, depth>>` where depth 0 = directly
/// imported, depth 1 = imported by a direct import, etc., clamped at 7.
pub(crate) fn compute_transitive_import_depth(
    imported: &HashMap<String, HashSet<String>>,
) -> HashMap<String, HashMap<String, u8>> {
    let mut result: HashMap<String, HashMap<String, u8>> = HashMap::new();
    for origin in imported.keys() {
        let mut depths: HashMap<String, u8> = HashMap::new();
        let mut queue: VecDeque<(&str, u8)> = VecDeque::new();
        if let Some(direct) = imported.get(origin.as_str()) {
            for uri in direct {
                if depths.insert(uri.clone(), 0).is_none() {
                    queue.push_back((uri.as_str(), 0));
                }
            }
        }
        while let Some((uri, depth)) = queue.pop_front() {
            if depth >= 6 {
                continue;
            }
            if let Some(next) = imported.get(uri) {
                for next_uri in next {
                    if depths.insert(next_uri.clone(), depth + 1).is_none() {
                        queue.push_back((next_uri.as_str(), depth + 1));
                    }
                }
            }
        }
        result.insert(origin.clone(), depths);
    }
    result
}

/// The detail every web asset import binding carries (RFC 0024); member completion keys on it.
pub(crate) fn web_asset_import_detail(name: &str) -> String {
    format!("import {name}: Asset")
}

/// Shows what a `.css`/`.js`/`.mjs`/`.svg` import evaluates to: its type, public URL, integrity
/// digest and size. Plain imports only know that they are imports.
fn describe_web_asset_imports(index: &mut Index, unit: &fusec::loader::ModuleUnit) {
    for def in &mut index.defs {
        if def.kind != SymbolKind::Variable || def.detail != format!("import {}", def.name) {
            continue;
        }
        let Some(asset) = unit.import_assets.get(&def.name) else {
            continue;
        };
        let ImportedAssetValue::Web(web) = &asset.value else {
            continue;
        };
        def.detail = web_asset_import_detail(&def.name);
        def.doc = Some(format!(
            "`url` `{}`\n\n`integrity` `{}`\n\n{} bytes, `{}`",
            web.url,
            web.integrity,
            web.text.len(),
            web.content_type
        ));
    }
}

fn import_path_target_for_decl(
    registry: &ModuleRegistry,
    unit: &fusec::loader::ModuleUnit,
    decl: &ImportDecl,
) -> Option<(Span, String)> {
    match &decl.spec {
        ImportSpec::Module { .. } => None,
        ImportSpec::ModuleFrom { name, path } => {
            if let Some(asset) = unit.import_assets.get(&name.name) {
                return Some((path.span, path_to_uri(&asset.path)));
            }
            let link = unit.modules.get(&name.name)?;
            let target = registry.get(link.id)?;
            Some((path.span, import_target_uri(registry, &target.path)?))
        }
        ImportSpec::NamedFrom { names, path } => {
            let first = names.first()?;
            let link = unit.import_items.get(&first.name)?;
            let target = registry.get(link.id)?;
            Some((path.span, import_target_uri(registry, &target.path)?))
        }
        ImportSpec::AliasFrom { alias, path, .. } => {
            let link = unit.modules.get(&alias.name)?;
            let target = registry.get(link.id)?;
            Some((path.span, import_target_uri(registry, &target.path)?))
        }
    }
}

fn import_binding_name(detail: &str) -> Option<&str> {
    detail
        .strip_prefix("import ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn unique_callable_target_by_name(defs: &[WorkspaceDef], name: &str) -> Option<usize> {
    let mut match_id = None;
    for def in defs {
        if !is_callable_def_kind(def.def.kind) || def.def.name != name {
            continue;
        }
        if match_id.is_some() {
            return None;
        }
        match_id = Some(def.id);
    }
    match_id
}

pub(crate) fn is_exported_def_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Type
            | SymbolKind::Enum
            | SymbolKind::Function
            | SymbolKind::Config
            | SymbolKind::Service
            | SymbolKind::App
            | SymbolKind::Migration
            | SymbolKind::Test
    )
}

pub(crate) fn is_callable_def_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Function
            | SymbolKind::Service
            | SymbolKind::App
            | SymbolKind::Migration
            | SymbolKind::Test
    )
}

fn find_import_def(index: &Index, name: &str) -> Option<usize> {
    index.defs.iter().enumerate().find_map(|(idx, def)| {
        if def.kind != SymbolKind::Variable {
            return None;
        }
        if def.name != name {
            return None;
        }
        if def.detail.starts_with("import ") {
            return Some(idx);
        }
        None
    })
}

fn find_module_binding_def(index: &Index, name: &str) -> Option<usize> {
    index.defs.iter().enumerate().find_map(|(idx, def)| {
        if def.kind != SymbolKind::Module {
            return None;
        }
        if def.name != name {
            return None;
        }
        if def.detail.starts_with("module ") {
            return Some(idx);
        }
        None
    })
}
