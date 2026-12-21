use crate::i18n::{FUSE_I18N_INTERNAL, FUSE_I18N_WRONG_CONTEXT};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::ast::{
    Block, CallArg, Capability, Expr, ExprKind, Item, Literal, Pattern, PatternKind, Program,
    RouteDecl, Stmt, StmtKind,
};
use crate::callbind::{CallArgSpec, CallBindError, ParamSpec, bind_call_args};
use crate::diag::Diagnostics;
use crate::frontend::html_shorthand::{CanonicalizationPhase, validate_named_args_for_phase};
use crate::frontend::html_tag_builtin::should_use_html_tag_builtin;
use crate::html_tags::{self, HtmlTagKind};
/// Type of the value a `.css`/`.js`/`.mjs`/`.svg` import evaluates to (RFC 0024).
pub(crate) const WEB_ASSET_TYPE: &str = crate::runtime_assets::WEB_ASSET_TYPE;

use crate::loader::{ImportedAsset, ImportedAssetKind, ModuleId, ModuleLink, ModuleMap};
use crate::refinement::{
    NumberLiteral, RefinementConstraint, base_is_string_like, parse_constraints,
};
use crate::span::Span;

use super::symbols::ModuleSymbols;
use super::types::{FnSig, ParamSig, Ty, TypeParamSig};

const TYPED_QUERY_CALL_DIAG_CODE: &str = "FUSE_TYPED_QUERY_CALL";
const TYPED_QUERY_TYPE_ARG_DIAG_CODE: &str = "FUSE_TYPED_QUERY_TYPE_ARG";
const TYPED_QUERY_SELECT_DIAG_CODE: &str = "FUSE_TYPED_QUERY_SELECT";
const TYPED_QUERY_FIELD_MISMATCH_DIAG_CODE: &str = "FUSE_TYPED_QUERY_FIELD_MISMATCH";
const FUSE_JOIN_TYPE_MISMATCH: &str = "FUSE_JOIN_TYPE_MISMATCH";
const FUSE_JOIN_UNKNOWN_COLUMN: &str = "FUSE_JOIN_UNKNOWN_COLUMN";
const FUSE_JOIN_UNSUPPORTED_TYPE: &str = "FUSE_JOIN_UNSUPPORTED_TYPE";
const FUSE_AGG_TYPE_MISMATCH: &str = "FUSE_AGG_TYPE_MISMATCH";
const FUSE_RAW_QUERY_UNANNOTATED: &str = "FUSE_RAW_QUERY_UNANNOTATED";
const FUSE_RAW_QUERY_NO_JUSTIFICATION: &str = "FUSE_RAW_QUERY_NO_JUSTIFICATION";
const FUSE_RAW_QUERY_AVOIDABLE: &str = "FUSE_RAW_QUERY_AVOIDABLE";
const FUSE_SLOT_MISSING: &str = "FUSE_SLOT_MISSING";
const FUSE_SLOT_UNKNOWN: &str = "FUSE_SLOT_UNKNOWN";
const FUSE_SLOT_TYPE_MISMATCH: &str = "FUSE_SLOT_TYPE_MISMATCH";
const FUSE_COMPONENT_CAPABILITY_MISSING: &str = "FUSE_COMPONENT_CAPABILITY_MISSING";
const FUSE_COMPONENT_WRONG_CONTEXT: &str = "FUSE_COMPONENT_WRONG_CONTEXT";
const FUSE_IMPL_DUPLICATE: &str = "FUSE_IMPL_DUPLICATE";
const FUSE_IMPL_INCOMPLETE: &str = "FUSE_IMPL_INCOMPLETE";
const FUSE_IMPL_SIGNATURE_MISMATCH: &str = "FUSE_IMPL_SIGNATURE_MISMATCH";
const FUSE_IMPL_ORPHAN: &str = "FUSE_IMPL_ORPHAN";
const FUSE_INTERFACE_NOT_A_TYPE: &str = "FUSE_INTERFACE_NOT_A_TYPE";
const FUSE_INTERFACE_DYNAMIC_USE: &str = "FUSE_INTERFACE_DYNAMIC_USE";
const FUSE_GENERIC_DUPLICATE_TYPE_PARAM: &str = "FUSE_GENERIC_DUPLICATE_TYPE_PARAM";
const FUSE_GENERIC_CALL_TYPE_ARG: &str = "FUSE_GENERIC_CALL_TYPE_ARG";
const FUSE_GENERIC_INFERENCE: &str = "FUSE_GENERIC_INFERENCE";
const FUSE_CALL_UNKNOWN_ARGUMENT: &str = "FUSE_CALL_UNKNOWN_ARGUMENT";
const FUSE_FUNCTION_AS_VALUE: &str = "FUSE_FUNCTION_AS_VALUE";
const FUSE_CALL_DUPLICATE_ARGUMENT: &str = "FUSE_CALL_DUPLICATE_ARGUMENT";
const FUSE_CALL_POSITIONAL_AFTER_NAMED: &str = "FUSE_CALL_POSITIONAL_AFTER_NAMED";
const FUSE_WHERE_UNKNOWN_INTERFACE: &str = "FUSE_WHERE_UNKNOWN_INTERFACE";
const FUSE_WHERE_MULTI_CONSTRAINT: &str = "FUSE_WHERE_MULTI_CONSTRAINT";
const FUSE_FORM_BODY_CONFLICT: &str = "FUSE_FORM_BODY_CONFLICT";
const FUSE_FORM_UNSUPPORTED_TYPE: &str = "FUSE_FORM_UNSUPPORTED_TYPE";
const FUSE_HTMX_WRONG_CONTEXT: &str = "FUSE_HTMX_WRONG_CONTEXT";
const FUSE_EXIT_CONTEXT: &str = "FUSE_EXIT_CONTEXT";
/// Builtin error domain of `fs.read` and `fs.write`.
const FS_ERROR: &str = "fs.error";
const HTTP_ERROR: &str = "http.error";
const HTTP_RESPONSE: &str = "http.response";
const FUSE_ANNOTATION_WRONG_CONTEXT: &str = "FUSE_ANNOTATION_WRONG_CONTEXT";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TypedQuerySelectError {
    MissingSelect,
    EmptySelect,
    InvalidColumns,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InterfaceMethodKind {
    Instance,
    Associated,
}

#[derive(Clone, Debug)]
struct ResolvedImplMethod {
    sig: FnSig,
}

/// A fill of a slot typed by a type parameter, awaiting the call's type arguments.
struct DeferredSlotCheck {
    span: Span,
    name: String,
    slot_ty: Ty,
    value_ty: Ty,
}

/// Type arguments inferred at one generic call site.
pub(crate) struct InferredCall {
    pub scope: String,
    pub span: Span,
    pub type_args: Vec<Ty>,
    /// Set when the callee is a generic `impl` method.
    pub method: Option<MethodTarget>,
}

/// A generic `impl` method, as named by its declaration.
#[derive(Clone)]
pub(crate) struct MethodTarget {
    pub module_id: ModuleId,
    pub interface: String,
    pub target: String,
    pub method: String,
}

/// Names the body of an `impl` method among inferred calls.
pub(crate) fn impl_method_scope(interface: &str, target: &str, method: &str) -> String {
    format!("{interface}.{target}.{method}")
}

pub struct Checker<'a> {
    module_id: ModuleId,
    symbols: &'a ModuleSymbols,
    modules: &'a ModuleMap,
    module_maps: &'a HashMap<ModuleId, ModuleMap>,
    import_items: &'a HashMap<String, ModuleLink>,
    import_assets: &'a HashMap<String, ImportedAsset>,
    module_capabilities: &'a HashMap<ModuleId, HashSet<Capability>>,
    module_symbols: &'a HashMap<ModuleId, ModuleSymbols>,
    module_import_items: &'a HashMap<ModuleId, HashMap<String, ModuleLink>>,
    module_paths: &'a HashMap<ModuleId, PathBuf>,
    db_schema: &'a crate::sema::db_schema::DbSchema,
    diags: &'a mut Diagnostics,
    env: TypeEnv,
    fn_cache: HashMap<(ModuleId, String), FnSig>,
    current_return: Option<Ty>,
    /// Expected type for the next `check_expr` call; only `Ok(..)` / `Err(..)` and the
    /// expressions that forward it to their parts read it (RFC 0019).
    expected_hint: Option<Ty>,
    spawn_scope_markers: Vec<usize>,
    transaction_scope_depth: usize,
    in_migration_block: bool,
    in_html_context: bool,
    /// Set while checking a `route` or `test` body, where `process.exit` is rejected.
    exit_forbidden: Option<&'static str>,
    declared_capabilities: HashSet<Capability>,
    used_capabilities: HashSet<Capability>,
    /// Name of the function or component being checked, used to tell apart
    /// inferred calls that share a span across specialisations.
    inference_scope: String,
    inferred_calls: Vec<InferredCall>,
    /// Generic `impl` methods resolved by member access, keyed by member name.
    method_targets: HashMap<Span, MethodTarget>,
    /// Names of builtin members (`time.format`, `text.slice`, ...) the checker typed as functions,
    /// by span. A call through one of them takes positional arguments only (RFC 0023).
    builtin_member_calls: HashSet<Span>,
    /// Span of the callee being checked: the one place a function-typed expression is allowed.
    callee_span: Option<Span>,
    /// Type arguments bound by the most recent generic call.
    call_bindings: HashMap<String, Ty>,
    current_self_type: Option<Ty>,
    type_param_scopes: Vec<HashMap<String, Option<String>>>,
}

