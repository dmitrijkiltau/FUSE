use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use fuse_rt::json as rt_json;

use crate::ast::{
    AppDecl, BinaryOp, Block, ComponentDecl, EnumDecl, Expr, ExprKind, FnDecl, Ident, Item,
    Literal, Pattern, PatternKind, Program, ServiceDecl, Stmt, StmtKind, TypeDecl, TypeRef,
    TypeRefKind, UnaryOp,
};
use crate::callbind::{CallArgSpec, CallBindError, ParamBinding, ParamSpec, bind_call_args};
use crate::frontend::component::component_fn_decl;
use crate::frontend::html_shorthand::{CanonicalizationPhase, validate_named_args_for_phase};
use crate::frontend::html_tag_builtin::should_use_html_tag_builtin;
use crate::html_tags::{self, HtmlTagKind};
use crate::loader::{
    ImportedAsset, ImportedAssetValue, ModuleExports, ModuleId, ModuleLink, ModuleMap,
    ModuleRegistry,
};
use crate::runtime_tooling;
use crate::runtime_types::is_optional_type;
use crate::span::Span;

use super::{
    CallKind, Config, ConfigField, Const, EnumInfo, EnumVariantInfo, Function, Instr,
    Program as IrProgram, Service, ServiceRoute, TypeField, TypeInfo,
};

fn is_query_method(name: &str) -> bool {
    matches!(
        name,
        "select"
            | "where"
            | "order_by"
            | "limit"
            | "insert"
            | "upsert"
            | "update"
            | "delete"
            | "count"
            | "count_into"
            | "one"
            | "all"
            | "exec"
            | "sql"
            | "params"
    )
}

pub fn canonical_function_name(module_id: ModuleId, name: &str) -> String {
    format!("m{module_id}::{name}")
}

fn canonicalize_predicate_names_in_type_ref(
    ty: &TypeRef,
    module_id: ModuleId,
    import_items: &HashMap<String, ModuleLink>,
    fn_decls: &HashMap<String, FnDecl>,
) -> TypeRef {
    let mut out = ty.clone();
    rewrite_predicate_names_in_type_ref(&mut out, module_id, import_items, fn_decls);
    out
}

fn rewrite_predicate_names_in_type_ref(
    ty: &mut TypeRef,
    module_id: ModuleId,
    import_items: &HashMap<String, ModuleLink>,
    fn_decls: &HashMap<String, FnDecl>,
) {
    match &mut ty.kind {
        TypeRefKind::Refined { args, .. } => {
            for arg in args {
                rewrite_predicate_name_in_refined_arg(arg, module_id, import_items, fn_decls);
            }
        }
        TypeRefKind::Generic { args, .. } => {
            for arg in args {
                rewrite_predicate_names_in_type_ref(arg, module_id, import_items, fn_decls);
            }
        }
        TypeRefKind::Optional(inner) => {
            rewrite_predicate_names_in_type_ref(inner, module_id, import_items, fn_decls);
        }
        TypeRefKind::Result { ok, err } => {
            rewrite_predicate_names_in_type_ref(ok, module_id, import_items, fn_decls);
            if let Some(err) = err {
                rewrite_predicate_names_in_type_ref(err, module_id, import_items, fn_decls);
            }
        }
        TypeRefKind::Simple(_) => {}
    }
}

fn rewrite_predicate_name_in_refined_arg(
    expr: &mut Expr,
    module_id: ModuleId,
    import_items: &HashMap<String, ModuleLink>,
    fn_decls: &HashMap<String, FnDecl>,
) {
    let ExprKind::Call {
        callee,
        args,
        type_args,
        ..
    } = &mut expr.kind
    else {
        return;
    };
    if !type_args.is_empty() {
        return;
    }
    let ExprKind::Ident(callee_ident) = &callee.kind else {
        return;
    };
    if callee_ident.name != "predicate" || args.len() != 1 {
        return;
    }
    let arg = &mut args[0];
    if arg.name.is_some() || arg.is_block_sugar {
        return;
    }
    let ExprKind::Ident(fn_ident) = &mut arg.value.kind else {
        return;
    };
    if fn_ident.name.contains("::") {
        return;
    }
    if fn_decls.contains_key(&fn_ident.name) {
        fn_ident.name = canonical_function_name(module_id, &fn_ident.name);
        return;
    }
    if let Some(link) = import_items.get(&fn_ident.name) {
        fn_ident.name = canonical_function_name(link.id, &fn_ident.name);
    }
}

pub fn lower_program(program: &Program, modules: &ModuleMap) -> Result<IrProgram, Vec<String>> {
    let import_items = HashMap::new();
    let import_assets = HashMap::new();
    let mut module_fn_decls = HashMap::new();
    module_fn_decls.insert(0, collect_function_decls(program));
    let module_type_decls = HashMap::from([(0, collect_type_decls(program))]);
    let mut lowerer = Lowerer::new(
        program,
        0,
        modules,
        &import_items,
        &import_assets,
        Rc::new(module_fn_decls),
        Rc::new(module_type_decls),
        None,
    );
    lowerer.lower();
    if lowerer.errors.is_empty() {
        Ok(IrProgram {
            functions: lowerer.functions,
            apps: lowerer.apps,
            configs: lowerer.configs,
            types: lowerer.types,
            enums: lowerer.enums,
            services: lowerer.services,
            web_assets: Vec::new(),
        })
    } else {
        Err(lowerer.errors)
    }
}

use crate::runtime_assets::WEB_ASSET_TYPE;

fn lower_program_in_module(
    program: &Program,
    module_id: ModuleId,
    modules: &ModuleMap,
    import_items: &HashMap<String, ModuleLink>,
    import_assets: &HashMap<String, ImportedAsset>,
    module_fn_decls: Rc<HashMap<ModuleId, HashMap<String, FnDecl>>>,
    module_type_decls: Rc<HashMap<ModuleId, HashMap<String, TypeDecl>>>,
    std_error_module_id: Option<ModuleId>,
    imported_variants: HashSet<String>,
) -> Result<IrProgram, Vec<String>> {
    let mut lowerer = Lowerer::new(
        program,
        module_id,
        modules,
        import_items,
        import_assets,
        module_fn_decls,
        module_type_decls,
        std_error_module_id,
    );
    // Bare variant patterns of imported enums are variants, not bindings.
    lowerer.enum_variant_names.extend(imported_variants);
    lowerer.lower();
    if lowerer.errors.is_empty() {
        Ok(IrProgram {
            functions: lowerer.functions,
            apps: lowerer.apps,
            configs: lowerer.configs,
            types: lowerer.types,
            enums: lowerer.enums,
            services: lowerer.services,
            web_assets: Vec::new(),
        })
    } else {
        Err(lowerer.errors)
    }
}

pub fn lower_registry(registry: &ModuleRegistry) -> Result<IrProgram, Vec<String>> {
    let monomorphized = crate::frontend::monomorphize::monomorphize_registry(registry);
    let lowered_registry = crate::frontend::interface_desugar::desugar_registry(&monomorphized);
    let registry = &lowered_registry;
    let mut module_fn_decls = HashMap::new();
    for (id, unit) in &registry.modules {
        module_fn_decls.insert(*id, collect_function_decls(&unit.program));
    }
    let module_fn_decls = Rc::new(module_fn_decls);
    let module_type_decls: Rc<HashMap<_, _>> = Rc::new(
        registry
            .modules
            .iter()
            .map(|(id, unit)| (*id, collect_type_decls(&unit.program)))
            .collect(),
    );
    let std_error_module_id = registry
        .modules
        .iter()
        .find(|(_, u)| u.path.to_string_lossy() == "<std.Error>")
        .map(|(id, _)| *id);

    let module_enums: HashMap<ModuleId, Vec<(String, Vec<String>)>> = registry
        .modules
        .iter()
        .map(|(id, unit)| {
            let enums = unit
                .program
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Enum(decl) => Some((
                        decl.name.name.clone(),
                        decl.variants.iter().map(|v| v.name.name.clone()).collect(),
                    )),
                    _ => None,
                })
                .collect();
            (*id, enums)
        })
        .collect();

    let mut merged = IrProgram {
        functions: HashMap::new(),
        apps: HashMap::new(),
        configs: HashMap::new(),
        types: HashMap::new(),
        enums: HashMap::new(),
        services: HashMap::new(),
        web_assets: Vec::new(),
    };
    let mut errors = Vec::new();
    for unit in registry.modules.values() {
        for asset in unit.import_assets.values() {
            if let ImportedAssetValue::Web(web) = &asset.value {
                if !merged.web_assets.iter().any(|known| known.url == web.url) {
                    merged.web_assets.push(web.clone());
                }
            }
        }
        let mut imported_variants = HashSet::new();
        for link in unit.modules.modules.values() {
            for (_, variants) in module_enums.get(&link.id).into_iter().flatten() {
                imported_variants.extend(variants.iter().cloned());
            }
        }
        for (name, link) in &unit.import_items {
            for (enum_name, variants) in module_enums.get(&link.id).into_iter().flatten() {
                if enum_name == name {
                    imported_variants.extend(variants.iter().cloned());
                }
            }
        }
        match lower_program_in_module(
            &unit.program,
            unit.id,
            &unit.modules,
            &unit.import_items,
            &unit.import_assets,
            module_fn_decls.clone(),
            module_type_decls.clone(),
            std_error_module_id,
            imported_variants,
        ) {
            Ok(ir) => {
                merge_named("function", ir.functions, &mut merged.functions, &mut errors);
                merge_named("app", ir.apps, &mut merged.apps, &mut errors);
                merge_named("config", ir.configs, &mut merged.configs, &mut errors);
                merge_named("type", ir.types, &mut merged.types, &mut errors);
                merge_named("enum", ir.enums, &mut merged.enums, &mut errors);
                merge_named("service", ir.services, &mut merged.services, &mut errors);
            }
            Err(mut errs) => errors.append(&mut errs),
        }
    }
    merged.web_assets.sort_by(|a, b| a.url.cmp(&b.url));
    if !merged.web_assets.is_empty() {
        merged
            .types
            .insert(WEB_ASSET_TYPE.to_string(), web_asset_type_info());
    }
    if errors.is_empty() {
        Ok(merged)
    } else {
        Err(errors)
    }
}

