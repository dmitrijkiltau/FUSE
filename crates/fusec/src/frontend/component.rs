//! Lowering of `component` declarations to ordinary functions, shared by every backend.

use crate::ast::{
    Block, ComponentDecl, Expr, ExprKind, FnDecl, Ident, Literal, Param, Stmt, StmtKind, TypeRef,
    TypeRefKind,
};
use crate::span::Span;

/// Returns the function form of a component: its declared parameters followed by the implicit
/// `attrs`, `children`, and `slot` parameters.
///
/// Slot defaults are applied at the start of the body, so they are evaluated in the scope of the
/// component's own module rather than the caller's.
pub fn component_fn_decl(decl: &ComponentDecl) -> FnDecl {
    let span = decl.span;
    let mut params = decl.params.clone();
    params.push(implicit_param(
        "attrs",
        generic("Map", &["String", "String"], span),
        ExprKind::MapLit(Vec::new()),
        span,
    ));
    params.push(implicit_param(
        "children",
        generic("List", &["Html"], span),
        ExprKind::ListLit(Vec::new()),
        span,
    ));
    params.push(implicit_param(
        "slot",
        generic("Map", &["String", "String"], span),
        ExprKind::MapLit(Vec::new()),
        span,
    ));

    let mut stmts: Vec<Stmt> = decl
        .slots
        .iter()
        .filter_map(|slot| {
            let default = slot.default.as_ref()?;
            Some(apply_slot_default(&slot.name, default, slot.span))
        })
        .collect();
    stmts.extend(decl.body.stmts.iter().cloned());

    FnDecl {
        name: decl.name.clone(),
        type_params: decl.type_params.clone(),
        params,
        ret: Some(TypeRef {
            kind: TypeRefKind::Simple(ident("Html", span)),
            span,
        }),
        where_clause: decl.where_clause.clone(),
        body: Block {
            stmts,
            span: decl.body.span,
        },
        doc: decl.doc.clone(),
        span,
    }
}

/// `slot["name"] = slot.name ?? default`
fn apply_slot_default(name: &Ident, default: &Expr, span: Span) -> Stmt {
    let slot = || Box::new(expr(ExprKind::Ident(ident("slot", span)), span));
    let key = expr(ExprKind::Literal(Literal::String(name.name.clone())), span);
    let current = expr(
        ExprKind::Member {
            base: slot(),
            name: name.clone(),
        },
        span,
    );
    Stmt {
        kind: StmtKind::Assign {
            target: expr(
                ExprKind::Index {
                    base: slot(),
                    index: Box::new(key),
                },
                span,
            ),
            expr: expr(
                ExprKind::Coalesce {
                    left: Box::new(current),
                    right: Box::new(default.clone()),
                },
                span,
            ),
        },
        span,
        annotation: None,
    }
}

fn ident(name: &str, span: Span) -> Ident {
    Ident {
        name: name.to_string(),
        span,
    }
}

fn expr(kind: ExprKind, span: Span) -> Expr {
    Expr { kind, span }
}

fn generic(base: &str, args: &[&str], span: Span) -> TypeRef {
    TypeRef {
        kind: TypeRefKind::Generic {
            base: ident(base, span),
            args: args
                .iter()
                .map(|arg| TypeRef {
                    kind: TypeRefKind::Simple(ident(arg, span)),
                    span,
                })
                .collect(),
        },
        span,
    }
}

fn implicit_param(name: &str, ty: TypeRef, default: ExprKind, span: Span) -> Param {
    Param {
        name: ident(name, span),
        ty,
        default: Some(expr(default, span)),
        span,
    }
}