impl<'a> Checker<'a> {
    pub fn new(
        module_id: ModuleId,
        symbols: &'a ModuleSymbols,
        modules: &'a ModuleMap,
        module_maps: &'a HashMap<ModuleId, ModuleMap>,
        import_items: &'a HashMap<String, ModuleLink>,
        import_assets: &'a HashMap<String, ImportedAsset>,
        module_symbols: &'a HashMap<ModuleId, ModuleSymbols>,
        module_import_items: &'a HashMap<ModuleId, HashMap<String, ModuleLink>>,
        module_capabilities: &'a HashMap<ModuleId, HashSet<Capability>>,
        module_paths: &'a HashMap<ModuleId, PathBuf>,
        db_schema: &'a crate::sema::db_schema::DbSchema,
        diags: &'a mut Diagnostics,
    ) -> Self {
        let mut env = TypeEnv::new();
        env.insert_builtin("log");
        env.insert_builtin_with_ty(
            "env",
            Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "name".to_string(),
                    ty: Ty::String,
                    has_default: false,
                }],
                ret: Box::new(Ty::Option(Box::new(Ty::String))),
            }),
        );
        env.insert_builtin_with_ty(
            "env_int",
            Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "name".to_string(),
                    ty: Ty::String,
                    has_default: false,
                }],
                ret: Box::new(Ty::Option(Box::new(Ty::Int))),
            }),
        );
        env.insert_builtin_with_ty(
            "env_float",
            Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "name".to_string(),
                    ty: Ty::String,
                    has_default: false,
                }],
                ret: Box::new(Ty::Option(Box::new(Ty::Float))),
            }),
        );
        env.insert_builtin_with_ty(
            "env_bool",
            Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "name".to_string(),
                    ty: Ty::String,
                    has_default: false,
                }],
                ret: Box::new(Ty::Option(Box::new(Ty::Bool))),
            }),
        );
        env.insert_builtin("print");
        env.insert_builtin_with_ty(
            "input",
            Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "prompt".to_string(),
                    ty: Ty::String,
                    has_default: true,
                }],
                ret: Box::new(Ty::String),
            }),
        );
        env.insert_builtin("assert");
        env.insert_builtin_with_ty(
            "asset",
            Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "path".to_string(),
                    ty: Ty::String,
                    has_default: false,
                }],
                ret: Box::new(Ty::String),
            }),
        );
        env.insert_builtin("serve");
        env.insert_builtin("errors");
        let declared_capabilities = module_capabilities
            .get(&module_id)
            .cloned()
            .unwrap_or_default();
        Self {
            module_id,
            symbols,
            modules,
            module_maps,
            import_items,
            import_assets,
            module_capabilities,
            module_symbols,
            module_import_items,
            module_paths,
            db_schema,
            diags,
            env,
            fn_cache: HashMap::new(),
            current_return: None,
            expected_hint: None,
            spawn_scope_markers: Vec::new(),
            transaction_scope_depth: 0,
            in_migration_block: false,
            in_html_context: false,
            exit_forbidden: None,
            declared_capabilities,
            used_capabilities: HashSet::new(),
            inference_scope: String::new(),
            inferred_calls: Vec::new(),
            method_targets: HashMap::new(),
            builtin_member_calls: HashSet::new(),
            callee_span: None,
            call_bindings: HashMap::new(),
            current_self_type: None,
            type_param_scopes: vec![HashMap::new()],
        }
    }

    pub fn check_program(&mut self, program: &Program) {
        for item in &program.items {
            match item {
                Item::Fn(decl) => self.check_fn_decl(decl),
                Item::Component(decl) => self.check_component_decl(decl),
                Item::Config(decl) => self.check_config_decl(decl),
                Item::Service(decl) => self.check_service_decl(decl),
                Item::App(decl) => {
                    self.env.push();
                    let prev_html = self.in_html_context;
                    self.in_html_context = true;
                    let _ = self.check_block(&decl.body);
                    self.in_html_context = prev_html;
                    self.env.pop();
                }
                Item::Test(decl) => {
                    self.env.push();
                    self.exit_forbidden = Some("test blocks");
                    let _ = self.check_block(&decl.body);
                    self.exit_forbidden = None;
                    self.env.pop();
                }
                Item::Migration(decl) => {
                    self.env.push();
                    self.in_migration_block = true;
                    let _ = self.check_block(&decl.body);
                    self.in_migration_block = false;
                    self.env.pop();
                }
                Item::Type(decl) => self.check_type_decl(decl),
                Item::Enum(decl) => self.check_enum_decl(decl),
                Item::Interface(decl) => self.check_interface_decl(decl),
                Item::Impl(decl) => self.check_impl_decl(decl),
                Item::Import(_) => {}
            }
        }
    }

    pub(crate) fn take_inferred_calls(&mut self) -> Vec<InferredCall> {
        std::mem::take(&mut self.inferred_calls)
    }

    pub fn used_capabilities(&self) -> &HashSet<Capability> {
        &self.used_capabilities
    }

    fn push_type_param_scope(&mut self) {
        self.type_param_scopes.push(HashMap::new());
    }

    fn pop_type_param_scope(&mut self) {
        if self.type_param_scopes.len() > 1 {
            self.type_param_scopes.pop();
        }
    }

    fn lookup_type_param_bound(&self, name: &str) -> Option<Option<String>> {
        for scope in self.type_param_scopes.iter().rev() {
            if let Some(bound) = scope.get(name) {
                return Some(bound.clone());
            }
        }
        None
    }

    fn with_ast_type_params<T, F>(
        &mut self,
        type_params: &[crate::ast::TypeParam],
        where_clause: &[crate::ast::WhereConstraint],
        f: F,
    ) -> T
    where
        F: FnOnce(&mut Self, Vec<TypeParamSig>) -> T,
    {
        self.push_type_param_scope();
        let resolved = self.declare_ast_type_params(type_params, where_clause);
        let out = f(self, resolved);
        self.pop_type_param_scope();
        out
    }

    fn with_ref_type_params<T, F>(
        &mut self,
        module_id: ModuleId,
        type_params: &[super::symbols::TypeParamRef],
        where_clause: &[super::symbols::WhereConstraintRef],
        f: F,
    ) -> T
    where
        F: FnOnce(&mut Self, Vec<TypeParamSig>) -> T,
    {
        self.push_type_param_scope();
        let resolved = self.declare_ref_type_params(module_id, type_params, where_clause);
        let out = f(self, resolved);
        self.pop_type_param_scope();
        out
    }

    fn declare_ast_type_params(
        &mut self,
        type_params: &[crate::ast::TypeParam],
        where_clause: &[crate::ast::WhereConstraint],
    ) -> Vec<TypeParamSig> {
        let mut resolved = Vec::new();
        let mut index = HashMap::new();
        for param in type_params {
            let name = param.name.name.clone();
            if self
                .type_param_scopes
                .last()
                .is_some_and(|scope| scope.contains_key(&name))
            {
                self.diags.error_with_code(
                    param.span,
                    FUSE_GENERIC_DUPLICATE_TYPE_PARAM,
                    format!("duplicate type parameter {}", name),
                );
                continue;
            }
            index.insert(name.clone(), resolved.len());
            self.type_param_scopes
                .last_mut()
                .expect("type param scope should exist")
                .insert(name.clone(), None);
            resolved.push(TypeParamSig {
                name,
                interface_bound: None,
            });
        }
        for constraint in where_clause {
            let name = constraint.type_param.name.clone();
            let existing = self
                .type_param_scopes
                .last()
                .and_then(|scope| scope.get(&name))
                .cloned();
            let Some(bound) = existing else {
                self.diags.error(
                    constraint.type_param.span,
                    format!("unknown type parameter {} in where clause", name),
                );
                continue;
            };
            if bound.is_some() {
                self.diags.error_with_code(
                    constraint.span,
                    FUSE_WHERE_MULTI_CONSTRAINT,
                    format!(
                        "type parameter {} already has an interface constraint",
                        name
                    ),
                );
                continue;
            }
            if self
                .interface_info_in_scope(&constraint.interface.name)
                .is_none()
            {
                self.diags.error_with_code(
                    constraint.interface.span,
                    FUSE_WHERE_UNKNOWN_INTERFACE,
                    format!("unknown interface {}", constraint.interface.name),
                );
                continue;
            }
            if let Some(bound) = self
                .type_param_scopes
                .last_mut()
                .and_then(|scope| scope.get_mut(&name))
            {
                *bound = Some(constraint.interface.name.clone());
            }
            if let Some(idx) = index.get(&name) {
                resolved[*idx].interface_bound = Some(constraint.interface.name.clone());
            }
        }
        resolved
    }

    fn declare_ref_type_params(
        &mut self,
        module_id: ModuleId,
        type_params: &[super::symbols::TypeParamRef],
        where_clause: &[super::symbols::WhereConstraintRef],
    ) -> Vec<TypeParamSig> {
        let mut resolved = Vec::new();
        let mut index = HashMap::new();
        for param in type_params {
            if self
                .type_param_scopes
                .last()
                .is_some_and(|scope| scope.contains_key(&param.name))
            {
                self.diags.error_with_code(
                    param.span,
                    FUSE_GENERIC_DUPLICATE_TYPE_PARAM,
                    format!("duplicate type parameter {}", param.name),
                );
                continue;
            }
            index.insert(param.name.clone(), resolved.len());
            self.type_param_scopes
                .last_mut()
                .expect("type param scope should exist")
                .insert(param.name.clone(), None);
            resolved.push(TypeParamSig {
                name: param.name.clone(),
                interface_bound: None,
            });
        }
        for constraint in where_clause {
            let existing = self
                .type_param_scopes
                .last()
                .and_then(|scope| scope.get(&constraint.type_param))
                .cloned();
            let Some(bound) = existing else {
                self.diags.error(
                    constraint.span,
                    format!(
                        "unknown type parameter {} in where clause",
                        constraint.type_param
                    ),
                );
                continue;
            };
            if bound.is_some() {
                self.diags.error_with_code(
                    constraint.span,
                    FUSE_WHERE_MULTI_CONSTRAINT,
                    format!(
                        "type parameter {} already has an interface constraint",
                        constraint.type_param
                    ),
                );
                continue;
            }
            if self
                .interface_info_in(module_id, &constraint.interface)
                .is_none()
            {
                self.diags.error_with_code(
                    constraint.span,
                    FUSE_WHERE_UNKNOWN_INTERFACE,
                    format!("unknown interface {}", constraint.interface),
                );
                continue;
            }
            if let Some(bound) = self
                .type_param_scopes
                .last_mut()
                .and_then(|scope| scope.get_mut(&constraint.type_param))
            {
                *bound = Some(constraint.interface.clone());
            }
            if let Some(idx) = index.get(&constraint.type_param) {
                resolved[*idx].interface_bound = Some(constraint.interface.clone());
            }
        }
        resolved
    }

    /// A top-level `fn` or `type` named `Ok` / `Err` hides the result constructor (RFC 0019).
    fn warn_result_ctor_shadow(&mut self, name: &crate::ast::Ident, kind: &str) {
        if matches!(name.name.as_str(), "Ok" | "Err") {
            self.diags.warning(
                name.span,
                format!(
                    "{kind} `{}` shadows the `{}(...)` Result constructor in this module",
                    name.name, name.name
                ),
            );
        }
    }

    fn check_type_decl(&mut self, decl: &crate::ast::TypeDecl) {
        self.warn_result_ctor_shadow(&decl.name, "type");
        for field in &decl.fields {
            let field_ty = self.resolve_type_ref(&field.ty);
            if let Some(default) = &field.default {
                let value_ty = self.check_expr(default);
                if !self.is_assignable(&value_ty, &field_ty) {
                    self.type_mismatch(default.span, &field_ty, &value_ty);
                }
            }
        }
    }

    fn check_enum_decl(&mut self, decl: &crate::ast::EnumDecl) {
        for variant in &decl.variants {
            for ty in &variant.payload {
                let _ = self.resolve_type_ref(ty);
            }
        }
    }

    fn check_interface_decl(&mut self, decl: &crate::ast::InterfaceDecl) {
        let prev_self = self.current_self_type.clone();
        self.current_self_type = Some(Ty::SelfType);
        for member in &decl.members {
            self.with_ast_type_params(&member.type_params, &member.where_clause, |this, _| {
                for param in &member.params {
                    let param_ty = this.resolve_type_ref(&param.ty);
                    if let Some(default) = &param.default {
                        let value_ty = this.check_expr(default);
                        if !this.is_assignable(&value_ty, &param_ty) {
                            this.type_mismatch(default.span, &param_ty, &value_ty);
                        }
                    }
                }
                if let Some(ret) = &member.ret {
                    let resolved = this.resolve_type_ref(ret);
                    this.validate_return_error_domains(
                        ret.span,
                        &resolved,
                        "interface member return type",
                    );
                }
            });
        }
        self.current_self_type = prev_self;
    }

    fn check_impl_decl(&mut self, decl: &crate::ast::ImplDecl) {
        let interface_info = self.interface_info_in_scope(&decl.interface.name).cloned();
        if interface_info.is_none() {
            self.diags.error(
                decl.interface.span,
                format!("unknown interface {}", decl.interface.name),
            );
        }
        let Some((target_ty, target_owner)) = self.resolve_impl_target(&decl.target) else {
            return;
        };
        self.check_impl_duplicate(decl);
        self.check_impl_orphan(decl, target_owner);

        let mut methods_by_name: HashMap<String, &crate::ast::FnDecl> = HashMap::new();
        for method in &decl.methods {
            if methods_by_name
                .insert(method.name.name.clone(), method)
                .is_some()
            {
                self.diags.error(
                    method.name.span,
                    format!(
                        "duplicate method {} in impl {} for {}",
                        method.name.name, decl.interface.name, decl.target.name
                    ),
                );
            }
            let uses_self = self
                .impl_method_uses_self(
                    self.module_id,
                    &decl.interface.name,
                    &decl.target.name,
                    &method.name.name,
                )
                .unwrap_or(false);
            self.inference_scope =
                impl_method_scope(&decl.interface.name, &decl.target.name, &method.name.name);
            self.check_impl_method(method, target_ty.clone(), uses_self);
            self.inference_scope.clear();
        }

        let Some(interface_info) = interface_info else {
            return;
        };
        let interface_owner = self
            .interface_owner_in_scope(&decl.interface.name)
            .unwrap_or(self.module_id);
        for member in &interface_info.members {
            let Some(method) = methods_by_name.get(&member.name) else {
                self.diags.error_with_code(
                    decl.span,
                    FUSE_IMPL_INCOMPLETE,
                    format!(
                        "impl {} for {} is missing method {}",
                        decl.interface.name, decl.target.name, member.name
                    ),
                );
                continue;
            };
            let expected =
                self.resolve_interface_member_sig_for_target(interface_owner, member, &target_ty);
            let actual = self.resolve_impl_method_sig(method, &target_ty);
            if !self.fn_sig_matches(&expected, &actual) {
                self.diags.error_with_code(
                    method.span,
                    FUSE_IMPL_SIGNATURE_MISMATCH,
                    format!(
                        "impl method {} does not match interface {}",
                        method.name.name, decl.interface.name
                    ),
                );
            }
        }
    }

    fn check_impl_method(&mut self, decl: &crate::ast::FnDecl, target_ty: Ty, uses_self: bool) {
        let prev_self = self.current_self_type.clone();
        self.current_self_type = Some(target_ty.clone());
        self.with_ast_type_params(
            &decl.type_params,
            &decl.where_clause,
            |this, type_params| {
                let sig = this.resolve_fn_sig_scoped(decl, type_params);
                if let Some(ret) = &decl.ret {
                    this.validate_return_error_domains(
                        ret.span,
                        sig.ret.as_ref(),
                        "impl method return type",
                    );
                }
                let prev_return = this.current_return.replace(*sig.ret.clone());
                this.env.push();
                if uses_self {
                    this.insert_var("self", target_ty.clone(), false, decl.span);
                }
                for param in &sig.params {
                    this.insert_var(&param.name, param.ty.clone(), false, decl.span);
                }
                let body_hint = Some(*sig.ret.clone());
                let _ = this.check_block_expecting(&decl.body, body_hint.as_ref());
                this.check_body_yields_value(decl, sig.ret.as_ref());
                this.env.pop();
                this.current_return = prev_return;
            },
        );
        self.current_self_type = prev_self;
    }

    fn resolve_impl_method_sig(&mut self, decl: &crate::ast::FnDecl, target_ty: &Ty) -> FnSig {
        let prev_self = self.current_self_type.clone();
        self.current_self_type = Some(target_ty.clone());
        let sig = self.with_ast_type_params(
            &decl.type_params,
            &decl.where_clause,
            |this, type_params| this.resolve_fn_sig_scoped(decl, type_params),
        );
        self.current_self_type = prev_self;
        sig
    }

    fn resolve_interface_member_sig_for_target(
        &mut self,
        module_id: ModuleId,
        member: &super::symbols::InterfaceMemberInfo,
        target_ty: &Ty,
    ) -> FnSig {
        let prev_self = self.current_self_type.clone();
        self.current_self_type = Some(target_ty.clone());
        let sig = self.with_ref_type_params(
            module_id,
            &member.type_params,
            &member.where_clause,
            |this, type_params| {
                let params = member
                    .params
                    .iter()
                    .map(|param| ParamSig {
                        name: param.name.clone(),
                        ty: this.resolve_type_ref_in(module_id, &param.ty),
                        has_default: param.has_default,
                    })
                    .collect();
                let ret = member
                    .ret
                    .as_ref()
                    .map(|ty| this.resolve_type_ref_in(module_id, ty))
                    .unwrap_or(Ty::Unit);
                FnSig {
                    type_params,
                    params,
                    ret: Box::new(ret),
                }
            },
        );
        self.current_self_type = prev_self;
        sig
    }

    fn fn_sig_matches(&self, expected: &FnSig, actual: &FnSig) -> bool {
        if expected.type_params.len() != actual.type_params.len() {
            return false;
        }
        if !expected
            .type_params
            .iter()
            .zip(&actual.type_params)
            .all(|(left, right)| left.interface_bound == right.interface_bound)
        {
            return false;
        }
        if expected.params.len() != actual.params.len() {
            return false;
        }
        if expected.ret != actual.ret {
            return false;
        }
        expected
            .params
            .iter()
            .zip(&actual.params)
            .all(|(left, right)| {
                left.name == right.name
                    && left.ty == right.ty
                    && left.has_default == right.has_default
            })
    }

    fn check_config_decl(&mut self, decl: &crate::ast::ConfigDecl) {
        for field in &decl.fields {
            let field_ty = self.resolve_type_ref(&field.ty);
            let value_ty = self.check_expr(&field.value);
            if !self.is_assignable_with_refined(&value_ty, &field_ty) {
                self.type_mismatch(field.value.span, &field_ty, &value_ty);
            }
        }
    }

    fn check_service_decl(&mut self, decl: &crate::ast::ServiceDecl) {
        for route in &decl.routes {
            self.env.push();
            self.exit_forbidden = Some("route bodies");
            let prev_return = self.current_return.clone();
            let prev_html = self.in_html_context;
            let route_ret = self.resolve_type_ref(&route.ret_type);
            self.validate_return_error_domains(
                route.ret_type.span,
                &route_ret,
                "service route return type",
            );
            self.current_return = Some(route_ret);
            self.in_html_context = true;
            for (name, ty) in self.extract_route_params(route) {
                self.insert_var(&name, ty, false, route.span);
            }
            if let Some(body_ty) = &route.body_type {
                let ty = self.resolve_type_ref(body_ty);
                self.insert_var("body", ty, false, route.span);
            }
            if let Some(form_ty) = &route.form_type {
                // form and body are mutually exclusive
                if route.body_type.is_some() {
                    let span = route.form_span.unwrap_or(route.span);
                    self.diags.error_with_code(
                        span,
                        FUSE_FORM_BODY_CONFLICT,
                        "a route cannot declare both `form` and `body`",
                    );
                }
                // T in `form T` must be a declared struct type
                let type_name = match &form_ty.kind {
                    crate::ast::TypeRefKind::Simple(ident) => Some(ident.name.as_str()),
                    _ => None,
                };
                let is_declared_struct = type_name
                    .map(|n| self.symbols.types.contains_key(n))
                    .unwrap_or(false);
                if !is_declared_struct {
                    self.diags.error(
                        form_ty.span,
                        "`form T` requires T to be a declared struct type",
                    );
                } else if let Some(name) = type_name {
                    // Reject List fields and nested type fields
                    if let Some(type_info) = self.symbols.types.get(name) {
                        for field in &type_info.fields {
                            if !is_flat_form_field_type(&field.ty) {
                                self.diags.error_with_code(
                                    field.span,
                                    FUSE_FORM_UNSUPPORTED_TYPE,
                                    format!(
                                        "field `{}` has an unsupported type for `form`: nested types and List are not allowed",
                                        field.name
                                    ),
                                );
                            }
                        }
                    }
                }
                let ty = self.resolve_type_ref(form_ty);
                self.insert_var("form", ty, false, route.span);
            }
            let route_hint = self.current_return.clone();
            let _ = self.check_block_expecting(&route.body, route_hint.as_ref());
            self.current_return = prev_return;
            self.in_html_context = prev_html;
            self.exit_forbidden = None;
            self.env.pop();
        }
    }

    /// A function with a declared return type other than `Unit` must end in a value or a
    /// `return`: running off the end would produce `()`, which the AST backend returns as is and
    /// the native backend cannot represent as the declared type.
    fn check_body_yields_value(&mut self, decl: &crate::ast::FnDecl, ret: &Ty) {
        if decl.ret.is_none() || matches!(ret, Ty::Unit | Ty::Unknown) {
            return;
        }
        if block_can_end_without_value(&decl.body) {
            self.diags.error(
                decl.name.span,
                format!(
                    "function `{}` can end without returning a value of type {}; add a `return`",
                    decl.name.name, ret
                ),
            );
        }
    }

    fn check_fn_decl(&mut self, decl: &crate::ast::FnDecl) {
        self.warn_result_ctor_shadow(&decl.name, "function");
        self.inference_scope = decl.name.name.clone();
        self.with_ast_type_params(
            &decl.type_params,
            &decl.where_clause,
            |this, type_params| {
                let sig = this.resolve_fn_sig_scoped(decl, type_params);
                if let Some(ret) = &decl.ret {
                    this.validate_return_error_domains(
                        ret.span,
                        sig.ret.as_ref(),
                        "function return type",
                    );
                }
                let prev_html = this.in_html_context;
                this.current_return = Some(*sig.ret.clone());
                this.in_html_context = sig.ret.as_ref() == &Ty::Html;
                this.env.push();
                for param in &sig.params {
                    this.insert_var(&param.name, param.ty.clone(), false, decl.span);
                }
                let body_hint = Some(*sig.ret.clone());
                let _ = this.check_block_expecting(&decl.body, body_hint.as_ref());
                this.check_body_yields_value(decl, sig.ret.as_ref());
                this.env.pop();
                this.in_html_context = prev_html;
                this.current_return = None;
            },
        );
        self.inference_scope.clear();
    }

    fn check_component_decl(&mut self, decl: &crate::ast::ComponentDecl) {
        self.inference_scope = decl.name.name.clone();
        self.with_ast_type_params(&decl.type_params, &decl.where_clause, |this, _| {
            let prev_return = this.current_return.take();
            let prev_html = this.in_html_context;
            this.current_return = Some(Ty::Html);
            this.in_html_context = true;
            this.env.push();
            for param in &decl.params {
                let param_ty = this.resolve_type_ref(&param.ty);
                if let Some(default) = &param.default {
                    let value_ty = this.check_expr(default);
                    if !this.is_assignable(&value_ty, &param_ty) {
                        this.type_mismatch(default.span, &param_ty, &value_ty);
                    }
                }
                this.insert_var(&param.name.name, param_ty, false, param.span);
            }
            // Check slot declarations and expose them as a `slot` map binding.
            let mut slot_map_fields: Vec<(String, Ty)> = Vec::new();
            for slot in &decl.slots {
                let slot_ty = slot
                    .ty
                    .as_ref()
                    .map(|ty| this.resolve_type_ref(ty))
                    .unwrap_or(Ty::Unknown);
                if let Some(default) = &slot.default {
                    let def_ty = this.check_expr(default);
                    if !this.is_assignable(&def_ty, &slot_ty) && !slot_ty.is_unknown() {
                        this.type_mismatch(default.span, &slot_ty, &def_ty);
                    }
                }
                slot_map_fields.push((slot.name.name.clone(), slot_ty));
            }
            // Expose slots via a `slot` binding so `slot.header` resolves as
            // a member access on the `slot` value. Typed as Unknown so that all
            // member accesses succeed (the interpreter will supply the real value).
            if !slot_map_fields.is_empty() {
                this.insert_var("slot", Ty::Unknown, false, decl.span);
            }
            this.insert_var(
                "attrs",
                Ty::Map(Box::new(Ty::String), Box::new(Ty::String)),
                false,
                decl.span,
            );
            this.insert_var("children", Ty::List(Box::new(Ty::Html)), false, decl.span);
            let body_ty = this.check_block(&decl.body);
            if !this.is_assignable(&body_ty, &Ty::Html) && !body_ty.is_unknown() {
                this.diags.error(
                    decl.span,
                    format!("component body must return Html, got {}", body_ty),
                );
            }
            this.env.pop();
            this.current_return = prev_return;
            this.in_html_context = prev_html;
        });
        self.inference_scope.clear();
    }

    /// Resolves a callee to the component it names: (defining module, name, label).
    fn resolve_component(&self, callee: &Expr) -> Option<(ModuleId, String, String)> {
        match &callee.kind {
            ExprKind::Ident(ident) => {
                let name = ident.name.clone();
                if self.symbols.components.contains_key(&name) {
                    return Some((self.module_id, name.clone(), name));
                }
                let link = self.import_items.get(&name)?;
                link.exports
                    .components
                    .contains(&name)
                    .then(|| (link.id, name.clone(), name))
            }
            ExprKind::Member { base, name } => {
                let ExprKind::Ident(module) = &base.kind else {
                    return None;
                };
                let link = self.modules.get(&module.name)?;
                link.exports.components.contains(&name.name).then(|| {
                    let label = format!("{}.{}", module.name, name.name);
                    (link.id, name.name.clone(), label)
                })
            }
            _ => None,
        }
    }

    /// Check slot fills at a component call site.
    fn check_slot_fills(
        &mut self,
        span: Span,
        module_id: ModuleId,
        name: &str,
        component_name: &str,
        slot_fills: &[crate::ast::SlotFill],
    ) -> Vec<DeferredSlotCheck> {
        let mut deferred = Vec::new();
        // Look up the component's declared slots.
        let slot_decls = self.component_slot_decls(module_id, name);
        let mut provided: std::collections::HashSet<String> = std::collections::HashSet::new();
        for fill in slot_fills {
            let fill_name = &fill.name.name;
            let Some((_, slot_ty, _)) = slot_decls.iter().find(|(name, ..)| name == fill_name)
            else {
                self.diags.error_with_code(
                    fill.span,
                    FUSE_SLOT_UNKNOWN,
                    format!("component `{component_name}` has no slot named `{fill_name}`"),
                );
                let _ = self.check_expr(&fill.value);
                continue;
            };
            provided.insert(fill_name.clone());
            let value_ty = self.check_expr(&fill.value);
            if mentions_type_param(slot_ty) {
                deferred.push(DeferredSlotCheck {
                    span: fill.span,
                    name: fill_name.clone(),
                    slot_ty: slot_ty.clone(),
                    value_ty,
                });
            } else {
                self.check_slot_value(fill.span, fill_name, slot_ty, &value_ty);
            }
        }
        // Check for missing required slots.
        for (required, ..) in slot_decls.iter().filter(|(.., required)| *required) {
            if !provided.contains(required.as_str()) {
                self.diags.error_with_code(
                    span,
                    FUSE_SLOT_MISSING,
                    format!("component `{component_name}` requires slot `{required}` but it was not provided"),
                );
            }
        }
        deferred
    }

    /// Checks an argument of a builtin. Builtins such as `json.encode` and `log`
    /// accept literals mixing value types, so literal elements are checked one by
    /// one instead of being unified.
    fn check_dynamic_value(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::ListLit(items) => {
                for item in items {
                    self.check_dynamic_value(item);
                }
            }
            ExprKind::MapLit(pairs) => {
                for (key, value) in pairs {
                    self.check_dynamic_value(key);
                    self.check_dynamic_value(value);
                }
            }
            _ => {
                let _ = self.check_expr(expr);
            }
        }
    }

    fn check_slot_value(&mut self, span: Span, name: &str, slot_ty: &Ty, value_ty: &Ty) {
        if !slot_ty.is_unknown() && !value_ty.is_unknown() && !self.is_assignable(value_ty, slot_ty)
        {
            self.diags.error_with_code(
                span,
                FUSE_SLOT_TYPE_MISMATCH,
                format!("slot `{name}` expects {slot_ty}, got {value_ty}"),
            );
        }
    }

    /// Returns the slot declarations for a component: (name, type, required at call site).
    fn component_slot_decls(
        &mut self,
        module_id: ModuleId,
        component_name: &str,
    ) -> Vec<(String, Ty, bool)> {
        let symbols = if module_id == self.module_id {
            Some(self.symbols)
        } else {
            self.module_symbols.get(&module_id)
        };
        let Some(info) = symbols.and_then(|symbols| symbols.components.get(component_name)) else {
            return Vec::new();
        };
        let info = info.clone();
        let sig = symbols.and_then(|symbols| symbols.functions.get(component_name));
        let (type_params, where_clause) = sig
            .map(|sig| (sig.type_params.clone(), sig.where_clause.clone()))
            .unwrap_or_default();
        // Slot types may name the component's type parameters.
        self.with_ref_type_params(module_id, &type_params, &where_clause, |this, _| {
            info.slots
                .iter()
                .map(|slot| {
                    let ty = slot
                        .ty
                        .as_ref()
                        .map(|ty| this.resolve_type_ref_in(module_id, ty));
                    (
                        slot.name.clone(),
                        ty.unwrap_or(Ty::Unknown),
                        !slot.has_default,
                    )
                })
                .collect()
        })
    }

    fn resolve_fn_sig_scoped(
        &mut self,
        decl: &crate::ast::FnDecl,
        type_params: Vec<TypeParamSig>,
    ) -> FnSig {
        let params = decl
            .params
            .iter()
            .map(|param| ParamSig {
                name: param.name.name.clone(),
                ty: self.resolve_type_ref(&param.ty),
                has_default: param.default.is_some(),
            })
            .collect();
        let ret = decl
            .ret
            .as_ref()
            .map(|ty| self.resolve_type_ref(ty))
            .unwrap_or(Ty::Unit);
        FnSig {
            type_params,
            params,
            ret: Box::new(ret),
        }
    }

    fn fn_sig_in(&mut self, module_id: ModuleId, name: &str) -> Option<FnSig> {
        if let Some(sig) = self.fn_cache.get(&(module_id, name.to_string())) {
            return Some(sig.clone());
        }
        let symbols = self.module_symbols.get(&module_id)?;
        let sig_ref = symbols.functions.get(name)?;
        let sig = self.with_ref_type_params(
            module_id,
            &sig_ref.type_params,
            &sig_ref.where_clause,
            |this, type_params| {
                let params = sig_ref
                    .params
                    .iter()
                    .map(|param| ParamSig {
                        name: param.name.clone(),
                        ty: this.resolve_type_ref_in(module_id, &param.ty),
                        has_default: param.has_default,
                    })
                    .collect();
                let ret = sig_ref
                    .ret
                    .as_ref()
                    .map(|ty| this.resolve_type_ref_in(module_id, ty))
                    .unwrap_or(Ty::Unit);
                FnSig {
                    type_params,
                    params,
                    ret: Box::new(ret),
                }
            },
        );
        self.fn_cache
            .insert((module_id, name.to_string()), sig.clone());
        Some(sig)
    }

    fn require_capability(&mut self, span: Span, capability: Capability, detail: &str) {
        self.used_capabilities.insert(capability);
        if self.transaction_scope_depth > 0 && capability != Capability::Db {
            let name = capability.as_str();
            self.diags.error(
                span,
                format!("transaction blocks cannot use capability {name} ({detail})"),
            );
            return;
        }
        if self.declared_capabilities.contains(&capability) {
            return;
        }
        let name = capability.as_str();
        self.diags.error(
            span,
            format!(
                "{detail} requires capability {name}; add `requires {name}` at module top-level"
            ),
        );
    }

    fn require_module_caps_for_component_call(
        &mut self,
        span: Span,
        callee_module_id: ModuleId,
        component_label: &str,
    ) {
        let Some(required_caps) = self.module_capabilities.get(&callee_module_id) else {
            return;
        };
        let mut caps: Vec<_> = required_caps.iter().copied().collect();
        caps.sort_by_key(|cap| cap.as_str());
        for capability in caps {
            self.used_capabilities.insert(capability);
            if self.declared_capabilities.contains(&capability) {
                continue;
            }
            let name = capability.as_str();
            self.diags.error_with_code(
                span,
                FUSE_COMPONENT_CAPABILITY_MISSING,
                format!(
                    "component `{component_label}` requires capability `{name}`; add `requires {name}` at module top-level"
                ),
            );
        }
    }

    fn require_module_capabilities_for_call(
        &mut self,
        span: Span,
        callee_module_id: ModuleId,
        callee_label: &str,
    ) {
        let Some(required_caps) = self.module_capabilities.get(&callee_module_id) else {
            return;
        };
        let mut caps: Vec<_> = required_caps.iter().copied().collect();
        caps.sort_by_key(|cap| cap.as_str());
        for capability in caps {
            self.used_capabilities.insert(capability);
            if self.transaction_scope_depth > 0 && capability != Capability::Db {
                let name = capability.as_str();
                self.diags.error(
                    span,
                    format!(
                        "transaction blocks cannot call {callee_label}: capability {name} is not allowed"
                    ),
                );
                continue;
            }
            if self.declared_capabilities.contains(&capability) {
                continue;
            }
            let name = capability.as_str();
            self.diags.error(
                span,
                format!(
                    "call to {callee_label} leaks capability {name}; add `requires {name}` at module top-level"
                ),
            );
        }
    }

    fn enforce_call_capabilities(&mut self, callee: &Expr, span: Span) {
        match &callee.kind {
            ExprKind::Ident(ident) => {
                if let Some(capability) = capability_for_ident_call(&ident.name) {
                    self.require_capability(span, capability, &format!("call {}", ident.name));
                }
                let imported_fn_module = self.import_items.get(&ident.name).and_then(|link| {
                    if link.exports.functions.contains(&ident.name) {
                        Some(link.id)
                    } else {
                        None
                    }
                });
                if let Some(module_id) = imported_fn_module {
                    self.require_module_capabilities_for_call(span, module_id, &ident.name);
                }
            }
            ExprKind::Member { base, name } => {
                let ExprKind::Ident(base_ident) = &base.kind else {
                    return;
                };
                let builtin = if self.user_declares(&base_ident.name) {
                    ""
                } else {
                    base_ident.name.as_str()
                };
                match builtin {
                    "db" if matches!(name.name.as_str(), "exec" | "query" | "one" | "from") => {
                        self.require_capability(span, Capability::Db, "db call")
                    }
                    "http" => self.require_capability(
                        span,
                        Capability::Network,
                        &format!("call http.{}", name.name),
                    ),
                    "time" => self.require_capability(span, Capability::Time, "time call"),
                    "crypto" => self.require_capability(span, Capability::Crypto, "crypto call"),
                    _ => {}
                }
                let imported_module_fn = self.modules.get(&base_ident.name).and_then(|link| {
                    if link.exports.functions.contains(&name.name) {
                        Some(link.id)
                    } else {
                        None
                    }
                });
                if let Some(module_id) = imported_module_fn {
                    let is_htmx = self
                        .module_paths
                        .get(&module_id)
                        .map(|p| crate::loader::is_std_htmx_virtual_path(p))
                        .unwrap_or(false);
                    if self.in_std_i18n_module(module_id)
                        && name.name == "from_request"
                        && !self
                            .declared_capabilities
                            .contains(&crate::ast::Capability::Network)
                    {
                        self.diags.error_with_code(
                            span,
                            FUSE_I18N_WRONG_CONTEXT,
                            "I18n.from_request requires `requires network`; it reads the HTTP request and is only valid in route handler scope",
                        );
                    }
                    if is_htmx {
                        if !self
                            .declared_capabilities
                            .contains(&crate::ast::Capability::Network)
                        {
                            self.diags.error_with_code(
                                span,
                                FUSE_HTMX_WRONG_CONTEXT,
                                format!(
                                    "Htmx.{} requires `requires network`; Htmx functions are only valid in HTTP route handler scope",
                                    name.name
                                ),
                            );
                        }
                    } else {
                        self.require_module_capabilities_for_call(
                            span,
                            module_id,
                            &format!("{}.{}", base_ident.name, name.name),
                        );
                    }
                }
                let imported_module_component =
                    self.modules.get(&base_ident.name).and_then(|link| {
                        if link.exports.components.contains(&name.name) {
                            Some(link.id)
                        } else {
                            None
                        }
                    });
                if let Some(module_id) = imported_module_component {
                    self.require_module_caps_for_component_call(span, module_id, &name.name);
                }
            }
            _ => {}
        }
    }

    fn check_block(&mut self, block: &Block) -> Ty {
        self.env.push();
        let mut last = Ty::Unit;
        for stmt in &block.stmts {
            last = self.check_stmt(stmt);
        }
        self.report_unawaited_tasks_in_current_scope();
        self.env.pop();
        last
    }

    fn in_spawn_scope(&self) -> bool {
        !self.spawn_scope_markers.is_empty()
    }

    fn is_outer_capture(&self, name: &str) -> bool {
        let Some(marker) = self.spawn_scope_markers.last().copied() else {
            return false;
        };
        let Some((_, depth)) = self.env.lookup_with_depth(name) else {
            return false;
        };
        depth < marker
    }

    fn check_stmt(&mut self, stmt: &Stmt) -> Ty {
        self.check_stmt_expecting(stmt, None)
    }

    /// `expected` is the type the enclosing block's value must have, when this is its last
    /// statement.
    fn check_stmt_expecting(&mut self, stmt: &Stmt, expected: Option<&Ty>) -> Ty {
        // Validate @raw_query annotation if present.
        if let Some(ann) = &stmt.annotation {
            if ann.name == "no_openapi" {
                self.diags.error_with_code(
                    ann.span,
                    FUSE_ANNOTATION_WRONG_CONTEXT,
                    "`@no_openapi` is only valid on route declarations inside a `service` block",
                );
            } else if ann.name == "raw_query" {
                match &ann.arg {
                    None => {
                        self.diags.warning_with_code(
                            ann.span,
                            FUSE_RAW_QUERY_NO_JUSTIFICATION,
                            "@raw_query requires a non-empty justification string: @raw_query(\"reason\")",
                        );
                    }
                    Some(s) if s.trim().is_empty() => {
                        self.diags.warning_with_code(
                            ann.span,
                            FUSE_RAW_QUERY_NO_JUSTIFICATION,
                            "@raw_query justification string must not be empty",
                        );
                    }
                    Some(_) => {
                        // Valid annotation — check if the raw query is avoidable.
                        self.check_raw_query_avoidability(stmt);
                    }
                }
            }
        }
        match &stmt.kind {
            StmtKind::Let { name, ty, expr } => {
                // Warn on unannotated db.exec/db.query.
                if stmt.annotation.as_ref().map(|a| a.name.as_str()) != Some("raw_query") {
                    self.check_unannotated_raw_query(expr);
                }
                let ann_ty = ty.as_ref().map(|ty_ref| self.resolve_type_ref(ty_ref));
                let value_ty = self.check_expr_expecting(expr, ann_ty.as_ref());
                let final_ty = if let Some(ann_ty) = ann_ty {
                    if !self.is_assignable(&value_ty, &ann_ty) {
                        self.type_mismatch(expr.span, &ann_ty, &value_ty);
                    }
                    ann_ty
                } else {
                    value_ty
                };
                self.insert_var(&name.name, final_ty, false, name.span);
                if matches!(expr.kind, ExprKind::Spawn { .. }) {
                    self.env.mark_pending_spawn(&name.name, expr.span);
                }
                Ty::Unit
            }
            StmtKind::Var { name, ty, expr } => {
                let ann_ty = ty.as_ref().map(|ty_ref| self.resolve_type_ref(ty_ref));
                let value_ty = self.check_expr_expecting(expr, ann_ty.as_ref());
                let final_ty = if let Some(ann_ty) = ann_ty {
                    if !self.is_assignable(&value_ty, &ann_ty) {
                        self.type_mismatch(expr.span, &ann_ty, &value_ty);
                    }
                    ann_ty
                } else {
                    value_ty
                };
                self.insert_var(&name.name, final_ty, true, name.span);
                if matches!(expr.kind, ExprKind::Spawn { .. }) {
                    self.env.mark_pending_spawn(&name.name, expr.span);
                }
                Ty::Unit
            }
            StmtKind::Assign { target, expr } => {
                if self.in_spawn_scope() {
                    if let Some(root) = lvalue_root_name(target) {
                        if self.is_outer_capture(root) {
                            self.diags.error(
                                target.span,
                                format!("spawn blocks cannot mutate captured outer state ({root})"),
                            );
                        }
                    }
                }
                let target_ty = self.check_lvalue(target);
                let value_ty = self.check_expr_expecting(expr, Some(&target_ty));
                if !self.is_assignable(&value_ty, &target_ty) {
                    self.type_mismatch(expr.span, &target_ty, &value_ty);
                }
                if let ExprKind::Ident(ident) = &target.kind {
                    if let Some(spawn_span) = self.env.pending_spawn_span(&ident.name) {
                        self.diags.error(
                            target.span,
                            format!(
                                "spawned task `{}` must be awaited before reassignment",
                                ident.name
                            ),
                        );
                        self.diags.error(
                            spawn_span,
                            format!("spawned task `{}` starts here", ident.name),
                        );
                        self.env.clear_pending_spawn(&ident.name);
                    }
                    if matches!(expr.kind, ExprKind::Spawn { .. }) {
                        self.env.mark_pending_spawn(&ident.name, expr.span);
                    }
                }
                Ty::Unit
            }
            StmtKind::Return { expr } => {
                if self.transaction_scope_depth > 0 {
                    self.diags.error(
                        stmt.span,
                        "transaction blocks cannot return early; use the final expression result",
                    );
                }
                let return_hint = self.current_return.clone();
                let value_ty = expr
                    .as_ref()
                    .map(|expr| self.check_expr_expecting(expr, return_hint.as_ref()))
                    .unwrap_or(Ty::Unit);
                if let Some(expected) = self.current_return.clone() {
                    if !self.is_assignable(&value_ty, &expected) {
                        self.type_mismatch(stmt.span, &expected, &value_ty);
                    }
                }
                value_ty
            }
            StmtKind::If {
                cond,
                then_block,
                else_if,
                else_block,
            } => {
                let cond_ty = self.check_expr(cond);
                self.expect_bool(cond.span, &cond_ty);
                let _ = self.check_block_expecting(then_block, expected);
                for (cond, block) in else_if {
                    let cond_ty = self.check_expr(cond);
                    self.expect_bool(cond.span, &cond_ty);
                    let _ = self.check_block_expecting(block, expected);
                }
                if let Some(block) = else_block {
                    let _ = self.check_block_expecting(block, expected);
                }
                Ty::Unit
            }
            StmtKind::Match { expr, cases } => {
                let expr_ty = self.check_expr(expr);
                for (pat, block) in cases {
                    self.env.push();
                    self.bind_pattern(pat, &expr_ty);
                    let _ = self.check_block_expecting(block, expected);
                    self.env.pop();
                }
                Ty::Unit
            }
            StmtKind::For { pat, iter, block } => {
                let iter_ty = self.check_expr(iter);
                let item_ty = match iter_ty {
                    Ty::List(inner) => *inner,
                    Ty::Map(_, value) => *value,
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.diags
                            .error(iter.span, format!("cannot iterate over type {}", other));
                        Ty::Unknown
                    }
                };
                self.env.push();
                self.bind_pattern(pat, &item_ty);
                let _ = self.check_block(block);
                self.env.pop();
                Ty::Unit
            }
            StmtKind::While { cond, block } => {
                let cond_ty = self.check_expr(cond);
                self.expect_bool(cond.span, &cond_ty);
                let _ = self.check_block(block);
                Ty::Unit
            }
            StmtKind::Transaction { block } => {
                if !self.declared_capabilities.contains(&Capability::Db) {
                    self.diags.error(
                        stmt.span,
                        "transaction blocks require capability db; add `requires db` at module top-level",
                    );
                }
                let mut extra_caps: Vec<&str> = self
                    .declared_capabilities
                    .iter()
                    .copied()
                    .filter(|cap| *cap != Capability::Db)
                    .map(|cap| cap.as_str())
                    .collect();
                extra_caps.sort_unstable();
                if !extra_caps.is_empty() {
                    self.diags.error(
                        stmt.span,
                        format!(
                            "transaction blocks require db-only modules; remove non-db capabilities: {}",
                            extra_caps.join(", ")
                        ),
                    );
                }
                self.transaction_scope_depth += 1;
                let _ = self.check_block(block);
                self.transaction_scope_depth -= 1;
                Ty::Unit
            }
            StmtKind::Expr(expr) => {
                if stmt.annotation.as_ref().map(|a| a.name.as_str()) != Some("raw_query") {
                    self.check_unannotated_raw_query(expr);
                }
                let expr_ty = self.check_expr_expecting(expr, expected);
                if matches!(expr_ty, Ty::Task(_)) {
                    self.diags.error_with_code(
                        expr.span,
                        "FUSE_DETACHED_TASK",
                        "detached task is forbidden; await it or bind it and await before scope exit",
                    );
                }
                expr_ty
            }
            StmtKind::Break | StmtKind::Continue => {
                if self.transaction_scope_depth > 0 {
                    self.diags.error(
                        stmt.span,
                        "transaction blocks cannot use loop control flow (break/continue)",
                    );
                }
                Ty::Unit
            }
        }
    }

    /// Checks `expr` where the context expects `expected` (`None`: no expectation).
    fn check_expr_expecting(&mut self, expr: &Expr, expected: Option<&Ty>) -> Ty {
        self.expected_hint = expected.cloned();
        let ty = self.check_expr(expr);
        self.expected_hint = None;
        ty
    }

    /// Like `check_block`, with `expected` given to the final expression (and to the final
    /// `if` / `match` branches), which is the block's value.
    fn check_block_expecting(&mut self, block: &Block, expected: Option<&Ty>) -> Ty {
        self.env.push();
        let mut last = Ty::Unit;
        let count = block.stmts.len();
        for (index, stmt) in block.stmts.iter().enumerate() {
            let hint = if index + 1 == count { expected } else { None };
            last = self.check_stmt_expecting(stmt, hint);
        }
        self.report_unawaited_tasks_in_current_scope();
        self.env.pop();
        last
    }

    fn check_expr_ctor_or(&mut self, expr: &Expr, hint: Option<Ty>) -> Option<Ty> {
        let ExprKind::Call {
            callee,
            args,
            type_args,
            slot_fills,
        } = &expr.kind
        else {
            return None;
        };
        let ExprKind::Ident(ident) = &callee.kind else {
            return None;
        };
        if !matches!(ident.name.as_str(), "Ok" | "Err")
            || !type_args.is_empty()
            || !slot_fills.is_empty()
            || self.user_declares(&ident.name)
        {
            return None;
        }
        Some(self.check_result_ctor(expr.span, &ident.name, args, hint))
    }

    /// `Ok(e)` / `Err(e)` (RFC 0019): the type is the expected `Result<T, E>`.
    fn check_result_ctor(
        &mut self,
        span: Span,
        name: &str,
        args: &[crate::ast::CallArg],
        hint: Option<Ty>,
    ) -> Ty {
        let is_ok = name == "Ok";
        let well_formed = args.len() == 1 && args[0].name.is_none() && !args[0].is_block_sugar;
        if !well_formed {
            self.diags.error(
                span,
                format!("{name} takes exactly one positional argument"),
            );
        }
        let Some(hint) = hint else {
            for arg in args {
                let _ = self.check_expr(&arg.value);
            }
            self.diags.error(
                span,
                format!("cannot infer the Result type of {name}(...); add a type annotation"),
            );
            return Ty::Unknown;
        };
        let hint = Self::unbox_transparent(hint);
        match &hint {
            Ty::Result(ok, err) if well_formed => {
                let arg = &args[0];
                if is_ok {
                    let arg_ty = self.check_expr_expecting(&arg.value, Some(ok));
                    if !self.is_assignable(&arg_ty, ok) {
                        self.type_mismatch(arg.span, ok, &arg_ty);
                    }
                } else {
                    let mut domains = Vec::new();
                    self.collect_result_errors(&hint, &mut domains);
                    let single = (domains.len() == 1).then(|| domains[0].clone());
                    let arg_ty = self.check_expr_expecting(&arg.value, single.as_ref());
                    if !arg_ty.is_unknown()
                        && !domains.iter().any(|d| self.is_assignable(&arg_ty, d))
                    {
                        let expected = domains.first().unwrap_or(err);
                        self.type_mismatch(arg.span, expected, &arg_ty);
                    }
                }
                hint
            }
            Ty::Result(..) | Ty::Unknown => {
                for arg in args {
                    let _ = self.check_expr(&arg.value);
                }
                hint
            }
            other => {
                for arg in args {
                    let _ = self.check_expr(&arg.value);
                }
                self.diags.error(
                    span,
                    format!("{name}(...) builds a Result, but the expected type is {other}"),
                );
                Ty::Unknown
            }
        }
    }

    fn check_expr(&mut self, expr: &Expr) -> Ty {
        // Read before checking: checking a callee that contains calls sets it again.
        let is_callee = self.callee_span == Some(expr.span);
        let ty = self.check_expr_unrestricted(expr);
        // Functions are not values: only the native backend lacks them, so the checker is where
        // the two backends are made to agree.
        if matches!(ty, Ty::Fn(_))
            && matches!(
                expr.kind,
                ExprKind::Ident(_) | ExprKind::Member { .. } | ExprKind::OptionalMember { .. }
            )
            && !is_callee
        {
            self.diags.error_with_code(
                expr.span,
                FUSE_FUNCTION_AS_VALUE,
                "a function is not a value: call it, or wrap the call in a function of your own",
            );
            return Ty::Unknown;
        }
        ty
    }

    fn check_expr_unrestricted(&mut self, expr: &Expr) -> Ty {
        let hint = self.expected_hint.take();
        if let Some(ty) = self.check_expr_ctor_or(expr, hint.clone()) {
            return ty;
        }
        if let (ExprKind::ListLit(items), Some(Ty::List(elem))) = (&expr.kind, &hint) {
            let mut elem_ty = Ty::Unknown;
            for item in items {
                let item_ty = self.check_expr_expecting(item, Some(elem));
                elem_ty = self.unify_types(item.span, elem_ty, item_ty);
            }
            return Ty::List(Box::new(elem_ty));
        }
        match &expr.kind {
            ExprKind::Literal(lit) => self.ty_from_literal(lit),
            ExprKind::Ident(ident) => self.resolve_ident_expr(ident),
            ExprKind::Unary { op, expr: inner } => {
                let inner_ty = self.check_expr(inner);
                match op {
                    crate::ast::UnaryOp::Neg => {
                        if self.is_numeric(&inner_ty) {
                            inner_ty
                        } else {
                            self.diags
                                .error(expr.span, "unary '-' requires numeric type");
                            Ty::Unknown
                        }
                    }
                    crate::ast::UnaryOp::Not => {
                        if matches!(inner_ty, Ty::Bool | Ty::Unknown) {
                            Ty::Bool
                        } else {
                            self.diags.error(expr.span, "unary '!' requires Bool");
                            Ty::Unknown
                        }
                    }
                }
            }
            ExprKind::Binary { op, left, right } => {
                let left_ty = self.check_expr(left);
                let right_ty = self.check_expr(right);
                self.check_binary(expr.span, op, left_ty, right_ty)
            }
            ExprKind::Call {
                callee,
                args,
                type_args,
                slot_fills,
            } => {
                let uses_html_block = args.iter().any(|arg| arg.is_block_sugar);
                if let ExprKind::Ident(ident) = &callee.kind {
                    if self.should_use_html_tag_builtin(&ident.name)
                        || force_html_input_tag_call(&ident.name, args)
                    {
                        return self.check_html_tag_call(expr.span, &ident.name, args);
                    }
                }
                // Check slot fills and context for component calls.
                let mut deferred_slots = Vec::new();
                if let Some((module_id, name, label)) = self.resolve_component(callee) {
                    deferred_slots =
                        self.check_slot_fills(expr.span, module_id, &name, &label, slot_fills);
                    if !self.in_html_context {
                        self.diags.warning_with_code(
                            expr.span,
                            FUSE_COMPONENT_WRONG_CONTEXT,
                            format!(
                                "component `{label}` is called outside an `app` or `service` block; component calls must be reachable from an HTML rendering context"
                            ),
                        );
                    }
                } else {
                    for fill in slot_fills {
                        self.diags.error_with_code(
                            fill.span,
                            FUSE_SLOT_UNKNOWN,
                            "slot fills are only valid in component calls",
                        );
                        let _ = self.check_expr(&fill.value);
                    }
                }
                if self.in_spawn_scope() {
                    let user_member = matches!(
                        &callee.kind,
                        ExprKind::Member { base, .. }
                            if matches!(&base.kind, ExprKind::Ident(i) if self.user_declares(&i.name))
                    );
                    if let Some(forbidden) =
                        spawn_forbidden_builtin(callee).filter(|_| !user_member)
                    {
                        self.diags.error(
                            expr.span,
                            format!("spawn blocks cannot call side-effect builtin {forbidden}"),
                        );
                    }
                }
                self.enforce_call_capabilities(callee, expr.span);
                if !type_args.is_empty()
                    && matches!(
                        &callee.kind,
                        ExprKind::Member { name, .. }
                            if matches!(name.name.as_str(), "one" | "all" | "count_into")
                    )
                {
                    return self.check_typed_query_call(expr.span, callee, args, type_args);
                }
                if let ExprKind::Member { base, name } = &callee.kind {
                    if let ExprKind::Ident(ident) = &base.kind {
                        if ident.name == "db"
                            && matches!(name.name.as_str(), "exec" | "query" | "one")
                            && !self.user_declares("db")
                        {
                            if uses_html_block {
                                self.diags.error(
                                    expr.span,
                                    "html block form requires a function that returns Html",
                                );
                            }
                            let named = args.iter().any(|arg| arg.name.is_some());
                            if named {
                                self.reject_builtin_named_args(args);
                            }
                            if args.len() < 1 || args.len() > 2 {
                                self.diags.error(expr.span, "db.* expects 1 or 2 arguments");
                            }
                            // With names rejected above, the values were already checked.
                            if let (false, Some(first)) = (named, args.get(0)) {
                                let arg_ty = self.check_expr(&first.value);
                                if !self.is_assignable(&arg_ty, &Ty::String) {
                                    self.type_mismatch(first.span, &Ty::String, &arg_ty);
                                }
                            }
                            if let (false, Some(second)) = (named, args.get(1)) {
                                let arg_ty = self.check_expr(&second.value);
                                match arg_ty {
                                    Ty::List(_) | Ty::Unknown => {}
                                    other => {
                                        self.diags.error(
                                            second.span,
                                            format!("expected List for params, got {other}"),
                                        );
                                    }
                                }
                            }
                            return match name.name.as_str() {
                                "exec" => Ty::Unit,
                                "query" => Ty::List(Box::new(Ty::Map(
                                    Box::new(Ty::String),
                                    Box::new(Ty::Unknown),
                                ))),
                                "one" => Ty::Option(Box::new(Ty::Map(
                                    Box::new(Ty::String),
                                    Box::new(Ty::Unknown),
                                ))),
                                _ => Ty::Unknown,
                            };
                        }
                    }
                }
                // Schema-validated query builder calls (sum, join, left_join).
                if let Some(ty) = self.check_query_schema_call(callee, args, expr.span) {
                    return ty;
                }
                let outer_callee = self.callee_span.replace(callee.span);
                let callee_ty = self.check_expr(callee);
                self.callee_span = outer_callee;
                match callee_ty {
                    Ty::Fn(raw_sig) => {
                        let method = match &callee.kind {
                            ExprKind::Member { name, .. } => self.method_targets.remove(&name.span),
                            _ => None,
                        };
                        let builtin_member = match &callee.kind {
                            ExprKind::Member { name, .. }
                            | ExprKind::OptionalMember { name, .. } => {
                                self.builtin_member_calls.remove(&name.span)
                            }
                            _ => false,
                        };
                        if builtin_member && args.iter().any(|arg| arg.name.is_some()) {
                            // Builtins that are not in `builtin_sigs.rs` take positional arguments.
                            self.reject_builtin_named_args(args);
                            return *raw_sig.ret;
                        }
                        let sig = self.instantiate_function_call_sig(
                            expr.span, &raw_sig, args, type_args, method,
                        );
                        let bindings = std::mem::take(&mut self.call_bindings);
                        // Slots typed by a type parameter can be checked now it is bound.
                        for slot in deferred_slots {
                            let slot_ty = self.substitute_ty(&slot.slot_ty, &bindings);
                            self.check_slot_value(slot.span, &slot.name, &slot_ty, &slot.value_ty);
                        }
                        if uses_html_block && !matches!(sig.ret.as_ref(), Ty::Html | Ty::Unknown) {
                            self.diags.error(
                                expr.span,
                                "html block form requires a function that returns Html",
                            );
                        }
                        if args.iter().any(|arg| arg.name.is_some()) {
                            self.check_named_call_args(expr.span, &sig, args);
                            return *sig.ret;
                        }
                        let provided = args.len();
                        let total = sig.params.len();
                        let missing_are_defaulted = provided <= total
                            && sig.params[provided..].iter().all(|param| param.has_default);
                        if !missing_are_defaulted {
                            self.diags.error_with_code(
                                expr.span,
                                "FUSE_WRONG_ARITY",
                                format!(
                                    "expected {} arguments, got {}",
                                    sig.params.len(),
                                    args.len()
                                ),
                            );
                            return *sig.ret;
                        }
                        for (arg, param) in args.iter().zip(sig.params.iter()) {
                            // Slot values differ in type per slot and are checked
                            // individually against their declarations.
                            if param.name == "slot"
                                && !slot_fills.is_empty()
                                && matches!(arg.value.kind, ExprKind::MapLit(_))
                            {
                                continue;
                            }
                            if arg.is_block_sugar
                                && matches!(&param.ty, Ty::List(inner) if inner.as_ref() == &Ty::Html)
                            {
                                self.check_html_children_expr(&arg.value);
                            } else {
                                let arg_ty = self.check_expr_expecting(&arg.value, Some(&param.ty));
                                if !self.is_assignable(&arg_ty, &param.ty) {
                                    self.type_mismatch(arg.span, &param.ty, &arg_ty);
                                }
                            }
                        }
                        *sig.ret
                    }
                    Ty::Unknown => {
                        // Builtins have no signature, but their arguments still
                        // need checking.
                        self.reject_builtin_named_args(args);
                        Ty::Unknown
                    }
                    _ => {
                        self.diags.error(expr.span, "call target is not a function");
                        Ty::Unknown
                    }
                }
            }
            ExprKind::Member { base, name } => self.check_member(base, name, false),
            ExprKind::OptionalMember { base, name } => self.check_member(base, name, true),
            ExprKind::Index { base, index } => self.check_index(base, index, false),
            ExprKind::OptionalIndex { base, index } => self.check_index(base, index, true),
            ExprKind::StructLit { name, fields } => self.check_struct_lit(name, fields, expr.span),
            ExprKind::ListLit(items) => {
                let mut elem_ty = Ty::Unknown;
                for item in items {
                    let item_ty = self.check_expr(item);
                    elem_ty = self.unify_types(item.span, elem_ty, item_ty);
                }
                Ty::List(Box::new(elem_ty))
            }
            ExprKind::MapLit(pairs) => {
                let mut key_ty = Ty::Unknown;
                let mut val_ty = Ty::Unknown;
                for (key, value) in pairs {
                    let k = self.check_expr(key);
                    let v = self.check_expr(value);
                    key_ty = self.unify_types(key.span, key_ty, k);
                    val_ty = self.unify_types(value.span, val_ty, v);
                }
                Ty::Map(Box::new(key_ty), Box::new(val_ty))
            }
            ExprKind::InterpString(parts) => {
                for part in parts {
                    if let crate::ast::InterpPart::Expr(expr) = part {
                        let ty = self.check_expr(expr);
                        let inner = ty.unwrap_optional().unwrap_or(&ty);
                        if matches!(inner, Ty::Locale) {
                            self.diags.error(
                                expr.span,
                                "a Locale cannot be interpolated; use `I18n.tag(l)` for its text",
                            );
                        }
                    }
                }
                Ty::String
            }
            ExprKind::Coalesce { left, right } => {
                let left_ty = self.check_expr(left);
                let right_ty = self.check_expr(right);
                match left_ty {
                    Ty::Option(inner) => {
                        let inner_ty = *inner;
                        self.unify_types(expr.span, inner_ty, right_ty)
                    }
                    _ => self.unify_types(expr.span, left_ty, right_ty),
                }
            }
            ExprKind::BangChain { expr: inner, error } => {
                let inner_ty = self.check_expr(inner);
                let err_ty = error.as_ref().map(|expr| self.check_expr(expr));
                match inner_ty {
                    Ty::Option(inner) => {
                        let Some(err_ty) = err_ty else {
                            self.diags
                                .error(expr.span, "?! on Option requires an explicit error value");
                            return *inner;
                        };
                        if self.validate_bang_error_domain(expr.span, &err_ty) {
                            self.check_bang_error(expr.span, &err_ty);
                        }
                        *inner
                    }
                    Ty::Result(ok, err) => {
                        if let Some(err_ty) = err_ty {
                            if self.validate_bang_error_domain(expr.span, &err_ty) {
                                self.check_bang_error(expr.span, &err_ty);
                            }
                        } else {
                            self.check_bang_error(expr.span, &err);
                        }
                        *ok
                    }
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.diags.error(
                            expr.span,
                            format!("?! expects Option or Result, got {}", other),
                        );
                        Ty::Unknown
                    }
                }
            }
            ExprKind::Spawn { block } => {
                if self.transaction_scope_depth > 0 {
                    self.diags
                        .error(expr.span, "transaction blocks cannot spawn tasks");
                }
                let marker = self.env.depth();
                self.spawn_scope_markers.push(marker);
                let block_ty = self.check_block(block);
                self.spawn_scope_markers.pop();
                Ty::Task(Box::new(block_ty))
            }
            ExprKind::HtmlIf {
                cond,
                then_children,
                else_if,
                else_children,
            } => {
                let cond_ty = self.check_expr(cond);
                self.expect_bool(cond.span, &cond_ty);
                self.check_html_children_items(then_children);
                for (branch_cond, branch_children) in else_if {
                    let branch_ty = self.check_expr(branch_cond);
                    self.expect_bool(branch_cond.span, &branch_ty);
                    self.check_html_children_items(branch_children);
                }
                self.check_html_children_items(else_children);
                Ty::List(Box::new(Ty::Html))
            }
            ExprKind::HtmlFor {
                pat,
                iter,
                body_children,
            } => {
                let iter_ty = self.check_expr(iter);
                let item_ty = match iter_ty {
                    Ty::List(inner) => *inner,
                    Ty::Map(_, value) => *value,
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.diags
                            .error(iter.span, format!("cannot iterate over type {}", other));
                        Ty::Unknown
                    }
                };
                self.env.push();
                self.bind_pattern(pat, &item_ty);
                self.check_html_children_items(body_children);
                self.env.pop();
                Ty::List(Box::new(Ty::Html))
            }
            ExprKind::Await { expr: inner } => {
                if self.transaction_scope_depth > 0 {
                    self.diags
                        .error(expr.span, "transaction blocks cannot await tasks");
                }
                let inner_ty = self.check_expr(inner);
                match inner_ty {
                    Ty::Task(task_inner) => {
                        if let ExprKind::Ident(ident) = &inner.kind {
                            self.env.clear_pending_spawn(&ident.name);
                        }
                        *task_inner
                    }
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.diags
                            .error(expr.span, format!("await expects Task, got {}", other));
                        Ty::Unknown
                    }
                }
            }
            ExprKind::Box { expr: inner } => {
                if self.in_spawn_scope() {
                    self.diags.error(
                        expr.span,
                        "spawn blocks cannot use box values (capture/share is forbidden)",
                    );
                }
                let inner_ty = self.check_expr(inner);
                Ty::Boxed(Box::new(inner_ty))
            }
        }
    }

    fn check_struct_lit(
        &mut self,
        name: &crate::ast::Ident,
        fields: &[crate::ast::StructField],
        span: Span,
    ) -> Ty {
        if matches!(name.name.as_str(), "Ok" | "Err") && !self.user_declares(&name.name) {
            // `Ok(x=1)` parses as a struct literal; the constructors take one positional value.
            for field in fields {
                let _ = self.check_expr(&field.value);
            }
            self.diags.error(
                span,
                format!("{} takes exactly one positional argument", name.name),
            );
            return Ty::Unknown;
        }
        if matches!(
            self.lookup_nominal_type_in_scope_silent(self.module_id, &name.name),
            Some((Ty::Locale, _))
        ) {
            for field in fields {
                let _ = self.check_expr(&field.value);
            }
            self.diags.error(
                span,
                "Locale is a built-in scalar and cannot be constructed; get one from `I18n.parse`, `I18n.negotiate`, `I18n.from_request`, `I18n.default` or `I18n.locales`, or from a route parameter, `body` or `form` field",
            );
            return Ty::Unknown;
        }
        // `alias.Type(...)` names a type of the aliased module; its field types
        // resolve there.
        let aliased = split_qualified_type_name(&name.name).and_then(|(alias, item)| {
            let link = self.modules.get(alias)?;
            let info = self.module_symbols.get(&link.id)?.types.get(item)?;
            Some((link.id, item.to_string(), info.fields.clone()))
        });
        let found = aliased.or_else(|| {
            let info = self.type_info(&name.name)?;
            Some((self.module_id, name.name.clone(), info.fields.clone()))
        });
        if let Some((owner_id, type_name, field_defs)) = found {
            let mut seen = HashSet::new();
            for field in fields {
                if !seen.insert(field.name.name.clone()) {
                    self.diags
                        .error(field.span, "duplicate field in struct literal");
                    continue;
                }
                let field_info = field_defs.iter().find(|f| f.name == field.name.name);
                if let Some(field_info) = field_info {
                    let value_ty = self.check_expr(&field.value);
                    let field_ty = self.resolve_type_ref_in(owner_id, &field_info.ty);
                    if !self.is_assignable_with_refined(&value_ty, &field_ty) {
                        self.type_mismatch(field.span, &field_ty, &value_ty);
                    }
                } else {
                    self.diags.error(
                        field.span,
                        format!("unknown field {} on {}", field.name.name, name.name),
                    );
                }
            }
            for field_info in &field_defs {
                if !seen.contains(&field_info.name) {
                    let field_ty = self.resolve_type_ref_in(owner_id, &field_info.ty);
                    if !field_info.has_default && !field_ty.is_optional() {
                        self.diags.error(
                            span,
                            format!("missing field {} for {}", field_info.name, name.name),
                        );
                    }
                }
            }
            Ty::Struct(type_name)
        } else if let Some(info) = self.config_info(&name.name) {
            let field_defs = info.fields.clone();
            let mut seen = HashSet::new();
            for field in fields {
                if !seen.insert(field.name.name.clone()) {
                    self.diags
                        .error(field.span, "duplicate field in config literal");
                    continue;
                }
                let field_info = field_defs.iter().find(|f| f.name == field.name.name);
                if let Some(field_info) = field_info {
                    let value_ty = self.check_expr(&field.value);
                    let field_ty = self.resolve_type_ref(&field_info.ty);
                    if !self.is_assignable_with_refined(&value_ty, &field_ty) {
                        self.type_mismatch(field.span, &field_ty, &value_ty);
                    }
                } else {
                    self.diags.error(
                        field.span,
                        format!("unknown field {} on {}", field.name.name, name.name),
                    );
                }
            }
            Ty::Config(name.name.clone())
        } else {
            self.diags
                .error(name.span, format!("unknown type {}", name.name));
            Ty::Unknown
        }
    }

    fn check_member(&mut self, base: &Expr, name: &crate::ast::Ident, is_optional: bool) -> Ty {
        let (base_ty, associated_receiver) = match &base.kind {
            ExprKind::Ident(ident) => {
                if let Some(var) = self.env.lookup(&ident.name) {
                    (var.ty.clone(), false)
                } else if ident.name == "Self" {
                    if let Some(self_ty) = &self.current_self_type {
                        (self_ty.clone(), true)
                    } else {
                        (self.check_expr(base), false)
                    }
                } else if self.lookup_type_param_bound(&ident.name).is_some() {
                    (Ty::TypeParam(ident.name.clone()), true)
                } else if self.modules.contains(&ident.name) {
                    (Ty::Module(ident.name.clone()), false)
                } else if let Some((ty, _)) =
                    self.lookup_nominal_type_in_scope_silent(self.module_id, &ident.name)
                {
                    (ty, true)
                } else {
                    (self.check_expr(base), false)
                }
            }
            ExprKind::Member {
                base: inner_base,
                name: inner_name,
            } => {
                if let ExprKind::Ident(module_ident) = &inner_base.kind {
                    let qualified = format!("{}.{}", module_ident.name, inner_name.name);
                    if let Some((ty, _)) =
                        self.lookup_nominal_type_in_scope_silent(self.module_id, &qualified)
                    {
                        (ty, true)
                    } else {
                        (self.check_expr(base), false)
                    }
                } else {
                    (self.check_expr(base), false)
                }
            }
            _ => (self.check_expr(base), false),
        };
        let mut inner = Self::unbox_transparent(base_ty.clone());
        if is_optional {
            match inner {
                Ty::Option(inner_ty) => inner = *inner_ty,
                Ty::Unknown => return Ty::Option(Box::new(Ty::Unknown)),
                other => {
                    self.diags.error(
                        base.span,
                        format!("optional access on non-optional {}", other),
                    );
                    return Ty::Unknown;
                }
            }
        }
        let field_ty = match inner {
            Ty::Struct(ref name_ty) if name_ty == WEB_ASSET_TYPE => {
                if matches!(name.name.as_str(), "url" | "integrity" | "text") {
                    Ty::String
                } else {
                    self.diags.error(
                        name.span,
                        format!(
                            "unknown field {} on Asset (fields: url, integrity, text)",
                            name.name
                        ),
                    );
                    Ty::Unknown
                }
            }
            Ty::Struct(ref name_ty) => {
                if associated_receiver {
                    if let Some(resolved) =
                        self.resolve_impl_method(name_ty, name, InterfaceMethodKind::Associated)
                    {
                        Ty::Fn(resolved.sig)
                    } else {
                        self.diags.error(
                            name.span,
                            format!("type {} has no member {}", name_ty, name.name),
                        );
                        Ty::Unknown
                    }
                } else if let Some((owner_id, field_ty)) =
                    self.lookup_field_opt(name_ty, &name.name)
                {
                    self.resolve_type_ref_in(owner_id, &field_ty)
                } else if let Some(resolved) =
                    self.resolve_impl_method(name_ty, name, InterfaceMethodKind::Instance)
                {
                    Ty::Fn(resolved.sig)
                } else {
                    self.diags.error(
                        name.span,
                        format!("unknown field {} on {}", name.name, name_ty),
                    );
                    Ty::Unknown
                }
            }
            Ty::Config(ref name_ty) => {
                if associated_receiver {
                    self.diags.error(
                        name.span,
                        format!("config {} has no member {}", name_ty, name.name),
                    );
                    Ty::Unknown
                } else {
                    self.lookup_config_field(name_ty, &name.name, name.span)
                }
            }
            Ty::Enum(ref name_ty) => {
                if associated_receiver {
                    if self.lookup_enum_variant_opt(name_ty, &name.name).is_some() {
                        self.lookup_enum_variant(name_ty, name)
                    } else if let Some(resolved) =
                        self.resolve_impl_method(name_ty, name, InterfaceMethodKind::Associated)
                    {
                        Ty::Fn(resolved.sig)
                    } else {
                        self.diags.error(
                            name.span,
                            format!("enum {} has no member {}", name_ty, name.name),
                        );
                        Ty::Unknown
                    }
                } else if let Some(resolved) =
                    self.resolve_impl_method(name_ty, name, InterfaceMethodKind::Instance)
                {
                    Ty::Fn(resolved.sig)
                } else {
                    self.diags.error(
                        name.span,
                        format!("type {} has no field {}", name_ty, name.name),
                    );
                    Ty::Unknown
                }
            }
            Ty::TypeParam(ref type_param) => {
                if let Some(sig) =
                    self.resolve_interface_bound_method(type_param, name, associated_receiver)
                {
                    Ty::Fn(sig)
                } else {
                    self.diags.error(
                        name.span,
                        format!("type parameter {} has no member {}", type_param, name.name),
                    );
                    Ty::Unknown
                }
            }
            Ty::Module(ref module_name) => self.lookup_module_member(module_name, name),
            Ty::External(ref external) => self.lookup_external_member(external, name, base),
            Ty::Error if name.name == "message" => Ty::String,
            Ty::Unknown => Ty::Unknown,
            other => {
                self.diags.error(
                    name.span,
                    format!("type {} has no field {}", other, name.name),
                );
                Ty::Unknown
            }
        };
        if is_optional {
            Ty::Option(Box::new(field_ty))
        } else {
            field_ty
        }
    }

    /// Checks a call that names at least one argument against the callee's parameters:
    /// positional arguments fill parameters in order, then named arguments fill the rest,
    /// and every parameter without a default must end up filled exactly once.
    /// Reports every named argument of a builtin call and checks the values.
    fn reject_builtin_named_args(&mut self, args: &[CallArg]) {
        for arg in args {
            if let Some(name) = &arg.name {
                self.diags.error_with_code(
                    arg.span,
                    FUSE_CALL_UNKNOWN_ARGUMENT,
                    format!(
                        "unknown argument `{}`: builtins do not take named arguments",
                        name.name
                    ),
                );
            }
            self.check_dynamic_value(&arg.value);
        }
    }

    fn check_named_call_args(&mut self, span: Span, sig: &FnSig, args: &[CallArg]) {
        let (arg_to_param, errors) = bind_args_to_params(&sig.params, args);
        let mut seen_named = false;
        for arg in args {
            if arg.name.is_some() {
                seen_named = true;
            } else if seen_named && !arg.is_block_sugar {
                self.diags.error_with_code(
                    arg.span,
                    FUSE_CALL_POSITIONAL_AFTER_NAMED,
                    "positional argument cannot follow a named argument",
                );
            }
        }
        let arg_span = |name: &str| {
            args.iter()
                .rev()
                .find(|arg| arg.name.as_ref().is_some_and(|n| n.name == name))
                .map(|arg| arg.span)
                .unwrap_or(span)
        };
        for err in &errors {
            match err {
                CallBindError::UnknownArgument(name) => self.diags.error_with_code(
                    arg_span(name),
                    FUSE_CALL_UNKNOWN_ARGUMENT,
                    format!("unknown argument `{name}`"),
                ),
                CallBindError::DuplicateArgument(name) => self.diags.error_with_code(
                    arg_span(name),
                    FUSE_CALL_DUPLICATE_ARGUMENT,
                    format!("argument `{name}` is given more than once"),
                ),
                CallBindError::TooManyArguments => self.diags.error_with_code(
                    span,
                    "FUSE_WRONG_ARITY",
                    format!(
                        "expected at most {} arguments, got {}",
                        sig.params.len(),
                        args.len()
                    ),
                ),
            }
        }
        if errors.is_empty() {
            let mut filled = vec![false; sig.params.len()];
            for idx in arg_to_param.iter().flatten() {
                filled[*idx] = true;
            }
            for (param, filled) in sig.params.iter().zip(filled) {
                if !filled && !param.has_default {
                    self.diags.error_with_code(
                        span,
                        "FUSE_WRONG_ARITY",
                        format!("missing argument `{}`", param.name),
                    );
                }
            }
        }
        for (arg, param_idx) in args.iter().zip(arg_to_param) {
            match param_idx.map(|idx| &sig.params[idx]) {
                Some(param) => {
                    let arg_ty = self.check_expr_expecting(&arg.value, Some(&param.ty));
                    if !self.is_assignable(&arg_ty, &param.ty) {
                        self.type_mismatch(arg.span, &param.ty, &arg_ty);
                    }
                }
                None => {
                    self.check_expr(&arg.value);
                }
            }
        }
    }

    fn instantiate_function_call_sig(
        &mut self,
        span: Span,
        sig: &FnSig,
        args: &[CallArg],
        type_args: &[crate::ast::TypeRef],
        method: Option<MethodTarget>,
    ) -> FnSig {
        if sig.type_params.is_empty() {
            if !type_args.is_empty() {
                self.diags.error_with_code(
                    span,
                    FUSE_GENERIC_CALL_TYPE_ARG,
                    "type arguments are only valid on generic callables",
                );
            }
            return sig.clone();
        }

        // A component's slot map mixes value types, so it takes no part in inference.
        let is_component = sig.params.iter().any(|param| param.name == "children");
        let (arg_to_param, _) = bind_args_to_params(&sig.params, args);
        let arg_tys: Vec<Ty> = args
            .iter()
            .zip(
                arg_to_param
                    .iter()
                    .map(|idx| idx.map(|idx| &sig.params[idx])),
            )
            .map(|(arg, param)| {
                let is_slot_map = is_component
                    && param.is_some_and(|param| param.name == "slot")
                    && matches!(arg.value.kind, ExprKind::MapLit(_));
                if is_slot_map {
                    Ty::Unknown
                } else {
                    self.check_expr(&arg.value)
                }
            })
            .collect();
        let mut bindings = HashMap::new();
        if !type_args.is_empty() {
            if type_args.len() != sig.type_params.len() {
                self.diags.error_with_code(
                    span,
                    FUSE_GENERIC_CALL_TYPE_ARG,
                    format!(
                        "expected {} type arguments, found {}",
                        sig.type_params.len(),
                        type_args.len()
                    ),
                );
            }
            for (param, ty_arg) in sig.type_params.iter().zip(type_args.iter()) {
                bindings.insert(param.name.clone(), self.resolve_type_ref(ty_arg));
            }
        } else {
            for (param_idx, arg_ty) in arg_to_param.iter().zip(arg_tys.iter()) {
                if let Some(idx) = param_idx {
                    self.collect_type_param_inference(&sig.params[*idx].ty, arg_ty, &mut bindings);
                }
            }
            let mut missing = Vec::new();
            for param in &sig.type_params {
                if !bindings.contains_key(&param.name)
                    || bindings.get(&param.name).is_some_and(|ty| ty.is_unknown())
                {
                    missing.push(param.name.clone());
                }
            }
            if !missing.is_empty() {
                self.diags.error_with_code(
                    span,
                    FUSE_GENERIC_INFERENCE,
                    format!("could not infer type arguments for {}", missing.join(", ")),
                );
                for name in missing {
                    bindings.insert(name, Ty::Unknown);
                }
            }
        }

        if type_args.is_empty() || method.is_some() {
            self.inferred_calls.push(InferredCall {
                method,
                scope: self.inference_scope.clone(),
                span,
                type_args: sig
                    .type_params
                    .iter()
                    .map(|param| bindings.get(&param.name).cloned().unwrap_or(Ty::Unknown))
                    .collect(),
            });
        }

        for param in &sig.type_params {
            if let Some(bound) = &param.interface_bound {
                let ty = bindings.get(&param.name).cloned().unwrap_or(Ty::Unknown);
                if !self.type_satisfies_interface(&ty, bound) {
                    self.diags.error_with_code(
                        span,
                        FUSE_GENERIC_INFERENCE,
                        format!("type {} does not satisfy {}", ty, bound),
                    );
                }
            }
        }

        let params = sig
            .params
            .iter()
            .map(|param| ParamSig {
                name: param.name.clone(),
                ty: self.substitute_ty(&param.ty, &bindings),
                has_default: param.has_default,
            })
            .collect();
        let ret = self.substitute_ty(sig.ret.as_ref(), &bindings);
        self.call_bindings = bindings;
        FnSig {
            type_params: Vec::new(),
            params,
            ret: Box::new(ret),
        }
    }

    fn collect_type_param_inference(
        &self,
        param_ty: &Ty,
        arg_ty: &Ty,
        bindings: &mut HashMap<String, Ty>,
    ) {
        match param_ty {
            Ty::TypeParam(name) => match bindings.get(name) {
                Some(existing) if *existing == *arg_ty || existing.is_unknown() => {}
                Some(_) => {
                    bindings.insert(name.clone(), Ty::Unknown);
                }
                None => {
                    bindings.insert(name.clone(), arg_ty.clone());
                }
            },
            Ty::List(inner) => {
                if let Ty::List(arg_inner) = arg_ty {
                    self.collect_type_param_inference(inner, arg_inner, bindings);
                }
            }
            Ty::Map(key, value) => {
                if let Ty::Map(arg_key, arg_value) = arg_ty {
                    self.collect_type_param_inference(key, arg_key, bindings);
                    self.collect_type_param_inference(value, arg_value, bindings);
                }
            }
            Ty::Option(inner) => {
                if let Ty::Option(arg_inner) = arg_ty {
                    self.collect_type_param_inference(inner, arg_inner, bindings);
                }
            }
            Ty::Result(ok, err) => {
                if let Ty::Result(arg_ok, arg_err) = arg_ty {
                    self.collect_type_param_inference(ok, arg_ok, bindings);
                    self.collect_type_param_inference(err, arg_err, bindings);
                }
            }
            Ty::Task(inner) => {
                if let Ty::Task(arg_inner) = arg_ty {
                    self.collect_type_param_inference(inner, arg_inner, bindings);
                }
            }
            Ty::Boxed(inner) => {
                if let Ty::Boxed(arg_inner) = arg_ty {
                    self.collect_type_param_inference(inner, arg_inner, bindings);
                }
            }
            Ty::Range(inner) => {
                if let Ty::Range(arg_inner) = arg_ty {
                    self.collect_type_param_inference(inner, arg_inner, bindings);
                }
            }
            Ty::Refined { base, .. } => self.collect_type_param_inference(base, arg_ty, bindings),
            _ => {}
        }
    }

    fn substitute_ty(&self, ty: &Ty, bindings: &HashMap<String, Ty>) -> Ty {
        match ty {
            Ty::TypeParam(name) => bindings.get(name).cloned().unwrap_or_else(|| ty.clone()),
            Ty::List(inner) => Ty::List(Box::new(self.substitute_ty(inner, bindings))),
            Ty::Map(key, value) => Ty::Map(
                Box::new(self.substitute_ty(key, bindings)),
                Box::new(self.substitute_ty(value, bindings)),
            ),
            Ty::Option(inner) => Ty::Option(Box::new(self.substitute_ty(inner, bindings))),
            Ty::Result(ok, err) => Ty::Result(
                Box::new(self.substitute_ty(ok, bindings)),
                Box::new(self.substitute_ty(err, bindings)),
            ),
            Ty::Task(inner) => Ty::Task(Box::new(self.substitute_ty(inner, bindings))),
            Ty::Boxed(inner) => Ty::Boxed(Box::new(self.substitute_ty(inner, bindings))),
            Ty::Range(inner) => Ty::Range(Box::new(self.substitute_ty(inner, bindings))),
            Ty::Refined { base, repr } => Ty::Refined {
                base: Box::new(self.substitute_ty(base, bindings)),
                repr: repr.clone(),
            },
            other => other.clone(),
        }
    }

    fn type_satisfies_interface(&self, ty: &Ty, interface_name: &str) -> bool {
        match ty {
            Ty::Struct(name) | Ty::Enum(name) => self.module_symbols.values().any(|symbols| {
                symbols.impls.iter().any(|impl_info| {
                    impl_info.interface == interface_name && impl_info.target == *name
                })
            }),
            Ty::TypeParam(name) => self
                .lookup_type_param_bound(name)
                .flatten()
                .is_some_and(|bound| bound == interface_name),
            Ty::Unknown => true,
            _ => false,
        }
    }

    fn check_typed_query_call(
        &mut self,
        span: Span,
        callee: &Expr,
        args: &[CallArg],
        type_args: &[crate::ast::TypeRef],
    ) -> Ty {
        let ExprKind::Member { base, name } = &callee.kind else {
            self.diags.error_with_code(
                span,
                TYPED_QUERY_CALL_DIAG_CODE,
                "type arguments are only supported on query.one<T>(), query.all<T>(), and query.count_into<T>()",
            );
            for arg in args {
                let _ = self.check_expr(&arg.value);
            }
            return Ty::Unknown;
        };
        if !matches!(name.name.as_str(), "one" | "all" | "count_into") {
            self.diags.error_with_code(
                span,
                TYPED_QUERY_CALL_DIAG_CODE,
                "type arguments are only supported on query.one<T>(), query.all<T>(), and query.count_into<T>()",
            );
            for arg in args {
                let _ = self.check_expr(&arg.value);
            }
            return Ty::Unknown;
        }
        if !args.is_empty() {
            self.diags.error_with_code(
                span,
                TYPED_QUERY_CALL_DIAG_CODE,
                "typed query methods do not accept arguments; use query.one<T>() / query.all<T>() / query.count_into<T>() with only a type argument",
            );
            for arg in args {
                let _ = self.check_expr(&arg.value);
            }
        }
        if type_args.len() != 1 {
            self.diags.error_with_code(
                span,
                TYPED_QUERY_TYPE_ARG_DIAG_CODE,
                format!(
                    "typed query methods expect exactly one type argument, found {}",
                    type_args.len()
                ),
            );
            return Ty::Unknown;
        }
        let base_ty = self.check_expr(base);
        if !matches!(base_ty, Ty::External(ref name) if name == "query") && !base_ty.is_unknown() {
            self.diags.error_with_code(
                base.span,
                TYPED_QUERY_CALL_DIAG_CODE,
                format!("typed query call expects Query receiver, got {base_ty}"),
            );
            return Ty::Unknown;
        }

        let target_ty = self.resolve_type_ref(&type_args[0]);
        let struct_name = match &target_ty {
            Ty::Struct(name) => name.clone(),
            Ty::Unknown => return Ty::Unknown,
            other => {
                self.diags.error_with_code(
                    type_args[0].span,
                    TYPED_QUERY_TYPE_ARG_DIAG_CODE,
                    format!(
                        "typed query result type must be a declared `type`, found {}",
                        other
                    ),
                );
                return Ty::Unknown;
            }
        };
        if name.name == "count_into" {
            if !Self::has_group_by_in_chain(base) {
                self.diags.error_with_code(
                    span,
                    TYPED_QUERY_CALL_DIAG_CODE,
                    "count_into<T>() requires a preceding .group_by([...]) call",
                );
                return Ty::Unknown;
            }
            self.check_count_into_projection(base, &type_args[0], &struct_name, span);
            return Ty::List(Box::new(target_ty));
        }
        self.check_typed_query_projection(base, &type_args[0], &struct_name, span);
        self.check_left_join_option_fields(base, &struct_name, span);
        if name.name == "one" {
            Ty::Option(Box::new(target_ty))
        } else {
            Ty::List(Box::new(target_ty))
        }
    }

    /// Validate that the result struct T for `count_into<T>()` contains a `count` field
    /// and all fields from the preceding `.group_by([...])` call.
    fn check_count_into_projection(
        &mut self,
        base: &Expr,
        target_type: &crate::ast::TypeRef,
        struct_name: &str,
        span: Span,
    ) {
        let Some(expected_fields) = self.typed_query_target_fields(target_type, struct_name) else {
            return;
        };
        if !expected_fields.iter().any(|f| f == "count") {
            self.diags.error_with_code(
                span,
                TYPED_QUERY_CALL_DIAG_CODE,
                format!(
                    "count_into<T>() result type `{struct_name}` must have a `count: Int` field"
                ),
            );
        }
        let group_fields = Self::extract_group_by_fields_from_chain(base);
        for gf in &group_fields {
            if !expected_fields.iter().any(|f| f == gf) {
                self.diags.error_with_code(
                    span,
                    TYPED_QUERY_CALL_DIAG_CODE,
                    format!("count_into<T>() result type `{struct_name}` is missing group_by field `{gf}`"),
                );
            }
        }
    }

    /// Walk the query builder chain and return the field names passed to `.group_by([...])`.
    fn extract_group_by_fields_from_chain(expr: &Expr) -> Vec<String> {
        let ExprKind::Call { callee, args, .. } = &expr.kind else {
            return Vec::new();
        };
        let ExprKind::Member { base, name } = &callee.kind else {
            return Vec::new();
        };
        if name.name == "group_by" {
            if let Some(arg) = args.first() {
                if let ExprKind::ListLit(items) = &arg.value.kind {
                    return items
                        .iter()
                        .filter_map(|item| {
                            if let ExprKind::Literal(Literal::String(s)) = &item.kind {
                                Some(s.clone())
                            } else {
                                None
                            }
                        })
                        .collect();
                }
            }
            return Vec::new();
        }
        if is_query_method_name(&name.name) {
            return Self::extract_group_by_fields_from_chain(base);
        }
        Vec::new()
    }

    fn check_typed_query_projection(
        &mut self,
        base: &Expr,
        target_type: &crate::ast::TypeRef,
        struct_name: &str,
        span: Span,
    ) {
        let Some(expected_fields) = self.typed_query_target_fields(target_type, struct_name) else {
            return;
        };
        let selected = match self.extract_query_select_columns(base) {
            Ok(selected) => selected,
            Err(TypedQuerySelectError::MissingSelect) => {
                self.diags.error_with_code(
                    span,
                    TYPED_QUERY_SELECT_DIAG_CODE,
                    format!(
                        "typed query requires select([...]) before one<T>()/all<T>(); expected {} fields [{}]",
                        struct_name,
                        expected_fields.join(", ")
                    ),
                );
                return;
            }
            Err(TypedQuerySelectError::EmptySelect) => {
                self.diags.error_with_code(
                    span,
                    TYPED_QUERY_SELECT_DIAG_CODE,
                    format!(
                        "typed query select([...]) cannot be empty for {}; expected fields [{}]",
                        struct_name,
                        expected_fields.join(", ")
                    ),
                );
                return;
            }
            Err(TypedQuerySelectError::InvalidColumns) => {
                self.diags.error_with_code(
                    span,
                    TYPED_QUERY_SELECT_DIAG_CODE,
                    format!(
                        "typed query select([...]) must use string literal columns for {}; expected fields [{}]",
                        struct_name,
                        expected_fields.join(", ")
                    ),
                );
                return;
            }
        };
        self.check_join_select_columns_against_schema(base, &selected, span);
        let selected_fields: HashSet<String> = selected
            .iter()
            .map(|name| name.rsplit('.').next().unwrap_or(name.as_str()).to_string())
            .collect();
        let declared_fields: HashSet<String> = expected_fields.iter().cloned().collect();
        let mut missing: Vec<String> = expected_fields
            .iter()
            .filter(|field| !selected_fields.contains(field.as_str()))
            .cloned()
            .collect();
        let mut unexpected: Vec<String> = selected_fields
            .iter()
            .filter(|field| !declared_fields.contains(field.as_str()))
            .cloned()
            .collect();
        if missing.is_empty() && unexpected.is_empty() {
            return;
        }
        missing.sort();
        unexpected.sort();
        let mut details = Vec::new();
        if !missing.is_empty() {
            details.push(format!("missing [{}]", missing.join(", ")));
        }
        if !unexpected.is_empty() {
            details.push(format!("unexpected [{}]", unexpected.join(", ")));
        }
        self.diags.error_with_code(
            span,
            TYPED_QUERY_FIELD_MISMATCH_DIAG_CODE,
            format!(
                "typed query projection for {struct_name} does not match selected columns: {}; expected fields [{}]",
                details.join("; "),
                expected_fields.join(", ")
            ),
        );
    }

    /// Collect all table names in a query chain: the `from` table plus any `join`/`left_join` tables.
    fn collect_all_join_chain_tables(expr: &Expr) -> Vec<String> {
        let mut tables = Vec::new();
        let mut cur = expr;
        loop {
            let ExprKind::Call { callee, args, .. } = &cur.kind else {
                break;
            };
            let ExprKind::Member { base, name } = &callee.kind else {
                break;
            };
            match name.name.as_str() {
                "join" | "left_join" => {
                    if let Some(arg) = args.first() {
                        if let ExprKind::Literal(Literal::String(table)) = &arg.value.kind {
                            tables.push(table.clone());
                        }
                    }
                }
                _ => {
                    // db.from("table") detection: base is db ident, name is "from"
                    if name.name == "from" {
                        if let Some(arg) = args.first() {
                            if let ExprKind::Literal(Literal::String(table)) = &arg.value.kind {
                                tables.push(table.clone());
                            }
                        }
                        break;
                    }
                }
            }
            cur = base;
        }
        tables
    }

    /// When schema is available and joins are present, validate that qualified SELECT columns
    /// (e.g., `"posts.id"`) exist on the stated table.  Emits `FUSE_JOIN_UNKNOWN_COLUMN`.
    fn check_join_select_columns_against_schema(
        &mut self,
        base: &Expr,
        select_cols: &[String],
        span: Span,
    ) {
        if !self.db_schema.is_populated() {
            return;
        }
        let chain_tables = Self::collect_all_join_chain_tables(base);
        if chain_tables.len() < 2 {
            // No joins present — column validation already handled elsewhere.
            return;
        }
        let chain_table_set: std::collections::HashSet<String> = chain_tables
            .iter()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        for col_ref in select_cols {
            let mut parts = col_ref.splitn(2, '.');
            let (Some(table_part), Some(col_part)) = (parts.next(), parts.next()) else {
                continue; // Unqualified column — conservative, skip.
            };
            let table_lower = table_part.to_ascii_lowercase();
            if !chain_table_set.contains(&table_lower) {
                continue; // Unknown table in join chain — conservative, skip.
            }
            if self.db_schema.table(&table_lower).is_none() {
                continue; // Table not in schema — conservative, skip.
            }
            if self.db_schema.column(&table_lower, col_part).is_none() {
                self.diags.error_with_code(
                    span,
                    FUSE_JOIN_UNKNOWN_COLUMN,
                    format!("column `{col_part}` does not exist on table `{table_part}`"),
                );
            }
        }
    }

    fn extract_query_select_columns(
        &self,
        expr: &Expr,
    ) -> Result<Vec<String>, TypedQuerySelectError> {
        let ExprKind::Call { callee, args, .. } = &expr.kind else {
            return Err(TypedQuerySelectError::MissingSelect);
        };
        let ExprKind::Member { base, name } = &callee.kind else {
            return Err(TypedQuerySelectError::MissingSelect);
        };
        if !is_query_method_name(&name.name) {
            return Err(TypedQuerySelectError::MissingSelect);
        }
        match name.name.as_str() {
            "select" => {
                if args.len() != 1 {
                    return Err(TypedQuerySelectError::InvalidColumns);
                }
                let ExprKind::ListLit(items) = &args[0].value.kind else {
                    return Err(TypedQuerySelectError::InvalidColumns);
                };
                if items.is_empty() {
                    return Err(TypedQuerySelectError::EmptySelect);
                }
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let ExprKind::Literal(Literal::String(text)) = &item.kind else {
                        return Err(TypedQuerySelectError::InvalidColumns);
                    };
                    out.push(text.clone());
                }
                Ok(out)
            }
            "where" | "order_by" | "limit" | "one" | "all" | "join" | "left_join" | "group_by" => {
                self.extract_query_select_columns(base)
            }
            "from" => Err(TypedQuerySelectError::MissingSelect),
            _ => Err(TypedQuerySelectError::MissingSelect),
        }
    }

    /// Returns true if the query builder chain rooted at `expr` contains a `.group_by(...)` call.
    fn has_group_by_in_chain(expr: &Expr) -> bool {
        let ExprKind::Call { callee, .. } = &expr.kind else {
            return false;
        };
        let ExprKind::Member { base, name } = &callee.kind else {
            return false;
        };
        if name.name == "group_by" {
            return true;
        }
        if is_query_method_name(&name.name) {
            return Self::has_group_by_in_chain(base);
        }
        false
    }

    fn typed_query_target_fields(
        &self,
        target_type: &crate::ast::TypeRef,
        struct_name: &str,
    ) -> Option<Vec<String>> {
        if let Some(info) = self.type_info(struct_name) {
            return Some(info.fields.iter().map(|field| field.name.clone()).collect());
        }
        let crate::ast::TypeRefKind::Simple(ident) = &target_type.kind else {
            return None;
        };
        let (module_name, item_name) = split_qualified_type_name(&ident.name)?;
        let link = self.modules.get(module_name)?;
        let symbols = self.module_symbols.get(&link.id)?;
        let info = symbols.types.get(item_name)?;
        Some(info.fields.iter().map(|field| field.name.clone()).collect())
    }

    /// Emit FUSE_RAW_QUERY_UNANNOTATED if the expression is a db.exec or db.query call
    /// without a @raw_query annotation on the enclosing statement.
    fn check_unannotated_raw_query(&mut self, expr: &Expr) {
        if self.in_migration_block || self.user_declares("db") {
            return;
        }
        if is_raw_db_call(expr) {
            self.diags.warning_with_code(
                expr.span,
                FUSE_RAW_QUERY_UNANNOTATED,
                "db.exec/db.query call is missing @raw_query annotation; add @raw_query(\"justification\") or migrate to the typed query builder",
            );
        }
    }

    /// Check if a @raw_query-annotated statement's raw query could be expressed
    /// through the typed builder (FUSE_RAW_QUERY_AVOIDABLE).
    fn check_raw_query_avoidability(&mut self, stmt: &Stmt) {
        let expr = match &stmt.kind {
            StmtKind::Let { expr, .. } | StmtKind::Var { expr, .. } => expr,
            StmtKind::Expr(expr) => expr,
            _ => return,
        };
        // Walk the expression to find the raw SQL string in db.exec/db.query.
        let sql = extract_raw_query_sql(expr);
        if let Some(sql) = sql {
            if is_avoidable_raw_query(&sql) {
                self.diags.warning_with_code(
                    expr.span,
                    FUSE_RAW_QUERY_AVOIDABLE,
                    "this raw query appears to be expressible through the typed query builder; consider migrating",
                );
            }
        }
    }

    fn check_index(&mut self, base: &Expr, index: &Expr, is_optional: bool) -> Ty {
        let base_ty = self.check_expr(base);
        let mut inner = Self::unbox_transparent(base_ty.clone());
        if is_optional {
            match inner {
                Ty::Option(inner_ty) => inner = *inner_ty,
                Ty::Unknown => return Ty::Option(Box::new(Ty::Unknown)),
                Ty::List(_) | Ty::Map(_, _) => {}
                other => {
                    self.diags.error(
                        base.span,
                        format!("optional access on non-optional {}", other),
                    );
                    return Ty::Unknown;
                }
            }
        }
        let index_ty = self.check_expr(index);
        let value_ty = match inner {
            Ty::List(elem_ty) => {
                if !matches!(index_ty, Ty::Unknown) && !self.is_int_like(&index_ty) {
                    self.diags.error(index.span, "list index must be Int");
                }
                *elem_ty
            }
            Ty::Map(key_ty, value_ty) => {
                if !self.is_assignable(&index_ty, &key_ty) {
                    self.diags.error(index.span, "map index type mismatch");
                }
                *value_ty
            }
            Ty::Unknown => Ty::Unknown,
            other => {
                self.diags
                    .error(base.span, format!("type {} is not indexable", other));
                Ty::Unknown
            }
        };
        match value_ty {
            value_ty @ Ty::Option(_) => value_ty,
            value_ty if is_optional => Ty::Option(Box::new(value_ty)),
            value_ty => value_ty,
        }
    }

    fn lookup_field(&mut self, type_name: &str, field: &str, span: Span) -> Ty {
        if let Some((owner_id, field_ty)) = self.lookup_field_opt(type_name, field) {
            return self.resolve_type_ref_in(owner_id, &field_ty);
        }
        self.diags
            .error(span, format!("unknown field {} on {}", field, type_name));
        Ty::Unknown
    }

    fn lookup_external_member(
        &mut self,
        external: &str,
        name: &crate::ast::Ident,
        base: &Expr,
    ) -> Ty {
        let ty = self.lookup_external_member_ty(external, name, base);
        let Ty::Fn(mut sig) = ty else {
            return ty;
        };
        // Parameter names and optional flags come from the shared table (RFC 0023); builtins
        // that are not in it take positional arguments only.
        match crate::builtin_sigs::builtin_params(&format!("{external}.{}", name.name)) {
            Some(params) => {
                debug_assert_eq!(
                    params.len(),
                    sig.params.len(),
                    "builtin_sigs.rs and the checker disagree on {external}.{}",
                    name.name
                );
                if params.len() == sig.params.len() {
                    for (param, listed) in sig.params.iter_mut().zip(params) {
                        param.name = listed.name.to_string();
                        param.has_default = listed.optional;
                    }
                }
            }
            None => {
                self.builtin_member_calls.insert(name.span);
            }
        }
        Ty::Fn(sig)
    }

    fn lookup_external_member_ty(
        &mut self,
        external: &str,
        name: &crate::ast::Ident,
        base: &Expr,
    ) -> Ty {
        match external {
            "db" => self.lookup_db_member(name),
            "query" => self.lookup_query_member(name, base),
            "task" => self.lookup_task_member(name),
            "html" => self.lookup_html_member(name),
            "svg" => self.lookup_svg_member(name),
            "request" => self.lookup_request_member(name),
            "response" => self.lookup_response_member(name),
            "http" => self.lookup_http_member(name),
            "http.response" => self.lookup_http_response_member(name),
            "http.error" => self.lookup_http_error_member(name),
            "time" => self.lookup_time_member(name),
            "crypto" => self.lookup_crypto_member(name),
            "text" | "list" | "fs" | "process" | "i18n" => {
                self.lookup_tooling_member(external, name)
            }
            FS_ERROR if matches!(name.name.as_str(), "code" | "message" | "path") => Ty::String,
            _ => {
                self.diags.error(
                    name.span,
                    format!("{} has no field {}", external, name.name),
                );
                Ty::Unknown
            }
        }
    }

    /// `text`, `list`, `fs` and `process` members. Capability and context rules apply to
    /// naming the member, so they cannot be skipped by calling through a variable.
    fn lookup_tooling_member(&mut self, namespace: &str, name: &crate::ast::Ident) -> Ty {
        let (params, ret): (Vec<(&str, Ty)>, Ty) = match (namespace, name.name.as_str()) {
            ("text", "len" | "byte_len") => (vec![("s", Ty::String)], Ty::Int),
            ("text", "chars") => (vec![("s", Ty::String)], Ty::List(Box::new(Ty::String))),
            ("text", "slice") => (
                vec![("s", Ty::String), ("start", Ty::Int), ("count", Ty::Int)],
                Ty::String,
            ),
            ("text", "to_int") => (vec![("s", Ty::String)], Ty::Option(Box::new(Ty::Int))),
            ("text", "to_float") => (vec![("s", Ty::String)], Ty::Option(Box::new(Ty::Float))),
            ("list", "len") => (vec![("xs", Ty::List(Box::new(Ty::Unknown)))], Ty::Int),
            ("fs", "read") => (vec![("path", Ty::String)], Self::fs_result(Ty::String)),
            ("fs", "write") => (
                vec![("path", Ty::String), ("contents", Ty::String)],
                Self::fs_result(Ty::Unit),
            ),
            ("process", "exit") => (vec![("code", Ty::Int)], Ty::Unit),
            ("i18n", "parse") => (
                vec![("tag", Ty::String), ("locales", Ty::String)],
                Ty::Option(Box::new(Ty::String)),
            ),
            ("i18n", "plural") => (vec![("tag", Ty::String), ("n", Ty::Int)], Ty::String),
            ("i18n", "negotiate") => (
                vec![
                    ("header", Ty::Option(Box::new(Ty::String))),
                    ("locales", Ty::String),
                    ("default", Ty::String),
                ],
                Ty::String,
            ),
            _ => {
                self.diags.error(
                    name.span,
                    format!("unknown {namespace} method {}", name.name),
                );
                return Ty::Unknown;
            }
        };
        match namespace {
            "fs" => {
                if self.in_spawn_scope() {
                    self.diags.error(
                        name.span,
                        "spawn blocks cannot call side-effect builtin fs.*",
                    );
                }
                self.require_capability(name.span, Capability::Fs, "fs call");
            }
            "process" => self.check_exit_context(name.span),
            "i18n" if !self.in_generated_i18n_module(self.module_id) => {
                self.diags.error_with_code(
                    name.span,
                    FUSE_I18N_INTERNAL,
                    format!(
                        "i18n.{} is internal to `std:i18n`; use `import I18n from \"std:i18n\"`",
                        name.name
                    ),
                );
            }
            _ => {}
        }
        Ty::Fn(FnSig {
            type_params: Vec::new(),
            params: params
                .into_iter()
                .map(|(name, ty)| ParamSig {
                    name: name.to_string(),
                    ty,
                    has_default: false,
                })
                .collect(),
            ret: Box::new(ret),
        })
    }

    /// `std:i18n` and the modules generated from catalogs may use the internal `i18n.*` builtins.
    fn in_generated_i18n_module(&self, module_id: ModuleId) -> bool {
        self.module_paths.get(&module_id).is_some_and(|p| {
            crate::loader::is_std_i18n_virtual_path(p)
                || crate::loader::is_i18n_catalog_virtual_path(p)
        })
    }

    /// The type named `name`, declared as a record in `module_id`. `std:i18n`'s `Locale` is the
    /// one declaration that is a scalar (RFC 0022).
    fn struct_ty(&self, module_id: ModuleId, name: &str) -> Ty {
        if name == "Locale" && self.in_std_i18n_module(module_id) {
            Ty::Locale
        } else {
            Ty::Struct(name.to_string())
        }
    }

    fn in_std_i18n_module(&self, module_id: ModuleId) -> bool {
        self.module_paths
            .get(&module_id)
            .is_some_and(|p| crate::loader::is_std_i18n_virtual_path(p))
    }

    fn fs_result(ok: Ty) -> Ty {
        Ty::Result(Box::new(ok), Box::new(Ty::External(FS_ERROR.to_string())))
    }

    fn check_exit_context(&mut self, span: Span) {
        let context = if self.in_spawn_scope() {
            Some("spawn blocks")
        } else if self.transaction_scope_depth > 0 {
            Some("transaction blocks")
        } else {
            self.exit_forbidden
        };
        if let Some(context) = context {
            self.diags.error_with_code(
                span,
                FUSE_EXIT_CONTEXT,
                format!("process.exit is not allowed in {context}"),
            );
        }
    }

    fn lookup_html_member(&mut self, name: &crate::ast::Ident) -> Ty {
        match name.name.as_str() {
            "text" | "raw" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "value".to_string(),
                    ty: Ty::String,
                    has_default: false,
                }],
                ret: Box::new(Ty::Html),
            }),
            "node" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "name".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "attrs".to_string(),
                        ty: Ty::Map(Box::new(Ty::String), Box::new(Ty::String)),
                        has_default: false,
                    },
                    ParamSig {
                        name: "children".to_string(),
                        ty: Ty::List(Box::new(Ty::Html)),
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::Html),
            }),
            "render" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "value".to_string(),
                    ty: Ty::Html,
                    has_default: false,
                }],
                ret: Box::new(Ty::String),
            }),
            _ => {
                self.diags
                    .error(name.span, format!("unknown html method {}", name.name));
                Ty::Unknown
            }
        }
    }

    fn lookup_svg_member(&mut self, name: &crate::ast::Ident) -> Ty {
        match name.name.as_str() {
            "inline" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "name".to_string(),
                    ty: Ty::String,
                    has_default: false,
                }],
                ret: Box::new(Ty::Html),
            }),
            _ => {
                self.diags
                    .error(name.span, format!("unknown svg method {}", name.name));
                Ty::Unknown
            }
        }
    }

    fn lookup_request_member(&mut self, name: &crate::ast::Ident) -> Ty {
        match name.name.as_str() {
            "header" | "cookie" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "name".to_string(),
                    ty: Ty::String,
                    has_default: false,
                }],
                ret: Box::new(Ty::Option(Box::new(Ty::String))),
            }),
            _ => {
                self.diags
                    .error(name.span, format!("unknown request method {}", name.name));
                Ty::Unknown
            }
        }
    }

    fn lookup_response_member(&mut self, name: &crate::ast::Ident) -> Ty {
        match name.name.as_str() {
            "header" | "cookie" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "name".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "value".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::Unit),
            }),
            "delete_cookie" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "name".to_string(),
                    ty: Ty::String,
                    has_default: false,
                }],
                ret: Box::new(Ty::Unit),
            }),
            _ => {
                self.diags
                    .error(name.span, format!("unknown response method {}", name.name));
                Ty::Unknown
            }
        }
    }

    fn lookup_time_member(&mut self, name: &crate::ast::Ident) -> Ty {
        match name.name.as_str() {
            "now" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![],
                ret: Box::new(Ty::Int),
            }),
            "sleep" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "ms".to_string(),
                    ty: Ty::Int,
                    has_default: false,
                }],
                ret: Box::new(Ty::Unit),
            }),
            "format" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "epoch".to_string(),
                        ty: Ty::Int,
                        has_default: false,
                    },
                    ParamSig {
                        name: "fmt".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::String),
            }),
            "parse" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "text".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "fmt".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::Result(Box::new(Ty::Int), Box::new(Ty::Error))),
            }),
            _ => {
                self.diags
                    .error(name.span, format!("unknown time method {}", name.name));
                Ty::Unknown
            }
        }
    }

    fn lookup_http_member(&mut self, name: &crate::ast::Ident) -> Ty {
        let response_ty = Ty::External("http.response".to_string());
        let error_ty = Ty::External("http.error".to_string());
        let headers_ty = Ty::Map(Box::new(Ty::String), Box::new(Ty::String));
        match name.name.as_str() {
            "request" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "method".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "url".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "body".to_string(),
                        ty: Ty::String,
                        has_default: true,
                    },
                    ParamSig {
                        name: "headers".to_string(),
                        ty: headers_ty.clone(),
                        has_default: true,
                    },
                    ParamSig {
                        name: "timeout_ms".to_string(),
                        ty: Ty::Int,
                        has_default: true,
                    },
                ],
                ret: Box::new(Ty::Result(Box::new(response_ty), Box::new(error_ty))),
            }),
            "get" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "url".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "headers".to_string(),
                        ty: headers_ty,
                        has_default: true,
                    },
                    ParamSig {
                        name: "timeout_ms".to_string(),
                        ty: Ty::Int,
                        has_default: true,
                    },
                ],
                ret: Box::new(Ty::Result(
                    Box::new(Ty::External("http.response".to_string())),
                    Box::new(Ty::External("http.error".to_string())),
                )),
            }),
            "post" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "url".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "body".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "headers".to_string(),
                        ty: Ty::Map(Box::new(Ty::String), Box::new(Ty::String)),
                        has_default: true,
                    },
                    ParamSig {
                        name: "timeout_ms".to_string(),
                        ty: Ty::Int,
                        has_default: true,
                    },
                ],
                ret: Box::new(Ty::Result(
                    Box::new(Ty::External("http.response".to_string())),
                    Box::new(Ty::External("http.error".to_string())),
                )),
            }),
            _ => {
                self.diags
                    .error(name.span, format!("unknown http method {}", name.name));
                Ty::Unknown
            }
        }
    }

    fn lookup_http_response_member(&mut self, name: &crate::ast::Ident) -> Ty {
        match name.name.as_str() {
            "method" | "url" | "body" => Ty::String,
            "status" => Ty::Int,
            "headers" => Ty::Map(Box::new(Ty::String), Box::new(Ty::String)),
            _ => {
                self.diags.error(
                    name.span,
                    format!("unknown http response field {}", name.name),
                );
                Ty::Unknown
            }
        }
    }

    fn lookup_http_error_member(&mut self, name: &crate::ast::Ident) -> Ty {
        match name.name.as_str() {
            "code" | "message" | "method" | "url" => Ty::String,
            "status" => Ty::Option(Box::new(Ty::Int)),
            "headers" => Ty::Map(Box::new(Ty::String), Box::new(Ty::String)),
            "body" => Ty::Option(Box::new(Ty::String)),
            _ => {
                self.diags
                    .error(name.span, format!("unknown http error field {}", name.name));
                Ty::Unknown
            }
        }
    }

    fn lookup_crypto_member(&mut self, name: &crate::ast::Ident) -> Ty {
        match name.name.as_str() {
            "hash" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "algo".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "data".to_string(),
                        ty: Ty::Bytes,
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::Bytes),
            }),
            "hmac" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "algo".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "key".to_string(),
                        ty: Ty::Bytes,
                        has_default: false,
                    },
                    ParamSig {
                        name: "data".to_string(),
                        ty: Ty::Bytes,
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::Bytes),
            }),
            "random_bytes" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "n".to_string(),
                    ty: Ty::Int,
                    has_default: false,
                }],
                ret: Box::new(Ty::Bytes),
            }),
            "constant_time_eq" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "a".to_string(),
                        ty: Ty::Bytes,
                        has_default: false,
                    },
                    ParamSig {
                        name: "b".to_string(),
                        ty: Ty::Bytes,
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::Bool),
            }),
            _ => {
                self.diags
                    .error(name.span, format!("unknown crypto method {}", name.name));
                Ty::Unknown
            }
        }
    }

    fn lookup_db_member(&mut self, name: &crate::ast::Ident) -> Ty {
        let sql_arg = ParamSig {
            name: "sql".to_string(),
            ty: Ty::String,
            has_default: false,
        };
        let row_ty = Ty::Map(Box::new(Ty::String), Box::new(Ty::Unknown));
        match name.name.as_str() {
            "exec" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![sql_arg.clone()],
                ret: Box::new(Ty::Unit),
            }),
            "query" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![sql_arg.clone()],
                ret: Box::new(Ty::List(Box::new(row_ty))),
            }),
            "one" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![sql_arg],
                ret: Box::new(Ty::Option(Box::new(row_ty))),
            }),
            "from" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "table".to_string(),
                    ty: Ty::String,
                    has_default: false,
                }],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            _ => {
                self.diags
                    .error(name.span, format!("unknown db method {}", name.name));
                Ty::Unknown
            }
        }
    }

    fn lookup_query_member(&mut self, name: &crate::ast::Ident, base: &Expr) -> Ty {
        let row_ty = Ty::Map(Box::new(Ty::String), Box::new(Ty::Unknown));
        match name.name.as_str() {
            "select" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "columns".to_string(),
                    ty: Ty::List(Box::new(Ty::String)),
                    has_default: false,
                }],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            "where" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "column".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "op".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "value".to_string(),
                        ty: Ty::Unknown,
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            "order_by" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "column".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "dir".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            "limit" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "n".to_string(),
                    ty: Ty::Int,
                    has_default: false,
                }],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            "insert" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "value".to_string(),
                    ty: Ty::Unknown,
                    has_default: false,
                }],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            "upsert" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "value".to_string(),
                    ty: Ty::Unknown,
                    has_default: false,
                }],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            "update" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "column".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "value".to_string(),
                        ty: Ty::Unknown,
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            "delete" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            "join" | "left_join" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![
                    ParamSig {
                        name: "table".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "left_col".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                    ParamSig {
                        name: "right_col".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    },
                ],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            "group_by" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![ParamSig {
                    name: "fields".to_string(),
                    ty: Ty::List(Box::new(Ty::String)),
                    has_default: false,
                }],
                ret: Box::new(Ty::External("query".to_string())),
            }),
            "avg" => {
                let ret = if Self::has_group_by_in_chain(base) {
                    Ty::List(Box::new(Ty::Map(
                        Box::new(Ty::String),
                        Box::new(Ty::Unknown),
                    )))
                } else {
                    Ty::Float
                };
                Ty::Fn(FnSig {
                    type_params: Vec::new(),
                    params: vec![ParamSig {
                        name: "field".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    }],
                    ret: Box::new(ret),
                })
            }
            "sum" => {
                let ret = if Self::has_group_by_in_chain(base) {
                    Ty::List(Box::new(Ty::Map(
                        Box::new(Ty::String),
                        Box::new(Ty::Unknown),
                    )))
                } else {
                    // Without schema information we conservatively accept both Int and Float
                    // by returning Unknown; callers annotating -> Int or -> Float are both valid.
                    Ty::Unknown
                };
                Ty::Fn(FnSig {
                    type_params: Vec::new(),
                    params: vec![ParamSig {
                        name: "field".to_string(),
                        ty: Ty::String,
                        has_default: false,
                    }],
                    ret: Box::new(ret),
                })
            }
            // count() returns List<Map<String,Int>> when preceded by group_by(), Int otherwise.
            "count" => {
                let ret = if Self::has_group_by_in_chain(base) {
                    Ty::List(Box::new(Ty::Map(Box::new(Ty::String), Box::new(Ty::Int))))
                } else {
                    Ty::Int
                };
                Ty::Fn(FnSig {
                    type_params: Vec::new(),
                    params: vec![],
                    ret: Box::new(ret),
                })
            }
            "one" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![],
                ret: Box::new(Ty::Option(Box::new(row_ty.clone()))),
            }),
            "all" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![],
                ret: Box::new(Ty::List(Box::new(row_ty.clone()))),
            }),
            // count_into<T>() is only valid with a type argument (handled via check_typed_query_call).
            // Return a fallback List type here for the no-type-arg case.
            "count_into" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![],
                ret: Box::new(Ty::List(Box::new(Ty::Map(
                    Box::new(Ty::String),
                    Box::new(Ty::Int),
                )))),
            }),
            "exec" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![],
                ret: Box::new(Ty::Unit),
            }),
            "sql" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![],
                ret: Box::new(Ty::String),
            }),
            "params" => Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: vec![],
                ret: Box::new(Ty::List(Box::new(Ty::Unknown))),
            }),
            "right_join" | "outer_join" | "cross_join" | "full_join" | "self_join" => {
                self.diags.error_with_code(
                    name.span,
                    FUSE_JOIN_UNSUPPORTED_TYPE,
                    format!(
                        "`{}` is not supported in v1.2; only `join` (INNER) and `left_join` (LEFT) are available",
                        name.name
                    ),
                );
                Ty::Unknown
            }
            _ => {
                self.diags
                    .error(name.span, format!("unknown query method {}", name.name));
                Ty::Unknown
            }
        }
    }

    /// Walk a query builder chain and return the `db.from("tablename")` table name, if found.
    fn extract_from_table_name(expr: &Expr) -> Option<String> {
        let ExprKind::Call { callee, args, .. } = &expr.kind else {
            return None;
        };
        let ExprKind::Member { base, name } = &callee.kind else {
            return None;
        };
        if let ExprKind::Ident(base_ident) = &base.kind {
            if base_ident.name == "db" && name.name == "from" {
                if let Some(arg) = args.first() {
                    if let ExprKind::Literal(Literal::String(table)) = &arg.value.kind {
                        return Some(table.clone());
                    }
                }
            }
        }
        // Recurse into base of the chain.
        Self::extract_from_table_name(base)
    }

    /// Parse a `"table.column"` join condition reference.  Returns `(table, column)`.
    fn parse_col_ref(s: &str) -> Option<(&str, &str)> {
        let dot = s.find('.')?;
        Some((&s[..dot], &s[dot + 1..]))
    }

    /// Schema-validated handling for `sum(field)`, `avg(field)`, `join(...)`, `left_join(...)`.
    /// Returns `Some(Ty)` when the call is handled here; `None` to fall through to
    /// standard call type-checking.
    fn check_query_schema_call(
        &mut self,
        callee: &Expr,
        args: &[crate::ast::CallArg],
        span: crate::span::Span,
    ) -> Option<Ty> {
        let ExprKind::Member { base, name } = &callee.kind else {
            return None;
        };
        // Only handle known query-builder method names.
        if !matches!(name.name.as_str(), "sum" | "avg" | "join" | "left_join") {
            return None;
        }
        // Only proceed if the chain is syntactically rooted at db.from(...).
        // This avoids evaluating unrelated member calls (e.g. Module.method).
        if self.user_declares("db") || Self::extract_from_table_name(base).is_none() {
            return None;
        }
        // Evaluate the inner chain to trigger capability and type checks.
        let _ = self.check_expr(base);
        match name.name.as_str() {
            "sum" | "avg" => {
                // Determine precise return type from column schema.
                let field_name = args.first().and_then(|a| {
                    if let ExprKind::Literal(Literal::String(s)) = &a.value.kind {
                        Some(s.clone())
                    } else {
                        None
                    }
                });
                let table_name = Self::extract_from_table_name(base);
                let grouped_ret_ty = Ty::List(Box::new(Ty::Map(
                    Box::new(Ty::String),
                    Box::new(Ty::Unknown),
                )));
                let ret_ty = if let (Some(table), Some(field)) = (&table_name, &field_name) {
                    match self.db_schema.column(table, field) {
                        Some(col) if !col.col_type.is_numeric() => {
                            self.diags.error_with_code(
                                span,
                                FUSE_AGG_TYPE_MISMATCH,
                                format!(
                                    "`.{}()` requires a numeric column, but `{}` on table `{}` is not numeric",
                                    name.name, field, table
                                ),
                            );
                            Ty::Unknown
                        }
                        Some(col) => {
                            if Self::has_group_by_in_chain(base) {
                                grouped_ret_ty
                            } else if name.name == "avg"
                                || col.col_type == crate::sema::db_schema::SqlColType::Real
                            {
                                Ty::Float
                            } else {
                                Ty::Int
                            }
                        }
                        // Column not found in schema — conservative: accept both Int and Float.
                        None => {
                            if Self::has_group_by_in_chain(base) {
                                grouped_ret_ty
                            } else if name.name == "avg" {
                                Ty::Float
                            } else {
                                Ty::Unknown
                            }
                        }
                    }
                } else {
                    if Self::has_group_by_in_chain(base) {
                        grouped_ret_ty
                    } else if name.name == "avg" {
                        Ty::Float
                    } else {
                        Ty::Unknown
                    }
                };
                // Type-check the field arg.
                if let Some(first) = args.first() {
                    let arg_ty = self.check_expr(&first.value);
                    if !self.is_assignable(&arg_ty, &Ty::String) {
                        self.type_mismatch(first.span, &Ty::String, &arg_ty);
                    }
                }
                Some(ret_ty)
            }
            "join" | "left_join" => {
                // Type-check all args first.
                for arg in args {
                    self.check_expr(&arg.value);
                }
                // Schema-validate column references (table, left_col, right_col).
                let right_table = args.first().and_then(|a| {
                    if let ExprKind::Literal(Literal::String(s)) = &a.value.kind {
                        Some(s.clone())
                    } else {
                        None
                    }
                });
                let left_col_str = args.get(1).and_then(|a| {
                    if let ExprKind::Literal(Literal::String(s)) = &a.value.kind {
                        Some(s.clone())
                    } else {
                        None
                    }
                });
                let right_col_str = args.get(2).and_then(|a| {
                    if let ExprKind::Literal(Literal::String(s)) = &a.value.kind {
                        Some(s.clone())
                    } else {
                        None
                    }
                });
                if self.db_schema.is_populated() {
                    if let Some(left_ref) = &left_col_str {
                        if let Some((tbl, col)) = Self::parse_col_ref(left_ref) {
                            if self.db_schema.table(tbl).is_some()
                                && self.db_schema.column(tbl, col).is_none()
                            {
                                self.diags.error_with_code(
                                    span,
                                    FUSE_JOIN_UNKNOWN_COLUMN,
                                    format!("unknown column `{}` on table `{}`", col, tbl),
                                );
                            }
                        }
                    }
                    if let Some(right_ref) = &right_col_str {
                        if let Some((tbl, col)) = Self::parse_col_ref(right_ref) {
                            if self.db_schema.table(tbl).is_some()
                                && self.db_schema.column(tbl, col).is_none()
                            {
                                self.diags.error_with_code(
                                    span,
                                    FUSE_JOIN_UNKNOWN_COLUMN,
                                    format!("unknown column `{}` on table `{}`", col, tbl),
                                );
                            }
                        }
                    }
                    // For left_join: right-side columns that map to non-nullable fields
                    // in the projected type should be Option. We can only check this
                    // once we know the projected type T (at .one<T>()/.all<T>() time).
                    // Emit FUSE_JOIN_TYPE_MISMATCH there instead.
                    let _ = right_table;
                }
                Some(Ty::External("query".to_string()))
            }
            _ => None,
        }
    }

    /// Collect the right-side table names of all `.left_join(table, ...)` calls in the chain.
    fn collect_left_join_right_tables(expr: &Expr) -> Vec<String> {
        let mut tables = Vec::new();
        let mut cur = expr;
        loop {
            let ExprKind::Call { callee, args, .. } = &cur.kind else {
                break;
            };
            let ExprKind::Member { base, name } = &callee.kind else {
                break;
            };
            if name.name == "left_join" {
                if let Some(arg) = args.first() {
                    if let ExprKind::Literal(Literal::String(table)) = &arg.value.kind {
                        tables.push(table.clone());
                    }
                }
            }
            cur = base;
        }
        tables
    }

    /// Check that fields in the projected type `T` which correspond to right-side
    /// left_join columns are declared as `Option<F>`.  Emits `FUSE_JOIN_TYPE_MISMATCH`.
    fn check_left_join_option_fields(&mut self, query_chain: &Expr, struct_name: &str, span: Span) {
        if !self.db_schema.is_populated() {
            return;
        }
        let right_tables = Self::collect_left_join_right_tables(query_chain);
        if right_tables.is_empty() {
            return;
        }
        let Some(type_info) = self.type_info(struct_name).cloned() else {
            return;
        };
        for field in &type_info.fields {
            let field_name_lower = field.name.to_ascii_lowercase();
            // Check if this field name maps to a column in any right-side table.
            let is_right_col = right_tables
                .iter()
                .any(|rt| self.db_schema.column(rt, &field_name_lower).is_some());
            if !is_right_col {
                continue;
            }
            // The field type must be Option<F>.
            let resolved = self.resolve_type_ref(&field.ty);
            if !matches!(resolved, Ty::Option(_)) && !resolved.is_unknown() {
                self.diags.error_with_code(
                    span,
                    FUSE_JOIN_TYPE_MISMATCH,
                    format!(
                        "field `{}` in `{}` comes from a LEFT JOIN table and must be declared as `Option<...>` (left-join right-side columns can be null)",
                        field.name, struct_name
                    ),
                );
            }
        }
    }

    fn lookup_task_member(&mut self, name: &crate::ast::Ident) -> Ty {
        self.diags.error(
            name.span,
            format!(
                "task.{} was removed in v0.2.0; use spawn + await instead",
                name.name
            ),
        );
        Ty::Unknown
    }

    fn lookup_config_field(&mut self, type_name: &str, field: &str, span: Span) -> Ty {
        let field_ty = self.lookup_config_field_opt(type_name, field);
        if let Some(field_ty) = field_ty {
            return self.resolve_type_ref(&field_ty);
        }
        self.diags
            .error(span, format!("unknown field {} on {}", field, type_name));
        Ty::Unknown
    }

    fn lookup_config_field_opt(&self, type_name: &str, field: &str) -> Option<crate::ast::TypeRef> {
        self.config_info(type_name).and_then(|info| {
            info.fields
                .iter()
                .find(|f| f.name == field)
                .map(|field_info| field_info.ty.clone())
        })
    }

    /// The field's declared type and the module it resolves in.
    fn lookup_field_opt(
        &self,
        type_name: &str,
        field: &str,
    ) -> Option<(ModuleId, crate::ast::TypeRef)> {
        // A value can have a type that this module only reaches through an alias.
        let (owner_id, info) = self
            .type_info(type_name)
            .map(|info| (self.module_id, info))
            .or_else(|| {
                self.modules
                    .modules
                    .values()
                    .filter_map(|link| {
                        let symbols = self.module_symbols.get(&link.id)?;
                        Some((link.id, symbols.types.get(type_name)?))
                    })
                    .min_by_key(|(id, _)| *id)
            })?;
        let field_info = info.fields.iter().find(|f| f.name == field)?;
        Some((owner_id, field_info.ty.clone()))
    }

    fn lookup_enum_variant_opt(
        &self,
        enum_name: &str,
        variant: &str,
    ) -> Option<super::symbols::EnumVariantInfo> {
        self.enum_info(enum_name).and_then(|info| {
            info.variants
                .iter()
                .find(|item| item.name == variant)
                .cloned()
        })
    }

    fn interface_info_in(
        &self,
        module_id: ModuleId,
        name: &str,
    ) -> Option<&super::symbols::InterfaceInfo> {
        if let Some((module_name, item_name)) = split_qualified_type_name(name) {
            let module_map = self.module_maps.get(&module_id).unwrap_or(self.modules);
            let link = module_map.get(module_name)?;
            let symbols = self.module_symbols.get(&link.id)?;
            return symbols.interfaces.get(item_name);
        }
        let symbols = self.module_symbols.get(&module_id).unwrap_or(self.symbols);
        if let Some(info) = symbols.interfaces.get(name) {
            return Some(info);
        }
        let import_items = self
            .module_import_items
            .get(&module_id)
            .unwrap_or(self.import_items);
        let link = import_items.get(name)?;
        let symbols = self.module_symbols.get(&link.id)?;
        symbols.interfaces.get(name)
    }

    fn interface_info_in_scope(&self, name: &str) -> Option<&super::symbols::InterfaceInfo> {
        self.interface_info_in(self.module_id, name)
    }

    fn interface_owner_in(&self, module_id: ModuleId, name: &str) -> Option<ModuleId> {
        if let Some((module_name, item_name)) = split_qualified_type_name(name) {
            let module_map = self.module_maps.get(&module_id).unwrap_or(self.modules);
            let link = module_map.get(module_name)?;
            let symbols = self.module_symbols.get(&link.id)?;
            return symbols
                .interfaces
                .contains_key(item_name)
                .then_some(link.id);
        }
        let symbols = self.module_symbols.get(&module_id).unwrap_or(self.symbols);
        if symbols.interfaces.contains_key(name) {
            return Some(module_id);
        }
        let import_items = self
            .module_import_items
            .get(&module_id)
            .unwrap_or(self.import_items);
        let link = import_items.get(name)?;
        let symbols = self.module_symbols.get(&link.id)?;
        symbols.interfaces.contains_key(name).then_some(link.id)
    }

    fn interface_owner_in_scope(&self, name: &str) -> Option<ModuleId> {
        self.interface_owner_in(self.module_id, name)
    }

    fn resolve_impl_target(&mut self, ident: &crate::ast::Ident) -> Option<(Ty, Option<ModuleId>)> {
        self.resolve_nominal_type_in_scope(&ident.name, ident.span)
    }

    fn resolve_nominal_type_in_scope(
        &mut self,
        name: &str,
        span: Span,
    ) -> Option<(Ty, Option<ModuleId>)> {
        if let Some((module_name, item_name)) = split_qualified_type_name(name) {
            let module_map = self
                .module_maps
                .get(&self.module_id)
                .unwrap_or(self.modules);
            let Some(link) = module_map.get(module_name) else {
                self.diags
                    .error(span, format!("unknown module {}", module_name));
                return None;
            };
            let Some(symbols) = self.module_symbols.get(&link.id) else {
                self.diags
                    .error(span, format!("unknown module {}", module_name));
                return None;
            };
            if symbols.types.contains_key(item_name) {
                return Some((self.struct_ty(link.id, item_name), Some(link.id)));
            }
            if symbols.enums.contains_key(item_name) {
                return Some((Ty::Enum(item_name.to_string()), Some(link.id)));
            }
            if symbols.interfaces.contains_key(item_name) {
                self.diags.error_with_code(
                    span,
                    FUSE_INTERFACE_NOT_A_TYPE,
                    format!("{}.{} is an interface, not a type", module_name, item_name),
                );
                return None;
            }
            self.diags
                .error(span, format!("unknown type {}.{}", module_name, item_name));
            return None;
        }
        if self.symbols.types.contains_key(name) {
            return Some((self.struct_ty(self.module_id, name), Some(self.module_id)));
        }
        if self.symbols.enums.contains_key(name) {
            return Some((Ty::Enum(name.to_string()), Some(self.module_id)));
        }
        if self.symbols.interfaces.contains_key(name) {
            self.diags.error_with_code(
                span,
                FUSE_INTERFACE_NOT_A_TYPE,
                format!("{} is an interface, not a type", name),
            );
            return None;
        }
        if let Some(link) = self.import_items.get(name) {
            if let Some(symbols) = self.module_symbols.get(&link.id) {
                if symbols.types.contains_key(name) {
                    return Some((self.struct_ty(link.id, name), Some(link.id)));
                }
                if symbols.enums.contains_key(name) {
                    return Some((Ty::Enum(name.to_string()), Some(link.id)));
                }
                if symbols.interfaces.contains_key(name) {
                    self.diags.error_with_code(
                        span,
                        FUSE_INTERFACE_NOT_A_TYPE,
                        format!("{} is an interface, not a type", name),
                    );
                    return None;
                }
            }
        }
        match name {
            "Unit" | "Int" | "Float" | "Bool" | "String" | "Bytes" | "Html" | "Id" | "Email"
            | "Error" => {
                self.diags
                    .error(span, format!("{} is not a nominal impl target", name));
            }
            _ => self.diags.error(span, format!("unknown type {}", name)),
        }
        None
    }

    fn module_package_root(&self, module_id: ModuleId) -> Option<PathBuf> {
        let path = self.module_paths.get(&module_id)?;
        if path.to_string_lossy().starts_with('<') {
            return None;
        }
        Some(crate::manifest::find_workspace_root_for_entry(path))
    }

    fn check_impl_duplicate(&mut self, decl: &crate::ast::ImplDecl) {
        let current_pkg = self.module_package_root(self.module_id);
        let mut count = 0usize;
        for (module_id, symbols) in self.module_symbols {
            let same_pkg = match (&current_pkg, self.module_package_root(*module_id)) {
                (Some(left), Some(right)) => *left == right,
                _ => *module_id == self.module_id,
            };
            if !same_pkg {
                continue;
            }
            count += symbols
                .impls
                .iter()
                .filter(|item| {
                    item.interface == decl.interface.name && item.target == decl.target.name
                })
                .count();
        }
        if count > 1 {
            self.diags.error_with_code(
                decl.span,
                FUSE_IMPL_DUPLICATE,
                format!(
                    "duplicate impl {} for {} in the same package",
                    decl.interface.name, decl.target.name
                ),
            );
        }
    }

    fn check_impl_orphan(&mut self, decl: &crate::ast::ImplDecl, target_owner: Option<ModuleId>) {
        let Some(current_pkg) = self.module_package_root(self.module_id) else {
            return;
        };
        let interface_owner = self.interface_owner_in_scope(&decl.interface.name);
        let interface_pkg = interface_owner.and_then(|id| self.module_package_root(id));
        let target_pkg = target_owner.and_then(|id| self.module_package_root(id));
        let external_interface = interface_pkg
            .as_ref()
            .is_some_and(|pkg| *pkg != current_pkg);
        let external_target = target_pkg.as_ref().is_some_and(|pkg| *pkg != current_pkg);
        if external_interface && external_target {
            self.diags.error_with_code(
                decl.span,
                FUSE_IMPL_ORPHAN,
                format!(
                    "impl {} for {} is orphaned in this package",
                    decl.interface.name, decl.target.name
                ),
            );
        }
    }

    fn impl_method_uses_self(
        &self,
        module_id: ModuleId,
        interface: &str,
        target: &str,
        method: &str,
    ) -> Option<bool> {
        self.module_symbols
            .get(&module_id)?
            .impls
            .iter()
            .find(|item| item.interface == interface && item.target == target)
            .and_then(|item| {
                item.methods
                    .iter()
                    .find(|candidate| candidate.name == method)
            })
            .map(|method| method.uses_self)
    }

    fn lookup_nominal_type_in_scope_silent(
        &self,
        module_id: ModuleId,
        name: &str,
    ) -> Option<(Ty, Option<ModuleId>)> {
        if let Some((module_name, item_name)) = split_qualified_type_name(name) {
            let module_map = self.module_maps.get(&module_id).unwrap_or(self.modules);
            let link = module_map.get(module_name)?;
            let symbols = self.module_symbols.get(&link.id)?;
            if symbols.types.contains_key(item_name) {
                return Some((self.struct_ty(link.id, item_name), Some(link.id)));
            }
            if symbols.enums.contains_key(item_name) {
                return Some((Ty::Enum(item_name.to_string()), Some(link.id)));
            }
            return None;
        }
        let symbols = self.module_symbols.get(&module_id).unwrap_or(self.symbols);
        if symbols.types.contains_key(name) {
            return Some((self.struct_ty(module_id, name), Some(module_id)));
        }
        if symbols.enums.contains_key(name) {
            return Some((Ty::Enum(name.to_string()), Some(module_id)));
        }
        let import_items = self
            .module_import_items
            .get(&module_id)
            .unwrap_or(self.import_items);
        let link = import_items.get(name)?;
        let symbols = self.module_symbols.get(&link.id)?;
        if symbols.types.contains_key(name) {
            return Some((self.struct_ty(link.id, name), Some(link.id)));
        }
        if symbols.enums.contains_key(name) {
            return Some((Ty::Enum(name.to_string()), Some(link.id)));
        }
        None
    }

    fn resolve_impl_method(
        &mut self,
        target_name: &str,
        name: &crate::ast::Ident,
        kind: InterfaceMethodKind,
    ) -> Option<ResolvedImplMethod> {
        let mut candidates: Vec<(ModuleId, super::symbols::ImplMethodInfo, String)> = Vec::new();
        for (module_id, symbols) in self.module_symbols {
            for impl_info in &symbols.impls {
                if impl_info.target != target_name {
                    continue;
                }
                for method in &impl_info.methods {
                    let method_kind = if method.uses_self {
                        InterfaceMethodKind::Instance
                    } else {
                        InterfaceMethodKind::Associated
                    };
                    if method.name == name.name && method_kind == kind {
                        candidates.push((*module_id, method.clone(), impl_info.interface.clone()));
                    }
                }
            }
        }
        if candidates.is_empty() {
            return None;
        }
        if candidates.len() > 1 {
            self.diags.error(
                name.span,
                format!(
                    "ambiguous interface method {} for {}",
                    name.name, target_name
                ),
            );
        }
        let (module_id, method, interface) = candidates.remove(0);
        if !method.type_params.is_empty() {
            self.method_targets.insert(
                name.span,
                MethodTarget {
                    module_id,
                    interface,
                    target: target_name.to_string(),
                    method: method.name.clone(),
                },
            );
        }
        let target_ty = self.resolve_simple_type_name_in(module_id, target_name, method.span);
        let prev_self = self.current_self_type.clone();
        self.current_self_type = Some(target_ty.clone());
        let sig = self.with_ref_type_params(
            module_id,
            &method.type_params,
            &method.where_clause,
            |this, type_params| {
                let params = method
                    .params
                    .iter()
                    .map(|param| ParamSig {
                        name: param.name.clone(),
                        ty: this.resolve_type_ref_in(module_id, &param.ty),
                        has_default: param.has_default,
                    })
                    .collect();
                let ret = method
                    .ret
                    .as_ref()
                    .map(|ty| this.resolve_type_ref_in(module_id, ty))
                    .unwrap_or(Ty::Unit);
                FnSig {
                    type_params,
                    params,
                    ret: Box::new(ret),
                }
            },
        );
        self.current_self_type = prev_self;
        Some(ResolvedImplMethod { sig })
    }

    fn resolve_interface_bound_method(
        &mut self,
        type_param: &str,
        name: &crate::ast::Ident,
        _associated_receiver: bool,
    ) -> Option<FnSig> {
        let interface_name = self.lookup_type_param_bound(type_param)??;
        let interface_owner = self
            .interface_owner_in_scope(&interface_name)
            .unwrap_or(self.module_id);
        let member = self
            .interface_info_in_scope(&interface_name)?
            .members
            .iter()
            .find(|member| member.name == name.name)
            .cloned()?;
        let prev_self = self.current_self_type.clone();
        self.current_self_type = Some(Ty::TypeParam(type_param.to_string()));
        let sig = self.with_ref_type_params(
            interface_owner,
            &member.type_params,
            &member.where_clause,
            |this, type_params| {
                let params = member
                    .params
                    .iter()
                    .map(|param| ParamSig {
                        name: param.name.clone(),
                        ty: this.resolve_type_ref_in(interface_owner, &param.ty),
                        has_default: param.has_default,
                    })
                    .collect();
                let ret = member
                    .ret
                    .as_ref()
                    .map(|ty| this.resolve_type_ref_in(interface_owner, ty))
                    .unwrap_or(Ty::Unit);
                FnSig {
                    type_params,
                    params,
                    ret: Box::new(ret),
                }
            },
        );
        self.current_self_type = prev_self;
        Some(sig)
    }

    fn type_info(&self, name: &str) -> Option<&super::symbols::TypeInfo> {
        if let Some(info) = self.symbols.types.get(name) {
            return Some(info);
        }
        let link = self.import_items.get(name)?;
        let symbols = self.module_symbols.get(&link.id)?;
        symbols.types.get(name)
    }

    fn config_info(&self, name: &str) -> Option<&super::symbols::ConfigInfo> {
        if let Some(info) = self.symbols.configs.get(name) {
            return Some(info);
        }
        let link = self.import_items.get(name)?;
        let symbols = self.module_symbols.get(&link.id)?;
        symbols.configs.get(name)
    }

    fn enum_info(&self, name: &str) -> Option<&super::symbols::EnumInfo> {
        if let Some(info) = self.symbols.enums.get(name) {
            return Some(info);
        }
        if let Some(info) = self
            .import_items
            .get(name)
            .and_then(|link| self.module_symbols.get(&link.id))
            .and_then(|symbols| symbols.enums.get(name))
        {
            return Some(info);
        }
        // Nominal names are unique across loaded modules (`FUSE_SYMBOL_DUPLICATE`), so an enum
        // reached through a module alias (`clock.Zone.Local`) resolves by its simple name.
        self.module_symbols
            .values()
            .find_map(|symbols| symbols.enums.get(name))
    }

    fn resolve_imported_value(&mut self, ident: &crate::ast::Ident, link: &ModuleLink) -> Ty {
        let Some(symbols) = self.module_symbols.get(&link.id) else {
            return Ty::Unknown;
        };
        if symbols.functions.contains_key(&ident.name) {
            if let Some(sig) = self.fn_sig_in(link.id, &ident.name) {
                return Ty::Fn(sig);
            }
            self.diags
                .error(ident.span, format!("unknown function {}", ident.name));
            return Ty::Unknown;
        }
        if symbols.configs.contains_key(&ident.name) {
            return Ty::Config(ident.name.clone());
        }
        if symbols.interfaces.contains_key(&ident.name) {
            self.diags.error_with_code(
                ident.span,
                FUSE_INTERFACE_DYNAMIC_USE,
                format!("{} is an interface, not a value", ident.name),
            );
            return Ty::Unknown;
        }
        if symbols.types.contains_key(&ident.name) || symbols.enums.contains_key(&ident.name) {
            self.diags
                .error(ident.span, format!("{} is a type, not a value", ident.name));
            return Ty::Unknown;
        }
        if symbols.services.contains_key(&ident.name) || link.exports.apps.contains(&ident.name) {
            self.diags
                .error(ident.span, format!("{} is not a value", ident.name));
            return Ty::Unknown;
        }
        self.diags
            .error(ident.span, format!("unknown identifier {}", ident.name));
        Ty::Unknown
    }

    fn resolve_imported_asset_value(&self, asset: &ImportedAsset) -> Ty {
        match asset.kind {
            ImportedAssetKind::Markdown => Ty::String,
            ImportedAssetKind::Json => Ty::Unknown,
            ImportedAssetKind::Web => Ty::Struct(WEB_ASSET_TYPE.to_string()),
        }
    }

    fn lookup_enum_variant(&mut self, enum_name: &str, name: &crate::ast::Ident) -> Ty {
        let info = match self.enum_info(enum_name) {
            Some(info) => info,
            None => {
                self.diags
                    .error(name.span, format!("unknown enum {}", enum_name));
                return Ty::Unknown;
            }
        };
        let payload = match info.variants.iter().find(|v| v.name == name.name) {
            Some(variant) => variant.payload.clone(),
            None => {
                self.diags.error(
                    name.span,
                    format!("unknown variant {} for {}", name.name, enum_name),
                );
                return Ty::Unknown;
            }
        };
        if payload.is_empty() {
            return Ty::Enum(enum_name.to_string());
        }
        let params = payload
            .iter()
            .enumerate()
            .map(|(idx, ty)| ParamSig {
                name: format!("arg{idx}"),
                ty: self.resolve_type_ref(ty),
                has_default: false,
            })
            .collect();
        Ty::Fn(FnSig {
            type_params: Vec::new(),
            params,
            ret: Box::new(Ty::Enum(enum_name.to_string())),
        })
    }

    fn lookup_module_member(&mut self, module_name: &str, name: &crate::ast::Ident) -> Ty {
        let Some(link) = self.modules.get(module_name) else {
            self.diags
                .error(name.span, format!("unknown module {}", module_name));
            return Ty::Unknown;
        };
        if !link.exports.contains(&name.name) {
            self.diags.error(
                name.span,
                format!("unknown module member {}.{}", module_name, name.name),
            );
            return Ty::Unknown;
        }
        let Some(symbols) = self.module_symbols.get(&link.id) else {
            self.diags
                .error(name.span, format!("unknown module {}", module_name));
            return Ty::Unknown;
        };
        if symbols.functions.contains_key(&name.name) {
            if let Some(sig) = self.fn_sig_in(link.id, &name.name) {
                return Ty::Fn(sig);
            }
            self.diags.error(
                name.span,
                format!("unknown function {} in {}", name.name, module_name),
            );
            return Ty::Unknown;
        }
        if symbols.configs.contains_key(&name.name) {
            return Ty::Config(name.name.clone());
        }
        if symbols.enums.contains_key(&name.name) {
            return Ty::Enum(name.name.clone());
        }
        if symbols.interfaces.contains_key(&name.name) {
            self.diags.error_with_code(
                name.span,
                FUSE_INTERFACE_DYNAMIC_USE,
                format!("{}.{} is an interface, not a value", module_name, name.name),
            );
            return Ty::Unknown;
        }
        if symbols.types.contains_key(&name.name) {
            self.diags.error(
                name.span,
                format!("{}.{} is a type, not a value", module_name, name.name),
            );
            return Ty::Unknown;
        }
        if symbols.services.contains_key(&name.name) || link.exports.apps.contains(&name.name) {
            self.diags.error(
                name.span,
                format!("{}.{} is not a value", module_name, name.name),
            );
            return Ty::Unknown;
        }
        if link.exports.components.contains(&name.name) {
            // Component — callable, returns Html. Slot fills and context are checked
            // at the call site in the ExprKind::Call handler.
            return Ty::Fn(FnSig {
                type_params: Vec::new(),
                params: Vec::new(),
                ret: Box::new(Ty::External("Html".to_string())),
            });
        }
        self.diags.error(
            name.span,
            format!("unknown module member {}.{}", module_name, name.name),
        );
        Ty::Unknown
    }

    fn check_lvalue(&mut self, target: &Expr) -> Ty {
        match &target.kind {
            ExprKind::Ident(ident) => {
                if let Some(var) = self.env.lookup(&ident.name) {
                    if let Ty::Boxed(inner) = &var.ty {
                        return *inner.clone();
                    }
                    if !var.mutable {
                        self.diags.error(
                            ident.span,
                            format!("cannot assign to immutable {}", ident.name),
                        );
                    }
                    var.ty.clone()
                } else {
                    self.diags
                        .error(ident.span, format!("unknown identifier {}", ident.name));
                    Ty::Unknown
                }
            }
            ExprKind::Member { base, name } => {
                let base_ty = Self::unbox_transparent(self.check_expr(base));
                match base_ty {
                    Ty::Struct(name_ty) => self.lookup_field(&name_ty, &name.name, name.span),
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.diags.error(
                            target.span,
                            format!("assignment target must be a struct field (got {other})"),
                        );
                        Ty::Unknown
                    }
                }
            }
            ExprKind::OptionalMember { base, name } => {
                let base_ty = Self::unbox_transparent(self.check_expr(base));
                let inner = match base_ty {
                    Ty::Option(inner) => *inner,
                    Ty::Unknown => return Ty::Unknown,
                    other => {
                        self.diags.error(
                            base.span,
                            format!("optional access on non-optional {}", other),
                        );
                        return Ty::Unknown;
                    }
                };
                match inner {
                    Ty::Struct(name_ty) => self.lookup_field(&name_ty, &name.name, name.span),
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.diags.error(
                            target.span,
                            format!("assignment target must be a struct field (got {other})"),
                        );
                        Ty::Unknown
                    }
                }
            }
            ExprKind::Index { base, index } => {
                let base_ty = Self::unbox_transparent(self.check_expr(base));
                let index_ty = self.check_expr(index);
                match base_ty {
                    Ty::List(elem_ty) => {
                        if !matches!(index_ty, Ty::Unknown) && !self.is_int_like(&index_ty) {
                            self.diags.error(index.span, "list index must be Int");
                        }
                        *elem_ty
                    }
                    Ty::Map(key_ty, value_ty) => {
                        if !self.is_assignable(&index_ty, &key_ty) {
                            self.diags.error(index.span, "map index type mismatch");
                        }
                        *value_ty
                    }
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.diags.error(
                            target.span,
                            format!("assignment target must be an indexable value (got {other})"),
                        );
                        Ty::Unknown
                    }
                }
            }
            ExprKind::OptionalIndex { base, index } => {
                let base_ty = self.check_expr(base);
                let inner = match base_ty {
                    Ty::Option(inner) => *inner,
                    Ty::Unknown => return Ty::Unknown,
                    other => {
                        self.diags.error(
                            base.span,
                            format!("optional access on non-optional {}", other),
                        );
                        return Ty::Unknown;
                    }
                };
                let index_ty = self.check_expr(index);
                match inner {
                    Ty::List(elem_ty) => {
                        if !matches!(index_ty, Ty::Unknown) && !self.is_int_like(&index_ty) {
                            self.diags.error(index.span, "list index must be Int");
                        }
                        *elem_ty
                    }
                    Ty::Map(key_ty, value_ty) => {
                        if !self.is_assignable(&index_ty, &key_ty) {
                            self.diags.error(index.span, "map index type mismatch");
                        }
                        *value_ty
                    }
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.diags.error(
                            target.span,
                            format!("assignment target must be an indexable value (got {other})"),
                        );
                        Ty::Unknown
                    }
                }
            }
            _ => {
                self.diags.error(target.span, "invalid assignment target");
                Ty::Unknown
            }
        }
    }

    /// Whether a local binding, declaration or import takes this name from a builtin namespace.
    fn user_declares(&self, name: &str) -> bool {
        self.env.lookup(name).is_some()
            || self.import_assets.contains_key(name)
            || self.import_items.contains_key(name)
            || self.symbols.functions.contains_key(name)
            || self.symbols.configs.contains_key(name)
            || self.symbols.types.contains_key(name)
            || self.symbols.enums.contains_key(name)
            || self.modules.contains(name)
    }

    fn resolve_ident_expr(&mut self, ident: &crate::ast::Ident) -> Ty {
        if let Some(var) = self.env.lookup(&ident.name) {
            if self.in_spawn_scope() && matches!(var.ty, Ty::Boxed(_)) {
                self.diags
                    .error(ident.span, "spawn blocks cannot capture or use box values");
            }
            return Self::unbox_transparent(var.ty.clone());
        }
        if let Some(asset) = self.import_assets.get(&ident.name) {
            return self.resolve_imported_asset_value(asset);
        }
        if let Some(link) = self.import_items.get(&ident.name) {
            return self.resolve_imported_value(ident, link);
        }
        if let Some(sig) = self.fn_sig_in(self.module_id, &ident.name) {
            return Ty::Fn(sig);
        }
        if self.symbols.configs.contains_key(&ident.name) {
            return Ty::Config(ident.name.clone());
        }
        if self.symbols.interfaces.contains_key(&ident.name) {
            self.diags.error_with_code(
                ident.span,
                FUSE_INTERFACE_DYNAMIC_USE,
                format!("{} is an interface, not a value", ident.name),
            );
            return Ty::Unknown;
        }
        if self.symbols.types.contains_key(&ident.name)
            || self.symbols.enums.contains_key(&ident.name)
        {
            self.diags
                .error(ident.span, format!("{} is a type, not a value", ident.name));
            return Ty::Unknown;
        }
        if self.modules.contains(&ident.name) {
            self.diags.error(
                ident.span,
                format!("{} is a module, not a value", ident.name),
            );
            return Ty::Unknown;
        }
        if ident.name == "json" {
            return Ty::Unknown;
        }
        if crate::runtime_tooling::is_builtin_namespace(&ident.name) || ident.name == "task" {
            return Ty::External(ident.name.clone());
        }
        self.diags
            .error(ident.span, format!("unknown identifier {}", ident.name));
        Ty::Unknown
    }

    fn resolve_type_ref(&mut self, ty: &crate::ast::TypeRef) -> Ty {
        self.resolve_type_ref_in(self.module_id, ty)
    }

    fn resolve_type_ref_in(&mut self, module_id: ModuleId, ty: &crate::ast::TypeRef) -> Ty {
        use crate::ast::TypeRefKind;
        match &ty.kind {
            TypeRefKind::Simple(ident) => {
                self.resolve_simple_type_name_in(module_id, &ident.name, ident.span)
            }
            TypeRefKind::Generic { base, args } => {
                let base_name = base.name.as_str();
                match base_name {
                    "List" => {
                        if args.len() != 1 {
                            self.diags.error(ty.span, "List expects 1 type argument");
                            return Ty::Unknown;
                        }
                        let inner = self.resolve_type_ref_in(module_id, &args[0]);
                        Ty::List(Box::new(inner))
                    }
                    "Map" => {
                        if args.len() != 2 {
                            self.diags.error(ty.span, "Map expects 2 type arguments");
                            return Ty::Unknown;
                        }
                        let key = self.resolve_type_ref_in(module_id, &args[0]);
                        let value = self.resolve_type_ref_in(module_id, &args[1]);
                        Ty::Map(Box::new(key), Box::new(value))
                    }
                    "Option" => {
                        if args.len() != 1 {
                            self.diags.error(ty.span, "Option expects 1 type argument");
                            return Ty::Unknown;
                        }
                        let inner = self.resolve_type_ref_in(module_id, &args[0]);
                        Ty::Option(Box::new(inner))
                    }
                    "Result" => {
                        if args.len() != 2 {
                            self.diags.error(ty.span, "Result expects 2 type arguments");
                            return Ty::Unknown;
                        }
                        let ok = self.resolve_type_ref_in(module_id, &args[0]);
                        let err = self.resolve_type_ref_in(module_id, &args[1]);
                        Ty::Result(Box::new(ok), Box::new(err))
                    }
                    _ => {
                        self.diags
                            .error(base.span, format!("unknown generic type {}", base.name));
                        Ty::Unknown
                    }
                }
            }
            TypeRefKind::Optional(inner) => {
                let inner = self.resolve_type_ref_in(module_id, inner);
                Ty::Option(Box::new(inner))
            }
            TypeRefKind::Result { ok, err } => {
                let ok = self.resolve_type_ref_in(module_id, ok);
                let err = match err {
                    Some(err) => self.resolve_type_ref_in(module_id, err),
                    None => {
                        self.diags.error(
                            ty.span,
                            "result type requires an explicit error domain; use `T!MyError`",
                        );
                        Ty::Unknown
                    }
                };
                Ty::Result(Box::new(ok), Box::new(err))
            }
            TypeRefKind::Refined { base, args } => {
                let base_ty = self.resolve_simple_type_name_in(module_id, &base.name, base.span);
                self.validate_refined_constraints(module_id, base, &base_ty, args);
                let repr = format!("{}(...)", base.name);
                Ty::Refined {
                    base: Box::new(base_ty),
                    repr,
                }
            }
        }
    }

    fn resolve_simple_type_name(&mut self, name: &str, span: Span) -> Ty {
        self.resolve_simple_type_name_in(self.module_id, name, span)
    }

    fn validate_refined_constraints(
        &mut self,
        module_id: ModuleId,
        base: &crate::ast::Ident,
        base_ty: &Ty,
        args: &[Expr],
    ) {
        let constraints = match parse_constraints(args) {
            Ok(items) => items,
            Err(err) => {
                let span = if err.span == Span::default() {
                    base.span
                } else {
                    err.span
                };
                self.diags.error(span, err.message);
                return;
            }
        };
        for constraint in constraints {
            match constraint {
                RefinementConstraint::Range { min, max, span } => {
                    self.validate_refined_range_constraint(&base.name, min, max, span);
                }
                RefinementConstraint::Regex { span, .. } => {
                    if !base_is_string_like(&base.name) {
                        self.diags.error(
                            span,
                            format!(
                                "regex() constraint is only supported for string-like refined bases, found {}",
                                base.name
                            ),
                        );
                    }
                }
                RefinementConstraint::Predicate { name, span } => {
                    self.validate_refined_predicate(module_id, &name, span, base_ty, &base.name);
                }
            }
        }
    }

    fn validate_refined_range_constraint(
        &mut self,
        base_name: &str,
        min: NumberLiteral,
        max: NumberLiteral,
        span: Span,
    ) {
        match base_name {
            "String" | "Id" | "Email" | "Bytes" => {
                if min.as_i64().is_none() || max.as_i64().is_none() {
                    self.diags
                        .error(span, "range bounds for string-like types must be integers");
                }
            }
            "Int" => {
                if min.as_i64().is_none() || max.as_i64().is_none() {
                    self.diags
                        .error(span, "range bounds for Int refinements must be integers");
                }
            }
            "Float" => {}
            _ => self.diags.error(
                span,
                format!(
                    "range constraints are not supported for refined base type {}",
                    base_name
                ),
            ),
        }
    }

    fn validate_refined_predicate(
        &mut self,
        module_id: ModuleId,
        fn_name: &str,
        span: Span,
        base_ty: &Ty,
        base_name: &str,
    ) {
        let sig = match self.resolve_function_sig_in_scope(module_id, fn_name) {
            Some(sig) => sig,
            None => {
                self.diags.error(
                    span,
                    format!(
                        "unknown predicate function {} in current module/import scope",
                        fn_name
                    ),
                );
                return;
            }
        };
        if sig.params.len() != 1 {
            self.diags.error(
                span,
                format!(
                    "predicate {} must accept exactly one parameter (found {})",
                    fn_name,
                    sig.params.len()
                ),
            );
            return;
        }
        let param_ty = &sig.params[0].ty;
        if !self.is_assignable(base_ty, param_ty) {
            self.diags.error(
                span,
                format!(
                    "predicate {} parameter type mismatch: expected {}, found {}",
                    fn_name, base_name, param_ty
                ),
            );
        }
        if !self.is_assignable(sig.ret.as_ref(), &Ty::Bool) {
            self.diags.error(
                span,
                format!(
                    "predicate {} must return Bool, found {}",
                    fn_name,
                    sig.ret.as_ref()
                ),
            );
        }
    }

    fn resolve_function_sig_in_scope(&mut self, module_id: ModuleId, name: &str) -> Option<FnSig> {
        if let Some(sig) = self.fn_sig_in(module_id, name) {
            return Some(sig);
        }
        let imported_module = self
            .module_import_items
            .get(&module_id)
            .and_then(|items| items.get(name))
            .map(|link| link.id)?;
        self.fn_sig_in(imported_module, name)
    }

    fn resolve_simple_type_name_in(&mut self, module_id: ModuleId, name: &str, span: Span) -> Ty {
        if name == "Self" {
            if let Some(self_ty) = &self.current_self_type {
                return self_ty.clone();
            }
            self.diags
                .error(span, "Self is only valid inside interface and impl members");
            return Ty::Unknown;
        }
        if !name.contains('.') {
            if self.lookup_type_param_bound(name).is_some() {
                return Ty::TypeParam(name.to_string());
            }
        }
        // A module imported as `fs` or `http` wins over the builtin types.
        for (builtin, namespace) in [
            (FS_ERROR, "fs"),
            (HTTP_ERROR, "http"),
            (HTTP_RESPONSE, "http"),
        ] {
            let module_map = self.module_maps.get(&module_id).unwrap_or(self.modules);
            if name == builtin && module_map.get(namespace).is_none() {
                return Ty::External(builtin.to_string());
            }
        }
        if !name.starts_with("std.") {
            if let Some((module_name, item_name)) = split_qualified_type_name(name) {
                let module_map = self.module_maps.get(&module_id).unwrap_or(self.modules);
                let Some(link) = module_map.get(module_name) else {
                    self.diags
                        .error(span, format!("unknown module {}", module_name));
                    return Ty::Unknown;
                };
                let Some(symbols) = self.module_symbols.get(&link.id) else {
                    self.diags
                        .error(span, format!("unknown module {}", module_name));
                    return Ty::Unknown;
                };
                if symbols.types.contains_key(item_name) {
                    return self.struct_ty(link.id, item_name);
                }
                if symbols.enums.contains_key(item_name) {
                    return Ty::Enum(item_name.to_string());
                }
                if symbols.configs.contains_key(item_name) {
                    return Ty::Config(item_name.to_string());
                }
                if symbols.interfaces.contains_key(item_name) {
                    self.diags.error_with_code(
                        span,
                        FUSE_INTERFACE_NOT_A_TYPE,
                        format!("{}.{} is an interface, not a type", module_name, item_name),
                    );
                    return Ty::Unknown;
                }
                if symbols.functions.contains_key(item_name)
                    || symbols.services.contains_key(item_name)
                    || link.exports.apps.contains(item_name)
                {
                    self.diags
                        .error(span, format!("{}.{} is not a type", module_name, item_name));
                } else {
                    self.diags
                        .error(span, format!("unknown type {}.{}", module_name, item_name));
                }
                return Ty::Unknown;
            }
            if name.contains('.') {
                self.diags
                    .error(span, format!("invalid type path {}", name));
                return Ty::Unknown;
            }
        }
        match name {
            "Unit" => Ty::Unit,
            "Int" => Ty::Int,
            "Float" => Ty::Float,
            "Bool" => Ty::Bool,
            "String" => Ty::String,
            "Bytes" => Ty::Bytes,
            "Html" => Ty::Html,
            "Id" => Ty::Id,
            "Email" => Ty::Email,
            "Error" => Ty::Error,
            _ => {
                let symbols = self.module_symbols.get(&module_id).unwrap_or(self.symbols);
                if symbols.types.contains_key(name) {
                    return self.struct_ty(module_id, name);
                }
                if symbols.enums.contains_key(name) {
                    return Ty::Enum(name.to_string());
                }
                if symbols.configs.contains_key(name) {
                    return Ty::Config(name.to_string());
                }
                if symbols.interfaces.contains_key(name) {
                    self.diags.error_with_code(
                        span,
                        FUSE_INTERFACE_NOT_A_TYPE,
                        format!("{} is an interface, not a type", name),
                    );
                    return Ty::Unknown;
                }
                let import_items = self
                    .module_import_items
                    .get(&module_id)
                    .unwrap_or(self.import_items);
                if let Some(link) = import_items.get(name) {
                    if let Some(symbols) = self.module_symbols.get(&link.id) {
                        if symbols.types.contains_key(name) {
                            return self.struct_ty(link.id, name);
                        }
                        if symbols.enums.contains_key(name) {
                            return Ty::Enum(name.to_string());
                        }
                        if symbols.configs.contains_key(name) {
                            return Ty::Config(name.to_string());
                        }
                        if symbols.interfaces.contains_key(name) {
                            self.diags.error_with_code(
                                span,
                                FUSE_INTERFACE_NOT_A_TYPE,
                                format!("{} is an interface, not a type", name),
                            );
                            return Ty::Unknown;
                        }
                    }
                }
                self.diags.error(span, format!("unknown type {}", name));
                Ty::Unknown
            }
        }
    }

    fn bind_pattern(&mut self, pat: &Pattern, ty: &Ty) {
        match &pat.kind {
            PatternKind::Wildcard => {}
            PatternKind::Ident(ident) => {
                if self.is_enum_variant_name(ty, &ident.name) {
                    self.check_enum_variant_pattern(ty, &ident.name, &[], pat.span);
                } else {
                    self.insert_var(&ident.name, ty.clone(), false, ident.span);
                }
            }
            PatternKind::Literal(lit) => {
                let lit_ty = self.ty_from_literal(lit);
                if !self.is_assignable(&lit_ty, ty) {
                    self.type_mismatch(pat.span, ty, &lit_ty);
                }
            }
            PatternKind::EnumVariant { name, args } => {
                self.check_enum_variant_pattern(ty, &name.name, args, pat.span);
            }
            PatternKind::Struct { name, fields } => {
                self.check_struct_pattern(ty, name, fields, pat.span);
            }
        }
    }

    fn ty_from_literal(&self, lit: &Literal) -> Ty {
        match lit {
            Literal::Int(_) => Ty::Int,
            Literal::Float(_) => Ty::Float,
            Literal::Bool(_) => Ty::Bool,
            Literal::String(_) => Ty::String,
            Literal::Null => Ty::Option(Box::new(Ty::Unknown)),
        }
    }

    fn check_binary(&mut self, span: Span, op: &crate::ast::BinaryOp, left: Ty, right: Ty) -> Ty {
        use crate::ast::BinaryOp::*;
        let left = Self::unbox_transparent(left);
        let right = Self::unbox_transparent(right);
        match *op {
            Add | Sub | Mul | Div | Mod => {
                if self.is_numeric(&left) && self.is_numeric(&right) {
                    if matches!(left, Ty::Float) || matches!(right, Ty::Float) {
                        Ty::Float
                    } else {
                        Ty::Int
                    }
                } else if let (Add, Ty::List(left_elem), Ty::List(right_elem)) = (op, &left, &right)
                {
                    // Element compatibility follows list literals.
                    let elem =
                        self.unify_types(span, (**left_elem).clone(), (**right_elem).clone());
                    Ty::List(Box::new(elem))
                } else if matches!(*op, Add)
                    && (matches!(left, Ty::String) || matches!(right, Ty::String))
                {
                    Ty::String
                } else if left.is_unknown() || right.is_unknown() {
                    Ty::Unknown
                } else {
                    self.diags
                        .error(span, "binary operator requires numeric types");
                    Ty::Unknown
                }
            }
            Eq | NotEq => {
                if !self.is_assignable(&left, &right) && !self.is_assignable(&right, &left) {
                    self.diags
                        .error(span, "equality comparison on incompatible types");
                }
                Ty::Bool
            }
            Lt | LtEq | Gt | GtEq => {
                if self.is_numeric(&left) && self.is_numeric(&right) {
                    Ty::Bool
                } else if left.is_unknown() || right.is_unknown() {
                    Ty::Bool
                } else {
                    self.diags.error(span, "comparison requires numeric types");
                    Ty::Unknown
                }
            }
            And | Or => {
                if matches!(left, Ty::Bool) && matches!(right, Ty::Bool) {
                    Ty::Bool
                } else if left.is_unknown() || right.is_unknown() {
                    Ty::Bool
                } else {
                    self.diags.error(span, "logical operators require Bool");
                    Ty::Unknown
                }
            }
            Range => {
                if self.is_numeric(&left) && self.is_numeric(&right) {
                    let elem_ty = self.range_elem_type(&left, &right);
                    Ty::List(Box::new(elem_ty))
                } else if left.is_unknown() || right.is_unknown() {
                    Ty::List(Box::new(Ty::Unknown))
                } else {
                    self.diags.error(span, "range requires numeric types");
                    Ty::Unknown
                }
            }
        }
    }

    fn unify_types(&mut self, span: Span, left: Ty, right: Ty) -> Ty {
        if left.is_unknown() {
            return right;
        }
        if right.is_unknown() {
            return left;
        }
        if self.is_assignable(&right, &left) {
            return left;
        }
        if self.is_assignable(&left, &right) {
            return right;
        }
        self.diags.error(span, "incompatible types");
        Ty::Unknown
    }

    fn is_numeric(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Int | Ty::Float => true,
            Ty::Refined { base, .. } => self.is_numeric(base),
            _ => false,
        }
    }

    fn is_int_like(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Int => true,
            Ty::Refined { base, .. } => self.is_int_like(base),
            _ => false,
        }
    }

    fn range_elem_type(&self, left: &Ty, right: &Ty) -> Ty {
        let left_base = self.numeric_base_type(left);
        let right_base = self.numeric_base_type(right);
        match (left_base, right_base) {
            (Some(Ty::Unknown), _) | (_, Some(Ty::Unknown)) => Ty::Unknown,
            (Some(Ty::Float), _) | (_, Some(Ty::Float)) => Ty::Float,
            (Some(Ty::Int), Some(Ty::Int)) => Ty::Int,
            (Some(_), Some(_)) => Ty::Float,
            _ => Ty::Unknown,
        }
    }

    fn numeric_base_type(&self, ty: &Ty) -> Option<Ty> {
        match ty {
            Ty::Int => Some(Ty::Int),
            Ty::Float => Some(Ty::Float),
            Ty::Unknown => Some(Ty::Unknown),
            Ty::Refined { base, .. } => self.numeric_base_type(base),
            Ty::Boxed(inner) => self.numeric_base_type(inner),
            _ => None,
        }
    }

    fn is_assignable(&self, value: &Ty, target: &Ty) -> bool {
        if target == value {
            return true;
        }
        match (value, target) {
            (Ty::Boxed(value_inner), _) => self.is_assignable(value_inner, target),
            (_, Ty::Boxed(target_inner)) => self.is_assignable(value, target_inner),
            // `std:i18n` builds its `Locale`s from the configured strings (RFC 0022).
            (Ty::String, Ty::Locale) | (Ty::Locale, Ty::String)
                if self.in_std_i18n_module(self.module_id) =>
            {
                true
            }
            (Ty::Refined { base, .. }, _) => self.is_assignable(base, target),
            (Ty::Result(value_ok, value_err), Ty::Result(target_ok, target_err)) => {
                self.is_assignable(value_ok, target_ok) && self.is_assignable(value_err, target_err)
            }
            (_, Ty::Result(target_ok, _)) => self.is_assignable(value, target_ok),
            (Ty::Result(_, _), _) => false,
            (Ty::Option(value_inner), Ty::Option(target_inner)) => {
                self.is_assignable(value_inner, target_inner)
            }
            (Ty::List(value_inner), Ty::List(target_inner)) => {
                self.is_assignable(value_inner, target_inner)
            }
            (Ty::Map(value_key, value_val), Ty::Map(target_key, target_val)) => {
                self.is_assignable(value_key, target_key)
                    && self.is_assignable(value_val, target_val)
            }
            (Ty::Task(value_inner), Ty::Task(target_inner)) => {
                self.is_assignable(value_inner, target_inner)
            }
            (Ty::Option(_), _) => false,
            (_, Ty::Option(inner)) => self.is_assignable(value, inner),
            (Ty::Unknown, _) | (_, Ty::Unknown) => true,
            _ => false,
        }
    }

    fn is_assignable_with_refined(&self, value: &Ty, target: &Ty) -> bool {
        if self.is_assignable(value, target) {
            return true;
        }
        match target {
            Ty::Refined { base, .. } => self.is_assignable(value, base),
            _ => false,
        }
    }

    fn type_mismatch(&mut self, span: Span, expected: &Ty, found: &Ty) {
        self.diags.error(
            span,
            format!("type mismatch: expected {}, found {}", expected, found),
        );
    }

    fn unbox_transparent(mut ty: Ty) -> Ty {
        while let Ty::Boxed(inner) = ty {
            ty = *inner;
        }
        ty
    }

    fn check_bang_error(&mut self, span: Span, err_ty: &Ty) {
        let expected_errs = match &self.current_return {
            Some(Ty::Result(_, _)) => {
                let mut errs = Vec::new();
                if let Some(current) = &self.current_return {
                    self.collect_result_errors(current, &mut errs);
                }
                if errs.is_empty() { None } else { Some(errs) }
            }
            Some(Ty::Unknown) => None,
            Some(other) => {
                self.diags.error(
                    span,
                    format!("?! used in non-fallible function returning {}", other),
                );
                return;
            }
            None => {
                self.diags.error(span, "?! used outside of a function");
                return;
            }
        };
        let mut actual_errs = Vec::new();
        self.collect_error_domains_from_error_ty(err_ty, &mut actual_errs);
        if let Some(expected_errs) = expected_errs {
            for actual_err in actual_errs {
                if !expected_errs
                    .iter()
                    .any(|expected| self.is_assignable(&actual_err, expected))
                {
                    if let Some(first) = expected_errs.first() {
                        self.type_mismatch(span, first, &actual_err);
                    }
                    break;
                }
            }
        }
    }

    fn collect_result_errors(&self, ty: &Ty, out: &mut Vec<Ty>) {
        let mut current = ty;
        loop {
            let Ty::Result(_, err) = current else {
                break;
            };
            if let Ty::Result(ok_next, _) = &**err {
                out.push(*ok_next.clone());
                current = err;
                continue;
            }
            out.push(*err.clone());
            break;
        }
    }

    fn collect_error_domains_from_error_ty(&self, err_ty: &Ty, out: &mut Vec<Ty>) {
        match err_ty {
            Ty::Result(ok, err) => {
                out.push(*ok.clone());
                self.collect_error_domains_from_error_ty(err, out);
            }
            other => out.push(other.clone()),
        }
    }

    fn validate_bang_error_domain(&mut self, span: Span, err_ty: &Ty) -> bool {
        if matches!(err_ty, Ty::Unknown) {
            return false;
        }
        if !matches!(err_ty, Ty::Struct(_) | Ty::Enum(_)) {
            self.diags.error(
                span,
                format!(
                    "?! error value must be a declared error domain type or enum, found {}",
                    err_ty
                ),
            );
            return false;
        }
        true
    }

    fn validate_return_error_domains(&mut self, span: Span, ret_ty: &Ty, context: &str) {
        let Ty::Result(_, _) = ret_ty else {
            return;
        };
        let mut domains = Vec::new();
        self.collect_result_errors(ret_ty, &mut domains);
        for domain in domains {
            self.validate_error_domain_type(span, &domain, context);
        }
    }

    fn validate_error_domain_type(&mut self, span: Span, domain_ty: &Ty, context: &str) {
        match domain_ty {
            Ty::Struct(_) | Ty::Enum(_) | Ty::Unknown => {}
            Ty::External(name) if name == FS_ERROR || name == HTTP_ERROR => {}
            Ty::Error => self.diags.error(
                span,
                format!(
                    "{context} cannot use catch-all Error; declare a module error domain type or enum"
                ),
            ),
            other => self.diags.error(
                span,
                format!(
                    "{context} error domains must be declared type/enum names, found {}",
                    other
                ),
            ),
        }
    }

    fn is_enum_variant_name(&self, ty: &Ty, name: &str) -> bool {
        match ty {
            Ty::Enum(enum_name) => self
                .enum_info(enum_name)
                .map(|info| info.variants.iter().any(|v| v.name == name))
                .unwrap_or(false),
            Ty::Option(_) => matches!(name, "Some" | "None"),
            Ty::Result(_, _) => matches!(name, "Ok" | "Err"),
            _ => false,
        }
    }

    fn check_enum_variant_pattern(&mut self, ty: &Ty, name: &str, args: &[Pattern], span: Span) {
        match ty {
            Ty::Enum(enum_name) => {
                let info = match self.enum_info(enum_name) {
                    Some(info) => info,
                    None => {
                        self.diags
                            .error(span, format!("unknown enum {}", enum_name));
                        return;
                    }
                };
                let payload = match info.variants.iter().find(|v| v.name == name) {
                    Some(variant) => variant.payload.clone(),
                    None => {
                        self.diags
                            .error(span, format!("unknown variant {} for {}", name, enum_name));
                        return;
                    }
                };
                if payload.len() != args.len() {
                    self.diags.error(
                        span,
                        format!(
                            "expected {} pattern args for {}, got {}",
                            payload.len(),
                            name,
                            args.len()
                        ),
                    );
                }
                for (pat, ty_ref) in args.iter().zip(payload.iter()) {
                    let payload_ty = self.resolve_type_ref(ty_ref);
                    self.bind_pattern(pat, &payload_ty);
                }
            }
            Ty::Option(inner) => match name {
                "Some" => {
                    if args.len() != 1 {
                        self.diags.error(span, "Some expects 1 pattern");
                        return;
                    }
                    let inner = *inner.clone();
                    self.bind_pattern(&args[0], &inner);
                }
                "None" => {
                    if !args.is_empty() {
                        self.diags.error(span, "None expects no patterns");
                    }
                }
                _ => {
                    self.diags.error(span, format!("unknown variant {}", name));
                }
            },
            Ty::Result(ok, err) => match name {
                "Ok" => {
                    if args.len() != 1 {
                        self.diags.error(span, "Ok expects 1 pattern");
                        return;
                    }
                    let ok = *ok.clone();
                    self.bind_pattern(&args[0], &ok);
                }
                "Err" => {
                    if args.len() != 1 {
                        self.diags.error(span, "Err expects 1 pattern");
                        return;
                    }
                    let err = *err.clone();
                    self.bind_pattern(&args[0], &err);
                }
                _ => {
                    self.diags.error(span, format!("unknown variant {}", name));
                }
            },
            Ty::Unknown => {
                for pat in args {
                    self.bind_pattern(pat, &Ty::Unknown);
                }
            }
            other => {
                self.diags.error(
                    span,
                    format!("{} is not matchable as enum variant {}", other, name),
                );
            }
        }
    }

    fn check_struct_pattern(
        &mut self,
        ty: &Ty,
        name: &crate::ast::Ident,
        fields: &[crate::ast::PatternField],
        span: Span,
    ) {
        let target = match ty {
            Ty::Struct(target) | Ty::Config(target) => {
                if target != &name.name {
                    self.diags.error(
                        span,
                        format!("pattern {} does not match {}", name.name, target),
                    );
                }
                target.clone()
            }
            Ty::Unknown => name.name.clone(),
            other => {
                self.diags.error(
                    span,
                    format!("{} is not matchable as struct {}", other, name.name),
                );
                name.name.clone()
            }
        };
        let field_defs = if let Some(info) = self.type_info(&target) {
            info.fields.clone()
        } else if let Some(info) = self.config_info(&target) {
            info.fields.clone()
        } else {
            self.diags
                .error(span, format!("unknown struct {}", name.name));
            return;
        };
        let mut seen = HashSet::new();
        for field in fields {
            if !seen.insert(field.name.name.clone()) {
                self.diags.error(field.span, "duplicate pattern field");
                continue;
            }
            let field_info = field_defs.iter().find(|f| f.name == field.name.name);
            if let Some(field_info) = field_info {
                let field_ty = self.resolve_type_ref(&field_info.ty);
                self.bind_pattern(&field.pat, &field_ty);
            } else {
                self.diags.error(
                    field.span,
                    format!("unknown field {} on {}", field.name.name, name.name),
                );
            }
        }
    }

    fn expect_bool(&mut self, span: Span, ty: &Ty) {
        if matches!(ty, Ty::Bool | Ty::Unknown) {
            return;
        }
        self.diags.error(span, "expected Bool condition");
    }

    fn report_unawaited_tasks_in_current_scope(&mut self) {
        for (name, spawn_span) in self.env.current_scope_unawaited_spawn_tasks() {
            self.diags.error(
                spawn_span,
                format!("spawned task `{name}` is not awaited before scope exit"),
            );
        }
    }

    fn insert_var(&mut self, name: &str, ty: Ty, mutable: bool, span: Span) {
        if let Err(msg) = self.env.insert(name, ty, mutable) {
            self.diags.error(span, msg);
        }
    }

    fn extract_route_params(&mut self, route: &RouteDecl) -> Vec<(String, Ty)> {
        let mut out = Vec::new();
        let path = &route.path.value;
        let mut idx = 0usize;
        while let Some(start) = path[idx..].find('{') {
            let start_idx = idx + start;
            if let Some(end) = path[start_idx + 1..].find('}') {
                let end_idx = start_idx + 1 + end;
                let inner = &path[start_idx + 1..end_idx];
                let mut parts = inner.splitn(2, ':');
                let name = parts.next().unwrap_or("").trim();
                let ty_name = parts.next().unwrap_or("").trim();
                if name.is_empty() || ty_name.is_empty() {
                    self.diags.error(route.path.span, "invalid route parameter");
                } else if let Some((module, item)) = split_qualified_type_name(ty_name)
                    .filter(|(module, item)| is_simple_ident(module) && is_simple_ident(item))
                {
                    // Only `I18n.Locale` (RFC 0022) is a qualified route param type.
                    let ty = self.resolve_simple_type_name(ty_name, route.path.span);
                    if matches!(ty, Ty::Locale) {
                        out.push((name.to_string(), ty));
                    } else {
                        if !matches!(ty, Ty::Unknown) {
                            self.diags.error(
                                route.path.span,
                                format!("unsupported route param type {module}.{item}"),
                            );
                        }
                    }
                } else if !is_simple_ident(ty_name) {
                    self.diags.error(
                        route.path.span,
                        format!("unsupported route param type {}", ty_name),
                    );
                } else {
                    let ty = self.resolve_simple_type_name(ty_name, route.path.span);
                    out.push((name.to_string(), ty));
                }
                idx = end_idx + 1;
            } else {
                self.diags
                    .error(route.path.span, "unclosed route parameter");
                break;
            }
        }
        out
    }

    fn should_use_html_tag_builtin(&mut self, name: &str) -> bool {
        should_use_html_tag_builtin(
            name,
            self.env.lookup(name).is_some(),
            self.fn_sig_in(self.module_id, name).is_some(),
            self.config_info(name).is_some(),
            self.import_items.contains_key(name) || self.import_assets.contains_key(name),
        )
    }

    fn check_html_tag_call(&mut self, span: Span, tag: &str, args: &[CallArg]) -> Ty {
        let Some(kind) = html_tags::tag_kind(tag) else {
            return Ty::Unknown;
        };
        let has_named = args.iter().any(|arg| arg.name.is_some());
        if has_named {
            for arg in args {
                let _ = self.check_expr(&arg.value);
            }
            if let Some(message) = self.validate_html_tag_named_args(args) {
                self.diags.error(span, message);
            }
            return Ty::Html;
        }

        let max = match kind {
            HtmlTagKind::Normal => 2usize,
            HtmlTagKind::Void => 1usize,
        };
        if args.len() > max {
            self.diags.error(
                span,
                format!("expected at most {} arguments, got {}", max, args.len()),
            );
        }
        if let Some(attrs) = args.get(0) {
            let attrs_ty = self.check_expr(&attrs.value);
            let expected_attrs = Ty::Map(Box::new(Ty::String), Box::new(Ty::String));
            if !self.is_assignable(&attrs_ty, &expected_attrs) {
                self.type_mismatch(attrs.span, &expected_attrs, &attrs_ty);
            }
            if let ExprKind::MapLit(pairs) = &attrs.value.kind {
                for (key_expr, val_expr) in pairs {
                    if let (
                        ExprKind::Literal(Literal::String(key)),
                        ExprKind::Literal(Literal::String(val)),
                    ) = (&key_expr.kind, &val_expr.kind)
                    {
                        check_aria_attr(self.diags, key_expr.span, key, val);
                    } else if let ExprKind::Literal(Literal::String(key)) = &key_expr.kind {
                        check_aria_attr_key_only(self.diags, key_expr.span, key);
                    }
                }
            }
        }
        if let Some(children) = args.get(1) {
            if matches!(kind, HtmlTagKind::Void) {
                self.diags.error(
                    children.span,
                    format!("void html tag {} does not accept children", tag),
                );
            }
            self.check_html_children_expr(&children.value);
        }
        for arg in args.iter().skip(2) {
            let _ = self.check_expr(&arg.value);
        }
        Ty::Html
    }

    /// Check an expression used as HTML block children. Accepts `Html`, `String`
    /// (auto-coerced to a text node at runtime), and `List<Html>` (spread into the
    /// parent children list). When the expression is a `ListLit` (the normal case
    /// produced by HTML block sugar), each element is checked individually.
    fn check_html_children_expr(&mut self, expr: &Expr) {
        if let ExprKind::ListLit(items) = &expr.kind {
            self.check_html_children_items(items);
        } else {
            let ty = self.check_expr(expr);
            let expected = Ty::List(Box::new(Ty::Html));
            if !self.is_assignable(&ty, &expected) {
                self.type_mismatch(expr.span, &expected, &ty);
            }
        }
    }

    fn check_html_children_items(&mut self, items: &[Expr]) {
        for item in items {
            let ty = self.check_expr(item);
            if !self.is_valid_html_child_ty(&ty) {
                self.type_mismatch(item.span, &Ty::Html, &ty);
            }
        }
    }

    /// Returns true if a value of this type may appear as an element inside an HTML
    /// block children list: direct `Html`, auto-coercible `String`, or spreadable
    /// `List<Html>` (or `List<String>`).
    fn is_valid_html_child_ty(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Html | Ty::String | Ty::Unknown => true,
            Ty::List(inner) => matches!(inner.as_ref(), Ty::Html | Ty::String | Ty::Unknown),
            _ => false,
        }
    }

    fn validate_html_tag_named_args(&self, args: &[CallArg]) -> Option<&'static str> {
        validate_named_args_for_phase(args, CanonicalizationPhase::TypeCheck)
    }
}

