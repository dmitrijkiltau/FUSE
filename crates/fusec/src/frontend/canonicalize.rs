use std::collections::{HashMap, HashSet};

use crate::ast::{
    Block, CallArg, Expr, ExprKind, Ident, Item, Literal, Pattern, PatternKind, Program, SlotFill,
    Stmt, StmtKind, StructField, TypeRef, TypeRefKind,
};
use crate::frontend::html_tag_builtin::should_use_html_tag_builtin;
use crate::html_tags;
use crate::loader::ModuleRegistry;

/// Explicit parameter names of each component, keyed by the name it is called by.
type ComponentParams = HashMap<String, Vec<String>>;

fn component_params(program: &Program) -> ComponentParams {
    program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Component(decl) => Some((
                decl.name.name.clone(),
                decl.params
                    .iter()
                    .map(|param| param.name.name.clone())
                    .collect(),
            )),
            _ => None,
        })
        .collect()
}

fn canonicalizer_for(program: &Program, components: ComponentParams) -> Canonicalizer {
    let mut fn_names = HashSet::new();
    let mut config_names = HashSet::new();
    for item in &program.items {
        match item {
            Item::Fn(decl) => {
                fn_names.insert(decl.name.name.clone());
            }
            Item::Config(decl) => {
                config_names.insert(decl.name.name.clone());
            }
            _ => {}
        }
    }
    Canonicalizer {
        fn_names,
        config_names,
        component_params: components,
        import_item_names: HashSet::new(),
        import_fn_names: HashSet::new(),
    }
}

pub fn canonicalize_registry(registry: &mut ModuleRegistry) {
    let mut ids: Vec<_> = registry.modules.keys().copied().collect();
    ids.sort_unstable();
    let exported: HashMap<_, ComponentParams> = registry
        .modules
        .iter()
        .map(|(id, unit)| (*id, component_params(&unit.program)))
        .collect();
    let exported_fns: HashMap<_, HashSet<String>> = registry
        .modules
        .iter()
        .map(|(id, unit)| {
            let fns = unit
                .program
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Fn(decl) => Some(decl.name.name.clone()),
                    _ => None,
                })
                .collect();
            (*id, fns)
        })
        .collect();
    for id in ids {
        let Some(unit) = registry.modules.get_mut(&id) else {
            continue;
        };
        let mut components = component_params(&unit.program);
        for (name, link) in &unit.import_items {
            if let Some(params) = exported.get(&link.id).and_then(|items| items.get(name)) {
                components.insert(name.clone(), params.clone());
            }
        }
        for (alias, link) in &unit.modules.modules {
            for (name, params) in exported.get(&link.id).into_iter().flatten() {
                components.insert(format!("{alias}.{name}"), params.clone());
            }
        }
        let mut canonicalizer = canonicalizer_for(&unit.program, components);
        for (name, link) in &unit.import_items {
            if exported_fns
                .get(&link.id)
                .is_some_and(|fns| fns.contains(name))
            {
                canonicalizer.import_fn_names.insert(name.clone());
            }
        }
        for (alias, link) in &unit.modules.modules {
            for name in exported_fns.get(&link.id).into_iter().flatten() {
                canonicalizer
                    .import_fn_names
                    .insert(format!("{alias}.{name}"));
            }
        }
        canonicalizer
            .import_item_names
            .extend(unit.import_items.keys().cloned());
        canonicalizer
            .import_item_names
            .extend(unit.import_assets.keys().cloned());
        canonicalizer.canonicalize_program(&mut unit.program.items);
    }
}

pub fn canonicalize_program(program: &mut Program) {
    let components = component_params(program);
    canonicalizer_for(program, components).canonicalize_program(&mut program.items);
}

struct Canonicalizer {
    fn_names: HashSet<String>,
    config_names: HashSet<String>,
    component_params: ComponentParams,
    import_item_names: HashSet<String>,
    /// Imported functions, by the name they are called by (`name` or `alias.name`).
    import_fn_names: HashSet<String>,
}

