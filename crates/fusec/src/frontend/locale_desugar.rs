//! `std:i18n`'s `Locale` for the backends (RFC 0022).
//!
//! The checker treats `Locale` as an opaque scalar. At run time it is a `String` that must be one
//! of the configured tags, which both backends already know how to validate and decode, so this
//! pass rewrites every reference to the type into `String(regex("^(en|de)$"))` and drops the
//! carrier declaration. Route parameters are spelled in the path text, so `{lang: Locale}` becomes
//! `{lang: Locale(en|de)}`, which `runtime_types::route_param_type_ref` turns into the same type.

use std::collections::HashMap;

use crate::ast::{FnDecl, Item, Program, TypeRef};
use crate::i18n;
use crate::loader::ModuleRegistry;

use super::monomorphize::{subst_block, subst_expr, subst_type_ref};

pub fn desugar_registry(registry: &ModuleRegistry) -> ModuleRegistry {
    let mut out = registry.clone();
    let Some((i18n_id, tags)) = registry.modules.iter().find_map(|(id, unit)| {
        if !crate::loader::is_std_i18n_virtual_path(&unit.path) {
            return None;
        }
        i18n::locale_tags(&unit.program).map(|tags| (*id, tags))
    }) else {
        return out;
    };
    let replacement = i18n::locale_type_ref(&tags);
    let route_type = format!("Locale({})", tags.join("|"));
    for (id, unit) in out.modules.iter_mut() {
        let mut bindings: HashMap<String, TypeRef> = HashMap::new();
        let imports_locale = unit
            .import_items
            .get("Locale")
            .is_some_and(|link| link.id == i18n_id);
        if *id == i18n_id || imports_locale {
            bindings.insert("Locale".to_string(), replacement.clone());
        }
        for (alias, link) in &unit.modules.modules {
            if link.id == i18n_id {
                bindings.insert(format!("{alias}.Locale"), replacement.clone());
            }
        }
        if *id == i18n_id {
            unit.program
                .items
                .retain(|item| !matches!(item, Item::Type(decl) if decl.name.name == "Locale"));
        }
        if bindings.is_empty() {
            continue;
        }
        let route_names: Vec<String> = bindings.keys().cloned().collect();
        rewrite_program(&mut unit.program, &bindings, &route_type, &route_names);
    }
    out
}

fn rewrite_program(
    program: &mut Program,
    bindings: &HashMap<String, TypeRef>,
    route_type: &str,
    route_names: &[String],
) {
    for item in &mut program.items {
        match item {
            Item::Type(decl) => {
                for field in &mut decl.fields {
                    subst_type_ref(&mut field.ty, bindings);
                    if let Some(default) = &mut field.default {
                        subst_expr(default, bindings);
                    }
                }
            }
            Item::Enum(decl) => {
                for variant in &mut decl.variants {
                    for ty in &mut variant.payload {
                        subst_type_ref(ty, bindings);
                    }
                }
            }
            Item::Import(_) | Item::Interface(_) => {}
            Item::Impl(decl) => {
                for method in &mut decl.methods {
                    rewrite_fn(method, bindings);
                }
            }
            Item::Fn(decl) => rewrite_fn(decl, bindings),
            Item::Component(decl) => {
                for param in &mut decl.params {
                    subst_type_ref(&mut param.ty, bindings);
                    if let Some(default) = &mut param.default {
                        subst_expr(default, bindings);
                    }
                }
                for slot in &mut decl.slots {
                    if let Some(ty) = &mut slot.ty {
                        subst_type_ref(ty, bindings);
                    }
                    if let Some(default) = &mut slot.default {
                        subst_expr(default, bindings);
                    }
                }
                subst_block(&mut decl.body, bindings);
            }
            Item::Service(decl) => {
                for route in &mut decl.routes {
                    if let Some(ty) = &mut route.body_type {
                        subst_type_ref(ty, bindings);
                    }
                    if let Some(ty) = &mut route.form_type {
                        subst_type_ref(ty, bindings);
                    }
                    subst_type_ref(&mut route.ret_type, bindings);
                    subst_block(&mut route.body, bindings);
                    route.path.value =
                        rewrite_route_path(&route.path.value, route_type, route_names);
                }
            }
            Item::Config(decl) => {
                for field in &mut decl.fields {
                    subst_type_ref(&mut field.ty, bindings);
                    subst_expr(&mut field.value, bindings);
                }
            }
            Item::App(decl) => subst_block(&mut decl.body, bindings),
            Item::Migration(decl) => subst_block(&mut decl.body, bindings),
            Item::Test(decl) => subst_block(&mut decl.body, bindings),
        }
    }
}

fn rewrite_fn(decl: &mut FnDecl, bindings: &HashMap<String, TypeRef>) {
    for param in &mut decl.params {
        subst_type_ref(&mut param.ty, bindings);
        if let Some(default) = &mut param.default {
            subst_expr(default, bindings);
        }
    }
    if let Some(ret) = &mut decl.ret {
        subst_type_ref(ret, bindings);
    }
    subst_block(&mut decl.body, bindings);
}

/// `{lang: Locale}` -> `{lang: Locale(en|de)}` for every segment typed with one of `names`
/// (`Locale`, `I18n.Locale`).
fn rewrite_route_path(path: &str, route_type: &str, names: &[String]) -> String {
    path.split('/')
        .map(|segment| {
            let inner = segment
                .strip_prefix('{')
                .and_then(|rest| rest.strip_suffix('}'));
            match inner.and_then(|inner| inner.split_once(':')) {
                Some((name, ty)) if names.iter().any(|n| n == ty.trim()) => {
                    format!("{{{name}: {route_type}}}")
                }
                _ => segment.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}