struct Lowerer<'a> {
    program: &'a Program,
    module_id: ModuleId,
    modules: &'a ModuleMap,
    import_items: &'a HashMap<String, ModuleLink>,
    import_assets: &'a HashMap<String, ImportedAsset>,
    fn_decls: Rc<HashMap<String, FnDecl>>,
    module_fn_decls: Rc<HashMap<ModuleId, HashMap<String, FnDecl>>>,
    module_type_decls: Rc<HashMap<ModuleId, HashMap<String, TypeDecl>>>,
    functions: HashMap<String, Function>,
    apps: HashMap<String, Function>,
    configs: HashMap<String, Config>,
    types: HashMap<String, TypeInfo>,
    enums: HashMap<String, EnumInfo>,
    services: HashMap<String, Service>,
    errors: Vec<String>,
    config_names: HashSet<String>,
    enum_names: HashSet<String>,
    enum_variant_names: HashSet<String>,
    imported_names: HashSet<String>,
    builtin_names: HashSet<String>,
    default_helpers: Rc<RefCell<HashMap<(String, String), String>>>,
    std_error_module_id: Option<ModuleId>,
}

struct LoopContext {
    break_jumps: Vec<usize>,
    continue_jumps: Vec<usize>,
    continue_target: usize,
}

enum AssignStep<'a> {
    Field {
        name: String,
        optional: bool,
    },
    Index {
        index: &'a Expr,
        slot: usize,
        optional: bool,
    },
}

impl<'a> Lowerer<'a> {
    fn new(
        program: &'a Program,
        module_id: ModuleId,
        modules: &'a ModuleMap,
        import_items: &'a HashMap<String, ModuleLink>,
        import_assets: &'a HashMap<String, ImportedAsset>,
        module_fn_decls: Rc<HashMap<ModuleId, HashMap<String, FnDecl>>>,
        module_type_decls: Rc<HashMap<ModuleId, HashMap<String, TypeDecl>>>,
        std_error_module_id: Option<ModuleId>,
    ) -> Self {
        let mut config_names = HashSet::new();
        let mut enum_names = HashSet::new();
        let mut enum_variant_names = HashSet::new();
        let mut imported_names = HashSet::new();
        let mut fn_decls = HashMap::new();
        for item in &program.items {
            if let Item::Config(cfg) = item {
                config_names.insert(cfg.name.name.clone());
            } else if let Item::Enum(decl) = item {
                enum_names.insert(decl.name.name.clone());
                for variant in &decl.variants {
                    enum_variant_names.insert(variant.name.name.clone());
                }
            } else if let Item::Fn(decl) = item {
                fn_decls.insert(decl.name.name.clone(), decl.clone());
            } else if let Item::Component(decl) = item {
                fn_decls.insert(decl.name.name.clone(), component_fn_decl(decl));
            } else if let Item::Import(decl) = item {
                match &decl.spec {
                    crate::ast::ImportSpec::Module { name }
                    | crate::ast::ImportSpec::ModuleFrom { name, .. } => {
                        imported_names.insert(name.name.clone());
                    }
                    crate::ast::ImportSpec::NamedFrom { names, .. } => {
                        for name in names {
                            imported_names.insert(name.name.clone());
                        }
                    }
                    crate::ast::ImportSpec::AliasFrom { alias, .. } => {
                        imported_names.insert(alias.name.clone());
                    }
                }
            }
        }
        let builtin_names = [
            "print",
            "input",
            "env",
            "env_int",
            "env_float",
            "env_bool",
            "serve",
            "log",
            "assert",
            "asset",
            "svg",
            "request",
            "response",
            "http",
            "time",
            "crypto",
        ]
        .into_iter()
        .map(|s| s.to_string())
        .collect();
        Self {
            program,
            module_id,
            modules,
            import_items,
            import_assets,
            fn_decls: Rc::new(fn_decls),
            module_fn_decls,
            module_type_decls,
            functions: HashMap::new(),
            apps: HashMap::new(),
            configs: HashMap::new(),
            types: HashMap::new(),
            enums: HashMap::new(),
            services: HashMap::new(),
            errors: Vec::new(),
            config_names,
            enum_names,
            enum_variant_names,
            imported_names,
            builtin_names,
            default_helpers: Rc::new(RefCell::new(HashMap::new())),
            std_error_module_id,
        }
    }

    fn lower(&mut self) {
        for item in &self.program.items {
            match item {
                Item::Fn(decl) => self.lower_fn(decl),
                Item::Component(decl) => self.lower_component(decl),
                Item::App(app) => self.lower_app(app),
                Item::Config(cfg) => self.lower_config(cfg),
                Item::Type(ty) => self.lower_type(ty),
                Item::Enum(decl) => self.lower_enum(decl),
                Item::Service(service) => self.lower_service(service),
                _ => {}
            }
        }
    }

    fn insert_extra_functions(&mut self, funcs: Vec<Function>) {
        for func in funcs {
            if self.functions.contains_key(&func.name) {
                self.errors
                    .push(format!("duplicate function {}", func.name));
            } else {
                self.functions.insert(func.name.clone(), func);
            }
        }
    }

    fn lower_fn(&mut self, decl: &FnDecl) {
        // Generic functions are specialised by the monomorphize pass.
        // The original polymorphic template must not be lowered directly.
        if !decl.type_params.is_empty() {
            return;
        }
        let fn_name = canonical_function_name(self.module_id, &decl.name.name);
        let ret = decl.ret.as_ref().map(|ty| {
            canonicalize_predicate_names_in_type_ref(
                ty,
                self.module_id,
                self.import_items,
                self.fn_decls.as_ref(),
            )
        });
        let mut builder = FuncBuilder::new(
            self.module_id,
            fn_name.clone(),
            ret,
            &self.config_names,
            &self.enum_names,
            &self.enum_variant_names,
            &self.imported_names,
            &self.builtin_names,
            self.modules,
            self.import_items,
            self.import_assets,
            self.fn_decls.clone(),
            self.module_fn_decls.clone(),
            self.module_type_decls.clone(),
            self.default_helpers.clone(),
            self.std_error_module_id,
        );
        for param in &decl.params {
            builder.declare_param(&param.name);
        }
        builder.lower_block(&decl.body);
        builder.return_body_value();
        let (func, errors, extra) = builder.finish();
        if let Some(func) = func {
            self.functions.insert(fn_name, func);
        }
        self.errors.extend(errors);
        self.insert_extra_functions(extra);
    }

    fn lower_component(&mut self, decl: &ComponentDecl) {
        self.lower_fn(&component_fn_decl(decl));
    }

    fn lower_app(&mut self, app: &AppDecl) {
        let mut builder = FuncBuilder::new(
            self.module_id,
            format!("app:{}", app.name.value),
            None,
            &self.config_names,
            &self.enum_names,
            &self.enum_variant_names,
            &self.imported_names,
            &self.builtin_names,
            self.modules,
            self.import_items,
            self.import_assets,
            self.fn_decls.clone(),
            self.module_fn_decls.clone(),
            self.module_type_decls.clone(),
            self.default_helpers.clone(),
            self.std_error_module_id,
        );
        builder.lower_block(&app.body);
        builder.ensure_return();
        let (func, errors, extra) = builder.finish();
        if let Some(func) = func {
            self.apps.insert(app.name.value.clone(), func);
        }
        self.errors.extend(errors);
        self.insert_extra_functions(extra);
    }

    fn lower_config(&mut self, cfg: &crate::ast::ConfigDecl) {
        let mut fields = Vec::new();
        for field in &cfg.fields {
            let fn_name = format!("__config::{}::{}", cfg.name.name, field.name.name);
            let mut builder = FuncBuilder::new(
                self.module_id,
                fn_name.clone(),
                None,
                &self.config_names,
                &self.enum_names,
                &self.enum_variant_names,
                &self.imported_names,
                &self.builtin_names,
                self.modules,
                self.import_items,
                self.import_assets,
                self.fn_decls.clone(),
                self.module_fn_decls.clone(),
                self.module_type_decls.clone(),
                self.default_helpers.clone(),
                self.std_error_module_id,
            );
            builder.lower_expr(&field.value);
            builder.emit(Instr::Return);
            let (func, errors, extra) = builder.finish();
            if let Some(func) = func {
                self.functions.insert(fn_name.clone(), func);
            }
            self.errors.extend(errors);
            self.insert_extra_functions(extra);
            fields.push(ConfigField {
                name: field.name.name.clone(),
                ty: canonicalize_predicate_names_in_type_ref(
                    &field.ty,
                    self.module_id,
                    self.import_items,
                    self.fn_decls.as_ref(),
                ),
                default_fn: Some(fn_name),
            });
        }
        self.configs.insert(
            cfg.name.name.clone(),
            Config {
                name: cfg.name.name.clone(),
                fields,
            },
        );
    }

    fn lower_type(&mut self, decl: &TypeDecl) {
        let mut fields = Vec::new();
        for field in &decl.fields {
            let default_fn = if let Some(expr) = &field.default {
                let fn_name = type_default_fn_name(&decl.name.name, &field.name.name);
                let mut builder = FuncBuilder::new(
                    self.module_id,
                    fn_name.clone(),
                    None,
                    &self.config_names,
                    &self.enum_names,
                    &self.enum_variant_names,
                    &self.imported_names,
                    &self.builtin_names,
                    self.modules,
                    self.import_items,
                    self.import_assets,
                    self.fn_decls.clone(),
                    self.module_fn_decls.clone(),
                    self.module_type_decls.clone(),
                    self.default_helpers.clone(),
                    self.std_error_module_id,
                );
                builder.lower_expr(expr);
                builder.emit(Instr::Return);
                let (func, errors, extra) = builder.finish();
                if let Some(func) = func {
                    self.functions.insert(fn_name.clone(), func);
                }
                self.errors.extend(errors);
                self.insert_extra_functions(extra);
                Some(fn_name)
            } else {
                None
            };
            fields.push(TypeField {
                name: field.name.name.clone(),
                ty: canonicalize_predicate_names_in_type_ref(
                    &field.ty,
                    self.module_id,
                    self.import_items,
                    self.fn_decls.as_ref(),
                ),
                default_fn,
            });
        }
        let bare_name = decl.name.name.clone();
        let qualified_name = if let Some(std_error_id) = self.std_error_module_id {
            if self.module_id == std_error_id {
                if bare_name == "Error" {
                    "std.Error".to_string()
                } else {
                    format!("std.Error.{}", bare_name)
                }
            } else {
                bare_name.clone()
            }
        } else {
            bare_name.clone()
        };
        let type_info = TypeInfo {
            name: qualified_name.clone(),
            fields,
        };
        self.types.insert(qualified_name.clone(), type_info.clone());
        if qualified_name != bare_name {
            self.types.insert(bare_name, type_info);
        }
    }

