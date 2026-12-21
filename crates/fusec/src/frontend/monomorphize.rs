use std::collections::{HashMap, HashSet};

use crate::ast::{
    Block, ComponentDecl, Expr, ExprKind, FnDecl, Ident, InterpPart, Item, Program, Stmt, StmtKind,
    TypeParam, TypeRef, TypeRefKind,
};
use crate::loader::{ModuleId, ModuleLink, ModuleMap, ModuleRegistry};
use crate::sema::check::{MethodTarget, impl_method_scope};
use crate::span::Span;

/// Upper bound on specialisation rounds, so that a generic which keeps
/// instantiating itself with ever larger types cannot loop forever.
const MAX_ROUNDS: usize = 64;

/// Run frontend monomorphization: specialise every generic function and component
/// call, producing concrete copies and rewriting call sites.  Iteration continues
/// until no new specialisations are needed (handles generics calling generics).
pub fn monomorphize_registry(registry: &ModuleRegistry) -> ModuleRegistry {
    let mut working = registry.clone();
    if GenericIndex::build(&working).items.is_empty() && !has_generic_methods(&working) {
        return working;
    }
    let mut already_generated: HashSet<(ModuleId, String)> = HashSet::new();

    for _ in 0..MAX_ROUNDS {
        // Calls written without `<...>` get the type arguments sema infers for them.
        let inferred = apply_inferred_type_args(&mut working);
        let specialized = collect_and_specialize(&mut working, &mut already_generated);
        if !inferred && !specialized {
            break;
        }
    }

    // Final pass: rewrite all call sites
    rewrite_call_sites(&mut working);

    working
}

// ---------------------------------------------------------------------------
// Index of generic declarations
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum GenericDecl {
    Fn(FnDecl),
    Component(ComponentDecl),
}

impl GenericDecl {
    fn type_params(&self) -> &[TypeParam] {
        match self {
            GenericDecl::Fn(decl) => &decl.type_params,
            GenericDecl::Component(decl) => &decl.type_params,
        }
    }
}

/// Lightweight index: (module_id, name) → declaration, for generic ones only.
struct GenericIndex {
    items: HashMap<(ModuleId, String), GenericDecl>,
}

impl GenericIndex {
    fn build(registry: &ModuleRegistry) -> Self {
        let mut items = HashMap::new();
        for (id, unit) in &registry.modules {
            for item in &unit.program.items {
                let (name, decl) = match item {
                    Item::Fn(decl) if !decl.type_params.is_empty() => {
                        (&decl.name.name, GenericDecl::Fn(decl.clone()))
                    }
                    Item::Component(decl) if !decl.type_params.is_empty() => {
                        (&decl.name.name, GenericDecl::Component(decl.clone()))
                    }
                    _ => continue,
                };
                items.insert((*id, name.clone()), decl);
            }
        }
        Self { items }
    }

    fn get(&self, module_id: ModuleId, name: &str) -> Option<&GenericDecl> {
        self.items.get(&(module_id, name.to_string()))
    }
}

fn has_generic_methods(registry: &ModuleRegistry) -> bool {
    registry.modules.values().any(|unit| {
        unit.program.items.iter().any(|item| {
            matches!(item, Item::Impl(decl)
                if decl.methods.iter().any(|method| !method.type_params.is_empty()))
        })
    })
}

fn sorted_module_ids(registry: &ModuleRegistry) -> Vec<ModuleId> {
    let mut ids: Vec<_> = registry.modules.keys().copied().collect();
    ids.sort_unstable();
    ids
}

// ---------------------------------------------------------------------------
// Phase 1a: fill in inferred type arguments
// ---------------------------------------------------------------------------