impl Canonicalizer {
    fn canonicalize_program(&mut self, items: &mut [Item]) {
        for item in items {
            match item {
                Item::Type(decl) => {
                    for field in &mut decl.fields {
                        self.canonicalize_type_ref(&mut field.ty, &ScopeStack::new());
                        if let Some(default) = &mut field.default {
                            self.canonicalize_expr(default, &mut ScopeStack::new());
                        }
                    }
                }
                Item::Enum(decl) => {
                    for variant in &mut decl.variants {
                        for ty in &mut variant.payload {
                            self.canonicalize_type_ref(ty, &ScopeStack::new());
                        }
                    }
                }
                Item::Interface(decl) => {
                    for member in &mut decl.members {
                        for param in &mut member.params {
                            self.canonicalize_type_ref(&mut param.ty, &ScopeStack::new());
                            if let Some(default) = &mut param.default {
                                self.canonicalize_expr(default, &mut ScopeStack::new());
                            }
                        }
                        if let Some(ret) = &mut member.ret {
                            self.canonicalize_type_ref(ret, &ScopeStack::new());
                        }
                    }
                }
                Item::Impl(decl) => {
                    for method in &mut decl.methods {
                        let mut scope = ScopeStack::new();
                        for param in &mut method.params {
                            self.canonicalize_type_ref(&mut param.ty, &scope);
                            if let Some(default) = &mut param.default {
                                self.canonicalize_expr(default, &mut scope.clone());
                            }
                            scope.declare(param.name.name.clone());
                        }
                        if let Some(ret) = &mut method.ret {
                            self.canonicalize_type_ref(ret, &scope);
                        }
                        self.canonicalize_block(&mut method.body, &mut scope);
                    }
                }
                Item::Fn(decl) => {
                    let mut scope = ScopeStack::new();
                    for param in &mut decl.params {
                        self.canonicalize_type_ref(&mut param.ty, &scope);
                        if let Some(default) = &mut param.default {
                            self.canonicalize_expr(default, &mut scope.clone());
                        }
                        scope.declare(param.name.name.clone());
                    }
                    if let Some(ret) = &mut decl.ret {
                        self.canonicalize_type_ref(ret, &scope);
                    }
                    self.canonicalize_block(&mut decl.body, &mut scope);
                }
                Item::Service(decl) => {
                    for route in &mut decl.routes {
                        if let Some(body_ty) = &mut route.body_type {
                            self.canonicalize_type_ref(body_ty, &ScopeStack::new());
                        }
                        self.canonicalize_type_ref(&mut route.ret_type, &ScopeStack::new());
                        self.canonicalize_block(&mut route.body, &mut ScopeStack::new());
                    }
                }
                Item::Config(decl) => {
                    for field in &mut decl.fields {
                        self.canonicalize_type_ref(&mut field.ty, &ScopeStack::new());
                        self.canonicalize_expr(&mut field.value, &mut ScopeStack::new());
                    }
                }
                Item::Component(decl) => {
                    let mut scope = ScopeStack::new();
                    scope.declare("attrs".to_string());
                    scope.declare("children".to_string());
                    for slot in &mut decl.slots {
                        if let Some(default) = &mut slot.default {
                            self.canonicalize_expr(default, &mut ScopeStack::new());
                        }
                    }
                    self.canonicalize_block(&mut decl.body, &mut scope);
                }
                Item::App(decl) => self.canonicalize_block(&mut decl.body, &mut ScopeStack::new()),
                Item::Migration(decl) => {
                    self.canonicalize_block(&mut decl.body, &mut ScopeStack::new())
                }
                Item::Test(decl) => self.canonicalize_block(&mut decl.body, &mut ScopeStack::new()),
                Item::Import(_) => {}
            }
        }
    }

    fn canonicalize_type_ref(&mut self, ty: &mut TypeRef, scope: &ScopeStack) {
        match &mut ty.kind {
            TypeRefKind::Simple(_) => {}
            TypeRefKind::Optional(inner) => self.canonicalize_type_ref(inner, scope),
            TypeRefKind::Result { ok, err } => {
                self.canonicalize_type_ref(ok, scope);
                if let Some(err) = err {
                    self.canonicalize_type_ref(err, scope);
                }
            }
            TypeRefKind::Generic { args, .. } => {
                for arg in args {
                    self.canonicalize_type_ref(arg, scope);
                }
            }
            TypeRefKind::Refined { args, .. } => {
                for arg in args {
                    self.canonicalize_expr(arg, &mut scope.clone());
                }
            }
        }
    }