fn lvalue_root_name(target: &Expr) -> Option<&str> {
    match &target.kind {
        ExprKind::Ident(ident) => Some(ident.name.as_str()),
        ExprKind::Member { base, .. }
        | ExprKind::OptionalMember { base, .. }
        | ExprKind::Index { base, .. }
        | ExprKind::OptionalIndex { base, .. } => lvalue_root_name(base),
        _ => None,
    }
}

fn force_html_input_tag_call(name: &str, args: &[CallArg]) -> bool {
    if name != "input" {
        return false;
    }
    args.iter()
        .any(|arg| arg.name.is_some() || arg.is_block_sugar)
        || matches!(
            args.first().map(|arg| &arg.value.kind),
            Some(ExprKind::MapLit(_))
        )
}

fn is_query_method_name(name: &str) -> bool {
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
            | "one"
            | "all"
            | "exec"
            | "sql"
            | "params"
            | "join"
            | "left_join"
            | "right_join"
            | "outer_join"
            | "cross_join"
            | "full_join"
            | "self_join"
            | "group_by"
            | "sum"
            | "avg"
            | "count_into"
    )
}

/// Returns true if the expression is a `db.exec(...)` or `db.query(...)` call.
fn is_raw_db_call(expr: &Expr) -> bool {
    let ExprKind::Call { callee, .. } = &expr.kind else {
        // Also check inside BangChain.
        if let ExprKind::BangChain { expr: inner, .. } = &expr.kind {
            return is_raw_db_call(inner);
        }
        return false;
    };
    let ExprKind::Member { base, name } = &callee.kind else {
        return false;
    };
    let ExprKind::Ident(base_ident) = &base.kind else {
        return false;
    };
    base_ident.name == "db" && matches!(name.name.as_str(), "exec" | "query")
}