fn apply_inferred_type_args(registry: &mut ModuleRegistry) -> bool {
    let index = GenericIndex::build(registry);
    let inferred: HashMap<(ModuleId, String, Span), (Vec<TypeRef>, Option<MethodTarget>)> =
        crate::sema::infer_type_args(registry)
            .into_iter()
            .map(|call| {
                (
                    (call.module_id, call.scope, call.span),
                    (call.type_args, call.method),
                )
            })
            .collect();
    let mut changed = false;
    let mut method_calls: Vec<(ModuleId, MethodTarget, String, Vec<TypeRef>)> = Vec::new();

    for module_id in sorted_module_ids(registry) {
        let Some(unit) = registry.modules.get_mut(&module_id) else {
            continue;
        };
        let modules = unit.modules.clone();
        let import_items = unit.import_items.clone();
        visit_exprs(&mut unit.program, &mut |scope, expr| {
            let span = expr.span;
            let ExprKind::Call {
                callee, type_args, ..
            } = &mut expr.kind
            else {
                return;
            };
            let Some((found, method)) = inferred.get(&(module_id, scope.to_string(), span)) else {
                return;
            };
            if let Some(target) = method {
                // A method call is renamed to its specialisation right away, as
                // the receiver's type is only known here.
                let ExprKind::Member { name, .. } = &mut callee.kind else {
                    return;
                };
                let written = std::mem::take(type_args);
                let args = if written.is_empty() {
                    found.clone()
                } else {
                    written
                };
                let arg_names: Vec<String> = args.iter().map(type_ref_to_name).collect();
                name.name = mono_method_name(&target.method, &arg_names);
                method_calls.push((module_id, target.clone(), name.name.clone(), args));
                changed = true;
            } else if type_args.is_empty()
                && resolve_callee(callee, module_id, &modules, &import_items, &index).is_some()
            {
                *type_args = found.clone();
                changed = true;
            }
        });
    }

    for (caller_id, target, mono_name, type_args) in method_calls {
        specialize_method(registry, caller_id, &target, &mono_name, type_args);
    }

    changed
}

// ---------------------------------------------------------------------------
// Phase 1b: collect call sites, generate specialisations
// ---------------------------------------------------------------------------

/// Scan every module for `Call { type_args: non-empty }` where the callee
/// resolves to a generic declaration.  For each unseen
/// `(owner_module, mono_name)` pair, inject the specialised declaration.
///
/// Returns `true` when at least one new specialisation was generated.
fn collect_and_specialize(
    registry: &mut ModuleRegistry,
    already_generated: &mut HashSet<(ModuleId, String)>,
) -> bool {
    let index = GenericIndex::build(registry);
    let mut calls: Vec<(ModuleId, ModuleId, String, Vec<TypeRef>)> = Vec::new();

    // Iterate over modules in deterministic order
    for caller_id in sorted_module_ids(registry) {
        let Some(unit) = registry.modules.get(&caller_id) else {
            continue;
        };
        let modules = unit.modules.clone();
        let import_items = unit.import_items.clone();
        let mut program = unit.program.clone();
        visit_exprs(&mut program, &mut |_, expr| {
            let ExprKind::Call {
                callee, type_args, ..
            } = &expr.kind
            else {
                return;
            };
            if type_args.is_empty() {
                return;
            }
            if let Some((owner, name)) =
                resolve_callee(callee, caller_id, &modules, &import_items, &index)
            {
                calls.push((caller_id, owner, name, type_args.clone()));
            }
        });
    }

    let mut changed = false;
    for (caller_id, owner_id, name, mut type_args) in calls {
        let Some(decl) = index.get(owner_id, &name) else {
            continue;
        };
        if decl.type_params().len() != type_args.len() {
            // arity mismatch – sema will report this; skip
            continue;
        }
        let type_arg_names: Vec<String> = type_args.iter().map(type_ref_to_name).collect();
        let mono_name = mono_fn_name(&name, &type_arg_names);
        if !already_generated.insert((owner_id, mono_name.clone())) {
            continue;
        }
        for type_arg in &mut type_args {
            import_type_arg(registry, caller_id, owner_id, type_arg);
        }
        let bindings: HashMap<String, TypeRef> = decl
            .type_params()
            .iter()
            .map(|param| param.name.name.clone())
            .zip(type_args)
            .collect();
        let Some(unit) = registry.modules.get_mut(&owner_id) else {
            continue;
        };
        match decl {
            GenericDecl::Fn(decl) => {
                let mono = specialize_fn(decl, &bindings, &mono_name);
                unit.program.items.push(Item::Fn(mono));
                unit.exports.functions.insert(mono_name);
            }
            GenericDecl::Component(decl) => {
                let mono = specialize_component(decl, &bindings, &mono_name);
                unit.program.items.push(Item::Component(mono));
                unit.exports.components.insert(mono_name);
            }
        }
        changed = true;
    }

    changed
}