    fn canonicalize_block(&mut self, block: &mut Block, scope: &mut ScopeStack) {
        scope.push();
        for stmt in &mut block.stmts {
            self.canonicalize_stmt(stmt, scope);
        }
        scope.pop();
    }

    fn canonicalize_stmt(&mut self, stmt: &mut Stmt, scope: &mut ScopeStack) {
        match &mut stmt.kind {
            StmtKind::Let { name, ty, expr } | StmtKind::Var { name, ty, expr } => {
                if let Some(ty) = ty {
                    self.canonicalize_type_ref(ty, scope);
                }
                self.canonicalize_expr(expr, scope);
                scope.declare(name.name.clone());
            }
            StmtKind::Assign { target, expr } => {
                self.canonicalize_expr(target, scope);
                self.canonicalize_expr(expr, scope);
            }
            StmtKind::Return { expr } => {
                if let Some(expr) = expr {
                    self.canonicalize_expr(expr, scope);
                }
            }
            StmtKind::If {
                cond,
                then_block,
                else_if,
                else_block,
            } => {
                self.canonicalize_expr(cond, scope);
                let mut then_scope = scope.clone();
                self.canonicalize_block(then_block, &mut then_scope);
                for (cond, block) in else_if {
                    self.canonicalize_expr(cond, scope);
                    let mut branch_scope = scope.clone();
                    self.canonicalize_block(block, &mut branch_scope);
                }
                if let Some(block) = else_block {
                    let mut else_scope = scope.clone();
                    self.canonicalize_block(block, &mut else_scope);
                }
            }
            StmtKind::Match { expr, cases } => {
                self.canonicalize_expr(expr, scope);
                for (pattern, block) in cases {
                    let mut case_scope = scope.clone();
                    let mut names = Vec::new();
                    collect_pattern_bindings(pattern, &mut names);
                    for name in names {
                        case_scope.declare(name);
                    }
                    self.canonicalize_block(block, &mut case_scope);
                }
            }
            StmtKind::For { pat, iter, block } => {
                self.canonicalize_expr(iter, scope);
                let mut loop_scope = scope.clone();
                let mut names = Vec::new();
                collect_pattern_bindings(pat, &mut names);
                for name in names {
                    loop_scope.declare(name);
                }
                self.canonicalize_block(block, &mut loop_scope);
            }
            StmtKind::While { cond, block } => {
                self.canonicalize_expr(cond, scope);
                let mut loop_scope = scope.clone();
                self.canonicalize_block(block, &mut loop_scope);
            }
            StmtKind::Transaction { block } => {
                let mut tx_scope = scope.clone();
                self.canonicalize_block(block, &mut tx_scope);
            }
            StmtKind::Expr(expr) => self.canonicalize_expr(expr, scope),
            StmtKind::Break | StmtKind::Continue => {}
        }
    }