    fn lower_enum(&mut self, decl: &EnumDecl) {
        let variants = decl
            .variants
            .iter()
            .map(|variant| EnumVariantInfo {
                name: variant.name.name.clone(),
                payload: variant
                    .payload
                    .iter()
                    .map(|ty| {
                        canonicalize_predicate_names_in_type_ref(
                            ty,
                            self.module_id,
                            self.import_items,
                            self.fn_decls.as_ref(),
                        )
                    })
                    .collect(),
            })
            .collect();
        self.enums.insert(
            decl.name.name.clone(),
            EnumInfo {
                name: decl.name.name.clone(),
                variants,
            },
        );
    }

    fn lower_service(&mut self, decl: &ServiceDecl) {
        let mut routes = Vec::new();
        for (idx, route) in decl.routes.iter().enumerate() {
            let handler = format!("__service::{}::{}", decl.name.name, idx);
            let params = extract_route_params(&route.path.value);
            let mut builder = FuncBuilder::new(
                self.module_id,
                handler.clone(),
                Some(canonicalize_predicate_names_in_type_ref(
                    &route.ret_type,
                    self.module_id,
                    self.import_items,
                    self.fn_decls.as_ref(),
                )),
                &self.config_names,
                &self.enum_names,
                &self.enum_variant_names,
                &self.imported_names,
                &self.builtin_names,
                self.modules,
                self.import_items,
                self.import_assets,
                self.fn_decls.clone(),
                self.module_fn_decls.clone(),
                self.module_type_decls.clone(),
                self.default_helpers.clone(),
                self.std_error_module_id,
            );
            for name in &params {
                let ident = Ident {
                    name: name.clone(),
                    span: Span::default(),
                };
                builder.declare_param(&ident);
            }
            if route.body_type.is_some() {
                let ident = Ident {
                    name: "body".to_string(),
                    span: Span::default(),
                };
                builder.declare_param(&ident);
            }
            if route.form_type.is_some() {
                let ident = Ident {
                    name: "form".to_string(),
                    span: Span::default(),
                };
                builder.declare_param(&ident);
            }
            builder.lower_block(&route.body);
            builder.ensure_return();
            let (func, errors, extra) = builder.finish();
            if let Some(func) = func {
                self.functions.insert(handler.clone(), func);
            }
            self.errors.extend(errors);
            self.insert_extra_functions(extra);
            routes.push(ServiceRoute {
                verb: route.verb.clone(),
                path: route.path.value.clone(),
                params,
                body_type: route.body_type.as_ref().map(|ty| {
                    canonicalize_predicate_names_in_type_ref(
                        ty,
                        self.module_id,
                        self.import_items,
                        self.fn_decls.as_ref(),
                    )
                }),
                form_type: route.form_type.as_ref().map(|ty| {
                    canonicalize_predicate_names_in_type_ref(
                        ty,
                        self.module_id,
                        self.import_items,
                        self.fn_decls.as_ref(),
                    )
                }),
                ret_type: canonicalize_predicate_names_in_type_ref(
                    &route.ret_type,
                    self.module_id,
                    self.import_items,
                    self.fn_decls.as_ref(),
                ),
                handler,
            });
        }
        self.services.insert(
            decl.name.name.clone(),
            Service {
                name: decl.name.name.clone(),
                base_path: decl.base_path.value.clone(),
                routes,
            },
        );
    }
}

fn extract_route_params(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    for segment in split_path(path) {
        if let Some((name, _)) = parse_route_param(&segment) {
            out.push(name);
        }
    }
    out
}

fn split_path(path: &str) -> Vec<String> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('/').map(|s| s.to_string()).collect()
    }
}

fn parse_route_param(segment: &str) -> Option<(String, String)> {
    if !segment.starts_with('{') || !segment.ends_with('}') {
        return None;
    }
    let inner = &segment[1..segment.len() - 1];
    let mut parts = inner.splitn(2, ':');
    let name = parts.next().unwrap_or("").trim();
    let ty = parts.next().unwrap_or("").trim();
    if name.is_empty() || ty.is_empty() {
        return None;
    }
    Some((name.to_string(), ty.to_string()))
}

fn merge_named<T>(
    kind: &str,
    items: HashMap<String, T>,
    out: &mut HashMap<String, T>,
    errors: &mut Vec<String>,
) {
    for (name, value) in items {
        if out.contains_key(&name) {
            errors.push(format!("duplicate {kind} {name}"));
        } else {
            out.insert(name, value);
        }
    }
}

/// The built-in struct type of imported web assets (RFC 0024), which has no source declaration.
fn web_asset_type_info() -> TypeInfo {
    let field = |name: &str| TypeField {
        name: name.to_string(),
        ty: TypeRef {
            kind: crate::ast::TypeRefKind::Simple(crate::ast::Ident {
                name: "String".to_string(),
                span: Span::default(),
            }),
            span: Span::default(),
        },
        default_fn: None,
    };
    TypeInfo {
        name: WEB_ASSET_TYPE.to_string(),
        fields: vec![field("url"), field("integrity"), field("text")],
    }
}

fn collect_function_decls(program: &Program) -> HashMap<String, FnDecl> {
    let mut out = HashMap::new();
    for item in &program.items {
        match item {
            Item::Fn(decl) => {
                out.insert(decl.name.name.clone(), decl.clone());
            }
            Item::Component(decl) => {
                out.insert(decl.name.name.clone(), component_fn_decl(decl));
            }
            _ => {}
        }
    }
    out
}

fn type_default_fn_name(type_name: &str, field_name: &str) -> String {
    format!("__type::{type_name}::{field_name}")
}

fn collect_type_decls(program: &Program) -> HashMap<String, TypeDecl> {
    let mut out = HashMap::new();
    for item in &program.items {
        if let Item::Type(decl) = item {
            out.insert(decl.name.name.clone(), decl.clone());
        }
    }
    out
}

fn is_callable_export(exports: &ModuleExports, name: &str) -> bool {
    exports.functions.contains(name) || exports.components.contains(name)
}

struct FuncBuilder {
    module_id: ModuleId,
    name: String,
    params: Vec<String>,
    ret: Option<crate::ast::TypeRef>,
    code: Vec<Instr>,
    locals: usize,
    scopes: Vec<HashMap<String, usize>>,
    errors: Vec<String>,
    extra_functions: Vec<Function>,
    spawn_counter: usize,
    config_names: HashSet<String>,
    enum_names: HashSet<String>,
    enum_variant_names: HashSet<String>,
    imported_names: HashSet<String>,
    builtin_names: HashSet<String>,
    modules: ModuleMap,
    import_items: HashMap<String, ModuleLink>,
    import_assets: HashMap<String, ImportedAsset>,
    loop_stack: Vec<LoopContext>,
    fn_decls: Rc<HashMap<String, FnDecl>>,
    module_fn_decls: Rc<HashMap<ModuleId, HashMap<String, FnDecl>>>,
    module_type_decls: Rc<HashMap<ModuleId, HashMap<String, TypeDecl>>>,
    default_helpers: Rc<RefCell<HashMap<(String, String), String>>>,
    std_error_module_id: Option<ModuleId>,
}

impl FuncBuilder {
    fn new(
        module_id: ModuleId,
        name: String,
        ret: Option<crate::ast::TypeRef>,
        config_names: &HashSet<String>,
        enum_names: &HashSet<String>,
        enum_variant_names: &HashSet<String>,
        imported_names: &HashSet<String>,
        builtin_names: &HashSet<String>,
        modules: &ModuleMap,
        import_items: &HashMap<String, ModuleLink>,
        import_assets: &HashMap<String, ImportedAsset>,
        fn_decls: Rc<HashMap<String, FnDecl>>,
        module_fn_decls: Rc<HashMap<ModuleId, HashMap<String, FnDecl>>>,
        module_type_decls: Rc<HashMap<ModuleId, HashMap<String, TypeDecl>>>,
        default_helpers: Rc<RefCell<HashMap<(String, String), String>>>,
        std_error_module_id: Option<ModuleId>,
    ) -> Self {
        Self {
            module_id,
            name,
            params: Vec::new(),
            ret,
            code: Vec::new(),
            locals: 0,
            scopes: vec![HashMap::new()],
            errors: Vec::new(),
            extra_functions: Vec::new(),
            spawn_counter: 0,
            config_names: config_names.clone(),
            enum_names: enum_names.clone(),
            enum_variant_names: enum_variant_names.clone(),
            imported_names: imported_names.clone(),
            builtin_names: builtin_names.clone(),
            modules: modules.clone(),
            import_items: import_items.clone(),
            import_assets: import_assets.clone(),
            loop_stack: Vec::new(),
            fn_decls,
            module_fn_decls,
            module_type_decls,
            default_helpers,
            std_error_module_id,
        }
    }

    fn finish(self) -> (Option<Function>, Vec<String>, Vec<Function>) {
        let func = if self.errors.is_empty() {
            Some(Function {
                name: self.name,
                params: self.params,
                ret: self.ret,
                locals: self.locals,
                code: self.code,
            })
        } else {
            None
        };
        (func, self.errors, self.extra_functions)
    }

    fn emit(&mut self, instr: Instr) {
        self.code.push(instr);
    }

    fn enter_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn exit_scope(&mut self) {
        self.scopes.pop();
        if self.scopes.is_empty() {
            self.scopes.push(HashMap::new());
        }
    }

    /// The declaration behind the type name of a struct literal.
    fn struct_decl(&self, name: &str) -> Option<&TypeDecl> {
        if let Some((alias, item)) = name.split_once('.') {
            let link = self.modules.get(alias)?;
            return self.module_type_decls.get(&link.id)?.get(item);
        }
        let local = self.module_type_decls.get(&self.module_id)?.get(name);
        local.or_else(|| {
            let owner_id = match self.import_items.get(name) {
                Some(link) => link.id,
                None => self.std_error_module_id.filter(|_| name == "Error")?,
            };
            self.module_type_decls.get(&owner_id)?.get(name)
        })
    }

    /// Pushes the fields a struct literal leaves out: the declared default, or
    /// null for an optional field.
    fn lower_omitted_fields(&mut self, type_name: &str, field_names: &mut Vec<String>) {
        let Some(decl) = self.struct_decl(type_name).cloned() else {
            return;
        };
        for field in &decl.fields {
            if field_names.contains(&field.name.name) {
                continue;
            }
            if field.default.is_some() {
                self.emit(Instr::Call {
                    name: type_default_fn_name(&decl.name.name, &field.name.name),
                    argc: 0,
                    kind: CallKind::Function,
                });
            } else if is_optional_type(&field.ty) {
                self.emit(Instr::Push(Const::Null));
            } else {
                continue;
            }
            field_names.push(field.name.name.clone());
        }
    }

