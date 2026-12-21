//! Parameter names of builtin functions (RFC 0023).
//!
//! One table for what every consumer needs to bind a call: the checker (it takes the names and
//! the optional flags from here), both backends (they reorder named arguments into declared
//! order), the language server (signature help and `name = ` completion) and the documentation
//! test. Types stay in the checker, which builds them from `Ty`; a test checks that the two agree.
//!
//! The names are part of the language contract (`spec/runtime.md`). Builtins that are not listed
//! (`print`, `log`, `assert`, `serve`, the query builder, `task.*`, ...) take positional arguments
//! only.

use crate::callbind::{CallArgSpec, CallBindError, ParamBinding, ParamSpec, bind_call_args};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinParam {
    pub name: &'static str,
    /// The parameter may be left out; the builtin then uses its default.
    pub optional: bool,
}

const fn req(name: &'static str) -> BuiltinParam {
    BuiltinParam {
        name,
        optional: false,
    }
}

const fn opt(name: &'static str) -> BuiltinParam {
    BuiltinParam {
        name,
        optional: true,
    }
}

/// `namespace.member` and its parameters in declared order.
pub const BUILTIN_SIGS: &[(&str, &[BuiltinParam])] = &[
    ("html.text", &[req("value")]),
    ("html.raw", &[req("value")]),
    ("html.node", &[req("name"), req("attrs"), req("children")]),
    ("html.render", &[req("value")]),
    ("svg.inline", &[req("path")]),
    ("request.header", &[req("name")]),
    ("request.cookie", &[req("name")]),
    ("response.header", &[req("name"), req("value")]),
    ("response.cookie", &[req("name"), req("value")]),
    ("response.delete_cookie", &[req("name")]),
    ("time.now", &[]),
    ("time.sleep", &[req("ms")]),
    ("time.format", &[req("epoch"), req("fmt")]),
    ("time.parse", &[req("text"), req("fmt")]),
    (
        "http.request",
        &[
            req("method"),
            req("url"),
            opt("body"),
            opt("headers"),
            opt("timeout_ms"),
        ],
    ),
    ("http.get", &[req("url"), opt("headers"), opt("timeout_ms")]),
    (
        "http.post",
        &[req("url"), req("body"), opt("headers"), opt("timeout_ms")],
    ),
    ("crypto.hash", &[req("algo"), req("data")]),
    ("crypto.hmac", &[req("algo"), req("key"), req("data")]),
    ("crypto.random_bytes", &[req("n")]),
    ("crypto.constant_time_eq", &[req("a"), req("b")]),
    ("text.len", &[req("s")]),
    ("text.byte_len", &[req("s")]),
    ("text.chars", &[req("s")]),
    ("text.slice", &[req("s"), req("start"), req("count")]),
    ("text.to_int", &[req("s")]),
    ("text.to_float", &[req("s")]),
    ("list.len", &[req("xs")]),
    ("fs.read", &[req("path")]),
    ("fs.write", &[req("path"), req("contents")]),
    ("process.exit", &[req("code")]),
];

/// The parameters of `namespace.member`, `None` for a builtin that takes positional arguments only.
pub fn builtin_params(qualified: &str) -> Option<&'static [BuiltinParam]> {
    BUILTIN_SIGS
        .iter()
        .find(|(name, _)| *name == qualified)
        .map(|(_, params)| *params)
}

/// Whether `namespace` has at least one entry, so `namespace.member(name = ...)` can be a call.
pub fn is_named_arg_namespace(namespace: &str) -> bool {
    BUILTIN_SIGS.iter().any(|(name, _)| {
        name.split_once('.')
            .is_some_and(|(prefix, _)| prefix == namespace)
    })
}

/// How the written arguments map to a builtin's parameters.
#[derive(Debug, PartialEq, Eq)]
pub struct BuiltinCallPlan {
    /// For each parameter up to the last one that is given: the index of the argument that fills
    /// it, or `None` for an optional parameter that is skipped and receives `null`.
    pub order: Vec<Option<usize>>,
}

/// Binds `args` (a name per named argument) to the parameters of `qualified` like a call to a
/// function written in FUSE. The builtin receives `order.len()` arguments: parameters after the
/// last given one are left off, as in a positional call.
pub fn plan_builtin_call(
    qualified: &str,
    args: &[Option<&str>],
) -> Option<Result<BuiltinCallPlan, Vec<CallBindError>>> {
    let params = builtin_params(qualified)?;
    let specs: Vec<ParamSpec<'_>> = params
        .iter()
        .map(|param| ParamSpec {
            name: param.name,
            has_default: param.optional,
        })
        .collect();
    let arg_specs: Vec<CallArgSpec<'_>> = args
        .iter()
        .map(|name| CallArgSpec { name: *name })
        .collect();
    let (plan, errors) = bind_call_args(&specs, &arg_specs);
    if !errors.is_empty() {
        return Some(Err(errors));
    }
    let mut order: Vec<Option<usize>> = plan
        .param_bindings
        .iter()
        .map(|binding| match binding {
            ParamBinding::Arg(idx) => Some(*idx),
            ParamBinding::Default | ParamBinding::MissingRequired => None,
        })
        .collect();
    // A missing required parameter is the checker's error; bind what is there.
    while order.last().is_some_and(Option::is_none) {
        order.pop();
    }
    Some(Ok(BuiltinCallPlan { order }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_no_duplicates_and_optionals_trail() {
        for (index, (name, params)) in BUILTIN_SIGS.iter().enumerate() {
            assert!(
                BUILTIN_SIGS[index + 1..]
                    .iter()
                    .all(|(other, _)| other != name),
                "{name} is listed twice"
            );
            let first_optional = params.iter().position(|p| p.optional);
            if let Some(pos) = first_optional {
                assert!(
                    params[pos..].iter().all(|p| p.optional),
                    "{name}: optional parameters must come last"
                );
            }
            for (i, param) in params.iter().enumerate() {
                assert!(
                    params[i + 1..].iter().all(|other| other.name != param.name),
                    "{name}: parameter {} is listed twice",
                    param.name
                );
            }
        }
    }

    #[test]
    fn named_arguments_are_reordered_into_declared_order() {
        let plan = plan_builtin_call("text.slice", &[Some("count"), Some("s"), Some("start")])
            .unwrap()
            .unwrap();
        assert_eq!(plan.order, vec![Some(1), Some(2), Some(0)]);
    }

    #[test]
    fn skipped_optionals_in_the_middle_become_null_and_trailing_ones_are_dropped() {
        let plan = plan_builtin_call("http.get", &[None, Some("timeout_ms")])
            .unwrap()
            .unwrap();
        assert_eq!(plan.order, vec![Some(0), None, Some(1)]);
        let plan = plan_builtin_call("http.get", &[None]).unwrap().unwrap();
        assert_eq!(plan.order, vec![Some(0)]);
    }

    #[test]
    fn unknown_and_duplicate_names_are_errors_and_unlisted_builtins_have_no_plan() {
        let errors = plan_builtin_call("text.len", &[Some("x")])
            .unwrap()
            .unwrap_err();
        assert_eq!(
            errors,
            vec![CallBindError::UnknownArgument("x".to_string())]
        );
        let errors = plan_builtin_call("text.len", &[None, Some("s")])
            .unwrap()
            .unwrap_err();
        assert_eq!(
            errors,
            vec![CallBindError::DuplicateArgument("s".to_string())]
        );
        assert!(plan_builtin_call("print", &[None]).is_none());
        assert!(is_named_arg_namespace("time"));
        assert!(!is_named_arg_namespace("db"));
    }
}