    fn canonicalize_expr(&mut self, expr: &mut Expr, scope: &mut ScopeStack) {
        if let ExprKind::StructLit { name, fields } = &expr.kind {
            if self.component_params.contains_key(&name.name)
                || self.names_function_call(&name.name, scope)
            {
                expr.kind = component_call_from_struct_lit(name, fields);
            }
        }
        match &mut expr.kind {
            ExprKind::Literal(_) | ExprKind::Ident(_) => {}
            ExprKind::Binary { left, right, .. } => {
                self.canonicalize_expr(left, scope);
                self.canonicalize_expr(right, scope);
            }
            ExprKind::Unary { expr, .. } => self.canonicalize_expr(expr, scope),
            ExprKind::Call {
                callee,
                args,
                slot_fills,
                ..
            } => {
                self.canonicalize_expr(callee, scope);
                for arg in args.iter_mut() {
                    self.canonicalize_expr(&mut arg.value, scope);
                }
                for fill in slot_fills.iter_mut() {
                    self.canonicalize_expr(&mut fill.value, scope);
                }
                if let ExprKind::Ident(ident) = &callee.kind {
                    if self.should_use_html_tag_builtin(&ident.name, scope)
                        || force_html_input_tag_call(&ident.name, args)
                    {
                        canonicalize_html_attr_shorthand(args);
                        return;
                    }
                }
                if let Some(params) =
                    callee_name(callee).and_then(|name| self.component_params.get(&name))
                {
                    canonicalize_component_call_shorthand(args, params, slot_fills);
                }
            }
            ExprKind::Member { base, .. } | ExprKind::OptionalMember { base, .. } => {
                self.canonicalize_expr(base, scope);
            }
            ExprKind::Index { base, index } | ExprKind::OptionalIndex { base, index } => {
                self.canonicalize_expr(base, scope);
                self.canonicalize_expr(index, scope);
            }
            ExprKind::StructLit { fields, .. } => {
                for field in fields {
                    self.canonicalize_expr(&mut field.value, scope);
                }
            }
            ExprKind::ListLit(items) => {
                for item in items {
                    self.canonicalize_expr(item, scope);
                }
            }
            ExprKind::MapLit(items) => {
                for (key, value) in items {
                    self.canonicalize_expr(key, scope);
                    self.canonicalize_expr(value, scope);
                }
            }
            ExprKind::InterpString(parts) => {
                for part in parts {
                    if let crate::ast::InterpPart::Expr(expr) = part {
                        self.canonicalize_expr(expr, scope);
                    }
                }
            }
            ExprKind::Coalesce { left, right } => {
                self.canonicalize_expr(left, scope);
                self.canonicalize_expr(right, scope);
            }
            ExprKind::BangChain { expr, error } => {
                self.canonicalize_expr(expr, scope);
                if let Some(error) = error {
                    self.canonicalize_expr(error, scope);
                }
            }
            ExprKind::Spawn { block } => {
                let mut spawn_scope = scope.clone();
                self.canonicalize_block(block, &mut spawn_scope);
            }
            ExprKind::HtmlIf {
                cond,
                then_children,
                else_if,
                else_children,
            } => {
                self.canonicalize_expr(cond, scope);
                let mut then_scope = scope.clone();
                for child in then_children {
                    self.canonicalize_expr(child, &mut then_scope);
                }
                for (branch_cond, branch_children) in else_if {
                    self.canonicalize_expr(branch_cond, scope);
                    let mut branch_scope = scope.clone();
                    for child in branch_children {
                        self.canonicalize_expr(child, &mut branch_scope);
                    }
                }
                let mut else_scope = scope.clone();
                for child in else_children {
                    self.canonicalize_expr(child, &mut else_scope);
                }
            }
            ExprKind::HtmlFor {
                pat,
                iter,
                body_children,
            } => {
                self.canonicalize_expr(iter, scope);
                let mut loop_scope = scope.clone();
                let mut names = Vec::new();
                collect_pattern_bindings(pat, &mut names);
                for name in names {
                    loop_scope.declare(name);
                }
                for child in body_children {
                    self.canonicalize_expr(child, &mut loop_scope);
                }
            }
            ExprKind::Await { expr } | ExprKind::Box { expr } => {
                self.canonicalize_expr(expr, scope);
            }
        }
    }

    /// The parser reads `name(a = 1)` as a struct literal. It is a call when `name` is a
    /// function, or a member of a local value (a method call).
    fn names_function_call(&self, name: &str, scope: &ScopeStack) -> bool {
        if scope.contains(name) {
            return false;
        }
        if self.fn_names.contains(name) || self.import_fn_names.contains(name) {
            return true;
        }
        let Some((root, _)) = name.split_once('.') else {
            return false;
        };
        if scope.contains(root) {
            return true;
        }
        // `time.format(epoch = 0, fmt = "%Y")` names a builtin, not a type (RFC 0023), unless the
        // program declares something called `time`.
        crate::builtin_sigs::builtin_params(name).is_some()
            && !self.fn_names.contains(root)
            && !self.config_names.contains(root)
            && !self.import_item_names.contains(root)
    }