/// Add a concrete copy of a generic method to the `impl` block that declares it,
/// where interface desugaring picks it up like any other method.
fn specialize_method(
    registry: &mut ModuleRegistry,
    caller_id: ModuleId,
    target: &MethodTarget,
    mono_name: &str,
    mut type_args: Vec<TypeRef>,
) {
    for type_arg in &mut type_args {
        import_type_arg(registry, caller_id, target.module_id, type_arg);
    }
    let Some(unit) = registry.modules.get_mut(&target.module_id) else {
        return;
    };
    for item in &mut unit.program.items {
        let Item::Impl(decl) = item else {
            continue;
        };
        if decl.interface.name != target.interface || decl.target.name != target.target {
            continue;
        }
        if decl
            .methods
            .iter()
            .any(|method| method.name.name == mono_name)
        {
            return;
        }
        let Some(method) = decl
            .methods
            .iter()
            .find(|method| method.name.name == target.method)
        else {
            return;
        };
        if method.type_params.len() != type_args.len() {
            // arity mismatch – sema will report this; skip
            return;
        }
        let bindings: HashMap<String, TypeRef> = method
            .type_params
            .iter()
            .map(|param| param.name.name.clone())
            .zip(type_args)
            .collect();
        let mono = specialize_fn(method, &bindings, mono_name);
        decl.methods.push(mono);
        return;
    }
}

/// The specialised copy lives in the generic's module, so that module must be
/// able to name the caller's type arguments (and reach their `impl` methods).
fn import_type_arg(
    registry: &mut ModuleRegistry,
    caller_id: ModuleId,
    owner_id: ModuleId,
    ty: &mut TypeRef,
) {
    match &mut ty.kind {
        TypeRefKind::Simple(ident) | TypeRefKind::Refined { base: ident, .. } => {
            let Some(caller) = registry.modules.get(&caller_id) else {
                return;
            };
            let (defining_id, name) = match ident.name.split_once('.') {
                Some((module, name)) => match caller.modules.get(module) {
                    Some(link) => (link.id, name.to_string()),
                    None => return,
                },
                None if declares_type(&caller.program, &ident.name) => {
                    (caller_id, ident.name.clone())
                }
                None => match caller.import_items.get(&ident.name) {
                    Some(link) => (link.id, ident.name.clone()),
                    None => return,
                },
            };
            ident.name = name.clone();
            if defining_id == owner_id {
                return;
            }
            let Some(exports) = registry
                .modules
                .get(&defining_id)
                .map(|unit| unit.exports.clone())
            else {
                return;
            };
            if let Some(owner) = registry.modules.get_mut(&owner_id) {
                if !declares_type(&owner.program, &name) {
                    owner.import_items.entry(name).or_insert(ModuleLink {
                        id: defining_id,
                        exports,
                    });
                }
            }
        }
        TypeRefKind::Generic { args, .. } => {
            for arg in args {
                import_type_arg(registry, caller_id, owner_id, arg);
            }
        }
        TypeRefKind::Optional(inner) => import_type_arg(registry, caller_id, owner_id, inner),
        TypeRefKind::Result { ok, err } => {
            import_type_arg(registry, caller_id, owner_id, ok);
            if let Some(err) = err {
                import_type_arg(registry, caller_id, owner_id, err);
            }
        }
    }
}