    fn qualify_struct_name(&self, name: &str) -> String {
        // `alias.Type` names a type of the aliased module.
        if let Some((alias, item)) = name.split_once('.') {
            let link = self.modules.get(alias);
            if let Some(link) = link.filter(|link| link.exports.types.contains(item)) {
                return match self.std_error_module_id {
                    Some(id) if id == link.id && item == "Error" => "std.Error".to_string(),
                    Some(id) if id == link.id => format!("std.Error.{item}"),
                    _ => item.to_string(),
                };
            }
        }
        if let Some(std_error_id) = self.std_error_module_id {
            // Check if explicitly imported from std.Error in this module
            if let Some(link) = self.import_items.get(name) {
                if link.id == std_error_id {
                    if name == "Error" {
                        return "std.Error".to_string();
                    }
                    return format!("std.Error.{}", name);
                }
            }
            // Error is a globally-builtin type usable without explicit import
            if name == "Error" {
                return "std.Error".to_string();
            }
        }
        name.to_string()
    }

    fn declare(&mut self, ident: &Ident) -> usize {
        let slot = self.locals;
        self.locals += 1;
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(ident.name.clone(), slot);
        }
        slot
    }

    fn declare_param(&mut self, ident: &Ident) -> usize {
        let slot = self.declare(ident);
        self.params.push(ident.name.clone());
        slot
    }

    fn declare_temp(&mut self) -> usize {
        let slot = self.locals;
        self.locals += 1;
        slot
    }

    fn next_spawn_name(&mut self) -> String {
        let id = self.spawn_counter;
        self.spawn_counter += 1;
        format!("__spawn::{}::{}", self.name, id)
    }

    fn capture_locals(&self) -> Vec<(String, usize)> {
        let mut captured: BTreeMap<String, usize> = BTreeMap::new();
        for scope in self.scopes.iter().rev() {
            for (name, slot) in scope {
                captured.entry(name.clone()).or_insert(*slot);
            }
        }
        captured.into_iter().collect()
    }

    fn collect_bindings(&self, pat: &Pattern, out: &mut Vec<Ident>) {
        match &pat.kind {
            PatternKind::Ident(ident) => {
                if !matches!(ident.name.as_str(), "Some" | "None" | "Ok" | "Err")
                    && !self.enum_variant_names.contains(&ident.name)
                {
                    out.push(ident.clone());
                }
            }
            PatternKind::EnumVariant { args, .. } => {
                for arg in args {
                    self.collect_bindings(arg, out);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for field in fields {
                    self.collect_bindings(&field.pat, out);
                }
            }
            PatternKind::Wildcard | PatternKind::Literal(_) => {}
        }
    }

    fn collect_assign_steps<'e>(
        &mut self,
        target: &'e Expr,
        out: &mut Vec<AssignStep<'e>>,
    ) -> Option<String> {
        match &target.kind {
            ExprKind::Ident(ident) => Some(ident.name.clone()),
            ExprKind::Member { base, name } => {
                let root = self.collect_assign_steps(base, out)?;
                out.push(AssignStep::Field {
                    name: name.name.clone(),
                    optional: false,
                });
                Some(root)
            }
            ExprKind::OptionalMember { base, name } => {
                let root = self.collect_assign_steps(base, out)?;
                out.push(AssignStep::Field {
                    name: name.name.clone(),
                    optional: true,
                });
                Some(root)
            }
            ExprKind::Index { base, index } => {
                let root = self.collect_assign_steps(base, out)?;
                let slot = self.declare_temp();
                out.push(AssignStep::Index {
                    index,
                    slot,
                    optional: false,
                });
                Some(root)
            }
            ExprKind::OptionalIndex { base, index } => {
                let root = self.collect_assign_steps(base, out)?;
                let slot = self.declare_temp();
                out.push(AssignStep::Index {
                    index,
                    slot,
                    optional: true,
                });
                Some(root)
            }
            _ => None,
        }
    }

    /// Whether a user declaration of `name` is visible here.
    fn declares_name(&self, name: &str) -> bool {
        self.resolve(name).is_some()
            || self.fn_decls.contains_key(name)
            || self.config_names.contains(name)
            || self.enum_names.contains(name)
            || self.imported_names.contains(name)
            || self.modules.contains(name)
    }

    fn resolve(&self, name: &str) -> Option<usize> {
        for scope in self.scopes.iter().rev() {
            if let Some(slot) = scope.get(name) {
                return Some(*slot);
            }
        }
        None
    }

    /// A function body's value is its last statement's value, which `lower_block` leaves on the
    /// stack (`Unit` for `let`, loops, and an `if` without `else`), as the AST backend returns it.
    fn return_body_value(&mut self) {
        if !matches!(self.code.last(), Some(Instr::Return)) {
            self.emit(Instr::Return);
        }
    }

    fn ensure_return(&mut self) {
        if !matches!(self.code.last(), Some(Instr::Return)) {
            self.emit(Instr::Push(Const::Unit));
            self.emit(Instr::Return);
        }
    }

    fn lower_block(&mut self, block: &Block) {
        self.enter_scope();
        if block.stmts.is_empty() {
            self.emit(Instr::Push(Const::Unit));
            self.exit_scope();
            return;
        }
        for (idx, stmt) in block.stmts.iter().enumerate() {
            let is_last = idx + 1 == block.stmts.len();
            self.lower_stmt(stmt);
            if !is_last {
                self.emit(Instr::Pop);
            }
        }
        self.exit_scope();
    }

    fn lower_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let { name, expr, .. } | StmtKind::Var { name, expr, .. } => {
                let slot = self.declare(name);
                self.lower_expr(expr);
                self.emit(Instr::StoreLocal(slot));
                self.emit(Instr::Push(Const::Unit));
            }
            StmtKind::Assign { target, expr } => match &target.kind {
                ExprKind::Ident(ident) => match self.resolve(&ident.name) {
                    Some(slot) => {
                        self.lower_expr(expr);
                        self.emit(Instr::LoadLocal(slot));
                        self.emit(Instr::WriteThrough);
                        self.emit(Instr::StoreLocal(slot));
                        self.emit(Instr::Push(Const::Unit));
                    }
                    None => self.errors.push(format!("unknown variable {}", ident.name)),
                },
                ExprKind::Member { .. }
                | ExprKind::OptionalMember { .. }
                | ExprKind::Index { .. }
                | ExprKind::OptionalIndex { .. } => {
                    let mut steps = Vec::new();
                    let Some(root) = self.collect_assign_steps(target, &mut steps) else {
                        self.errors
                            .push("unsupported assignment target".to_string());
                        self.emit(Instr::Push(Const::Unit));
                        return;
                    };
                    if steps.is_empty() {
                        self.errors
                            .push("unsupported assignment target".to_string());
                        self.emit(Instr::Push(Const::Unit));
                        return;
                    }
                    let Some(slot) = self.resolve(&root) else {
                        self.errors.push(format!("unknown variable {}", root));
                        self.emit(Instr::Push(Const::Unit));
                        return;
                    };
                    self.emit(Instr::LoadLocal(slot));
                    for (idx, step) in steps.iter().enumerate() {
                        let is_last = idx + 1 == steps.len();
                        match step {
                            AssignStep::Field { name, optional } => {
                                if *optional {
                                    self.emit_optional_assign_guard();
                                }
                                if !is_last {
                                    self.emit(Instr::Dup);
                                    self.emit(Instr::GetField {
                                        field: name.clone(),
                                    });
                                }
                            }
                            AssignStep::Index {
                                index,
                                slot: index_slot,
                                optional,
                            } => {
                                if *optional {
                                    self.emit_optional_assign_guard();
                                }
                                if !is_last {
                                    self.emit(Instr::Dup);
                                    self.lower_expr(index);
                                    self.emit(Instr::StoreLocal(*index_slot));
                                    self.emit(Instr::LoadLocal(*index_slot));
                                    self.emit(Instr::GetIndex);
                                } else {
                                    self.lower_expr(index);
                                    self.emit(Instr::StoreLocal(*index_slot));
                                }
                            }
                        }
                    }
                    let last = steps.last().unwrap();
                    match last {
                        AssignStep::Field { name, .. } => {
                            self.lower_expr(expr);
                            self.emit(Instr::SetField {
                                field: name.clone(),
                            });
                        }
                        AssignStep::Index {
                            slot: index_slot, ..
                        } => {
                            self.emit(Instr::LoadLocal(*index_slot));
                            self.lower_expr(expr);
                            self.emit(Instr::SetIndex);
                        }
                    }
                    if steps.len() > 1 {
                        for step in steps[..steps.len() - 1].iter().rev() {
                            match step {
                                AssignStep::Field { name, .. } => {
                                    self.emit(Instr::SetField {
                                        field: name.clone(),
                                    });
                                }
                                AssignStep::Index {
                                    slot: index_slot, ..
                                } => {
                                    self.emit(Instr::LoadLocal(*index_slot));
                                    self.emit(Instr::SetIndex);
                                }
                            }
                        }
                    }
                    self.emit(Instr::StoreLocal(slot));
                    self.emit(Instr::Push(Const::Unit));
                }
                _ => self
                    .errors
                    .push("unsupported assignment target".to_string()),
            },
            StmtKind::Return { expr } => {
                if let Some(expr) = expr {
                    self.lower_expr(expr);
                } else {
                    self.emit(Instr::Push(Const::Unit));
                }
                self.emit(Instr::Return);
            }
            StmtKind::If {
                cond,
                then_block,
                else_if,
                else_block,
            } => {
                self.lower_if(cond, then_block, else_if, else_block.as_ref());
            }
            StmtKind::Expr(expr) => {
                self.lower_expr(expr);
            }
            StmtKind::Match { expr, cases } => {
                self.lower_match(expr, cases);
            }
            StmtKind::While { cond, block } => {
                self.lower_while(cond, block);
            }
            StmtKind::Transaction { block } => {
                self.emit(Instr::Call {
                    name: "db.tx_begin".to_string(),
                    argc: 0,
                    kind: CallKind::Builtin,
                });
                self.emit(Instr::Pop);
                self.lower_block(block);
                self.emit(Instr::Pop);
                self.emit(Instr::Call {
                    name: "db.tx_commit".to_string(),
                    argc: 0,
                    kind: CallKind::Builtin,
                });
            }
            StmtKind::For { pat, iter, block } => {
                self.lower_for(pat, iter, block);
            }
            StmtKind::Break => {
                self.lower_break();
            }
            StmtKind::Continue => {
                self.lower_continue();
            }
        }
    }

    fn lower_match(&mut self, expr: &Expr, cases: &[(Pattern, Block)]) {
        let temp = self.declare_temp();
        self.lower_expr(expr);
        self.emit(Instr::StoreLocal(temp));

        let mut end_jumps = Vec::new();
        for (pat, block) in cases {
            self.enter_scope();
            let mut bindings = Vec::new();
            self.collect_bindings(pat, &mut bindings);
            let mut binding_slots = Vec::new();
            let mut seen = HashSet::new();
            for ident in bindings {
                if seen.insert(ident.name.clone()) {
                    let slot = self.declare(&ident);
                    binding_slots.push((ident.name.clone(), slot));
                }
            }
            let match_idx = self.emit_match(temp, pat.clone(), binding_slots);
            self.lower_block(block);
            self.exit_scope();
            end_jumps.push(self.emit_placeholder());
            self.emit(Instr::Jump(0));
            let next_case = self.code.len();
            self.patch_match_jump(match_idx, next_case);
        }

        self.emit(Instr::Push(Const::Unit));
        let end = self.code.len();
        for jump in end_jumps {
            self.patch_jump(jump, end);
        }
    }

    fn lower_if(
        &mut self,
        cond: &Expr,
        then_block: &Block,
        else_if: &[(Expr, Block)],
        else_block: Option<&Block>,
    ) {
        let mut end_jumps = Vec::new();

        self.lower_expr(cond);
        let jump_to_else = self.emit_placeholder();
        self.emit(Instr::JumpIfFalse(0));
        self.lower_block(then_block);
        end_jumps.push(self.emit_placeholder());
        self.emit(Instr::Jump(0));
        self.patch_jump(jump_to_else, self.code.len());

        let pending_else = else_block;
        for (cond, block) in else_if {
            self.lower_expr(cond);
            let jump_next = self.emit_placeholder();
            self.emit(Instr::JumpIfFalse(0));
            self.lower_block(block);
            end_jumps.push(self.emit_placeholder());
            self.emit(Instr::Jump(0));
            self.patch_jump(jump_next, self.code.len());
        }

        if let Some(block) = pending_else {
            self.lower_block(block);
        } else {
            self.emit(Instr::Push(Const::Unit));
        }

        let end = self.code.len();
        for jump in end_jumps {
            self.patch_jump(jump, end);
        }
    }

    fn lower_html_children_list(&mut self, items: &[Expr]) {
        for item in items {
            self.lower_expr(item);
        }
        self.emit(Instr::MakeList { len: items.len() });
    }

    fn lower_html_if_expr(
        &mut self,
        cond: &Expr,
        then_children: &[Expr],
        else_if: &[(Expr, Vec<Expr>)],
        else_children: &[Expr],
    ) {
        let mut end_jumps = Vec::new();

        self.lower_expr(cond);
        let jump_to_else = self.emit_placeholder();
        self.emit(Instr::JumpIfFalse(0));
        self.lower_html_children_list(then_children);
        end_jumps.push(self.emit_placeholder());
        self.emit(Instr::Jump(0));
        self.patch_jump(jump_to_else, self.code.len());

        for (branch_cond, branch_children) in else_if {
            self.lower_expr(branch_cond);
            let jump_next = self.emit_placeholder();
            self.emit(Instr::JumpIfFalse(0));
            self.lower_html_children_list(branch_children);
            end_jumps.push(self.emit_placeholder());
            self.emit(Instr::Jump(0));
            self.patch_jump(jump_next, self.code.len());
        }

        self.lower_html_children_list(else_children);

        let end = self.code.len();
        for jump in end_jumps {
            self.patch_jump(jump, end);
        }
    }

    fn lower_html_for_expr(&mut self, pat: &Pattern, iter: &Expr, body_children: &[Expr]) {
        // Accumulate per-iteration children into a single list using list concatenation.
        self.emit(Instr::MakeList { len: 0 });
        let out_slot = self.declare_temp();
        self.emit(Instr::StoreLocal(out_slot));

        self.lower_expr(iter);
        self.emit(Instr::IterInit);
        let iter_slot = self.declare_temp();
        self.emit(Instr::StoreLocal(iter_slot));
        let item_slot = self.declare_temp();

        self.enter_scope();
        let mut bindings = Vec::new();
        self.collect_bindings(pat, &mut bindings);
        let mut binding_slots = Vec::new();
        let mut seen = HashSet::new();
        for ident in bindings {
            if seen.insert(ident.name.clone()) {
                let slot = self.declare(&ident);
                binding_slots.push((ident.name.clone(), slot));
            }
        }

        let loop_start = self.code.len();
        self.emit(Instr::LoadLocal(iter_slot));
        let iter_next = self.emit_placeholder();
        self.emit(Instr::IterNext { jump: 0 });
        self.emit(Instr::StoreLocal(iter_slot));
        self.emit(Instr::StoreLocal(item_slot));

        let match_idx = self.emit_match(item_slot, pat.clone(), binding_slots);
        self.emit(Instr::LoadLocal(out_slot));
        self.lower_html_children_list(body_children);
        self.emit(Instr::Add);
        self.emit(Instr::StoreLocal(out_slot));
        self.emit(Instr::Jump(loop_start));

        let pattern_error = self.code.len();
        self.emit(Instr::RuntimeError(
            "for pattern did not match value".to_string(),
        ));

        let end = self.code.len();
        self.patch_jump(iter_next, end);
        self.patch_match_jump(match_idx, pattern_error);
        self.exit_scope();
        self.emit(Instr::LoadLocal(out_slot));
    }

    fn lower_while(&mut self, cond: &Expr, block: &Block) {
        // The loop head is a jump target, and the native entry block cannot be one.
        if self.code.is_empty() {
            self.emit(Instr::Push(Const::Unit));
            self.emit(Instr::Pop);
        }
        let loop_start = self.code.len();
        self.lower_expr(cond);
        let jump_end = self.emit_placeholder();
        self.emit(Instr::JumpIfFalse(0));

        self.loop_stack.push(LoopContext {
            break_jumps: Vec::new(),
            continue_jumps: Vec::new(),
            continue_target: loop_start,
        });

        self.lower_block(block);
        self.emit(Instr::Pop);
        self.emit(Instr::Jump(loop_start));

        let loop_ctx = self.loop_stack.pop().unwrap_or(LoopContext {
            break_jumps: Vec::new(),
            continue_jumps: Vec::new(),
            continue_target: loop_start,
        });

        let end = self.code.len();
        self.patch_jump(jump_end, end);
        for jump in loop_ctx.break_jumps {
            self.patch_jump(jump, end);
        }
        for jump in loop_ctx.continue_jumps {
            self.patch_jump(jump, loop_ctx.continue_target);
        }

        self.emit(Instr::Push(Const::Unit));
    }

    fn lower_for(&mut self, pat: &Pattern, iter: &Expr, block: &Block) {
        self.lower_expr(iter);
        self.emit(Instr::IterInit);
        let iter_slot = self.declare_temp();
        self.emit(Instr::StoreLocal(iter_slot));
        let item_slot = self.declare_temp();

        self.enter_scope();
        let mut bindings = Vec::new();
        self.collect_bindings(pat, &mut bindings);
        let mut binding_slots = Vec::new();
        let mut seen = HashSet::new();
        for ident in bindings {
            if seen.insert(ident.name.clone()) {
                let slot = self.declare(&ident);
                binding_slots.push((ident.name.clone(), slot));
            }
        }

        let loop_start = self.code.len();
        self.emit(Instr::LoadLocal(iter_slot));
        let iter_next = self.emit_placeholder();
        self.emit(Instr::IterNext { jump: 0 });
        self.emit(Instr::StoreLocal(iter_slot));
        self.emit(Instr::StoreLocal(item_slot));

        self.loop_stack.push(LoopContext {
            break_jumps: Vec::new(),
            continue_jumps: Vec::new(),
            continue_target: loop_start,
        });

        let match_idx = self.emit_match(item_slot, pat.clone(), binding_slots);
        self.lower_block(block);
        self.emit(Instr::Pop);
        self.emit(Instr::Jump(loop_start));

        let loop_ctx = self.loop_stack.pop().unwrap_or(LoopContext {
            break_jumps: Vec::new(),
            continue_jumps: Vec::new(),
            continue_target: loop_start,
        });

        let pattern_error = self.code.len();
        self.emit(Instr::RuntimeError(
            "for pattern did not match value".to_string(),
        ));

        let end = self.code.len();
        self.patch_jump(iter_next, end);
        self.patch_match_jump(match_idx, pattern_error);
        for jump in loop_ctx.break_jumps {
            self.patch_jump(jump, end);
        }
        for jump in loop_ctx.continue_jumps {
            self.patch_jump(jump, loop_ctx.continue_target);
        }

        self.exit_scope();
        self.emit(Instr::Push(Const::Unit));
    }

    fn lower_break(&mut self) {
        if self.loop_stack.is_empty() {
            self.errors.push("break used outside of loop".to_string());
            self.emit(Instr::Push(Const::Unit));
            return;
        }
        let jump = self.emit_placeholder();
        self.emit(Instr::Jump(0));
        if let Some(loop_ctx) = self.loop_stack.last_mut() {
            loop_ctx.break_jumps.push(jump);
        }
    }

    fn lower_continue(&mut self) {
        if self.loop_stack.is_empty() {
            self.errors
                .push("continue used outside of loop".to_string());
            self.emit(Instr::Push(Const::Unit));
            return;
        }
        let jump = self.emit_placeholder();
        self.emit(Instr::Jump(0));
        if let Some(loop_ctx) = self.loop_stack.last_mut() {
            loop_ctx.continue_jumps.push(jump);
        }
    }

    fn emit_placeholder(&mut self) -> usize {
        self.code.len()
    }

    fn emit_optional_assign_guard(&mut self) {
        self.emit(Instr::Dup);
        let jump_err = self.emit_placeholder();
        self.emit(Instr::JumpIfNull(0));
        let jump_ok = self.emit_placeholder();
        self.emit(Instr::Jump(0));
        let err_pos = self.code.len();
        self.emit(Instr::RuntimeError(
            "cannot assign through optional access".to_string(),
        ));
        let ok_pos = self.code.len();
        self.patch_jump(jump_err, err_pos);
        self.patch_jump(jump_ok, ok_pos);
    }

    fn patch_jump(&mut self, at: usize, target: usize) {
        match self.code.get_mut(at) {
            Some(Instr::Jump(slot)) => *slot = target,
            Some(Instr::JumpIfFalse(slot)) => *slot = target,
            Some(Instr::JumpIfNull(slot)) => *slot = target,
            Some(Instr::IterNext { jump }) => *jump = target,
            _ => {
                self.errors.push("invalid jump patch".to_string());
            }
        }
    }

    fn emit_match(&mut self, slot: usize, pat: Pattern, bindings: Vec<(String, usize)>) -> usize {
        let idx = self.code.len();
        self.code.push(Instr::MatchLocal {
            slot,
            pat,
            bindings,
            jump: 0,
        });
        idx
    }

    fn patch_match_jump(&mut self, at: usize, target: usize) {
        match self.code.get_mut(at) {
            Some(Instr::MatchLocal { jump, .. }) => *jump = target,
            _ => {
                self.errors.push("invalid match patch".to_string());
            }
        }
    }

    fn lower_expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Literal(lit) => self.emit(Instr::Push(self.const_from_lit(lit))),
            ExprKind::Ident(ident) => {
                if let Some(slot) = self.resolve(&ident.name) {
                    self.emit(Instr::LoadLocal(slot));
                } else if self.lower_imported_asset(&ident.name) {
                    // Asset imports lower directly to deterministic constants.
                } else {
                    self.errors
                        .push(format!("unknown identifier {}", ident.name));
                }
            }
            ExprKind::Binary {
                op: op @ (BinaryOp::And | BinaryOp::Or),
                left,
                right,
            } => {
                // Short-circuit: the left value stays as the result unless the right operand runs.
                self.lower_expr(left);
                self.emit(Instr::Dup);
                let branch = self.emit_placeholder();
                self.emit(Instr::JumpIfFalse(0));
                let end_jump = if matches!(op, BinaryOp::Or) {
                    // truthy left: it is the result
                    let jump = self.emit_placeholder();
                    self.emit(Instr::Jump(0));
                    Some(jump)
                } else {
                    None
                };
                // `and`: truthy left falls through to the right operand;
                // `or`: falsy left jumps here.
                let rhs_pos = self.code.len();
                self.emit(Instr::Pop);
                self.lower_expr(right);
                let end = self.code.len();
                match end_jump {
                    Some(jump) => {
                        self.patch_jump(branch, rhs_pos);
                        self.patch_jump(jump, end);
                    }
                    None => self.patch_jump(branch, end),
                }
            }
            ExprKind::Binary {
                op: BinaryOp::Add,
                left,
                right,
            } if matches!(&right.kind, ExprKind::ListLit(items) if items.len() == 1) => {
                // `xs + [e]`: the native backend appends `e` without building the list `[e]`.
                let ExprKind::ListLit(items) = &right.kind else {
                    unreachable!("guarded above");
                };
                self.lower_expr(left);
                self.lower_expr(&items[0]);
                self.emit(Instr::Call {
                    name: runtime_tooling::APPEND_ONE.to_string(),
                    argc: 2,
                    kind: CallKind::Builtin,
                });
            }
            ExprKind::Binary { op, left, right } => {
                self.lower_expr(left);
                self.lower_expr(right);
                match op {
                    BinaryOp::Add => self.emit(Instr::Add),
                    BinaryOp::Sub => self.emit(Instr::Sub),
                    BinaryOp::Mul => self.emit(Instr::Mul),
                    BinaryOp::Div => self.emit(Instr::Div),
                    BinaryOp::Mod => self.emit(Instr::Mod),
                    BinaryOp::Eq => self.emit(Instr::Eq),
                    BinaryOp::NotEq => self.emit(Instr::NotEq),
                    BinaryOp::Lt => self.emit(Instr::Lt),
                    BinaryOp::LtEq => self.emit(Instr::LtEq),
                    BinaryOp::Gt => self.emit(Instr::Gt),
                    BinaryOp::GtEq => self.emit(Instr::GtEq),
                    BinaryOp::And => self.emit(Instr::And),
                    BinaryOp::Or => self.emit(Instr::Or),
                    BinaryOp::Range => {
                        self.emit(Instr::Call {
                            name: "range".to_string(),
                            argc: 2,
                            kind: CallKind::Builtin,
                        });
                    }
                }
            }
            ExprKind::Unary { op, expr } => {
                self.lower_expr(expr);
                match op {
                    UnaryOp::Neg => self.emit(Instr::Neg),
                    UnaryOp::Not => self.emit(Instr::Not),
                }
            }
            ExprKind::Call {
                callee,
                args,
                type_args,
                ..
            } => match &callee.kind {
                ExprKind::Ident(ident) => {
                    if !type_args.is_empty() {
                        self.errors.push(
                            "type arguments are only supported on query.one<T>() and query.all<T>()"
                                .to_string(),
                        );
                    }
                    if self.should_use_html_tag_builtin(&ident.name)
                        || force_html_input_tag_call(&ident.name, args)
                    {
                        self.lower_html_tag_builtin_call(&ident.name, args);
                        return;
                    }
                    let declared_by_user = self.fn_decls.contains_key(&ident.name)
                        || self.resolve_imported_function_name(&ident.name).is_some();
                    if matches!(ident.name.as_str(), "Ok" | "Err")
                        && args.len() == 1
                        && !self.declares_name(&ident.name)
                    {
                        self.lower_expr(&args[0].value);
                        let name = if ident.name == "Ok" {
                            runtime_tooling::RESULT_OK
                        } else {
                            runtime_tooling::RESULT_ERR
                        };
                        self.emit(Instr::Call {
                            name: name.to_string(),
                            argc: 1,
                            kind: CallKind::Builtin,
                        });
                    } else if self.builtin_names.contains(&ident.name) && !declared_by_user {
                        for arg in args {
                            self.lower_expr(&arg.value);
                        }
                        self.emit(Instr::Call {
                            name: ident.name.clone(),
                            argc: args.len(),
                            kind: CallKind::Builtin,
                        });
                    } else if let Some(decl) = self.canonical_function_decl(&ident.name) {
                        // Specialised generics are already named canonically.
                        self.lower_call_with_defaults(&ident.name, &decl, args);
                    } else if let Some(decl) = self.fn_decls.get(&ident.name).cloned() {
                        let target = canonical_function_name(self.module_id, &ident.name);
                        self.lower_call_with_defaults(&target, &decl, args);
                    } else if let Some((target, decl)) =
                        self.resolve_imported_function_decl(&ident.name)
                    {
                        self.lower_call_with_defaults(&target, &decl, args);
                    } else if let Some(target) = self.resolve_imported_function_name(&ident.name) {
                        for arg in args {
                            self.lower_expr(&arg.value);
                        }
                        self.emit(Instr::Call {
                            name: target,
                            argc: args.len(),
                            kind: CallKind::Function,
                        });
                    } else {
                        for arg in args {
                            self.lower_expr(&arg.value);
                        }
                        self.emit(Instr::Call {
                            name: ident.name.clone(),
                            argc: args.len(),
                            kind: CallKind::Function,
                        });
                    }
                }
                ExprKind::Member { base, name } => {
                    if let ExprKind::Ident(ident) = &base.kind {
                        if runtime_tooling::is_builtin_namespace(&ident.name)
                            && !self.declares_name(&ident.name)
                        {
                            let qualified = format!("{}.{}", ident.name, name.name);
                            if args.iter().any(|arg| arg.name.is_some()) {
                                self.lower_builtin_call_with_names(&qualified, args);
                                return;
                            }
                            for arg in args {
                                self.lower_expr(&arg.value);
                            }
                            self.emit(Instr::Call {
                                name: qualified,
                                argc: args.len(),
                                kind: CallKind::Builtin,
                            });
                            return;
                        }
                    }
                    if is_query_method(&name.name) {
                        if !type_args.is_empty() {
                            if !matches!(name.name.as_str(), "one" | "all" | "count_into") {
                                self.errors.push(
                                    "type arguments are only supported on query.one<T>(), query.all<T>(), and query.count_into<T>()"
                                        .to_string(),
                                );
                            } else if type_args.len() != 1 {
                                self.errors.push(
                                    "typed query methods expect exactly one type argument"
                                        .to_string(),
                                );
                            } else if !args.is_empty() {
                                self.errors.push(
                                    "typed query methods do not accept arguments".to_string(),
                                );
                            } else if let Some(type_name) =
                                self.query_type_arg_name_for_builtin(&type_args[0])
                            {
                                self.lower_expr(base);
                                self.emit(Instr::Push(Const::String(type_name)));
                                self.emit(Instr::Call {
                                    name: format!("query.{}_typed", name.name),
                                    argc: 2,
                                    kind: CallKind::Builtin,
                                });
                                return;
                            } else {
                                self.errors.push(
                                    "typed query result type must be a declared type name"
                                        .to_string(),
                                );
                            }
                        }
                        self.lower_expr(base);
                        for arg in args {
                            self.lower_expr(&arg.value);
                        }
                        self.emit(Instr::Call {
                            name: format!("query.{}", name.name),
                            argc: args.len() + 1,
                            kind: CallKind::Builtin,
                        });
                        return;
                    }
                    if let ExprKind::Ident(module_ident) = &base.kind {
                        if let Some((target, decl)) =
                            self.resolve_module_member_function_decl(&module_ident.name, &name.name)
                        {
                            self.lower_call_with_defaults(&target, &decl, args);
                            return;
                        }
                        if let Some(module) = self.modules.get(&module_ident.name) {
                            if is_callable_export(&module.exports, &name.name) {
                                let module_id = module.id;
                                // This should not happen in normal lowering: exported
                                // functions should have declaration metadata available.
                                self.errors.push(format!(
                                    "missing function declaration for exported module member {}.{}",
                                    module_ident.name, name.name
                                ));
                                for arg in args {
                                    self.lower_expr(&arg.value);
                                }
                                self.emit(Instr::Call {
                                    name: canonical_function_name(module_id, &name.name),
                                    argc: args.len(),
                                    kind: CallKind::Function,
                                });
                                return;
                            }
                        }
                    }
                    if let ExprKind::Member {
                        base: inner_base,
                        name: inner_name,
                    } = &base.kind
                    {
                        if let ExprKind::Ident(module_ident) = &inner_base.kind {
                            if let Some(module) = self.modules.get(&module_ident.name) {
                                if module.exports.enums.contains(&inner_name.name) {
                                    for arg in args {
                                        self.lower_expr(&arg.value);
                                    }
                                    self.emit(Instr::MakeEnum {
                                        name: inner_name.name.clone(),
                                        variant: name.name.clone(),
                                        argc: args.len(),
                                    });
                                    return;
                                }
                            }
                        }
                    }
                    if let ExprKind::Ident(enum_name) = &base.kind {
                        if self.enum_names.contains(&enum_name.name) {
                            for arg in args {
                                self.lower_expr(&arg.value);
                            }
                            self.emit(Instr::MakeEnum {
                                name: enum_name.name.clone(),
                                variant: name.name.clone(),
                                argc: args.len(),
                            });
                        } else {
                            self.lower_non_callable_target(callee, args);
                        }
                    } else {
                        self.lower_non_callable_target(callee, args);
                    }
                }
                _ => {
                    self.lower_non_callable_target(callee, args);
                }
            },
            ExprKind::Member { base, name } => {
                if let ExprKind::Member {
                    base: inner_base,
                    name: inner_name,
                } = &base.kind
                {
                    if let ExprKind::Ident(module_ident) = &inner_base.kind {
                        if let Some(module) = self.modules.get(&module_ident.name) {
                            if module.exports.configs.contains(&inner_name.name) {
                                self.emit(Instr::LoadConfigField {
                                    config: inner_name.name.clone(),
                                    field: name.name.clone(),
                                });
                                return;
                            }
                            if module.exports.enums.contains(&inner_name.name) {
                                self.emit(Instr::MakeEnum {
                                    name: inner_name.name.clone(),
                                    variant: name.name.clone(),
                                    argc: 0,
                                });
                                return;
                            }
                        }
                    }
                }
                if let ExprKind::Ident(module_ident) = &base.kind {
                    if self.modules.contains(&module_ident.name) {
                        self.errors
                            .push("module members are not values in IR yet".to_string());
                        return;
                    }
                }
                if let ExprKind::Ident(ident) = &base.kind {
                    if self.config_names.contains(&ident.name) {
                        self.emit(Instr::LoadConfigField {
                            config: ident.name.clone(),
                            field: name.name.clone(),
                        });
                    } else if self.enum_names.contains(&ident.name) {
                        self.emit(Instr::MakeEnum {
                            name: ident.name.clone(),
                            variant: name.name.clone(),
                            argc: 0,
                        });
                    } else {
                        self.lower_expr(base);
                        self.emit(Instr::GetField {
                            field: name.name.clone(),
                        });
                    }
                } else {
                    self.lower_expr(base);
                    self.emit(Instr::GetField {
                        field: name.name.clone(),
                    });
                }
            }
            ExprKind::OptionalMember { base, name } => {
                self.lower_expr(base);
                self.emit(Instr::Dup);
                let jump_idx = self.emit_placeholder();
                self.emit(Instr::JumpIfNull(0));
                self.emit(Instr::GetField {
                    field: name.name.clone(),
                });
                self.patch_jump(jump_idx, self.code.len());
            }
            ExprKind::Index { base, index } => {
                self.lower_expr(base);
                self.lower_expr(index);
                self.emit(Instr::GetIndex);
            }
            ExprKind::OptionalIndex { base, index } => {
                self.lower_expr(base);
                self.emit(Instr::Dup);
                let jump_idx = self.emit_placeholder();
                self.emit(Instr::JumpIfNull(0));
                self.lower_expr(index);
                self.emit(Instr::Call {
                    name: runtime_tooling::OPTIONAL_INDEX.to_string(),
                    argc: 2,
                    kind: CallKind::Builtin,
                });
                self.patch_jump(jump_idx, self.code.len());
            }
            ExprKind::StructLit { name, fields } => {
                let mut field_names = Vec::new();
                for field in fields {
                    self.lower_expr(&field.value);
                    field_names.push(field.name.name.clone());
                }
                self.lower_omitted_fields(&name.name, &mut field_names);
                self.emit(Instr::MakeStruct {
                    name: self.qualify_struct_name(&name.name),
                    fields: field_names,
                });
            }
            ExprKind::ListLit(items) => {
                for item in items {
                    self.lower_expr(item);
                }
                self.emit(Instr::MakeList { len: items.len() });
            }
            ExprKind::MapLit(pairs) => {
                for (key, value) in pairs {
                    self.lower_expr(key);
                    self.lower_expr(value);
                }
                self.emit(Instr::MakeMap { len: pairs.len() });
            }
            ExprKind::InterpString(parts) => {
                for part in parts {
                    match part {
                        crate::ast::InterpPart::Text(text) => {
                            self.emit(Instr::Push(Const::String(text.clone())));
                        }
                        crate::ast::InterpPart::Expr(expr) => {
                            self.lower_expr(expr);
                        }
                    }
                }
                self.emit(Instr::InterpString { parts: parts.len() });
            }
            ExprKind::Coalesce { left, right } => {
                self.lower_expr(left);
                self.emit(Instr::Dup);
                let jump_else = self.emit_placeholder();
                self.emit(Instr::JumpIfNull(0));
                let jump_end = self.emit_placeholder();
                self.emit(Instr::Jump(0));
                self.patch_jump(jump_else, self.code.len());
                self.emit(Instr::Pop);
                self.lower_expr(right);
                self.patch_jump(jump_end, self.code.len());
            }
            ExprKind::BangChain { expr, error } => {
                self.lower_expr(expr);
                if let Some(error) = error {
                    self.lower_expr(error);
                    self.emit(Instr::Bang { has_error: true });
                } else {
                    self.emit(Instr::Bang { has_error: false });
                }
            }
            ExprKind::Box { expr } => {
                self.lower_expr(expr);
                self.emit(Instr::MakeBox);
            }
            ExprKind::Spawn { block } => {
                let captured = self.capture_locals();
                let spawn_name = self.next_spawn_name();
                let mut builder = FuncBuilder::new(
                    self.module_id,
                    spawn_name.clone(),
                    None,
                    &self.config_names,
                    &self.enum_names,
                    &self.enum_variant_names,
                    &self.imported_names,
                    &self.builtin_names,
                    &self.modules,
                    &self.import_items,
                    &self.import_assets,
                    self.fn_decls.clone(),
                    self.module_fn_decls.clone(),
                    self.module_type_decls.clone(),
                    self.default_helpers.clone(),
                    self.std_error_module_id,
                );
                for (name, _) in &captured {
                    let ident = Ident {
                        name: name.clone(),
                        span: Span::default(),
                    };
                    builder.declare_param(&ident);
                }
                builder.lower_block(block);
                builder.emit(Instr::Return);
                builder.ensure_return();
                let (func, errors, extra) = builder.finish();
                if let Some(func) = func {
                    self.extra_functions.push(func);
                }
                self.errors.extend(errors);
                self.extra_functions.extend(extra);
                for (_, slot) in &captured {
                    self.emit(Instr::LoadLocal(*slot));
                }
                self.emit(Instr::Spawn {
                    name: spawn_name,
                    argc: captured.len(),
                });
            }
            ExprKind::HtmlIf {
                cond,
                then_children,
                else_if,
                else_children,
            } => {
                self.lower_html_if_expr(cond, then_children, else_if, else_children);
            }
            ExprKind::HtmlFor {
                pat,
                iter,
                body_children,
            } => {
                self.lower_html_for_expr(pat, iter, body_children);
            }
            ExprKind::Await { expr } => {
                self.lower_expr(expr);
                self.emit(Instr::Await);
            }
        }
    }

    fn should_use_html_tag_builtin(&self, name: &str) -> bool {
        should_use_html_tag_builtin(
            name,
            false,
            self.fn_decls.contains_key(name),
            self.config_names.contains(name),
            self.imported_names.contains(name) || name == "input",
        )
    }

    fn canonical_function_decl(&self, name: &str) -> Option<FnDecl> {
        let (module_id, raw_name) = name.strip_prefix('m')?.split_once("::")?;
        let module_id: ModuleId = module_id.parse().ok()?;
        self.module_fn_decls.get(&module_id)?.get(raw_name).cloned()
    }

    fn resolve_imported_function_name(&self, name: &str) -> Option<String> {
        let link = self.import_items.get(name)?;
        if !is_callable_export(&link.exports, name) {
            return None;
        }
        Some(canonical_function_name(link.id, name))
    }

    fn resolve_imported_function_decl(&self, name: &str) -> Option<(String, FnDecl)> {
        let link = self.import_items.get(name)?;
        if !is_callable_export(&link.exports, name) {
            return None;
        }
        let decl = self.module_fn_decls.get(&link.id)?.get(name)?.clone();
        Some((canonical_function_name(link.id, name), decl))
    }

    fn resolve_module_member_function_decl(
        &self,
        module_name: &str,
        function_name: &str,
    ) -> Option<(String, FnDecl)> {
        let module = self.modules.get(module_name)?;
        if !is_callable_export(&module.exports, function_name) {
            return None;
        }
        let decl = self
            .module_fn_decls
            .get(&module.id)?
            .get(function_name)?
            .clone();
        Some((canonical_function_name(module.id, function_name), decl))
    }

    fn lower_html_tag_builtin_call(&mut self, tag: &str, args: &[crate::ast::CallArg]) {
        let Some(kind) = html_tags::tag_kind(tag) else {
            self.errors
                .push(format!("unknown html tag builtin {}", tag));
            return;
        };
        if let Some(message) = self.validate_html_tag_named_args(args) {
            self.errors.push(message.to_string());
            return;
        }

        let max = match kind {
            HtmlTagKind::Normal => 2usize,
            HtmlTagKind::Void => 1usize,
        };
        if args.len() > max {
            self.errors.push(format!(
                "html tag {} expects at most {} arguments, got {}",
                tag,
                max,
                args.len()
            ));
        }
        self.emit(Instr::Push(Const::String(tag.to_string())));
        if let Some(attrs) = args.get(0) {
            self.lower_expr(&attrs.value);
        } else {
            self.emit(Instr::MakeMap { len: 0 });
        }
        if matches!(kind, HtmlTagKind::Normal) {
            if let Some(children) = args.get(1) {
                self.lower_expr(&children.value);
            } else {
                self.emit(Instr::MakeList { len: 0 });
            }
        } else {
            if args.get(1).is_some() {
                self.errors
                    .push(format!("void html tag {} does not accept children", tag));
            }
            self.emit(Instr::MakeList { len: 0 });
        }
        self.emit(Instr::Call {
            name: "html.node".to_string(),
            argc: 3,
            kind: CallKind::Builtin,
        });
    }

    fn validate_html_tag_named_args(&self, args: &[crate::ast::CallArg]) -> Option<&'static str> {
        validate_named_args_for_phase(args, CanonicalizationPhase::Lowering)
    }

    fn lower_non_callable_target(&mut self, callee: &Expr, args: &[crate::ast::CallArg]) {
        // Preserve call evaluation order (callee first, then arguments) and emit
        // a deterministic runtime failure instead of lowering-time placeholder errors.
        self.lower_expr(callee);
        self.emit(Instr::Pop);
        for arg in args {
            self.lower_expr(&arg.value);
            self.emit(Instr::Pop);
        }
        self.emit(Instr::RuntimeError(
            "call target is not callable".to_string(),
        ));
    }

    fn query_type_arg_name_for_builtin(&self, ty: &TypeRef) -> Option<String> {
        match &ty.kind {
            TypeRefKind::Simple(ident) => ident
                .name
                .rsplit('.')
                .next()
                .map(std::string::ToString::to_string),
            _ => None,
        }
    }

    /// A call to a builtin that names arguments (RFC 0023): the values are evaluated in the order
    /// written, then pushed in the builtin's declared order with `null` for a skipped optional.
    fn lower_builtin_call_with_names(&mut self, qualified: &str, args: &[crate::ast::CallArg]) {
        let written: Vec<Option<&str>> = args
            .iter()
            .map(|arg| arg.name.as_ref().map(|ident| ident.name.as_str()))
            .collect();
        let plan = match crate::builtin_sigs::plan_builtin_call(qualified, &written) {
            Some(Ok(plan)) => plan,
            Some(Err(errors)) => {
                self.errors
                    .push(format!("invalid arguments for {qualified}: {errors:?}"));
                return;
            }
            None => {
                self.errors
                    .push(format!("{qualified} does not take named arguments"));
                return;
            }
        };
        let slots: Vec<usize> = args.iter().map(|_| self.declare_temp()).collect();
        for (arg, slot) in args.iter().zip(&slots) {
            self.lower_expr(&arg.value);
            self.emit(Instr::StoreLocal(*slot));
        }
        for source in &plan.order {
            match source {
                Some(idx) => self.emit(Instr::LoadLocal(slots[*idx])),
                None => self.emit(Instr::Push(Const::Null)),
            }
        }
        self.emit(Instr::Call {
            name: qualified.to_string(),
            argc: plan.order.len(),
            kind: CallKind::Builtin,
        });
    }

    fn lower_call_with_defaults(
        &mut self,
        name: &str,
        decl: &FnDecl,
        args: &[crate::ast::CallArg],
    ) {
        let param_count = decl.params.len();
        if args.is_empty() && param_count == 0 {
            self.emit(Instr::Call {
                name: name.to_string(),
                argc: 0,
                kind: CallKind::Function,
            });
            return;
        }

        let uses_named = args.iter().any(|arg| arg.name.is_some());
        let has_defaults = decl.params.iter().any(|param| param.default.is_some());
        if !uses_named && !has_defaults && args.len() == param_count {
            for arg in args {
                self.lower_expr(&arg.value);
            }
            self.emit(Instr::Call {
                name: name.to_string(),
                argc: args.len(),
                kind: CallKind::Function,
            });
            return;
        }

        let param_specs: Vec<ParamSpec<'_>> = decl
            .params
            .iter()
            .map(|param| ParamSpec {
                name: &param.name.name,
                has_default: param.default.is_some(),
            })
            .collect();
        let arg_specs: Vec<CallArgSpec<'_>> = args
            .iter()
            .map(|arg| CallArgSpec {
                name: arg.name.as_ref().map(|ident| ident.name.as_str()),
            })
            .collect();
        let (plan, bind_errors) = bind_call_args(&param_specs, &arg_specs);
        for err in bind_errors {
            match err {
                CallBindError::UnknownArgument(arg) => {
                    self.errors
                        .push(format!("unknown argument {} for {}", arg, name));
                }
                CallBindError::DuplicateArgument(param) => {
                    self.errors
                        .push(format!("duplicate argument {} for {}", param, name));
                }
                CallBindError::TooManyArguments => {
                    self.errors.push(format!("too many arguments for {}", name));
                }
            }
        }

        let mut param_slots = Vec::with_capacity(param_count);
        for _ in 0..param_count {
            param_slots.push(self.declare_temp());
        }

        for (arg, slot_idx) in args.iter().zip(plan.arg_to_param.iter()) {
            self.lower_expr(&arg.value);
            if let Some(idx) = slot_idx {
                self.emit(Instr::StoreLocal(param_slots[*idx]));
            } else {
                self.emit(Instr::Pop);
            }
        }

        for (idx, param) in decl.params.iter().enumerate() {
            match plan.param_bindings.get(idx) {
                Some(ParamBinding::Arg(_)) => {}
                Some(ParamBinding::Default) => {
                    let helper = self.ensure_default_helper(name, idx, decl, param);
                    for prev in 0..idx {
                        self.emit(Instr::LoadLocal(param_slots[prev]));
                    }
                    self.emit(Instr::Call {
                        name: helper,
                        argc: idx,
                        kind: CallKind::Function,
                    });
                    self.emit(Instr::StoreLocal(param_slots[idx]));
                }
                Some(ParamBinding::MissingRequired) | None => {
                    self.errors
                        .push(format!("missing argument {} for {}", param.name.name, name));
                    self.emit(Instr::Push(Const::Null));
                    self.emit(Instr::StoreLocal(param_slots[idx]));
                }
            }
        }

        for slot in &param_slots {
            self.emit(Instr::LoadLocal(*slot));
        }
        self.emit(Instr::Call {
            name: name.to_string(),
            argc: param_count,
            kind: CallKind::Function,
        });
    }

    fn ensure_default_helper(
        &mut self,
        func_name: &str,
        param_index: usize,
        decl: &FnDecl,
        param: &crate::ast::Param,
    ) -> String {
        let key = (func_name.to_string(), param.name.name.clone());
        if let Some(existing) = self.default_helpers.borrow().get(&key) {
            return existing.clone();
        }
        let helper_name = format!(
            "__default::m{}::{}::{}",
            self.module_id, func_name, param.name.name
        );
        self.default_helpers
            .borrow_mut()
            .insert(key, helper_name.clone());
        let mut builder = FuncBuilder::new(
            self.module_id,
            helper_name.clone(),
            Some(canonicalize_predicate_names_in_type_ref(
                &param.ty,
                self.module_id,
                &self.import_items,
                self.fn_decls.as_ref(),
            )),
            &self.config_names,
            &self.enum_names,
            &self.enum_variant_names,
            &self.imported_names,
            &self.builtin_names,
            &self.modules,
            &self.import_items,
            &self.import_assets,
            self.fn_decls.clone(),
            self.module_fn_decls.clone(),
            self.module_type_decls.clone(),
            self.default_helpers.clone(),
            self.std_error_module_id,
        );
        for param in decl.params.iter().take(param_index) {
            builder.declare_param(&param.name);
        }
        if let Some(default) = &param.default {
            builder.lower_expr(default);
        } else {
            builder.emit(Instr::Push(Const::Null));
        }
        builder.emit(Instr::Return);
        builder.ensure_return();
        let (func, errors, extra) = builder.finish();
        if let Some(func) = func {
            self.extra_functions.push(func);
        }
        self.errors.extend(errors);
        self.extra_functions.extend(extra);
        helper_name
    }

    fn const_from_lit(&self, lit: &Literal) -> Const {
        match lit {
            Literal::Int(v) => Const::Int(*v),
            Literal::Float(v) => Const::Float(*v),
            Literal::Bool(v) => Const::Bool(*v),
            Literal::String(v) => Const::String(v.clone()),
            Literal::Null => Const::Null,
        }
    }

    fn lower_imported_asset(&mut self, name: &str) -> bool {
        let Some(asset) = self.import_assets.get(name).cloned() else {
            return false;
        };
        self.lower_imported_asset_value(&asset.value);
        true
    }

    fn lower_imported_asset_value(&mut self, value: &ImportedAssetValue) {
        match value {
            ImportedAssetValue::Markdown(text) => {
                self.emit(Instr::Push(Const::String(text.clone())));
            }
            ImportedAssetValue::Json(json) => self.lower_json_const(json),
            ImportedAssetValue::Web(asset) => {
                self.emit(Instr::Push(Const::String(asset.url.clone())));
                self.emit(Instr::Push(Const::String(asset.integrity.clone())));
                self.emit(Instr::Push(Const::String(asset.text.clone())));
                self.emit(Instr::MakeStruct {
                    name: crate::runtime_assets::WEB_ASSET_TYPE.to_string(),
                    fields: vec![
                        "url".to_string(),
                        "integrity".to_string(),
                        "text".to_string(),
                    ],
                });
            }
        }
    }

    fn lower_json_const(&mut self, json: &rt_json::JsonValue) {
        match json {
            rt_json::JsonValue::Null => self.emit(Instr::Push(Const::Null)),
            rt_json::JsonValue::Bool(v) => self.emit(Instr::Push(Const::Bool(*v))),
            rt_json::JsonValue::Int(v) => self.emit(Instr::Push(Const::Int(*v))),
            rt_json::JsonValue::Number(v) => {
                if v.fract() == 0.0 {
                    self.emit(Instr::Push(Const::Int(*v as i64)));
                } else {
                    self.emit(Instr::Push(Const::Float(*v)));
                }
            }
            rt_json::JsonValue::String(text) => {
                self.emit(Instr::Push(Const::String(text.clone())));
            }
            rt_json::JsonValue::Array(items) => {
                for item in items {
                    self.lower_json_const(item);
                }
                self.emit(Instr::MakeList { len: items.len() });
            }
            rt_json::JsonValue::Object(items) => {
                for (key, value) in items {
                    self.emit(Instr::Push(Const::String(key.clone())));
                    self.lower_json_const(value);
                }
                self.emit(Instr::MakeMap { len: items.len() });
            }
        }
    }
}

fn force_html_input_tag_call(name: &str, args: &[crate::ast::CallArg]) -> bool {
    if name != "input" {
        return false;
    }
    args.iter()
        .any(|arg| arg.name.is_some() || arg.is_block_sugar)
        || matches!(
            args.first().map(|arg| &arg.value.kind),
            Some(crate::ast::ExprKind::MapLit(_))
        )
}