    fn should_use_html_tag_builtin(&self, name: &str, scope: &ScopeStack) -> bool {
        should_use_html_tag_builtin(
            name,
            scope.contains(name),
            self.fn_names.contains(name),
            self.config_names.contains(name),
            self.import_item_names.contains(name),
        )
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

/// The name a component call refers to: `Name` or `Module.Name`.
fn callee_name(callee: &Expr) -> Option<String> {
    match &callee.kind {
        ExprKind::Ident(ident) => Some(ident.name.clone()),
        ExprKind::Member { base, name } => match &base.kind {
            ExprKind::Ident(module) => Some(format!("{}.{}", module.name, name.name)),
            _ => None,
        },
        _ => None,
    }
}

fn component_call_from_struct_lit(name: &Ident, fields: &[StructField]) -> ExprKind {
    ExprKind::Call {
        callee: Box::new(crate::parser::dotted_callee(name)),
        args: fields
            .iter()
            .map(|field| CallArg {
                name: Some(field.name.clone()),
                value: field.value.clone(),
                span: field.span,
                comma_before: field.comma_before,
                is_block_sugar: false,
            })
            .collect(),
        type_args: Vec::new(),
        slot_fills: Vec::new(),
    }
}

fn canonicalize_component_call_shorthand(
    args: &mut Vec<CallArg>,
    explicit_params: &[String],
    slot_fills: &mut Vec<SlotFill>,
) {
    // When there are no named HTML attr args, the parser has already laid out the
    // args correctly (block_sugar attrs + children args if there is a block body).
    // In this case just append the slot map without re-canonicalizing.
    if !args.iter().any(|arg| arg.name.is_some()) {
        if !slot_fills.is_empty() {
            args.push(build_slot_map_arg(slot_fills));
        }
        return;
    }

    let mut positional = Vec::new();
    let mut explicit_values: HashMap<String, Expr> = HashMap::new();
    let mut attrs: Vec<(String, Expr, crate::span::Span)> = Vec::new();
    let mut child_expr: Option<Expr> = None;

    for arg in args.iter() {
        if let Some(name) = &arg.name {
            if explicit_params.iter().any(|param| param == &name.name)
                && !explicit_values.contains_key(&name.name)
            {
                explicit_values.insert(name.name.clone(), arg.value.clone());
            } else {
                attrs.push((
                    html_tags::normalize_attr_name(&name.name),
                    arg.value.clone(),
                    arg.span,
                ));
            }
            continue;
        }
        if arg.is_block_sugar && child_expr.is_none() {
            child_expr = Some(arg.value.clone());
        } else {
            positional.push(arg.clone());
        }
    }

    let mut canonical = positional;
    for param in explicit_params {
        if let Some(value) = explicit_values.remove(param) {
            let span = value.span;
            canonical.push(CallArg {
                name: None,
                value,
                span,
                comma_before: None,
                is_block_sugar: false,
            });
        }
    }

    let mut children_was_added = false;
    if !attrs.is_empty() || child_expr.is_some() {
        let map_span = attrs
            .iter()
            .map(|(_, _, span)| *span)
            .reduce(|acc, span| acc.merge(span))
            .unwrap_or_default();
        let map_entries = attrs
            .into_iter()
            .map(|(key, value_expr, span)| {
                let key_expr = Expr {
                    kind: ExprKind::Literal(Literal::String(key)),
                    span,
                };
                (key_expr, value_expr)
            })
            .collect();
        canonical.push(CallArg {
            name: None,
            value: Expr {
                kind: ExprKind::MapLit(map_entries),
                span: map_span,
            },
            span: map_span,
            comma_before: None,
            is_block_sugar: false,
        });
        if let Some(child) = child_expr {
            children_was_added = true;
            let span = child.span;
            canonical.push(CallArg {
                name: None,
                value: child,
                span,
                comma_before: None,
                is_block_sugar: true,
            });
        }
    }

    // Append slot map after attrs+children. If children weren't added by the existing
    // logic (named attrs but no block body), pad with an empty children list first.
    if !slot_fills.is_empty() {
        if !children_was_added {
            let span = slot_fills[0].span;
            canonical.push(CallArg {
                name: None,
                value: Expr {
                    kind: ExprKind::ListLit(Vec::new()),
                    span,
                },
                span,
                comma_before: None,
                is_block_sugar: false,
            });
        }
        canonical.push(build_slot_map_arg(slot_fills));
    }

    *args = canonical;
}

fn build_slot_map_arg(slot_fills: &[SlotFill]) -> CallArg {
    let map_span = slot_fills
        .iter()
        .map(|fill| fill.span)
        .reduce(|acc, span| acc.merge(span))
        .unwrap_or_default();
    let map_entries: Vec<(Expr, Expr)> = slot_fills
        .iter()
        .map(|fill| {
            let key_expr = Expr {
                kind: ExprKind::Literal(Literal::String(fill.name.name.clone())),
                span: fill.name.span,
            };
            (key_expr, fill.value.clone())
        })
        .collect();
    CallArg {
        name: None,
        value: Expr {
            kind: ExprKind::MapLit(map_entries),
            span: map_span,
        },
        span: map_span,
        comma_before: None,
        is_block_sugar: false,
    }
}

fn canonicalize_html_attr_shorthand(args: &mut Vec<CallArg>) {
    let has_named = args.iter().any(|arg| arg.name.is_some());
    if !has_named {
        return;
    }

    let mut attrs: Vec<(String, Expr, crate::span::Span)> = Vec::new();
    let mut child_expr: Option<Expr> = None;
    for arg in args.iter() {
        if let Some(name) = &arg.name {
            attrs.push((
                html_tags::normalize_attr_name(&name.name),
                arg.value.clone(),
                arg.span,
            ));
            continue;
        }
        if arg.is_block_sugar && child_expr.is_none() {
            child_expr = Some(arg.value.clone());
            continue;
        }
        return;
    }
    if attrs.is_empty() {
        return;
    }

    let map_span = attrs
        .iter()
        .map(|(_, _, span)| *span)
        .reduce(|acc, span| acc.merge(span))
        .unwrap_or_default();
    let map_entries = attrs
        .into_iter()
        .map(|(key, value_expr, span)| {
            let key_expr = Expr {
                kind: ExprKind::Literal(Literal::String(key)),
                span,
            };
            (key_expr, value_expr)
        })
        .collect();
    let mut canonical = vec![CallArg {
        name: None,
        value: Expr {
            kind: ExprKind::MapLit(map_entries),
            span: map_span,
        },
        span: map_span,
        comma_before: None,
        is_block_sugar: false,
    }];
    if let Some(child) = child_expr {
        let span = child.span;
        canonical.push(CallArg {
            name: None,
            value: child,
            span,
            comma_before: None,
            is_block_sugar: true,
        });
    }
    *args = canonical;
}

fn collect_pattern_bindings(pattern: &Pattern, out: &mut Vec<String>) {
    match &pattern.kind {
        PatternKind::Wildcard | PatternKind::Literal(_) => {}
        PatternKind::Ident(ident) => {
            if ident.name != "_" {
                out.push(ident.name.clone());
            }
        }
        PatternKind::EnumVariant { args, .. } => {
            for arg in args {
                collect_pattern_bindings(arg, out);
            }
        }
        PatternKind::Struct { fields, .. } => {
            for field in fields {
                collect_pattern_bindings(&field.pat, out);
            }
        }
    }
}

#[derive(Clone, Default)]
struct ScopeStack {
    scopes: Vec<HashSet<String>>,
}

impl ScopeStack {
    fn new() -> Self {
        Self {
            scopes: vec![HashSet::new()],
        }
    }

    fn contains(&self, name: &str) -> bool {
        self.scopes.iter().rev().any(|scope| scope.contains(name))
    }

    fn declare(&mut self, name: String) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name);
        }
    }

    fn push(&mut self) {
        self.scopes.push(HashSet::new());
    }

    fn pop(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
        }
    }
}