fn declares_type(program: &Program, name: &str) -> bool {
    program.items.iter().any(|item| match item {
        Item::Type(decl) => decl.name.name == name,
        Item::Enum(decl) => decl.name.name == name,
        _ => false,
    })
}

/// Given a callee expression, try to resolve it to the `(owner_module, name)`
/// of a generic declaration.
fn resolve_callee(
    callee: &Expr,
    caller_module_id: ModuleId,
    modules: &ModuleMap,
    import_items: &HashMap<String, ModuleLink>,
    index: &GenericIndex,
) -> Option<(ModuleId, String)> {
    let found = |id: ModuleId, name: &str| index.get(id, name).map(|_| (id, name.to_string()));
    match &callee.kind {
        // Plain name: `decode<T>(…)` → look up locally then via imports
        ExprKind::Ident(ident) => parse_canonical_name(&ident.name)
            .and_then(|(id, name)| found(id, name))
            .or_else(|| found(caller_module_id, &ident.name))
            .or_else(|| {
                let link = import_items.get(&ident.name)?;
                found(link.id, &ident.name)
            }),
        // `Module.fn<T>(…)` – Member access on a module alias
        ExprKind::Member { base, name } => {
            let ExprKind::Ident(base) = &base.kind else {
                return None;
            };
            let link = modules
                .get(&base.name)
                .or_else(|| import_items.get(&base.name))?;
            found(link.id, &name.name)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Phase 2: rewrite call sites
// ---------------------------------------------------------------------------

/// Rewrite `Call { type_args: non-empty, callee: generic }` to
/// `Call { type_args: [], callee: Ident(canonical mono name) }`.
fn rewrite_call_sites(registry: &mut ModuleRegistry) {
    let index = GenericIndex::build(registry);

    for module_id in sorted_module_ids(registry) {
        let Some(unit) = registry.modules.get_mut(&module_id) else {
            continue;
        };
        let modules = unit.modules.clone();
        let import_items = unit.import_items.clone();
        visit_exprs(&mut unit.program, &mut |_, expr| {
            let ExprKind::Call {
                callee,
                type_args,
                slot_fills,
                ..
            } = &mut expr.kind
            else {
                return;
            };
            if type_args.is_empty() {
                return;
            }
            let Some((owner, name)) =
                resolve_callee(callee, module_id, &modules, &import_items, &index)
            else {
                return;
            };
            if index
                .get(owner, &name)
                .is_none_or(|decl| decl.type_params().len() != type_args.len())
            {
                return;
            }
            let type_arg_names: Vec<String> = type_args.iter().map(type_ref_to_name).collect();
            let span = callee.span;
            **callee = Expr {
                kind: ExprKind::Ident(Ident {
                    name: canonical_name(owner, &mono_fn_name(&name, &type_arg_names)),
                    span,
                }),
                span,
            };
            type_args.clear();
            slot_fills.clear();
        });
    }
}

// ---------------------------------------------------------------------------
// Expression traversal
// ---------------------------------------------------------------------------

/// Visit every expression of a program, children first.  The first argument of
/// `visit` names the enclosing function, component or `impl` method, empty elsewhere.
fn visit_exprs(program: &mut Program, visit: &mut impl FnMut(&str, &mut Expr)) {
    for item in &mut program.items {
        match item {
            Item::Fn(decl) => visit_block(&mut decl.body, &decl.name.name, visit),
            Item::Component(decl) => {
                for slot in &mut decl.slots {
                    if let Some(default) = &mut slot.default {
                        visit_expr(default, &decl.name.name, visit);
                    }
                }
                visit_block(&mut decl.body, &decl.name.name, visit);
            }
            Item::Service(decl) => {
                for route in &mut decl.routes {
                    visit_block(&mut route.body, "", visit);
                }
            }
            Item::Config(decl) => {
                for field in &mut decl.fields {
                    visit_expr(&mut field.value, "", visit);
                }
            }
            Item::App(decl) => visit_block(&mut decl.body, "", visit),
            Item::Migration(decl) => visit_block(&mut decl.body, "", visit),
            Item::Test(decl) => visit_block(&mut decl.body, "", visit),
            Item::Impl(decl) => {
                for method in &mut decl.methods {
                    let scope = impl_method_scope(
                        &decl.interface.name,
                        &decl.target.name,
                        &method.name.name,
                    );
                    visit_block(&mut method.body, &scope, visit);
                }
            }
            _ => {}
        }
    }
}

fn visit_block(block: &mut Block, scope: &str, visit: &mut impl FnMut(&str, &mut Expr)) {
    for stmt in &mut block.stmts {
        visit_stmt(stmt, scope, visit);
    }
}

fn visit_stmt(stmt: &mut Stmt, scope: &str, visit: &mut impl FnMut(&str, &mut Expr)) {
    match &mut stmt.kind {
        StmtKind::Let { expr, .. } | StmtKind::Var { expr, .. } => visit_expr(expr, scope, visit),
        StmtKind::Assign { target, expr } => {
            visit_expr(target, scope, visit);
            visit_expr(expr, scope, visit);
        }
        StmtKind::Return { expr } => {
            if let Some(expr) = expr {
                visit_expr(expr, scope, visit);
            }
        }
        StmtKind::If {
            cond,
            then_block,
            else_if,
            else_block,
        } => {
            visit_expr(cond, scope, visit);
            visit_block(then_block, scope, visit);
            for (cond, block) in else_if {
                visit_expr(cond, scope, visit);
                visit_block(block, scope, visit);
            }
            if let Some(block) = else_block {
                visit_block(block, scope, visit);
            }
        }
        StmtKind::Match { expr, cases } => {
            visit_expr(expr, scope, visit);
            for (_, block) in cases {
                visit_block(block, scope, visit);
            }
        }
        StmtKind::For { iter, block, .. } => {
            visit_expr(iter, scope, visit);
            visit_block(block, scope, visit);
        }
        StmtKind::While { cond, block } => {
            visit_expr(cond, scope, visit);
            visit_block(block, scope, visit);
        }
        StmtKind::Transaction { block } => visit_block(block, scope, visit),
        StmtKind::Expr(expr) => visit_expr(expr, scope, visit),
        StmtKind::Break | StmtKind::Continue => {}
    }
}

fn visit_expr(expr: &mut Expr, scope: &str, visit: &mut impl FnMut(&str, &mut Expr)) {
    match &mut expr.kind {
        ExprKind::Literal(_) | ExprKind::Ident(_) => {}
        ExprKind::Call {
            callee,
            args,
            slot_fills,
            ..
        } => {
            visit_expr(callee, scope, visit);
            for arg in args {
                visit_expr(&mut arg.value, scope, visit);
            }
            for fill in slot_fills {
                visit_expr(&mut fill.value, scope, visit);
            }
        }
        ExprKind::Binary { left, right, .. } | ExprKind::Coalesce { left, right } => {
            visit_expr(left, scope, visit);
            visit_expr(right, scope, visit);
        }
        ExprKind::Unary { expr, .. } | ExprKind::Await { expr } | ExprKind::Box { expr } => {
            visit_expr(expr, scope, visit)
        }
        ExprKind::BangChain { expr, error } => {
            visit_expr(expr, scope, visit);
            if let Some(error) = error {
                visit_expr(error, scope, visit);
            }
        }
        ExprKind::Member { base, .. } | ExprKind::OptionalMember { base, .. } => {
            visit_expr(base, scope, visit)
        }
        ExprKind::Index { base, index } | ExprKind::OptionalIndex { base, index } => {
            visit_expr(base, scope, visit);
            visit_expr(index, scope, visit);
        }
        ExprKind::StructLit { fields, .. } => {
            for field in fields {
                visit_expr(&mut field.value, scope, visit);
            }
        }
        ExprKind::ListLit(items) => {
            for item in items {
                visit_expr(item, scope, visit);
            }
        }
        ExprKind::MapLit(pairs) => {
            for (key, value) in pairs {
                visit_expr(key, scope, visit);
                visit_expr(value, scope, visit);
            }
        }
        ExprKind::InterpString(parts) => {
            for part in parts {
                if let InterpPart::Expr(expr) = part {
                    visit_expr(expr, scope, visit);
                }
            }
        }
        ExprKind::Spawn { block } => visit_block(block, scope, visit),
        ExprKind::HtmlIf {
            cond,
            then_children,
            else_if,
            else_children,
        } => {
            visit_expr(cond, scope, visit);
            for child in then_children {
                visit_expr(child, scope, visit);
            }
            for (cond, children) in else_if {
                visit_expr(cond, scope, visit);
                for child in children {
                    visit_expr(child, scope, visit);
                }
            }
            for child in else_children {
                visit_expr(child, scope, visit);
            }
        }
        ExprKind::HtmlFor {
            iter,
            body_children,
            ..
        } => {
            visit_expr(iter, scope, visit);
            for child in body_children {
                visit_expr(child, scope, visit);
            }
        }
    }
    visit(scope, expr);
}

// ---------------------------------------------------------------------------
// Specialisation: clone + substitute
// ---------------------------------------------------------------------------

fn specialize_fn(decl: &FnDecl, bindings: &HashMap<String, TypeRef>, mono_name: &str) -> FnDecl {
    let mut new_decl = decl.clone();
    new_decl.name = Ident {
        name: mono_name.to_string(),
        span: decl.name.span,
    };
    new_decl.type_params = Vec::new();
    new_decl.where_clause = Vec::new();
    new_decl.doc = None;

    // Substitute params
    for param in &mut new_decl.params {
        subst_type_ref(&mut param.ty, bindings);
        if let Some(default) = &mut param.default {
            subst_expr(default, bindings);
        }
    }
    // Substitute return type
    if let Some(ret) = &mut new_decl.ret {
        subst_type_ref(ret, bindings);
    }
    // Substitute body
    subst_block(&mut new_decl.body, bindings);

    new_decl
}

fn specialize_component(
    decl: &ComponentDecl,
    bindings: &HashMap<String, TypeRef>,
    mono_name: &str,
) -> ComponentDecl {
    let mut new_decl = decl.clone();
    new_decl.name = Ident {
        name: mono_name.to_string(),
        span: decl.name.span,
    };
    new_decl.type_params = Vec::new();
    new_decl.where_clause = Vec::new();
    new_decl.doc = None;
    for param in &mut new_decl.params {
        subst_type_ref(&mut param.ty, bindings);
        if let Some(default) = &mut param.default {
            subst_expr(default, bindings);
        }
    }
    for slot in &mut new_decl.slots {
        if let Some(ty) = &mut slot.ty {
            subst_type_ref(ty, bindings);
        }
        if let Some(default) = &mut slot.default {
            subst_expr(default, bindings);
        }
    }
    subst_block(&mut new_decl.body, bindings);
    new_decl
}

// ---------------------------------------------------------------------------
// Type substitution
// ---------------------------------------------------------------------------

pub(crate) fn subst_type_ref(ty: &mut TypeRef, bindings: &HashMap<String, TypeRef>) {
    match ty.kind.clone() {
        TypeRefKind::Simple(ident) => {
            if let Some(replacement) = bindings.get(&ident.name) {
                *ty = replacement.clone();
            }
        }
        TypeRefKind::Generic { base, mut args } => {
            for arg in &mut args {
                subst_type_ref(arg, bindings);
            }
            ty.kind = TypeRefKind::Generic { base, args };
        }
        TypeRefKind::Optional(mut inner) => {
            subst_type_ref(&mut inner, bindings);
            ty.kind = TypeRefKind::Optional(inner);
        }
        TypeRefKind::Result { mut ok, mut err } => {
            subst_type_ref(&mut ok, bindings);
            if let Some(e) = &mut err {
                subst_type_ref(e, bindings);
            }
            ty.kind = TypeRefKind::Result { ok, err };
        }
        TypeRefKind::Refined { base, args } => {
            if let Some(replacement) = bindings.get(&base.name) {
                if let TypeRefKind::Simple(new_base) = &replacement.kind {
                    ty.kind = TypeRefKind::Refined {
                        base: new_base.clone(),
                        args,
                    };
                }
            } else {
                ty.kind = TypeRefKind::Refined { base, args };
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Expression substitution (type param names used as values, e.g. T.method())
// ---------------------------------------------------------------------------

pub(crate) fn subst_block(block: &mut Block, bindings: &HashMap<String, TypeRef>) {
    for stmt in &mut block.stmts {
        subst_stmt(stmt, bindings);
    }
}

fn subst_stmt(stmt: &mut Stmt, bindings: &HashMap<String, TypeRef>) {
    match &mut stmt.kind {
        StmtKind::Let { ty, expr, .. } | StmtKind::Var { ty, expr, .. } => {
            if let Some(t) = ty {
                subst_type_ref(t, bindings);
            }
            subst_expr(expr, bindings);
        }
        StmtKind::Assign { target, expr } => {
            subst_expr(target, bindings);
            subst_expr(expr, bindings);
        }
        StmtKind::Return { expr } => {
            if let Some(e) = expr {
                subst_expr(e, bindings);
            }
        }
        StmtKind::If {
            cond,
            then_block,
            else_if,
            else_block,
        } => {
            subst_expr(cond, bindings);
            subst_block(then_block, bindings);
            for (c, b) in else_if {
                subst_expr(c, bindings);
                subst_block(b, bindings);
            }
            if let Some(b) = else_block {
                subst_block(b, bindings);
            }
        }
        StmtKind::Match { expr, cases } => {
            subst_expr(expr, bindings);
            for (_, b) in cases {
                subst_block(b, bindings);
            }
        }
        StmtKind::For { iter, block, .. } => {
            subst_expr(iter, bindings);
            subst_block(block, bindings);
        }
        StmtKind::While { cond, block } => {
            subst_expr(cond, bindings);
            subst_block(block, bindings);
        }
        StmtKind::Transaction { block } => subst_block(block, bindings),
        StmtKind::Expr(e) => subst_expr(e, bindings),
        StmtKind::Break | StmtKind::Continue => {}
    }
}

pub(crate) fn subst_expr(expr: &mut Expr, bindings: &HashMap<String, TypeRef>) {
    match &mut expr.kind {
        ExprKind::Ident(ident) => {
            // Type param used as a value (e.g. `T.decode(…)` where T is the base
            // of a member access – but also bare `T` as an expression).
            if let Some(replacement) = bindings.get(&ident.name) {
                if let TypeRefKind::Simple(new_ident) = &replacement.kind {
                    ident.name = new_ident.name.clone();
                }
            }
        }
        ExprKind::Literal(_) => {}
        ExprKind::Binary { left, right, .. } | ExprKind::Coalesce { left, right } => {
            subst_expr(left, bindings);
            subst_expr(right, bindings);
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Await { expr: inner }
        | ExprKind::Box { expr: inner }
        | ExprKind::BangChain {
            expr: inner,
            error: None,
        } => subst_expr(inner, bindings),
        ExprKind::BangChain {
            expr: inner,
            error: Some(err),
        } => {
            subst_expr(inner, bindings);
            subst_expr(err, bindings);
        }
        ExprKind::Call {
            callee,
            args,
            type_args,
            ..
        } => {
            subst_expr(callee, bindings);
            for arg in args.iter_mut() {
                subst_expr(&mut arg.value, bindings);
            }
            for ta in type_args.iter_mut() {
                subst_type_ref(ta, bindings);
            }
        }
        ExprKind::Member { base, .. } | ExprKind::OptionalMember { base, .. } => {
            subst_expr(base, bindings);
        }
        ExprKind::Index { base, index } | ExprKind::OptionalIndex { base, index } => {
            subst_expr(base, bindings);
            subst_expr(index, bindings);
        }
        ExprKind::StructLit { name, fields } => {
            // If the struct name is a type param, replace it
            if let Some(replacement) = bindings.get(&name.name) {
                if let TypeRefKind::Simple(new_name) = &replacement.kind {
                    name.name = new_name.name.clone();
                }
            }
            for f in fields {
                subst_expr(&mut f.value, bindings);
            }
        }
        ExprKind::ListLit(items) => {
            for e in items {
                subst_expr(e, bindings);
            }
        }
        ExprKind::MapLit(pairs) => {
            for (k, v) in pairs {
                subst_expr(k, bindings);
                subst_expr(v, bindings);
            }
        }
        ExprKind::InterpString(parts) => {
            for part in parts {
                if let InterpPart::Expr(e) = part {
                    subst_expr(e, bindings);
                }
            }
        }
        ExprKind::Spawn { block } => subst_block(block, bindings),
        ExprKind::HtmlIf {
            cond,
            then_children,
            else_if,
            else_children,
        } => {
            subst_expr(cond, bindings);
            for e in then_children {
                subst_expr(e, bindings);
            }
            for (c, children) in else_if {
                subst_expr(c, bindings);
                for e in children {
                    subst_expr(e, bindings);
                }
            }
            for e in else_children {
                subst_expr(e, bindings);
            }
        }
        ExprKind::HtmlFor {
            iter,
            body_children,
            ..
        } => {
            subst_expr(iter, bindings);
            for e in body_children {
                subst_expr(e, bindings);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Naming helpers
// ---------------------------------------------------------------------------

fn type_ref_to_name(ty: &TypeRef) -> String {
    match &ty.kind {
        TypeRefKind::Simple(ident) => ident.name.replace('.', "_"),
        TypeRefKind::Generic { base, args } => {
            format!(
                "{}_{}",
                base.name,
                args.iter()
                    .map(type_ref_to_name)
                    .collect::<Vec<_>>()
                    .join("_")
            )
        }
        TypeRefKind::Optional(inner) => format!("Opt_{}", type_ref_to_name(inner)),
        TypeRefKind::Result { ok, err } => {
            let err_str = err
                .as_deref()
                .map(type_ref_to_name)
                .unwrap_or_else(|| "Err".to_string());
            format!("Result_{}_{}", type_ref_to_name(ok), err_str)
        }
        TypeRefKind::Refined { base, .. } => base.name.clone(),
    }
}

fn mono_fn_name(fn_name: &str, type_arg_names: &[String]) -> String {
    format!("{}_{}", fn_name, type_arg_names.join("_"))
}

/// Kept apart from user method names, as both share the `impl` block.
fn mono_method_name(method: &str, type_arg_names: &[String]) -> String {
    format!("{method}__mono_{}", type_arg_names.join("_"))
}

fn canonical_name(module_id: ModuleId, name: &str) -> String {
    format!("m{module_id}::{name}")
}

fn parse_canonical_name(name: &str) -> Option<(ModuleId, &str)> {
    let rest = name.strip_prefix('m')?;
    let (module_id, raw_name) = rest.split_once("::")?;
    Some((module_id.parse().ok()?, raw_name))
}