/// Extract the raw SQL string from a db.exec/db.query call expression.
fn extract_raw_query_sql(expr: &Expr) -> Option<String> {
    let inner = match &expr.kind {
        ExprKind::Call { .. } => expr,
        ExprKind::BangChain { expr: inner, .. } => inner,
        _ => return None,
    };
    let ExprKind::Call { callee, args, .. } = &inner.kind else {
        return None;
    };
    let ExprKind::Member { base, name } = &callee.kind else {
        return None;
    };
    let ExprKind::Ident(base_ident) = &base.kind else {
        return None;
    };
    if base_ident.name != "db" || !matches!(name.name.as_str(), "exec" | "query") {
        return None;
    }
    let first_arg = args.first()?;
    match &first_arg.value.kind {
        ExprKind::Literal(Literal::String(s)) => Some(s.clone()),
        _ => None,
    }
}

//// Heuristic: a raw query is avoidable if it looks like a simple SELECT without JOIN/GROUP BY,
// OR conditions, SQL function calls, or subqueries — all of which the typed builder cannot express.
fn is_avoidable_raw_query(sql: &str) -> bool {
    let s = sql.trim().to_ascii_lowercase();
    if !s.starts_with("select") {
        return false;
    }
    // If it contains JOIN or GROUP BY, it's not avoidable via the basic typed builder.
    if s.contains("join") || s.contains("group by") || s.contains("having") {
        return false;
    }
    // OR conditions cannot be expressed via the typed builder's where() chain.
    if s.contains(" or ") {
        return false;
    }
    // SQL function calls indicate SQLite-specific logic the builder cannot express.
    let sql_fns = [
        "lower(",
        "upper(",
        "hex(",
        "randomblob(",
        "instr(",
        "substr(",
        "coalesce(",
        "nullif(",
        "cast(",
        "case when",
        "exists(",
        "count(*)",
    ];
    if sql_fns.iter().any(|f| s.contains(f)) {
        return false;
    }
    // Subqueries (nested SELECT) cannot be expressed via the builder.
    if let Some(pos) = s.find("select") {
        if s[pos + 6..].contains("select") {
            return false;
        }
    }
    true
}

fn mentions_type_param(ty: &Ty) -> bool {
    match ty {
        Ty::TypeParam(_) => true,
        Ty::List(inner) | Ty::Option(inner) => mentions_type_param(inner),
        Ty::Map(left, right) | Ty::Result(left, right) => {
            mentions_type_param(left) || mentions_type_param(right)
        }
        _ => false,
    }
}

fn capability_for_ident_call(name: &str) -> Option<Capability> {
    match name {
        "serve" => Some(Capability::Network),
        _ => None,
    }
}

fn spawn_forbidden_builtin(callee: &Expr) -> Option<&'static str> {
    match &callee.kind {
        ExprKind::Ident(ident) => match ident.name.as_str() {
            "print" => Some("print"),
            "input" => Some("input"),
            "log" => Some("log"),
            "env" => Some("env"),
            "env_int" => Some("env_int"),
            "env_float" => Some("env_float"),
            "env_bool" => Some("env_bool"),
            "asset" => Some("asset"),
            "serve" => Some("serve"),
            _ => None,
        },
        ExprKind::Member { base, name } => match &base.kind {
            ExprKind::Ident(ident) if ident.name == "db" => Some("db.*"),
            ExprKind::Ident(ident) if ident.name == "response" => match name.name.as_str() {
                "header" | "cookie" | "delete_cookie" => Some("response.*"),
                _ => None,
            },
            ExprKind::Ident(ident) if ident.name == "svg" && name.name == "inline" => {
                Some("svg.inline")
            }
            ExprKind::Ident(ident) if ident.name == "time" && name.name == "sleep" => {
                Some("time.sleep")
            }
            _ => None,
        },
        _ => None,
    }
}

fn split_qualified_type_name(name: &str) -> Option<(&str, &str)> {
    let mut parts = name.split('.');
    let module = parts.next()?;
    let item = parts.next()?;
    if module.is_empty() || item.is_empty() || parts.next().is_some() {
        return None;
    }
    Some((module, item))
}

fn is_simple_ident(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[derive(Default)]
struct TypeEnv {
    scopes: Vec<Scope>,
}

impl TypeEnv {
    fn new() -> Self {
        Self {
            scopes: vec![Scope::default()],
        }
    }

    fn push(&mut self) {
        self.scopes.push(Scope::default());
    }

    fn pop(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
        }
    }

    fn depth(&self) -> usize {
        self.scopes.len()
    }

    fn insert_builtin(&mut self, name: &str) {
        let _ = self.insert(name, Ty::Unknown, false);
    }

    fn insert_builtin_with_ty(&mut self, name: &str, ty: Ty) {
        let _ = self.insert(name, ty, false);
    }

    fn insert(&mut self, name: &str, ty: Ty, mutable: bool) -> Result<(), String> {
        if let Some(scope) = self.scopes.last_mut() {
            if scope.vars.contains_key(name) {
                return Err(format!("duplicate binding: {name}"));
            }
            scope.vars.insert(
                name.to_string(),
                VarInfo {
                    ty,
                    mutable,
                    pending_spawn: None,
                },
            );
        }
        Ok(())
    }

    fn lookup(&self, name: &str) -> Option<&VarInfo> {
        for scope in self.scopes.iter().rev() {
            if let Some(var) = scope.vars.get(name) {
                return Some(var);
            }
        }
        None
    }

    fn lookup_with_depth(&self, name: &str) -> Option<(&VarInfo, usize)> {
        for (idx, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(var) = scope.vars.get(name) {
                return Some((var, idx));
            }
        }
        None
    }

    fn lookup_mut(&mut self, name: &str) -> Option<&mut VarInfo> {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(var) = scope.vars.get_mut(name) {
                return Some(var);
            }
        }
        None
    }

    fn mark_pending_spawn(&mut self, name: &str, span: Span) {
        if let Some(var) = self.lookup_mut(name) {
            var.pending_spawn = Some(span);
        }
    }

    fn clear_pending_spawn(&mut self, name: &str) {
        if let Some(var) = self.lookup_mut(name) {
            var.pending_spawn = None;
        }
    }

    fn pending_spawn_span(&self, name: &str) -> Option<Span> {
        self.lookup(name).and_then(|var| var.pending_spawn)
    }

    fn current_scope_unawaited_spawn_tasks(&self) -> Vec<(String, Span)> {
        let Some(scope) = self.scopes.last() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (name, var) in &scope.vars {
            if let Some(span) = var.pending_spawn {
                out.push((name.clone(), span));
            }
        }
        out
    }
}

#[derive(Default)]
struct Scope {
    vars: HashMap<String, VarInfo>,
}

struct VarInfo {
    ty: Ty,
    mutable: bool,
    pending_spawn: Option<Span>,
}

// ---------------------------------------------------------------------------
// aria-* attribute validation
// ---------------------------------------------------------------------------

/// Known aria-* attribute names (subset; covers all common interactive roles).
static KNOWN_ARIA_ATTRS: &[&str] = &[
    "aria-activedescendant",
    "aria-atomic",
    "aria-autocomplete",
    "aria-braillelabel",
    "aria-brailleroledescription",
    "aria-busy",
    "aria-checked",
    "aria-colcount",
    "aria-colindex",
    "aria-colindextext",
    "aria-colspan",
    "aria-controls",
    "aria-current",
    "aria-describedby",
    "aria-description",
    "aria-details",
    "aria-disabled",
    "aria-errormessage",
    "aria-expanded",
    "aria-flowto",
    "aria-haspopup",
    "aria-hidden",
    "aria-invalid",
    "aria-keyshortcuts",
    "aria-label",
    "aria-labelledby",
    "aria-level",
    "aria-live",
    "aria-modal",
    "aria-multiline",
    "aria-multiselectable",
    "aria-orientation",
    "aria-owns",
    "aria-placeholder",
    "aria-posinset",
    "aria-pressed",
    "aria-readonly",
    "aria-relevant",
    "aria-required",
    "aria-roledescription",
    "aria-rowcount",
    "aria-rowindex",
    "aria-rowindextext",
    "aria-rowspan",
    "aria-selected",
    "aria-setsize",
    "aria-sort",
    "aria-valuemax",
    "aria-valuemin",
    "aria-valuenow",
    "aria-valuetext",
];

fn check_aria_attr_key_only(diags: &mut crate::diag::Diagnostics, span: Span, key: &str) {
    if !key.starts_with("aria-") {
        return;
    }
    // Pattern 1: `aria-role` is never a valid attribute; the correct attribute is `role`.
    if key == "aria-role" {
        diags.error(
            span,
            "invalid aria attribute: use `role` instead of `aria-role`",
        );
        return;
    }
    // Pattern 2: unknown aria-* attribute (likely a typo).
    if !KNOWN_ARIA_ATTRS.contains(&key) {
        diags.error(
            span,
            format!("unknown aria attribute `{key}`; check spelling"),
        );
    }
}

fn check_aria_attr(diags: &mut crate::diag::Diagnostics, span: Span, key: &str, val: &str) {
    if !key.starts_with("aria-") {
        return;
    }
    // Run key-only checks first.
    check_aria_attr_key_only(diags, span, key);

    // Pattern 3: aria-hidden must be "true" or "false".
    if key == "aria-hidden" && val != "true" && val != "false" {
        diags.error(
            span,
            format!("`aria-hidden` value must be \"true\" or \"false\", got \"{val}\""),
        );
    }
    // Pattern 4: aria-expanded must be "true", "false", or "undefined".
    if key == "aria-expanded" && val != "true" && val != "false" && val != "undefined" {
        diags.error(
            span,
            format!(
                "`aria-expanded` value must be \"true\", \"false\", or \"undefined\", got \"{val}\""
            ),
        );
    }
    // Pattern 5: aria-checked must be "true", "false", "mixed", or "undefined".
    if key == "aria-checked"
        && val != "true"
        && val != "false"
        && val != "mixed"
        && val != "undefined"
    {
        diags.error(
            span,
            format!(
                "`aria-checked` value must be \"true\", \"false\", \"mixed\", or \"undefined\", got \"{val}\""
            ),
        );
    }
    // Pattern 6: aria-level must be a positive integer string.
    if key == "aria-level" && val.parse::<u32>().map_or(true, |n| n == 0) {
        diags.error(
            span,
            format!("`aria-level` value must be a positive integer, got \"{val}\""),
        );
    }
    // Pattern 7: aria-pressed must be "true", "false", "mixed", or "undefined".
    if key == "aria-pressed"
        && val != "true"
        && val != "false"
        && val != "mixed"
        && val != "undefined"
    {
        diags.error(
            span,
            format!(
                "`aria-pressed` value must be \"true\", \"false\", \"mixed\", or \"undefined\", got \"{val}\""
            ),
        );
    }
}

/// Returns true if `ty` is a flat scalar type allowed as a field in `form T`.
/// Allowed: Int, Float, Bool, String, Id, Email, Bytes (plain or Refined), and
/// Optional<flat>.  Rejected: List, Map, Result, nested user-defined types.
fn is_flat_form_field_type(ty: &crate::ast::TypeRef) -> bool {
    use crate::ast::TypeRefKind;
    const SCALARS: &[&str] = &["Int", "Float", "Bool", "String", "Id", "Email", "Bytes"];
    match &ty.kind {
        TypeRefKind::Simple(ident) => SCALARS.contains(&ident.name.as_str()),
        TypeRefKind::Refined { base, .. } => SCALARS.contains(&base.name.as_str()),
        TypeRefKind::Optional(inner) => is_flat_form_field_type(inner),
        _ => false,
    }
}

/// True when control can reach the end of `block` with no value: the block is empty, or its last
/// statement is a `let`, assignment, loop, or a branch that falls through without one.
fn block_can_end_without_value(block: &Block) -> bool {
    use crate::ast::StmtKind;
    let Some(last) = block.stmts.last() else {
        return true;
    };
    match &last.kind {
        StmtKind::Return { .. } | StmtKind::Expr(_) | StmtKind::Transaction { .. } => false,
        StmtKind::Let { .. }
        | StmtKind::Var { .. }
        | StmtKind::Assign { .. }
        | StmtKind::For { .. }
        | StmtKind::Break
        | StmtKind::Continue => true,
        // `while true:` only ends through a `return` or `break`.
        StmtKind::While { cond, .. } => !matches!(
            &cond.kind,
            ExprKind::Literal(crate::ast::Literal::Bool(true))
        ),
        StmtKind::If {
            then_block,
            else_if,
            else_block,
            ..
        } => match else_block {
            None => true,
            Some(else_block) => {
                block_can_end_without_value(then_block)
                    || else_if
                        .iter()
                        .any(|(_, block)| block_can_end_without_value(block))
                    || block_can_end_without_value(else_block)
            }
        },
        StmtKind::Match { cases, .. } => cases
            .iter()
            .any(|(_, block)| block_can_end_without_value(block)),
    }
}

/// Maps each call argument to the parameter it fills (`None` when it fits no parameter).
/// Without named arguments this pairs arguments with parameters by position.
fn bind_args_to_params(
    params: &[ParamSig],
    args: &[CallArg],
) -> (Vec<Option<usize>>, Vec<CallBindError>) {
    let params: Vec<ParamSpec<'_>> = params
        .iter()
        .map(|param| ParamSpec {
            name: &param.name,
            has_default: param.has_default,
        })
        .collect();
    let args: Vec<CallArgSpec<'_>> = args
        .iter()
        .map(|arg| CallArgSpec {
            name: arg.name.as_ref().map(|name| name.name.as_str()),
        })
        .collect();
    let (plan, errors) = bind_call_args(&params, &args);
    (plan.arg_to_param, errors)
}
