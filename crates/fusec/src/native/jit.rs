use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use cranelift_codegen::ir::{
    AbiParam, BlockArg, InstBuilder, MemFlags, StackSlotData, StackSlotKind, TrapCode,
    Value as ClifValue,
    condcodes::{FloatCC, IntCC},
    types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};
use cranelift_native::builder as native_builder;
use cranelift_object::{ObjectBuilder, ObjectModule};

use crate::ast::{BinaryOp, Expr, Literal, PatternKind, TypeRef, TypeRefKind};
use crate::db::{DEFAULT_DB_POOL_SIZE, parse_db_pool_size, parse_db_pool_size_value};
use crate::interp::{DYNAMIC_OPS, DynamicOp, HtmlNode, Interpreter, ListValue, Value};
use crate::ir::{CallKind, Const, Function, Instr, Program as IrProgram};
use crate::native::value::{
    HeapValue, NativeFields, NativeHeap, NativeIterator, NativeList, NativeMap, NativeTag,
    NativeValue, TaskResultValue, TaskValue,
};
use crate::refinement::{
    NumberLiteral, RefinementConstraint, base_is_string_like, parse_constraints,
};

use fuse_rt::{config as rt_config, json as rt_json, validate as rt_validate};

use super::{NativeVm, is_result_type};
use crate::runtime_tooling;

type EntryFn = unsafe extern "C" fn(*const NativeValue, *mut NativeValue, *mut NativeHeap) -> u8;

type NativeVmPtr = *mut NativeVm<'static>;

thread_local! {
    static CURRENT_VM: Cell<NativeVmPtr> = Cell::new(std::ptr::null_mut());
    static LAST_JIT_COMPILE_ERROR: RefCell<Option<String>> = RefCell::new(None);
}

pub(crate) struct VmGuard {
    prev: NativeVmPtr,
}

impl VmGuard {
    pub(crate) fn enter(vm: NativeVmPtr) -> Self {
        let prev = CURRENT_VM.with(|cell| {
            let prev = cell.get();
            cell.set(vm);
            prev
        });
        Self { prev }
    }
}

impl Drop for VmGuard {
    fn drop(&mut self) {
        CURRENT_VM.with(|cell| cell.set(self.prev));
    }
}

pub(crate) fn current_vm() -> Option<&'static mut NativeVm<'static>> {
    CURRENT_VM.with(|cell| {
        let ptr = cell.get();
        if ptr.is_null() {
            None
        } else {
            // SAFETY: pointer is set by VmGuard for the duration of a JIT call.
            Some(unsafe { &mut *ptr })
        }
    })
}

fn set_last_jit_compile_error(message: String) {
    LAST_JIT_COMPILE_ERROR.with(|slot| {
        *slot.borrow_mut() = Some(message);
    });
}

fn take_last_jit_compile_error() -> Option<String> {
    LAST_JIT_COMPILE_ERROR.with(|slot| slot.borrow_mut().take())
}

fn clear_last_jit_compile_error() {
    LAST_JIT_COMPILE_ERROR.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

macro_rules! jit_fail {
    ($func:expr, $ip:expr, $instr:expr, $reason:expr) => {{
        let detail = match ($ip, $instr) {
            (Some(ip), Some(instr)) => format!(
                "native compile failed in {} at {ip}: {instr:?} ({})",
                $func.name, $reason
            ),
            _ => format!("native compile failed in {} ({})", $func.name, $reason),
        };
        set_last_jit_compile_error(detail.clone());
        if std::env::var("FUSE_NATIVE_DEBUG").is_ok() {
            eprintln!("{detail}");
        }
        return None;
    }};
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
enum JitType {
    Int,
    Bool,
    Float,
    Null,
    Heap,
    Struct,
    Enum,
    Boxed,
    Unit,
    Value,
}

#[derive(Copy, Clone)]
struct StackValue {
    value: ClifValue,
    kind: JitType,
}

#[derive(Copy, Clone)]
enum ReturnKind {
    Int,
    Bool,
    Float,
    Heap,
    Value,
}

struct CompiledEntry {
    id: FuncId,
    entry: EntryFn,
    arity: usize,
}

struct PendingCompiled {
    id: FuncId,
    arity: usize,
    key: FuncKey,
}

type FuncKey = (String, Vec<JitType>);

struct CompileState {
    func_ids: HashMap<FuncKey, FuncId>,
    in_progress: HashSet<FuncKey>,
    compiled: HashSet<FuncKey>,
}

impl CompileState {
    fn new() -> Self {
        Self {
            func_ids: HashMap::new(),
            in_progress: HashSet::new(),
            compiled: HashSet::new(),
        }
    }

    fn from_compiled(functions: &HashMap<FuncKey, CompiledEntry>) -> Self {
        let mut state = Self::new();
        for (key, entry) in functions {
            state.func_ids.insert(key.clone(), entry.id);
            state.compiled.insert(key.clone());
        }
        state
    }

    fn ensure_declared<M: Module>(
        &mut self,
        module: &mut M,
        name: &str,
        param_types: &[JitType],
        linkage: Linkage,
    ) -> Result<(FuncKey, FuncId), String> {
        let key = (name.to_string(), param_types.to_vec());
        if let Some(id) = self.func_ids.get(&key) {
            return Ok((key, *id));
        }
        let signature = entry_signature(module);
        // One function is compiled once per combination of argument kinds, so
        // each specialization needs its own symbol. `jit_symbol` never emits `$`,
        // so a suffix cannot collide with another function's name.
        let mut symbol = jit_symbol(name);
        for kind in param_types {
            symbol.push_str(&format!("${kind:?}"));
        }
        let id = module
            .declare_function(&symbol, linkage, &signature)
            .map_err(|err| format!("signature declaration failed: {err}"))?;
        self.func_ids.insert(key.clone(), id);
        Ok((key, id))
    }
}

pub(crate) struct HostCalls {
    make_list: FuncId,
    make_map: FuncId,
    make_struct: FuncId,
    get_struct_field: FuncId,
    get_index: FuncId,
    set_index: FuncId,
    set_field: FuncId,
    make_enum: FuncId,
    match_enum: FuncId,
    match_optional: FuncId,
    make_box: FuncId,
    write_through: FuncId,
    interp_string: FuncId,
    bang: FuncId,
    tx_active: FuncId,
    gc_safepoint: FuncId,
    dynamic_op: FuncId,
    /// Builtins that share one hostcall shape, keyed by builtin name.
    tooling: HashMap<&'static str, FuncId>,
    wrap_result: FuncId,
    iter_init: FuncId,
    iter_next: FuncId,
    task_await: FuncId,
    spawn_async: FuncId,
    add: FuncId,
    eq: FuncId,
    not_eq: FuncId,
    range: FuncId,
    builtin_log: FuncId,
    builtin_print: FuncId,
    builtin_input: FuncId,
    builtin_env: FuncId,
    builtin_env_int: FuncId,
    builtin_env_float: FuncId,
    builtin_env_bool: FuncId,
    builtin_serve: FuncId,
    builtin_assert: FuncId,
    builtin_asset: FuncId,
    builtin_http_request: FuncId,
    builtin_http_get: FuncId,
    builtin_http_post: FuncId,
    builtin_request_header: FuncId,
    builtin_request_cookie: FuncId,
    builtin_response_header: FuncId,
    builtin_response_cookie: FuncId,
    builtin_response_delete_cookie: FuncId,
    builtin_time_now: FuncId,
    builtin_time_sleep: FuncId,
    builtin_time_format: FuncId,
    builtin_time_parse: FuncId,
    builtin_crypto_hash: FuncId,
    builtin_crypto_hmac: FuncId,
    builtin_crypto_random_bytes: FuncId,
    builtin_crypto_constant_time_eq: FuncId,
    config_get: FuncId,
    db_exec: FuncId,
    db_query: FuncId,
    db_one: FuncId,
    db_from: FuncId,
    db_tx_begin: FuncId,
    db_tx_commit: FuncId,
    db_tx_rollback: FuncId,
    query_select: FuncId,
    query_where: FuncId,
    query_order_by: FuncId,
    query_limit: FuncId,
    query_insert: FuncId,
    query_upsert: FuncId,
    query_update: FuncId,
    query_delete: FuncId,
    query_count: FuncId,
    query_one: FuncId,
    query_one_typed: FuncId,
    query_all: FuncId,
    query_all_typed: FuncId,
    query_exec: FuncId,
    query_sql: FuncId,
    query_params: FuncId,
    json_encode: FuncId,
    json_decode: FuncId,
    json_is_valid: FuncId,
    html_text: FuncId,
    html_raw: FuncId,
    html_node: FuncId,
    html_render: FuncId,
    svg_inline: FuncId,
    validate_struct: FuncId,
}

pub(crate) struct JitRuntime {
    _module: JITModule,
    functions: HashMap<(String, Vec<JitType>), CompiledEntry>,
    hostcalls: HostCalls,
}

#[derive(Debug)]
pub(crate) enum JitCallError {
    Error(Value),
    Runtime(String),
    Compile(String),
}

pub(crate) struct ObjectArtifact {
    pub object: Vec<u8>,
    pub interned_strings: Vec<String>,
    pub entry_symbol: String,
}

pub(crate) struct ObjectArtifactSet {
    pub object: Vec<u8>,
    pub interned_strings: Vec<String>,
}

const NATIVE_VALUE_SIZE: i32 = std::mem::size_of::<NativeValue>() as i32;
const NATIVE_VALUE_PAYLOAD_OFFSET: i32 = std::mem::size_of::<NativeTag>() as i32;
const NATIVE_VALUE_ALIGN_SHIFT: u8 = 3;
/// `JITBuilder::new` with the settings chosen for compile speed: the JIT compiles code on every
/// run, so compile time is a start-up cost. The IR verifier (a self-check of the code generator)
/// runs in debug builds only. `fast_compile` also uses Cranelift's single-pass register
/// allocator: about 7 ms less to compile the compiler's own lexer (RFC 0018) for code that runs
/// about 3% slower, which suits a program that runs once per command and not user programs.
fn jit_builder(fast_compile: bool) -> JITBuilder {
    let mut flags = settings::builder();
    for (name, value) in [("use_colocated_libcalls", "false"), ("is_pic", "false")] {
        flags.set(name, value).expect("cranelift flag");
    }
    flags.set("opt_level", "none").expect("cranelift flag");
    if !cfg!(debug_assertions) {
        flags
            .set("enable_verifier", "false")
            .expect("cranelift flag");
    }
    if fast_compile {
        flags
            .set("regalloc_algorithm", "single_pass")
            .expect("cranelift flag");
    }
    let isa = native_builder()
        .expect("native isa")
        .finish(settings::Flags::new(flags))
        .expect("isa");
    JITBuilder::with_isa(isa, default_libcall_names())
}

impl JitRuntime {
    pub(crate) fn build(fast_compile: bool) -> Self {
        let mut builder = jit_builder(fast_compile);
        builder.symbol("fuse_native_make_list", fuse_native_make_list as *const u8);
        builder.symbol("fuse_native_make_map", fuse_native_make_map as *const u8);
        builder.symbol(
            "fuse_native_make_struct",
            fuse_native_make_struct as *const u8,
        );
        builder.symbol(
            "fuse_native_get_struct_field",
            fuse_native_get_struct_field as *const u8,
        );
        builder.symbol("fuse_native_get_index", fuse_native_get_index as *const u8);
        builder.symbol("fuse_native_set_index", fuse_native_set_index as *const u8);
        builder.symbol("fuse_native_set_field", fuse_native_set_field as *const u8);
        builder.symbol("fuse_native_make_enum", fuse_native_make_enum as *const u8);
        builder.symbol(
            "fuse_native_match_enum",
            fuse_native_match_enum as *const u8,
        );
        builder.symbol(
            "fuse_native_match_optional",
            fuse_native_match_optional as *const u8,
        );
        builder.symbol("fuse_native_make_box", fuse_native_make_box as *const u8);
        builder.symbol(
            "fuse_native_write_through",
            fuse_native_write_through as *const u8,
        );
        builder.symbol(
            "fuse_native_interp_string",
            fuse_native_interp_string as *const u8,
        );
        builder.symbol("fuse_native_bang", fuse_native_bang as *const u8);
        builder.symbol("fuse_native_tx_active", fuse_native_tx_active as *const u8);
        builder.symbol(
            "fuse_native_gc_safepoint",
            fuse_native_gc_safepoint as *const u8,
        );
        builder.symbol(
            "fuse_native_wrap_result",
            fuse_native_wrap_result as *const u8,
        );
        builder.symbol("fuse_native_iter_init", fuse_native_iter_init as *const u8);
        builder.symbol("fuse_native_iter_next", fuse_native_iter_next as *const u8);
        builder.symbol(
            "fuse_native_task_await",
            fuse_native_task_await as *const u8,
        );
        builder.symbol(
            "fuse_native_spawn_async",
            fuse_native_spawn_async as *const u8,
        );
        for (_, symbol, hostcall) in TOOLING_HOSTCALLS {
            builder.symbol(symbol, hostcall as *const u8);
        }
        builder.symbol(
            "fuse_native_dynamic_op",
            fuse_native_dynamic_op as *const u8,
        );
        builder.symbol("fuse_native_add", fuse_native_add as *const u8);
        builder.symbol("fuse_native_eq", fuse_native_eq as *const u8);
        builder.symbol("fuse_native_not_eq", fuse_native_not_eq as *const u8);
        builder.symbol("fuse_native_range", fuse_native_range as *const u8);
        builder.symbol(
            "fuse_native_builtin_log",
            fuse_native_builtin_log as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_print",
            fuse_native_builtin_print as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_input",
            fuse_native_builtin_input as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_env",
            fuse_native_builtin_env as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_env_int",
            fuse_native_builtin_env_int as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_env_float",
            fuse_native_builtin_env_float as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_env_bool",
            fuse_native_builtin_env_bool as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_serve",
            fuse_native_builtin_serve as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_assert",
            fuse_native_builtin_assert as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_asset",
            fuse_native_builtin_asset as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_http_request",
            fuse_native_builtin_http_request as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_http_get",
            fuse_native_builtin_http_get as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_http_post",
            fuse_native_builtin_http_post as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_request_header",
            fuse_native_builtin_request_header as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_request_cookie",
            fuse_native_builtin_request_cookie as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_response_header",
            fuse_native_builtin_response_header as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_response_cookie",
            fuse_native_builtin_response_cookie as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_response_delete_cookie",
            fuse_native_builtin_response_delete_cookie as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_time_now",
            fuse_native_builtin_time_now as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_time_sleep",
            fuse_native_builtin_time_sleep as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_time_format",
            fuse_native_builtin_time_format as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_time_parse",
            fuse_native_builtin_time_parse as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_crypto_hash",
            fuse_native_builtin_crypto_hash as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_crypto_hmac",
            fuse_native_builtin_crypto_hmac as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_crypto_random_bytes",
            fuse_native_builtin_crypto_random_bytes as *const u8,
        );
        builder.symbol(
            "fuse_native_builtin_crypto_constant_time_eq",
            fuse_native_builtin_crypto_constant_time_eq as *const u8,
        );
        builder.symbol(
            "fuse_native_config_get",
            fuse_native_config_get as *const u8,
        );
        builder.symbol(
            "fuse_native_json_encode",
            fuse_native_json_encode as *const u8,
        );
        builder.symbol(
            "fuse_native_json_decode",
            fuse_native_json_decode as *const u8,
        );
        builder.symbol(
            "fuse_native_json_is_valid",
            fuse_native_json_is_valid as *const u8,
        );
        builder.symbol("fuse_native_html_text", fuse_native_html_text as *const u8);
        builder.symbol("fuse_native_html_raw", fuse_native_html_raw as *const u8);
        builder.symbol("fuse_native_html_node", fuse_native_html_node as *const u8);
        builder.symbol(
            "fuse_native_html_render",
            fuse_native_html_render as *const u8,
        );
        builder.symbol(
            "fuse_native_svg_inline",
            fuse_native_svg_inline as *const u8,
        );
        builder.symbol(
            "fuse_native_validate_struct",
            fuse_native_validate_struct as *const u8,
        );
        builder.symbol("fuse_native_db_exec", fuse_native_db_exec as *const u8);
        builder.symbol("fuse_native_db_query", fuse_native_db_query as *const u8);
        builder.symbol("fuse_native_db_one", fuse_native_db_one as *const u8);
        builder.symbol("fuse_native_db_from", fuse_native_db_from as *const u8);
        builder.symbol(
            "fuse_native_db_tx_begin",
            fuse_native_db_tx_begin as *const u8,
        );
        builder.symbol(
            "fuse_native_db_tx_commit",
            fuse_native_db_tx_commit as *const u8,
        );
        builder.symbol(
            "fuse_native_db_tx_rollback",
            fuse_native_db_tx_rollback as *const u8,
        );
        builder.symbol(
            "fuse_native_query_select",
            fuse_native_query_select as *const u8,
        );
        builder.symbol(
            "fuse_native_query_where",
            fuse_native_query_where as *const u8,
        );
        builder.symbol(
            "fuse_native_query_order_by",
            fuse_native_query_order_by as *const u8,
        );
        builder.symbol(
            "fuse_native_query_limit",
            fuse_native_query_limit as *const u8,
        );
        builder.symbol(
            "fuse_native_query_insert",
            fuse_native_query_insert as *const u8,
        );
        builder.symbol(
            "fuse_native_query_upsert",
            fuse_native_query_upsert as *const u8,
        );
        builder.symbol(
            "fuse_native_query_update",
            fuse_native_query_update as *const u8,
        );
        builder.symbol(
            "fuse_native_query_delete",
            fuse_native_query_delete as *const u8,
        );
        builder.symbol(
            "fuse_native_query_count",
            fuse_native_query_count as *const u8,
        );
        builder.symbol("fuse_native_query_one", fuse_native_query_one as *const u8);
        builder.symbol(
            "fuse_native_query_one_typed",
            fuse_native_query_one_typed as *const u8,
        );
        builder.symbol("fuse_native_query_all", fuse_native_query_all as *const u8);
        builder.symbol(
            "fuse_native_query_all_typed",
            fuse_native_query_all_typed as *const u8,
        );
        builder.symbol(
            "fuse_native_query_exec",
            fuse_native_query_exec as *const u8,
        );
        builder.symbol("fuse_native_query_sql", fuse_native_query_sql as *const u8);
        builder.symbol(
            "fuse_native_query_params",
            fuse_native_query_params as *const u8,
        );
        let mut module = JITModule::new(builder);
        let hostcalls = HostCalls::declare(&mut module);
        Self {
            _module: module,
            functions: HashMap::new(),
            hostcalls,
        }
    }

    pub(crate) fn try_call(
        &mut self,
        program: &IrProgram,
        name: &str,
        args: &[Value],
        heap: &mut NativeHeap,
    ) -> Option<Result<Value, JitCallError>> {
        match self.try_call_raw(program, name, args, heap)? {
            Err(err) => Some(Err(err)),
            Ok((status, out)) => match status {
                0 => out.to_value(heap).map(Ok),
                1 => out
                    .to_value(heap)
                    .map(|value| Err(JitCallError::Error(value))),
                2 => {
                    let value = out.to_value(heap)?;
                    let message = value.to_string_value();
                    Some(Err(JitCallError::Runtime(message)))
                }
                _ => Some(Err(JitCallError::Runtime(format!(
                    "native hostcall returned invalid status {status}"
                )))),
            },
        }
    }

    /// Compiles (once) and runs `name`, returning the status and the result as the function left
    /// them, still on the heap: 0 is a value, 1 an error value, 2 a runtime message.
    pub(crate) fn try_call_raw(
        &mut self,
        program: &IrProgram,
        name: &str,
        args: &[Value],
        heap: &mut NativeHeap,
    ) -> Option<Result<(u8, NativeValue), JitCallError>> {
        clear_last_jit_compile_error();
        let mut param_types = Vec::with_capacity(args.len());
        for arg in args {
            param_types.push(canonical_param_kind(value_kind(arg)?));
        }
        let key = (name.to_string(), param_types.clone());
        if !self.functions.contains_key(&key) {
            let func = program
                .functions
                .get(name)
                .or_else(|| program.apps.get(name))
                .or_else(|| program.apps.values().find(|func| func.name == name))?;
            let mut state = CompileState::from_compiled(&self.functions);
            let mut pending = Vec::new();
            if compile_function(
                &mut self._module,
                &self.hostcalls,
                program,
                name,
                func,
                &param_types,
                Linkage::Local,
                heap,
                &mut state,
                &mut pending,
            )
            .is_some()
            {
                if !pending.is_empty() {
                    if self._module.finalize_definitions().is_err() {
                        let message = format!(
                            "native backend could not compile function {name} (jit finalize failed)"
                        );
                        return Some(Err(JitCallError::Compile(message)));
                    }
                    for compiled in pending {
                        if self.functions.contains_key(&compiled.key) {
                            continue;
                        }
                        let raw = self._module.get_finalized_function(compiled.id);
                        // SAFETY: The JIT function is declared with matching signature.
                        let entry = unsafe { std::mem::transmute::<*const u8, EntryFn>(raw) };
                        self.functions.insert(
                            compiled.key,
                            CompiledEntry {
                                id: compiled.id,
                                entry,
                                arity: compiled.arity,
                            },
                        );
                    }
                }
            } else {
                let message = take_last_jit_compile_error()
                    .unwrap_or_else(|| format!("native backend could not compile function {name}"));
                return Some(Err(JitCallError::Compile(message)));
            }
        }
        let compiled = match self.functions.get(&key) {
            Some(compiled) => compiled,
            None => {
                let message = format!("native backend could not compile function {name}");
                return Some(Err(JitCallError::Compile(message)));
            }
        };
        if args.len() != compiled.arity {
            return None;
        }
        let mut native_args = Vec::with_capacity(args.len());
        for arg in args {
            native_args.push(NativeValue::from_value(arg, heap)?);
        }
        let mut out = NativeValue::null();
        // SAFETY: Function pointer is JIT-compiled with matching signature and argument layout.
        heap.begin_scanned_call(&out as *const NativeValue as usize, &native_args);
        let status = unsafe { (compiled.entry)(native_args.as_ptr(), &mut out, heap) };
        heap.end_scanned_call();
        Some(Ok((status, out)))
    }

    pub(crate) fn has_function(&self, name: &str) -> bool {
        self.functions
            .keys()
            .any(|(func_name, _)| func_name == name)
    }
}

pub(crate) fn emit_object_for_function(
    program: &IrProgram,
    func: &Function,
) -> Result<ObjectArtifact, String> {
    if !func.params.is_empty() {
        return Err("object emission requires zero-arg functions".to_string());
    }
    let mut flag_builder = settings::builder();
    flag_builder
        .set("is_pic", "true")
        .map_err(|err| format!("cranelift settings error: {err}"))?;
    let isa_builder = native_builder().map_err(|err| format!("native isa error: {err}"))?;
    let isa = isa_builder
        .finish(settings::Flags::new(flag_builder))
        .map_err(|err| format!("native isa error: {err}"))?;
    let builder = ObjectBuilder::new(isa, "fuse_native", default_libcall_names())
        .map_err(|err| format!("object builder error: {err}"))?;
    let mut module = ObjectModule::new(builder);
    let hostcalls = HostCalls::declare(&mut module);
    let mut heap = NativeHeap::new();
    let param_types: Vec<JitType> = Vec::new();
    let mut state = CompileState::new();
    let mut pending = Vec::new();
    compile_function(
        &mut module,
        &hostcalls,
        program,
        &func.name,
        func,
        &param_types,
        Linkage::Export,
        &mut heap,
        &mut state,
        &mut pending,
    )
    .ok_or_else(|| "native backend could not compile function".to_string())?;
    let product = module.finish();
    let object = product
        .emit()
        .map_err(|err| format!("object emit error: {err}"))?;
    let interned_strings = heap.interned_strings_in_order();
    Ok(ObjectArtifact {
        object,
        interned_strings,
        entry_symbol: jit_symbol(&func.name),
    })
}

pub(crate) fn emit_object_for_functions(
    program: &IrProgram,
    funcs: &[&Function],
) -> Result<ObjectArtifactSet, String> {
    if funcs.is_empty() {
        return Err("object emission requires at least one function".to_string());
    }
    for func in funcs {
        if !func.params.is_empty() {
            return Err("object emission requires zero-arg functions".to_string());
        }
    }
    let mut flag_builder = settings::builder();
    flag_builder
        .set("is_pic", "true")
        .map_err(|err| format!("cranelift settings error: {err}"))?;
    let isa_builder = native_builder().map_err(|err| format!("native isa error: {err}"))?;
    let isa = isa_builder
        .finish(settings::Flags::new(flag_builder))
        .map_err(|err| format!("native isa error: {err}"))?;
    let builder = ObjectBuilder::new(isa, "fuse_native", default_libcall_names())
        .map_err(|err| format!("object builder error: {err}"))?;
    let mut module = ObjectModule::new(builder);
    let hostcalls = HostCalls::declare(&mut module);
    let mut heap = NativeHeap::new();
    let param_types: Vec<JitType> = Vec::new();
    let mut state = CompileState::new();
    let mut pending = Vec::new();
    // Declare every root as exported first: a root that another root calls would otherwise be
    // declared `Local` by the caller, and the runner could not link it.
    for func in funcs {
        if state
            .ensure_declared(&mut module, &func.name, &param_types, Linkage::Export)
            .is_err()
        {
            return Err(format!(
                "native backend could not declare function {}",
                func.name
            ));
        }
    }
    let mut seen = HashSet::new();
    for func in funcs {
        if !seen.insert(func.name.clone()) {
            continue;
        }
        let compiled = compile_function(
            &mut module,
            &hostcalls,
            program,
            &func.name,
            func,
            &param_types,
            Linkage::Export,
            &mut heap,
            &mut state,
            &mut pending,
        );
        if compiled.is_none() {
            return Err(format!(
                "native backend could not compile function {}",
                func.name
            ));
        }
    }
    let product = module.finish();
    let object = product
        .emit()
        .map_err(|err| format!("object emit error: {err}"))?;
    let interned_strings = heap.interned_strings_in_order();
    Ok(ObjectArtifactSet {
        object,
        interned_strings,
    })
}

impl HostCalls {
    fn declare<M: Module>(module: &mut M) -> Self {
        let pointer_ty = module.target_config().pointer_type();
        let mut list_sig = module.make_signature();
        list_sig.params.push(AbiParam::new(pointer_ty));
        list_sig.params.push(AbiParam::new(pointer_ty));
        list_sig.params.push(AbiParam::new(types::I64));
        list_sig.returns.push(AbiParam::new(types::I64));
        let make_list = module
            .declare_function("fuse_native_make_list", Linkage::Import, &list_sig)
            .expect("declare make_list hostcall");

        let mut map_sig = module.make_signature();
        map_sig.params.push(AbiParam::new(pointer_ty));
        map_sig.params.push(AbiParam::new(pointer_ty));
        map_sig.params.push(AbiParam::new(types::I64));
        map_sig.returns.push(AbiParam::new(types::I64));
        let make_map = module
            .declare_function("fuse_native_make_map", Linkage::Import, &map_sig)
            .expect("declare make_map hostcall");

        let mut struct_sig = module.make_signature();
        struct_sig.params.push(AbiParam::new(pointer_ty));
        struct_sig.params.push(AbiParam::new(types::I64));
        struct_sig.params.push(AbiParam::new(pointer_ty));
        struct_sig.params.push(AbiParam::new(types::I64));
        struct_sig.returns.push(AbiParam::new(types::I64));
        let make_struct = module
            .declare_function("fuse_native_make_struct", Linkage::Import, &struct_sig)
            .expect("declare make_struct hostcall");

        let mut get_field_sig = module.make_signature();
        get_field_sig.params.push(AbiParam::new(pointer_ty));
        get_field_sig.params.push(AbiParam::new(types::I64));
        get_field_sig.params.push(AbiParam::new(types::I64));
        get_field_sig.params.push(AbiParam::new(pointer_ty));
        get_field_sig.returns.push(AbiParam::new(types::I8));
        let get_struct_field = module
            .declare_function(
                "fuse_native_get_struct_field",
                Linkage::Import,
                &get_field_sig,
            )
            .expect("declare get_struct_field hostcall");

        let mut enum_sig = module.make_signature();
        enum_sig.params.push(AbiParam::new(pointer_ty));
        enum_sig.params.push(AbiParam::new(types::I64));
        enum_sig.params.push(AbiParam::new(types::I64));
        enum_sig.params.push(AbiParam::new(pointer_ty));
        enum_sig.params.push(AbiParam::new(types::I64));
        enum_sig.returns.push(AbiParam::new(types::I64));
        let make_enum = module
            .declare_function("fuse_native_make_enum", Linkage::Import, &enum_sig)
            .expect("declare make_enum hostcall");

        let mut match_sig = module.make_signature();
        match_sig.params.push(AbiParam::new(pointer_ty));
        match_sig.params.push(AbiParam::new(types::I64));
        match_sig.params.push(AbiParam::new(types::I64));
        match_sig.params.push(AbiParam::new(pointer_ty));
        match_sig.params.push(AbiParam::new(types::I64));
        match_sig.returns.push(AbiParam::new(types::I64));
        let match_enum = module
            .declare_function("fuse_native_match_enum", Linkage::Import, &match_sig)
            .expect("declare match_enum hostcall");

        let mut optional_sig = module.make_signature();
        optional_sig.params.push(AbiParam::new(pointer_ty));
        optional_sig.params.push(AbiParam::new(pointer_ty));
        optional_sig.params.push(AbiParam::new(types::I64));
        optional_sig.params.push(AbiParam::new(types::I64));
        optional_sig.params.push(AbiParam::new(pointer_ty));
        optional_sig.params.push(AbiParam::new(types::I64));
        optional_sig.returns.push(AbiParam::new(types::I64));
        let match_optional = module
            .declare_function("fuse_native_match_optional", Linkage::Import, &optional_sig)
            .expect("declare match_optional hostcall");

        let mut box_sig = module.make_signature();
        box_sig.params.push(AbiParam::new(pointer_ty));
        box_sig.params.push(AbiParam::new(pointer_ty));
        box_sig.returns.push(AbiParam::new(types::I64));
        let make_box = module
            .declare_function("fuse_native_make_box", Linkage::Import, &box_sig)
            .expect("declare make_box hostcall");

        let mut write_through_sig = module.make_signature();
        for _ in 0..4 {
            write_through_sig.params.push(AbiParam::new(pointer_ty));
        }
        let write_through = module
            .declare_function(
                "fuse_native_write_through",
                Linkage::Import,
                &write_through_sig,
            )
            .expect("declare write_through hostcall");

        let mut interp_sig = module.make_signature();
        interp_sig.params.push(AbiParam::new(pointer_ty));
        interp_sig.params.push(AbiParam::new(pointer_ty));
        interp_sig.params.push(AbiParam::new(types::I64));
        interp_sig.returns.push(AbiParam::new(types::I64));
        let interp_string = module
            .declare_function("fuse_native_interp_string", Linkage::Import, &interp_sig)
            .expect("declare interp_string hostcall");

        let mut bang_sig = module.make_signature();
        bang_sig.params.push(AbiParam::new(pointer_ty));
        bang_sig.params.push(AbiParam::new(pointer_ty));
        bang_sig.params.push(AbiParam::new(pointer_ty));
        bang_sig.params.push(AbiParam::new(types::I64));
        bang_sig.params.push(AbiParam::new(pointer_ty));
        bang_sig.returns.push(AbiParam::new(types::I8));
        let bang = module
            .declare_function("fuse_native_bang", Linkage::Import, &bang_sig)
            .expect("declare bang hostcall");

        let mut tx_active_sig = module.make_signature();
        tx_active_sig.params.push(AbiParam::new(pointer_ty));
        tx_active_sig.returns.push(AbiParam::new(types::I8));
        let tx_active = module
            .declare_function("fuse_native_tx_active", Linkage::Import, &tx_active_sig)
            .expect("declare tx active hostcall");

        let mut gc_safepoint_sig = module.make_signature();
        gc_safepoint_sig.params.push(AbiParam::new(pointer_ty));
        let gc_safepoint = module
            .declare_function(
                "fuse_native_gc_safepoint",
                Linkage::Import,
                &gc_safepoint_sig,
            )
            .expect("declare gc safepoint hostcall");

        let mut wrap_result_sig = module.make_signature();
        wrap_result_sig.params.push(AbiParam::new(pointer_ty));
        wrap_result_sig.params.push(AbiParam::new(types::I8));
        wrap_result_sig.params.push(AbiParam::new(types::I8));
        wrap_result_sig.params.push(AbiParam::new(pointer_ty));
        wrap_result_sig.returns.push(AbiParam::new(types::I8));
        let wrap_result = module
            .declare_function("fuse_native_wrap_result", Linkage::Import, &wrap_result_sig)
            .expect("declare wrap result hostcall");

        let mut iter_sig = module.make_signature();
        iter_sig.params.push(AbiParam::new(pointer_ty));
        iter_sig.params.push(AbiParam::new(pointer_ty));
        iter_sig.params.push(AbiParam::new(pointer_ty));
        iter_sig.returns.push(AbiParam::new(types::I8));
        let iter_init = module
            .declare_function("fuse_native_iter_init", Linkage::Import, &iter_sig)
            .expect("declare iter init hostcall");
        let iter_next = module
            .declare_function("fuse_native_iter_next", Linkage::Import, &iter_sig)
            .expect("declare iter next hostcall");
        let task_await = module
            .declare_function("fuse_native_task_await", Linkage::Import, &iter_sig)
            .expect("declare task await hostcall");
        // fuse_native_spawn_async(heap: ptr, name_handle: i64, argc: i32, args: ptr) -> i64
        let mut spawn_async_sig = module.make_signature();
        spawn_async_sig.params.push(AbiParam::new(pointer_ty));
        spawn_async_sig.params.push(AbiParam::new(types::I64));
        spawn_async_sig.params.push(AbiParam::new(types::I32));
        spawn_async_sig.params.push(AbiParam::new(pointer_ty));
        spawn_async_sig.returns.push(AbiParam::new(types::I64));
        let spawn_async = module
            .declare_function("fuse_native_spawn_async", Linkage::Import, &spawn_async_sig)
            .expect("declare spawn_async hostcall");

        let mut builtin_sig = module.make_signature();
        builtin_sig.params.push(AbiParam::new(pointer_ty));
        builtin_sig.params.push(AbiParam::new(pointer_ty));
        builtin_sig.params.push(AbiParam::new(types::I64));
        builtin_sig.params.push(AbiParam::new(pointer_ty));
        builtin_sig.returns.push(AbiParam::new(types::I8));
        let tooling = TOOLING_HOSTCALLS
            .iter()
            .map(|(name, symbol, _)| {
                let id = module
                    .declare_function(symbol, Linkage::Import, &builtin_sig)
                    .expect("declare tooling builtin hostcall");
                (*name, id)
            })
            .collect();
        let dynamic_op = module
            .declare_function("fuse_native_dynamic_op", Linkage::Import, &builtin_sig)
            .expect("declare dynamic op hostcall");
        let add = module
            .declare_function("fuse_native_add", Linkage::Import, &builtin_sig)
            .expect("declare add hostcall");
        let eq = module
            .declare_function("fuse_native_eq", Linkage::Import, &builtin_sig)
            .expect("declare eq hostcall");
        let not_eq = module
            .declare_function("fuse_native_not_eq", Linkage::Import, &builtin_sig)
            .expect("declare not_eq hostcall");
        let get_index = module
            .declare_function("fuse_native_get_index", Linkage::Import, &builtin_sig)
            .expect("declare get_index hostcall");
        let set_index = module
            .declare_function("fuse_native_set_index", Linkage::Import, &builtin_sig)
            .expect("declare set_index hostcall");
        let set_field = module
            .declare_function("fuse_native_set_field", Linkage::Import, &builtin_sig)
            .expect("declare set_field hostcall");
        let range = module
            .declare_function("fuse_native_range", Linkage::Import, &builtin_sig)
            .expect("declare range hostcall");
        let builtin_log = module
            .declare_function("fuse_native_builtin_log", Linkage::Import, &builtin_sig)
            .expect("declare builtin log hostcall");
        let builtin_print = module
            .declare_function("fuse_native_builtin_print", Linkage::Import, &builtin_sig)
            .expect("declare builtin print hostcall");
        let builtin_input = module
            .declare_function("fuse_native_builtin_input", Linkage::Import, &builtin_sig)
            .expect("declare builtin input hostcall");
        let builtin_env = module
            .declare_function("fuse_native_builtin_env", Linkage::Import, &builtin_sig)
            .expect("declare builtin env hostcall");
        let builtin_env_int = module
            .declare_function("fuse_native_builtin_env_int", Linkage::Import, &builtin_sig)
            .expect("declare builtin env_int hostcall");
        let builtin_env_float = module
            .declare_function(
                "fuse_native_builtin_env_float",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin env_float hostcall");
        let builtin_env_bool = module
            .declare_function(
                "fuse_native_builtin_env_bool",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin env_bool hostcall");
        let builtin_serve = module
            .declare_function("fuse_native_builtin_serve", Linkage::Import, &builtin_sig)
            .expect("declare builtin serve hostcall");
        let builtin_assert = module
            .declare_function("fuse_native_builtin_assert", Linkage::Import, &builtin_sig)
            .expect("declare builtin assert hostcall");
        let builtin_asset = module
            .declare_function("fuse_native_builtin_asset", Linkage::Import, &builtin_sig)
            .expect("declare builtin asset hostcall");
        let builtin_http_request = module
            .declare_function(
                "fuse_native_builtin_http_request",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin http.request hostcall");
        let builtin_http_get = module
            .declare_function(
                "fuse_native_builtin_http_get",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin http.get hostcall");
        let builtin_http_post = module
            .declare_function(
                "fuse_native_builtin_http_post",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin http.post hostcall");
        let builtin_request_header = module
            .declare_function(
                "fuse_native_builtin_request_header",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin request.header hostcall");
        let builtin_request_cookie = module
            .declare_function(
                "fuse_native_builtin_request_cookie",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin request.cookie hostcall");
        let builtin_response_header = module
            .declare_function(
                "fuse_native_builtin_response_header",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin response.header hostcall");
        let builtin_response_cookie = module
            .declare_function(
                "fuse_native_builtin_response_cookie",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin response.cookie hostcall");
        let builtin_response_delete_cookie = module
            .declare_function(
                "fuse_native_builtin_response_delete_cookie",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin response.delete_cookie hostcall");
        let builtin_time_now = module
            .declare_function(
                "fuse_native_builtin_time_now",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin time.now hostcall");
        let builtin_time_sleep = module
            .declare_function(
                "fuse_native_builtin_time_sleep",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin time.sleep hostcall");
        let builtin_time_format = module
            .declare_function(
                "fuse_native_builtin_time_format",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin time.format hostcall");
        let builtin_time_parse = module
            .declare_function(
                "fuse_native_builtin_time_parse",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin time.parse hostcall");
        let builtin_crypto_hash = module
            .declare_function(
                "fuse_native_builtin_crypto_hash",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin crypto.hash hostcall");
        let builtin_crypto_hmac = module
            .declare_function(
                "fuse_native_builtin_crypto_hmac",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin crypto.hmac hostcall");
        let builtin_crypto_random_bytes = module
            .declare_function(
                "fuse_native_builtin_crypto_random_bytes",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin crypto.random_bytes hostcall");
        let builtin_crypto_constant_time_eq = module
            .declare_function(
                "fuse_native_builtin_crypto_constant_time_eq",
                Linkage::Import,
                &builtin_sig,
            )
            .expect("declare builtin crypto.constant_time_eq hostcall");
        let config_get = module
            .declare_function("fuse_native_config_get", Linkage::Import, &builtin_sig)
            .expect("declare config get hostcall");
        let db_exec = module
            .declare_function("fuse_native_db_exec", Linkage::Import, &builtin_sig)
            .expect("declare db exec hostcall");
        let db_query = module
            .declare_function("fuse_native_db_query", Linkage::Import, &builtin_sig)
            .expect("declare db query hostcall");
        let db_one = module
            .declare_function("fuse_native_db_one", Linkage::Import, &builtin_sig)
            .expect("declare db one hostcall");
        let db_from = module
            .declare_function("fuse_native_db_from", Linkage::Import, &builtin_sig)
            .expect("declare db from hostcall");
        let db_tx_begin = module
            .declare_function("fuse_native_db_tx_begin", Linkage::Import, &builtin_sig)
            .expect("declare db tx begin hostcall");
        let db_tx_commit = module
            .declare_function("fuse_native_db_tx_commit", Linkage::Import, &builtin_sig)
            .expect("declare db tx commit hostcall");
        let db_tx_rollback = module
            .declare_function("fuse_native_db_tx_rollback", Linkage::Import, &builtin_sig)
            .expect("declare db tx rollback hostcall");
        let query_select = module
            .declare_function("fuse_native_query_select", Linkage::Import, &builtin_sig)
            .expect("declare query select hostcall");
        let query_where = module
            .declare_function("fuse_native_query_where", Linkage::Import, &builtin_sig)
            .expect("declare query where hostcall");
        let query_order_by = module
            .declare_function("fuse_native_query_order_by", Linkage::Import, &builtin_sig)
            .expect("declare query order_by hostcall");
        let query_limit = module
            .declare_function("fuse_native_query_limit", Linkage::Import, &builtin_sig)
            .expect("declare query limit hostcall");
        let query_insert = module
            .declare_function("fuse_native_query_insert", Linkage::Import, &builtin_sig)
            .expect("declare query insert hostcall");
        let query_upsert = module
            .declare_function("fuse_native_query_upsert", Linkage::Import, &builtin_sig)
            .expect("declare query upsert hostcall");
        let query_update = module
            .declare_function("fuse_native_query_update", Linkage::Import, &builtin_sig)
            .expect("declare query update hostcall");
        let query_delete = module
            .declare_function("fuse_native_query_delete", Linkage::Import, &builtin_sig)
            .expect("declare query delete hostcall");
        let query_count = module
            .declare_function("fuse_native_query_count", Linkage::Import, &builtin_sig)
            .expect("declare query count hostcall");
        let query_one = module
            .declare_function("fuse_native_query_one", Linkage::Import, &builtin_sig)
            .expect("declare query one hostcall");
        let query_one_typed = module
            .declare_function("fuse_native_query_one_typed", Linkage::Import, &builtin_sig)
            .expect("declare query one_typed hostcall");
        let query_all = module
            .declare_function("fuse_native_query_all", Linkage::Import, &builtin_sig)
            .expect("declare query all hostcall");
        let query_all_typed = module
            .declare_function("fuse_native_query_all_typed", Linkage::Import, &builtin_sig)
            .expect("declare query all_typed hostcall");
        let query_exec = module
            .declare_function("fuse_native_query_exec", Linkage::Import, &builtin_sig)
            .expect("declare query exec hostcall");
        let query_sql = module
            .declare_function("fuse_native_query_sql", Linkage::Import, &builtin_sig)
            .expect("declare query sql hostcall");
        let query_params = module
            .declare_function("fuse_native_query_params", Linkage::Import, &builtin_sig)
            .expect("declare query params hostcall");
        let json_encode = module
            .declare_function("fuse_native_json_encode", Linkage::Import, &builtin_sig)
            .expect("declare json encode hostcall");
        let json_decode = module
            .declare_function("fuse_native_json_decode", Linkage::Import, &builtin_sig)
            .expect("declare json decode hostcall");
        let json_is_valid = module
            .declare_function("fuse_native_json_is_valid", Linkage::Import, &builtin_sig)
            .expect("declare json is_valid hostcall");
        let html_text = module
            .declare_function("fuse_native_html_text", Linkage::Import, &builtin_sig)
            .expect("declare html text hostcall");
        let html_raw = module
            .declare_function("fuse_native_html_raw", Linkage::Import, &builtin_sig)
            .expect("declare html raw hostcall");
        let html_node = module
            .declare_function("fuse_native_html_node", Linkage::Import, &builtin_sig)
            .expect("declare html node hostcall");
        let html_render = module
            .declare_function("fuse_native_html_render", Linkage::Import, &builtin_sig)
            .expect("declare html render hostcall");
        let svg_inline = module
            .declare_function("fuse_native_svg_inline", Linkage::Import, &builtin_sig)
            .expect("declare svg inline hostcall");
        let mut validate_sig = module.make_signature();
        validate_sig.params.push(AbiParam::new(pointer_ty));
        validate_sig.params.push(AbiParam::new(types::I64));
        validate_sig.params.push(AbiParam::new(pointer_ty));
        validate_sig.params.push(AbiParam::new(types::I64));
        validate_sig.params.push(AbiParam::new(pointer_ty));
        validate_sig.returns.push(AbiParam::new(types::I8));
        let validate_struct = module
            .declare_function(
                "fuse_native_validate_struct",
                Linkage::Import,
                &validate_sig,
            )
            .expect("declare validate struct hostcall");

        Self {
            make_list,
            make_map,
            make_struct,
            get_struct_field,
            get_index,
            set_index,
            set_field,
            make_enum,
            match_enum,
            match_optional,
            make_box,
            write_through,
            interp_string,
            bang,
            tx_active,
            gc_safepoint,
            dynamic_op,
            tooling,
            wrap_result,
            iter_init,
            iter_next,
            task_await,
            spawn_async,
            add,
            eq,
            not_eq,
            range,
            builtin_log,
            builtin_print,
            builtin_input,
            builtin_env,
            builtin_env_int,
            builtin_env_float,
            builtin_env_bool,
            builtin_serve,
            builtin_assert,
            builtin_asset,
            builtin_http_request,
            builtin_http_get,
            builtin_http_post,
            builtin_request_header,
            builtin_request_cookie,
            builtin_response_header,
            builtin_response_cookie,
            builtin_response_delete_cookie,
            builtin_time_now,
            builtin_time_sleep,
            builtin_time_format,
            builtin_time_parse,
            builtin_crypto_hash,
            builtin_crypto_hmac,
            builtin_crypto_random_bytes,
            builtin_crypto_constant_time_eq,
            config_get,
            db_exec,
            db_query,
            db_one,
            db_from,
            db_tx_begin,
            db_tx_commit,
            db_tx_rollback,
            query_select,
            query_where,
            query_order_by,
            query_limit,
            query_insert,
            query_upsert,
            query_update,
            query_delete,
            query_count,
            query_one,
            query_one_typed,
            query_all,
            query_all_typed,
            query_exec,
            query_sql,
            query_params,
            json_encode,
            json_decode,
            json_is_valid,
            html_text,
            html_raw,
            html_node,
            html_render,
            svg_inline,
            validate_struct,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    fn label(self) -> &'static str {
        match self {
            LogLevel::Trace => "TRACE",
            LogLevel::Debug => "DEBUG",
            LogLevel::Info => "INFO",
            LogLevel::Warn => "WARN",
            LogLevel::Error => "ERROR",
        }
    }

    fn json_label(self) -> &'static str {
        match self {
            LogLevel::Trace => "trace",
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }
}

fn parse_log_level(raw: &str) -> Option<LogLevel> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "trace" => Some(LogLevel::Trace),
        "debug" => Some(LogLevel::Debug),
        "info" => Some(LogLevel::Info),
        "warn" | "warning" => Some(LogLevel::Warn),
        "error" => Some(LogLevel::Error),
        _ => None,
    }
}

fn min_log_level() -> LogLevel {
    std::env::var("FUSE_LOG")
        .ok()
        .and_then(|raw| parse_log_level(&raw))
        .unwrap_or(LogLevel::Info)
}

fn value_to_json(value: &Value) -> rt_json::JsonValue {
    crate::runtime_types::value_to_json(value)
}

fn json_to_value(json: &rt_json::JsonValue) -> Value {
    crate::runtime_types::json_to_value(json)
}

fn value_type_name(value: &Value) -> String {
    crate::runtime_types::value_type_name(value)
}

fn validation_error_value(path: &str, code: &str, message: impl Into<String>) -> Value {
    crate::runtime_types::validation_error_value(path, code, message)
}

enum ValidateResult {
    Ok,
    Error(Value),
    Runtime(String),
}

struct JitValidateHost;

impl crate::runtime_types::RuntimeTypeHost for JitValidateHost {
    type Error = ValidateResult;

    fn runtime_error(&self, message: String) -> Self::Error {
        ValidateResult::Runtime(message)
    }

    fn validation_error(&self, path: &str, code: &str, message: String) -> Self::Error {
        ValidateResult::Error(validation_error_value(path, code, message))
    }

    fn has_struct_type(&self, _name: &str) -> bool {
        false
    }

    fn has_enum_type(&self, _name: &str) -> bool {
        false
    }

    fn decode_struct_type_json(
        &mut self,
        _json: &rt_json::JsonValue,
        _name: &str,
        path: &str,
    ) -> Result<Value, Self::Error> {
        Err(self.validation_error(
            path,
            "invalid_value",
            "JIT JSON struct decode is not supported in this context".to_string(),
        ))
    }

    fn decode_enum_type_json(
        &mut self,
        _json: &rt_json::JsonValue,
        _name: &str,
        path: &str,
    ) -> Result<Value, Self::Error> {
        Err(self.validation_error(
            path,
            "invalid_value",
            "JIT JSON enum decode is not supported in this context".to_string(),
        ))
    }

    fn check_refined_value(
        &mut self,
        value: &Value,
        base: &str,
        args: &[Expr],
        path: &str,
    ) -> Result<(), Self::Error> {
        match check_refined(value, base, args, path) {
            ValidateResult::Ok => Ok(()),
            other => Err(other),
        }
    }
}

/// `true` only when `value` certainly satisfies `ty`, decided on the native value itself.
/// Converting a field to a `Value` just to validate it copies everything it contains: building a
/// record that holds a 12,000-element list cost 127 ms. `false` means "not sure" (refinements,
/// `Id`, `Email`, `Bytes`, `Html`, `Result`, anything unusual), and the caller then runs the full
/// validation, so this never changes what is accepted or the error reported.
fn native_value_matches(heap: &NativeHeap, value: NativeValue, ty: &TypeRef) -> bool {
    let mut value = value;
    while value.tag == NativeTag::Heap {
        match heap.get(value.payload) {
            Some(HeapValue::Boxed(inner)) => value = *inner,
            _ => break,
        }
    }
    let heap_value = if value.tag == NativeTag::Heap {
        heap.get(value.payload)
    } else {
        None
    };
    match &ty.kind {
        TypeRefKind::Optional(inner) => {
            value.tag == NativeTag::Null || native_value_matches(heap, value, inner)
        }
        TypeRefKind::Refined { base, args } => {
            native_refined_matches(value, heap_value, &base.name, args)
        }
        TypeRefKind::Simple(ident) => {
            let (module, simple_name) = crate::runtime_types::split_type_name(&ident.name);
            if module.is_none() {
                match simple_name {
                    "Int" => return value.tag == NativeTag::Int,
                    "Float" => return value.tag == NativeTag::Float,
                    "Bool" => return value.tag == NativeTag::Bool,
                    "String" => return matches!(heap_value, Some(HeapValue::String(_))),
                    "Id" | "Email" => {
                        return matches!(heap_value, Some(HeapValue::String(s)) if string_base_ok(simple_name, s));
                    }
                    "Bytes" | "Html" => return false,
                    _ => {}
                }
            }
            match heap_value {
                Some(HeapValue::Struct { name, .. }) => &**name == simple_name,
                Some(HeapValue::Enum { name, .. }) => name == simple_name,
                _ => false,
            }
        }
        TypeRefKind::Generic { base, args } => match (base.name.as_str(), args.as_slice()) {
            ("Option", [inner]) => {
                value.tag == NativeTag::Null || native_value_matches(heap, value, inner)
            }
            ("List", [item_ty]) => match heap_value {
                Some(HeapValue::List(list)) => {
                    // Skip the prefix already validated against this type (a list built by
                    // appends is checked again by every struct literal that holds it).
                    let memo_key = (list.len() > 32).then(|| format!("{item_ty:?}"));
                    let start = memo_key.as_deref().map_or(0, |key| list.validated_len(key));
                    let ok = (start..list.len()).all(|idx| {
                        list.get(idx)
                            .is_some_and(|item| native_value_matches(heap, item, item_ty))
                    });
                    if ok {
                        if let Some(key) = memo_key.as_deref() {
                            list.mark_validated(key, list.len());
                        }
                    }
                    ok
                }
                _ => false,
            },
            ("Map", [key_ty, value_ty]) if matches!(&key_ty.kind, TypeRefKind::Simple(key) if key.name == "String") => {
                match heap_value {
                    Some(HeapValue::Map(items)) => items
                        .values()
                        .iter()
                        .all(|item| native_value_matches(heap, *item, value_ty)),
                    _ => false,
                }
            }
            _ => false,
        },
        _ => false,
    }
}

/// The base-type check of `validate_simple_value` for the string-like types.
fn string_base_ok(base: &str, text: &str) -> bool {
    match base {
        "Id" => !text.is_empty(),
        "Email" => rt_validate::is_email(text),
        _ => true,
    }
}

/// Fast path for refined types whose constraints are all ranges or regexes (pure checks on the
/// native value). Predicates run FUSE code, so they, unsupported bases and anything malformed
/// answer `false` and the caller runs the full validation, which also builds the error.
fn native_refined_matches(
    value: NativeValue,
    heap_value: Option<&HeapValue>,
    base: &str,
    args: &[Expr],
) -> bool {
    use crate::refinement::{RefinementConstraint, parse_constraints};
    let Ok(constraints) = parse_constraints(args) else {
        return false;
    };
    let text = match (base, heap_value) {
        ("String" | "Id" | "Email", Some(HeapValue::String(s))) if string_base_ok(base, s) => {
            Some(s.as_str())
        }
        ("Int", _) if value.tag == NativeTag::Int => None,
        ("Float", _) if value.tag == NativeTag::Float => None,
        _ => return false,
    };
    constraints.iter().all(|constraint| match constraint {
        RefinementConstraint::Range { min, max, .. } => match (base, text) {
            ("Int", _) => match (min.as_i64(), max.as_i64()) {
                (Some(min), Some(max)) => {
                    rt_validate::check_int_range(value.payload as i64, min, max)
                }
                _ => false,
            },
            ("Float", _) => rt_validate::check_float_range(
                f64::from_bits(value.payload),
                min.as_f64(),
                max.as_f64(),
            ),
            (_, Some(text)) => match (min.as_i64(), max.as_i64()) {
                (Some(min), Some(max)) => {
                    rt_validate::check_len(text.chars().count() as i64, min, max)
                }
                _ => false,
            },
            _ => false,
        },
        RefinementConstraint::Regex { pattern, .. } => {
            text.is_some_and(|text| regex_matches(pattern, text).unwrap_or(false))
        }
        RefinementConstraint::Predicate { .. } => false,
    })
}

/// Full validation of a list field whose elements `native_value_matches` cannot decide
/// (`predicate(...)` refinements, `Bytes`, `Html`, `Result`), converting only the elements not yet
/// validated against this element type. `None` means the field is not a native list, and the
/// caller validates the whole value. The error is the first failing element, as in
/// `runtime_types::validate_value`.
fn validate_list_tail(
    heap: &NativeHeap,
    value: NativeValue,
    ty: &TypeRef,
    path: &str,
) -> Option<ValidateResult> {
    let mut value = value;
    while value.tag == NativeTag::Heap {
        match heap.get(value.payload) {
            Some(HeapValue::Boxed(inner)) => value = *inner,
            _ => break,
        }
    }
    let item_ty = match &ty.kind {
        TypeRefKind::Optional(inner) => return validate_list_tail(heap, value, inner, path),
        TypeRefKind::Generic { base, args } => match (base.name.as_str(), args.as_slice()) {
            ("Option", [inner]) => return validate_list_tail(heap, value, inner, path),
            ("List", [item_ty]) => item_ty,
            _ => return None,
        },
        _ => return None,
    };
    if value.tag != NativeTag::Heap {
        return None;
    }
    // An owned handle: a predicate runs on this same heap and may reallocate its slots, so no
    // reference into the heap may live across `validate_value`.
    let Some(HeapValue::List(list)) = heap.get(value.payload) else {
        return None;
    };
    let list = list.clone();
    let memo_key = (list.len() > 32).then(|| format!("{item_ty:?}"));
    let start = memo_key.as_deref().map_or(0, |key| list.validated_len(key));
    for idx in start..list.len() {
        let Some(item) = list.get(idx) else {
            return None;
        };
        if native_value_matches(heap, item, item_ty) {
            continue;
        }
        let item_value = item.to_value(heap)?;
        match validate_value(&item_value, item_ty, &format!("{path}[{idx}]")) {
            ValidateResult::Ok => {}
            other => return Some(other),
        }
    }
    if let Some(key) = memo_key.as_deref() {
        list.mark_validated(key, list.len());
    }
    Some(ValidateResult::Ok)
}

fn validate_value(value: &Value, ty: &TypeRef, path: &str) -> ValidateResult {
    let mut host = JitValidateHost;
    match crate::runtime_types::validate_value(&mut host, value, ty, path) {
        Ok(()) => ValidateResult::Ok,
        Err(err) => err,
    }
}

fn check_refined(value: &Value, base: &str, args: &[Expr], path: &str) -> ValidateResult {
    let constraints = match parse_constraints(args) {
        Ok(items) => items,
        Err(err) => {
            return ValidateResult::Runtime(format!("invalid refined constraint: {}", err.message));
        }
    };
    for constraint in constraints {
        match constraint {
            RefinementConstraint::Range { min, max, .. } => {
                match check_refined_range(value, base, min, max, path) {
                    ValidateResult::Ok => {}
                    other => return other,
                }
            }
            RefinementConstraint::Regex { pattern, .. } => {
                if !base_is_string_like(base) {
                    return ValidateResult::Runtime(format!(
                        "regex() constraint is not supported for refined {base}"
                    ));
                }
                let Value::String(text) = value.unboxed() else {
                    return ValidateResult::Runtime("refined String expects a String".to_string());
                };
                let matched = match regex_matches(&pattern, &text) {
                    Ok(ok) => ok,
                    Err(msg) => return ValidateResult::Runtime(msg),
                };
                if !matched {
                    return ValidateResult::Error(validation_error_value(
                        path,
                        "invalid_value",
                        crate::runtime_types::regex_mismatch_message(&pattern),
                    ));
                }
            }
            RefinementConstraint::Predicate { name, .. } => {
                let ok = match eval_refinement_predicate(&name, value) {
                    Ok(ok) => ok,
                    Err(msg) => return ValidateResult::Runtime(msg),
                };
                if !ok {
                    return ValidateResult::Error(validation_error_value(
                        path,
                        "invalid_value",
                        format!(
                            "predicate {} rejected value",
                            crate::refinement::predicate_display_name(&name)
                        ),
                    ));
                }
            }
        }
    }
    ValidateResult::Ok
}

fn check_refined_range(
    value: &Value,
    base: &str,
    min: NumberLiteral,
    max: NumberLiteral,
    path: &str,
) -> ValidateResult {
    match base {
        "String" | "Id" | "Email" => {
            let min = match min.as_i64() {
                Some(v) => v,
                None => return ValidateResult::Runtime("invalid refined range".to_string()),
            };
            let max = match max.as_i64() {
                Some(v) => v,
                None => return ValidateResult::Runtime("invalid refined range".to_string()),
            };
            let len = match value.unboxed() {
                Value::String(s) => s.chars().count() as i64,
                _ => return ValidateResult::Runtime("refined String expects a String".to_string()),
            };
            if rt_validate::check_len(len, min, max) {
                ValidateResult::Ok
            } else {
                ValidateResult::Error(validation_error_value(
                    path,
                    "invalid_value",
                    format!("length {len} out of range {min}..{max}"),
                ))
            }
        }
        "Bytes" => {
            let min = match min.as_i64() {
                Some(v) => v,
                None => return ValidateResult::Runtime("invalid refined range".to_string()),
            };
            let max = match max.as_i64() {
                Some(v) => v,
                None => return ValidateResult::Runtime("invalid refined range".to_string()),
            };
            let len = match value.unboxed() {
                Value::Bytes(bytes) => bytes.len() as i64,
                _ => return ValidateResult::Runtime("refined Bytes expects Bytes".to_string()),
            };
            if rt_validate::check_len(len, min, max) {
                ValidateResult::Ok
            } else {
                ValidateResult::Error(validation_error_value(
                    path,
                    "invalid_value",
                    format!("length {len} out of range {min}..{max}"),
                ))
            }
        }
        "Int" => {
            let min = match min.as_i64() {
                Some(v) => v,
                None => return ValidateResult::Runtime("invalid refined range".to_string()),
            };
            let max = match max.as_i64() {
                Some(v) => v,
                None => return ValidateResult::Runtime("invalid refined range".to_string()),
            };
            let val = match value.unboxed() {
                Value::Int(v) => v,
                _ => return ValidateResult::Runtime("refined Int expects an Int".to_string()),
            };
            if rt_validate::check_int_range(val, min, max) {
                ValidateResult::Ok
            } else {
                ValidateResult::Error(validation_error_value(
                    path,
                    "invalid_value",
                    format!("value {val} out of range {min}..{max}"),
                ))
            }
        }
        "Float" => {
            let min = min.as_f64();
            let max = max.as_f64();
            let val = match value.unboxed() {
                Value::Float(v) => v,
                _ => return ValidateResult::Runtime("refined Float expects a Float".to_string()),
            };
            if rt_validate::check_float_range(val, min, max) {
                ValidateResult::Ok
            } else {
                ValidateResult::Error(validation_error_value(
                    path,
                    "invalid_value",
                    format!("value {val} out of range {min}..{max}"),
                ))
            }
        }
        _ => ValidateResult::Runtime(format!(
            "range constraint is not supported for refined {base}"
        )),
    }
}

fn regex_matches(pattern: &str, text: &str) -> Result<bool, String> {
    if let Some(vm) = current_vm() {
        if !vm.regex_cache.contains_key(pattern) {
            let compiled = regex::Regex::new(pattern)
                .map_err(|err| format!("invalid regex pattern {pattern}: {err}"))?;
            vm.regex_cache.insert(pattern.to_string(), compiled);
        }
        let regex = vm
            .regex_cache
            .get(pattern)
            .ok_or_else(|| "regex cache error".to_string())?;
        return Ok(regex.is_match(text));
    }
    let regex = regex::Regex::new(pattern)
        .map_err(|err| format!("invalid regex pattern {pattern}: {err}"))?;
    Ok(regex.is_match(text))
}

fn eval_refinement_predicate(fn_name: &str, value: &Value) -> Result<bool, String> {
    let vm = current_vm()
        .ok_or_else(|| "predicate evaluation requires an active native VM".to_string())?;
    let resolved = super::resolve_public_function_name(vm.program, fn_name)
        .unwrap_or_else(|_| fn_name.to_string());
    let result = vm.call_function_native_only_inner(&resolved, vec![value.clone()])?;
    match result.unboxed() {
        Value::Bool(ok) => Ok(ok),
        _ => Err(format!(
            "predicate {} must return Bool",
            crate::refinement::predicate_display_name(fn_name)
        )),
    }
}

fn builtin_runtime_error(
    out: &mut NativeValue,
    heap: &mut NativeHeap,
    message: impl Into<String>,
) -> u8 {
    let handle = heap.intern_string(message.into());
    *out = NativeValue {
        tag: NativeTag::Heap,
        payload: handle,
    };
    2
}

fn native_default_error_value(message: impl Into<String>) -> Value {
    let mut fields = HashMap::new();
    fields.insert("message".to_string(), Value::String(message.into()));
    Value::Struct {
        name: "std.Error".to_string(),
        fields,
    }
}

fn db_url() -> Result<String, String> {
    if let Ok(url) = std::env::var("FUSE_DB_URL") {
        return Ok(url);
    }
    let key = rt_config::env_key("App", "dbUrl");
    if let Ok(url) = std::env::var(key) {
        return Ok(url);
    }
    let config_path = std::env::var("FUSE_CONFIG").unwrap_or_else(|_| "config.toml".to_string());
    let file_values = rt_config::load_config_file(&config_path)?;
    if let Some(section) = file_values.get("App") {
        if let Some(raw) = section.get("dbUrl") {
            return Ok(raw.clone());
        }
    }
    Err("db url not configured (set FUSE_DB_URL or App.dbUrl)".to_string())
}

fn db_pool_size(heap: &NativeHeap) -> Result<usize, String> {
    if let Ok(raw) = std::env::var("FUSE_DB_POOL_SIZE") {
        return parse_db_pool_size(&raw, "FUSE_DB_POOL_SIZE");
    }
    if let Some(value) = heap.config_field("App", "dbPoolSize") {
        return parse_db_pool_size_value(&value, "App.dbPoolSize");
    }
    let key = rt_config::env_key("App", "dbPoolSize");
    if let Ok(raw) = std::env::var(key) {
        return parse_db_pool_size(&raw, "App.dbPoolSize");
    }
    let config_path = std::env::var("FUSE_CONFIG").unwrap_or_else(|_| "config.toml".to_string());
    let file_values = rt_config::load_config_file(&config_path)?;
    if let Some(section) = file_values.get("App") {
        if let Some(raw) = section.get("dbPoolSize") {
            return parse_db_pool_size(raw, "App.dbPoolSize");
        }
    }
    Ok(DEFAULT_DB_POOL_SIZE)
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_make_list(
    heap: *mut NativeHeap,
    values: *const NativeValue,
    len: u64,
) -> u64 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return u64::MAX;
    };
    let count = len as usize;
    if count == 0 {
        return heap.insert(HeapValue::List(NativeList::new(Vec::new())));
    }
    let slice = unsafe { std::slice::from_raw_parts(values, count) };
    let items = slice.to_vec();
    heap.insert(HeapValue::List(NativeList::new(items)))
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_make_map(
    heap: *mut NativeHeap,
    pairs: *const NativeValue,
    len: u64,
) -> u64 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return u64::MAX;
    };
    let count = len as usize;
    if count == 0 {
        return heap.insert(HeapValue::Map(NativeMap::new(HashMap::new())));
    }
    let slice = unsafe { std::slice::from_raw_parts(pairs, count.saturating_mul(2)) };
    let mut map = HashMap::new();
    for idx in 0..count {
        let key = slice[idx * 2];
        let value = slice[idx * 2 + 1];
        if key.tag != NativeTag::Heap {
            return u64::MAX;
        }
        let Some(heap_value) = heap.get(key.payload) else {
            return u64::MAX;
        };
        let HeapValue::String(text) = heap_value else {
            return u64::MAX;
        };
        map.insert(text.clone(), value);
    }
    heap.insert(HeapValue::Map(NativeMap::new(map)))
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_make_struct(
    heap: *mut NativeHeap,
    name_handle: u64,
    pairs: *const NativeValue,
    len: u64,
) -> u64 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return u64::MAX;
    };
    let Some(name) = heap.shared_str(name_handle) else {
        return u64::MAX;
    };
    let count = len as usize;
    if count == 0 {
        return heap.insert(HeapValue::Struct {
            name,
            fields: NativeFields::default(),
        });
    }
    let slice = unsafe { std::slice::from_raw_parts(pairs, count.saturating_mul(2)) };
    let mut fields = NativeFields::with_capacity(count);
    for idx in 0..count {
        let key = slice[idx * 2];
        let value = slice[idx * 2 + 1];
        if key.tag != NativeTag::Heap {
            return u64::MAX;
        }
        let Some(key) = heap.shared_str(key.payload) else {
            return u64::MAX;
        };
        fields.insert(key, value);
    }
    heap.insert(HeapValue::Struct { name, fields })
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_get_struct_field(
    heap: *mut NativeHeap,
    struct_handle: u64,
    field_handle: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let Some(field_value) = heap.get(field_handle) else {
        return builtin_runtime_error(out, heap, "field lookup failed: invalid field handle");
    };
    let HeapValue::String(field) = field_value else {
        return builtin_runtime_error(out, heap, "field lookup failed: field name is not a string");
    };
    let field = field.clone();
    let Some(struct_value) = heap.get(struct_handle) else {
        return builtin_runtime_error(out, heap, "field lookup failed: invalid struct handle");
    };
    // Member access on a map reads the key (null when absent), as on the AST backend.
    if let HeapValue::Map(entries) = struct_value {
        *out = entries.get(&field).unwrap_or_else(NativeValue::null);
        return 0;
    }
    let HeapValue::Struct { fields, .. } = struct_value else {
        return builtin_runtime_error(out, heap, "field lookup failed: value is not a struct");
    };
    let Some(value) = fields.get(&field).copied() else {
        return builtin_runtime_error(
            out,
            heap,
            format!("field lookup failed: unknown field '{}'", field),
        );
    };
    *out = value;
    0
}

/// The list behind a value, looking through `box` cells. Cloning it is O(1).
/// `map[key]` for a string key, read in place. `None` when `base` is not a map or `index` not a
/// string; the caller then converts the values (and reports the error).
fn native_map_lookup(
    heap: &NativeHeap,
    base: NativeValue,
    index: NativeValue,
) -> Option<NativeValue> {
    if index.tag != NativeTag::Heap {
        return None;
    }
    let HeapValue::String(key) = heap.get(index.payload)? else {
        return None;
    };
    let mut value = base;
    loop {
        if value.tag != NativeTag::Heap {
            return None;
        }
        match heap.get(value.payload)? {
            HeapValue::Boxed(inner) => value = *inner,
            HeapValue::Map(items) => {
                return Some(items.get(key.as_str()).unwrap_or_else(NativeValue::null));
            }
            _ => return None,
        }
    }
}

fn native_list(heap: &NativeHeap, value: NativeValue) -> Option<NativeList> {
    let mut value = value;
    loop {
        if value.tag != NativeTag::Heap {
            return None;
        }
        match heap.get(value.payload)? {
            HeapValue::Boxed(inner) => value = *inner,
            HeapValue::List(list) => return Some(list.clone()),
            _ => return None,
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_get_index(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "index access expects 2 values");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(base) = args.get(0) else {
        return builtin_runtime_error(out, heap, "index access expects 2 values");
    };
    let Some(index) = args.get(1) else {
        return builtin_runtime_error(out, heap, "index access expects 2 values");
    };
    // List reads must not convert (and so copy) the whole list.
    if let Some(list) = native_list(heap_ref, *base) {
        if index.tag == NativeTag::Int {
            let item = usize::try_from(index.payload as i64)
                .ok()
                .and_then(|idx| list.get(idx));
            return match item {
                Some(item) => {
                    *out = item;
                    0
                }
                None => builtin_runtime_error(out, heap, "index out of bounds"),
            };
        }
    }
    // Nor may a map read convert (and so copy) the whole map.
    if let Some(item) = native_map_lookup(heap_ref, *base, *index) {
        *out = item;
        return 0;
    }
    let Some(base) = base.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "index access not supported on this value");
    };
    let Some(index) = index.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "index access not supported on this value");
    };
    let base = base.unboxed();
    let index = index.unboxed();
    let value = match base {
        Value::List(items) => {
            let idx = match index {
                Value::Int(v) if v >= 0 => v as usize,
                Value::Int(_) => {
                    return builtin_runtime_error(out, heap, "index out of bounds");
                }
                _ => {
                    return builtin_runtime_error(out, heap, "list index must be Int");
                }
            };
            items
                .get(idx)
                .cloned()
                .ok_or_else(|| "index out of bounds".to_string())
        }
        Value::Map(items) => match index {
            Value::String(key) => Ok(items.get(&key).cloned().unwrap_or(Value::Null)),
            _ => Err("map keys must be strings".to_string()),
        },
        Value::Null => Err("null access".to_string()),
        _ => Err("index access not supported on this value".to_string()),
    };
    let value = match value {
        Ok(value) => value,
        Err(message) => return builtin_runtime_error(out, heap, message),
    };
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "index result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_set_index(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 3 {
        return builtin_runtime_error(out, heap, "index assignment expects 3 values");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let Some(base) = args.get(0) else {
        return builtin_runtime_error(out, heap, "index assignment expects 3 values");
    };
    let Some(index) = args.get(1) else {
        return builtin_runtime_error(out, heap, "index assignment expects 3 values");
    };
    let Some(value) = args.get(2) else {
        return builtin_runtime_error(out, heap, "index assignment expects 3 values");
    };
    let (index_value, boxed_inner) = {
        let heap_ref: &NativeHeap = heap;
        let Some(index_value) = index.to_value(heap_ref) else {
            return builtin_runtime_error(
                out,
                heap,
                "assignment target must be an indexable value",
            );
        };
        let boxed_inner = if base.tag == NativeTag::Heap {
            match heap_ref.get(base.payload) {
                Some(HeapValue::Boxed(inner)) => Some(*inner),
                _ => None,
            }
        } else {
            None
        };
        (index_value, boxed_inner)
    };

    // Maps: persistent update, no conversion of the existing entries.
    {
        let target = boxed_inner.unwrap_or(*base);
        let map = if target.tag == NativeTag::Heap {
            match heap.get(target.payload) {
                Some(HeapValue::Map(map)) => Some(map.clone()),
                _ => None,
            }
        } else {
            None
        };
        if let Some(map) = map {
            let Value::String(key) = index_value.unboxed() else {
                return builtin_runtime_error(out, heap, "map keys must be strings");
            };
            let updated = map.set(key, *value);
            let handle = heap.insert(HeapValue::Map(updated));
            let native = NativeValue {
                tag: NativeTag::Heap,
                payload: handle,
            };
            if boxed_inner.is_some() {
                if let Some(HeapValue::Boxed(inner)) = heap.get_mut(base.payload) {
                    *inner = native;
                }
                *out = *base;
            } else {
                *out = native;
            }
            return 0;
        }
    }

    // Lists: persistent update, no conversion of the existing items.
    {
        let target = boxed_inner.unwrap_or(*base);
        let list = if target.tag == NativeTag::Heap {
            match heap.get(target.payload) {
                Some(HeapValue::List(list)) => Some(list.clone()),
                _ => None,
            }
        } else {
            None
        };
        if let Some(list) = list {
            let idx = match index_value.unboxed() {
                Value::Int(v) if v >= 0 => v as usize,
                Value::Int(_) => {
                    return builtin_runtime_error(out, heap, "index out of bounds");
                }
                _ => {
                    return builtin_runtime_error(out, heap, "list index must be Int");
                }
            };
            if idx >= list.len() {
                return builtin_runtime_error(out, heap, "index out of bounds");
            }
            let handle = heap.insert(HeapValue::List(list.set(idx, *value)));
            let native = NativeValue {
                tag: NativeTag::Heap,
                payload: handle,
            };
            if boxed_inner.is_some() {
                if let Some(HeapValue::Boxed(inner)) = heap.get_mut(base.payload) {
                    *inner = native;
                }
                *out = *base;
            } else {
                *out = native;
            }
            return 0;
        }
    }

    let Some(value_value) = value.to_value(heap) else {
        return builtin_runtime_error(out, heap, "assignment target must be an indexable value");
    };

    if let Some(inner_native) = boxed_inner {
        let inner_value = {
            let heap_ref: &NativeHeap = heap;
            match inner_native.to_value(heap_ref) {
                Some(value) => value,
                None => {
                    return builtin_runtime_error(
                        out,
                        heap,
                        "assignment target must be an indexable value",
                    );
                }
            }
        };
        let updated = match inner_value.unboxed() {
            Value::List(mut items) => {
                let idx = match index_value.unboxed() {
                    Value::Int(v) if v >= 0 => v as usize,
                    Value::Int(_) => {
                        return builtin_runtime_error(out, heap, "index out of bounds");
                    }
                    _ => {
                        return builtin_runtime_error(out, heap, "list index must be Int");
                    }
                };
                if idx >= items.len() {
                    return builtin_runtime_error(out, heap, "index out of bounds");
                }
                items.make_mut()[idx] = value_value;
                Value::List(items)
            }
            Value::Map(mut items) => {
                let key = match index_value.unboxed() {
                    Value::String(key) => key,
                    _ => {
                        return builtin_runtime_error(out, heap, "map keys must be strings");
                    }
                };
                Arc::make_mut(&mut items).insert(key, value_value);
                Value::Map(items)
            }
            Value::Null => return builtin_runtime_error(out, heap, "null access"),
            _ => {
                return builtin_runtime_error(
                    out,
                    heap,
                    "assignment target must be an indexable value",
                );
            }
        };
        let Some(native) = NativeValue::from_value(&updated, heap) else {
            return builtin_runtime_error(out, heap, "index assignment unsupported");
        };
        if let Some(slot) = heap.get_mut(base.payload) {
            if let HeapValue::Boxed(inner) = slot {
                *inner = native;
            }
        }
        *out = *base;
        return 0;
    }

    let base_value = {
        let heap_ref: &NativeHeap = heap;
        let Some(value) = base.to_value(heap_ref) else {
            return builtin_runtime_error(
                out,
                heap,
                "assignment target must be an indexable value",
            );
        };
        value
    };
    let updated = match base_value.unboxed() {
        Value::List(mut items) => {
            let idx = match index_value.unboxed() {
                Value::Int(v) if v >= 0 => v as usize,
                Value::Int(_) => {
                    return builtin_runtime_error(out, heap, "index out of bounds");
                }
                _ => {
                    return builtin_runtime_error(out, heap, "list index must be Int");
                }
            };
            if idx >= items.len() {
                return builtin_runtime_error(out, heap, "index out of bounds");
            }
            items.make_mut()[idx] = value_value;
            Value::List(items)
        }
        Value::Map(mut items) => {
            let key = match index_value.unboxed() {
                Value::String(key) => key,
                _ => {
                    return builtin_runtime_error(out, heap, "map keys must be strings");
                }
            };
            Arc::make_mut(&mut items).insert(key, value_value);
            Value::Map(items)
        }
        Value::Null => return builtin_runtime_error(out, heap, "null access"),
        _ => {
            return builtin_runtime_error(
                out,
                heap,
                "assignment target must be an indexable value",
            );
        }
    };
    let Some(native) = NativeValue::from_value(&updated, heap) else {
        return builtin_runtime_error(out, heap, "index assignment unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_set_field(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 3 {
        return builtin_runtime_error(out, heap, "field assignment expects 3 values");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(base) = args.get(0) else {
        return builtin_runtime_error(out, heap, "field assignment expects 3 values");
    };
    let Some(field) = args.get(1) else {
        return builtin_runtime_error(out, heap, "field assignment expects 3 values");
    };
    let Some(value) = args.get(2) else {
        return builtin_runtime_error(out, heap, "field assignment expects 3 values");
    };
    let Some(field_value) = field.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "assignment target must be a struct field");
    };
    let field_name = match field_value.unboxed() {
        Value::String(name) => name,
        _ => {
            return builtin_runtime_error(out, heap, "assignment target must be a struct field");
        }
    };
    // Fast path: replace the field on a copy of the struct's field table without converting
    // the new value (converting a long list is O(n), which made `st.xs = st.xs + [e]` quadratic).
    let target = if base.tag == NativeTag::Heap {
        match heap_ref.get(base.payload) {
            Some(HeapValue::Boxed(inner)) => Some((true, *inner)),
            Some(HeapValue::Struct { .. }) => Some((false, *base)),
            _ => None,
        }
    } else {
        None
    };
    if let Some((boxed, struct_native)) = target {
        let copy = if struct_native.tag == NativeTag::Heap {
            match heap_ref.get(struct_native.payload) {
                Some(HeapValue::Struct { name, fields }) => {
                    Some((Arc::clone(name), fields.clone()))
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some((name, mut fields)) = copy {
            fields.set(&field_name, *value);
            let updated = NativeValue::struct_value_shared(name, fields, heap);
            if boxed {
                if let Some(HeapValue::Boxed(inner)) = heap.get_mut(base.payload) {
                    *inner = updated;
                }
                *out = *base;
            } else {
                *out = updated;
            }
            return 0;
        }
    }

    let Some(value_value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "assignment target must be a struct field");
    };

    let boxed_inner = if base.tag == NativeTag::Heap {
        match heap_ref.get(base.payload) {
            Some(HeapValue::Boxed(inner)) => Some(*inner),
            _ => None,
        }
    } else {
        None
    };

    if let Some(inner_native) = boxed_inner {
        let inner_value = match inner_native.to_value(heap_ref) {
            Some(value) => value,
            None => {
                return builtin_runtime_error(
                    out,
                    heap,
                    "assignment target must be a struct field",
                );
            }
        };
        let updated = match inner_value.unboxed() {
            Value::Struct { name, mut fields } => {
                fields.insert(field_name, value_value);
                Value::Struct { name, fields }
            }
            _ => {
                return builtin_runtime_error(
                    out,
                    heap,
                    "assignment target must be a struct field",
                );
            }
        };
        let Some(native) = NativeValue::from_value(&updated, heap) else {
            return builtin_runtime_error(out, heap, "field assignment unsupported");
        };
        if let Some(slot) = heap.get_mut(base.payload) {
            if let HeapValue::Boxed(inner) = slot {
                *inner = native;
            }
        }
        *out = *base;
        return 0;
    }

    let base_value = match base.to_value(heap_ref) {
        Some(value) => value,
        None => {
            return builtin_runtime_error(out, heap, "assignment target must be a struct field");
        }
    };
    let updated = match base_value.unboxed() {
        Value::Struct { name, mut fields } => {
            fields.insert(field_name, value_value);
            Value::Struct { name, fields }
        }
        _ => {
            return builtin_runtime_error(out, heap, "assignment target must be a struct field");
        }
    };
    let Some(native) = NativeValue::from_value(&updated, heap) else {
        return builtin_runtime_error(out, heap, "field assignment unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_make_enum(
    heap: *mut NativeHeap,
    name_handle: u64,
    variant_handle: u64,
    payload: *const NativeValue,
    len: u64,
) -> u64 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return u64::MAX;
    };
    let Some(name_value) = heap.get(name_handle) else {
        return u64::MAX;
    };
    let HeapValue::String(name) = name_value else {
        return u64::MAX;
    };
    let Some(variant_value) = heap.get(variant_handle) else {
        return u64::MAX;
    };
    let HeapValue::String(variant) = variant_value else {
        return u64::MAX;
    };
    let count = len as usize;
    if count == 0 {
        return heap.insert(HeapValue::Enum {
            name: name.clone(),
            variant: variant.clone(),
            payload: Vec::new(),
        });
    }
    let slice = unsafe { std::slice::from_raw_parts(payload, count) };
    let items = slice.to_vec();
    heap.insert(HeapValue::Enum {
        name: name.clone(),
        variant: variant.clone(),
        payload: items,
    })
}

/// `None` / `Some(p)` where a user enum also declares the variant: the value decides, as in the
/// interpreter. A value of an enum that declares `variant` is matched as that enum's variant;
/// anything else is an optional (`null` or a bare value). On a match, `out[0]` holds the payload
/// (`Some(p)` binds the bare value itself when the value is not a user variant).
#[unsafe(no_mangle)]
extern "C" fn fuse_native_match_optional(
    heap: *mut NativeHeap,
    value: *const NativeValue,
    variant_handle: u64,
    enums_handle: u64,
    out: *mut NativeValue,
    nargs: u64,
) -> u64 {
    let Some(heap) = (unsafe { heap.as_ref() }) else {
        return 0;
    };
    let Some(value) = (unsafe { value.as_ref() }) else {
        return 0;
    };
    let (Some(HeapValue::String(variant)), Some(HeapValue::String(enums))) =
        (heap.get(variant_handle), heap.get(enums_handle))
    else {
        return 0;
    };
    if value.tag == NativeTag::Heap {
        if let Some(HeapValue::Enum {
            name,
            variant: actual,
            payload,
        }) = heap.get(value.payload)
        {
            if enums.split('\n').any(|declared| declared == name) {
                if actual != variant || payload.len() != nargs as usize {
                    return 0;
                }
                if let (Some(first), Some(out)) = (payload.first(), unsafe { out.as_mut() }) {
                    *out = *first;
                }
                return 1;
            }
        }
    }
    let is_null = value.tag == NativeTag::Null;
    match (variant.as_str(), nargs) {
        ("None", 0) => u64::from(is_null),
        ("Some", 1) if !is_null => {
            if let Some(out) = unsafe { out.as_mut() } {
                *out = *value;
            }
            1
        }
        _ => 0,
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_match_enum(
    heap: *mut NativeHeap,
    handle: u64,
    variant_handle: u64,
    out: *mut NativeValue,
    len: u64,
) -> u64 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 0;
    };
    let Some(value) = heap.get(handle) else {
        return 0;
    };
    let (actual_variant, actual_payload) = match value {
        HeapValue::Enum {
            variant, payload, ..
        } => (variant.clone(), payload.clone()),
        HeapValue::ResultOk(inner) => ("Ok".to_string(), vec![*inner]),
        HeapValue::ResultErr(inner) => ("Err".to_string(), vec![*inner]),
        _ => return 0,
    };
    let Some(variant_value) = heap.get(variant_handle) else {
        return 0;
    };
    let HeapValue::String(expected_variant) = variant_value else {
        return 0;
    };
    if actual_variant != *expected_variant {
        return 0;
    }
    if actual_payload.len() != len as usize {
        return 0;
    }
    if !out.is_null() {
        let slice = unsafe { std::slice::from_raw_parts_mut(out, len as usize) };
        for (dst, src) in slice.iter_mut().zip(actual_payload.iter()) {
            *dst = src.clone();
        }
    }
    1
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_make_box(heap: *mut NativeHeap, value: *const NativeValue) -> u64 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return u64::MAX;
    };
    let value = unsafe { value.as_ref() };
    let Some(value) = value else {
        return u64::MAX;
    };
    heap.insert(HeapValue::Boxed(*value))
}

/// Reassignment of a local: if `current` is a box, stores `value` in its cell and
/// yields the box; otherwise yields `value`, which the local is rebound to.
#[unsafe(no_mangle)]
extern "C" fn fuse_native_write_through(
    heap: *mut NativeHeap,
    current: *const NativeValue,
    value: *const NativeValue,
    out: *mut NativeValue,
) {
    let (Some(heap), Some(current), Some(value), Some(out)) = (unsafe {
        (
            heap.as_mut(),
            current.as_ref(),
            value.as_ref(),
            out.as_mut(),
        )
    }) else {
        return;
    };
    let is_box = |heap: &NativeHeap, value: &NativeValue| match heap.get(value.payload) {
        Some(HeapValue::Boxed(inner)) if value.tag == NativeTag::Heap => Some(*inner),
        _ => None,
    };
    if is_box(heap, current).is_none() {
        *out = *value;
        return;
    }
    let mut value = *value;
    while let Some(inner) = is_box(heap, &value) {
        value = inner;
    }
    if let Some(HeapValue::Boxed(inner)) = heap.get_mut(current.payload) {
        *inner = value;
    }
    *out = *current;
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_interp_string(
    heap: *mut NativeHeap,
    parts: *const NativeValue,
    len: u64,
) -> u64 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return u64::MAX;
    };
    let count = len as usize;
    if count == 0 {
        return heap.insert(HeapValue::String(String::new()));
    }
    let slice = unsafe { std::slice::from_raw_parts(parts, count) };
    let mut out = String::new();
    for value in slice {
        let Some(part) = value.to_value(heap) else {
            return u64::MAX;
        };
        out.push_str(&part.to_string_value());
    }
    heap.insert(HeapValue::String(out))
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_bang(
    heap: *mut NativeHeap,
    value: *const NativeValue,
    err_value: *const NativeValue,
    has_error: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(value) = (unsafe { value.as_ref() }) else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    let err_override = if has_error != 0 {
        unsafe { err_value.as_ref() }.copied()
    } else {
        None
    };

    let default_error = || {
        let mut fields = HashMap::new();
        fields.insert(
            "message".to_string(),
            Value::String("missing value".to_string()),
        );
        let value = Value::Struct {
            name: "std.Error".to_string(),
            fields,
        };
        NativeValue::from_value(&value, heap).unwrap_or_else(NativeValue::null)
    };

    match value.tag {
        NativeTag::Null => {
            *out = err_override.unwrap_or_else(default_error);
            1
        }
        NativeTag::Heap => {
            let Some(heap_value) = heap.get(value.payload) else {
                return 2;
            };
            match heap_value {
                HeapValue::ResultOk(inner) => {
                    *out = *inner;
                    0
                }
                HeapValue::ResultErr(inner) => {
                    *out = err_override.unwrap_or(*inner);
                    1
                }
                _ => {
                    *out = *value;
                    0
                }
            }
        }
        _ => {
            *out = *value;
            0
        }
    }
}

/// `text.chars` without going through `Value`: one heap string per distinct char, shared by every
/// occurrence in the list (heap strings are immutable). The generic path allocates three strings
/// per char. `None` (not a string) falls back to the generic path and its error.
fn native_chars(heap: &mut NativeHeap, text: NativeValue) -> Option<NativeValue> {
    let mut text = text;
    let source = loop {
        if text.tag != NativeTag::Heap {
            return None;
        }
        match heap.get(text.payload)? {
            HeapValue::Boxed(inner) => text = *inner,
            HeapValue::String(source) => break source.clone(),
            _ => return None,
        }
    };
    let mut ascii: [Option<NativeValue>; 128] = [None; 128];
    let mut other: std::collections::HashMap<char, NativeValue> = std::collections::HashMap::new();
    let mut items = Vec::with_capacity(source.len());
    for ch in source.chars() {
        let known = if ch.is_ascii() {
            ascii[ch as usize]
        } else {
            other.get(&ch).copied()
        };
        let value = match known {
            Some(value) => value,
            None => {
                let value = NativeValue::string(ch.to_string(), heap);
                if ch.is_ascii() {
                    ascii[ch as usize] = Some(value);
                } else {
                    other.insert(ch, value);
                }
                value
            }
        };
        items.push(value);
    }
    Some(NativeValue::list(items, heap))
}

type ToolingHostcall =
    extern "C" fn(*mut NativeHeap, *const NativeValue, u64, *mut NativeValue) -> u8;

fn is_tooling_builtin(name: &str) -> bool {
    TOOLING_HOSTCALLS
        .iter()
        .any(|(builtin, ..)| *builtin == name)
}

/// One exported symbol per builtin (AOT links by symbol name), all sharing one body.
macro_rules! tooling_hostcalls {
    ($($builtin:expr => $symbol:ident),* $(,)?) => {
        $(
            #[unsafe(no_mangle)]
            extern "C" fn $symbol(
                heap: *mut NativeHeap,
                args: *const NativeValue,
                len: u64,
                out: *mut NativeValue,
            ) -> u8 {
                tooling_hostcall($builtin, heap, args, len, out)
            }
        )*
        const TOOLING_HOSTCALLS: [(&str, &str, ToolingHostcall); 17] = [
            $(($builtin, stringify!($symbol), $symbol)),*
        ];
    };
}

tooling_hostcalls! {
    "text.len" => fuse_native_text_len,
    "text.byte_len" => fuse_native_text_byte_len,
    "text.chars" => fuse_native_text_chars,
    "text.slice" => fuse_native_text_slice,
    "text.to_int" => fuse_native_text_to_int,
    "text.to_float" => fuse_native_text_to_float,
    "list.len" => fuse_native_list_len,
    "fs.read" => fuse_native_fs_read,
    "fs.write" => fuse_native_fs_write,
    "process.exit" => fuse_native_process_exit,
    "i18n.parse" => fuse_native_i18n_parse,
    "i18n.negotiate" => fuse_native_i18n_negotiate,
    "i18n.plural" => fuse_native_i18n_plural,
    "index.optional" => fuse_native_index_optional,
    "list.append_one" => fuse_native_list_append_one,
    "result.ok" => fuse_native_result_ok,
    "result.err" => fuse_native_result_err,
}

fn tooling_hostcall(
    name: &str,
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let args = if len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(args, len as usize) }
    };
    // These two work on list handles: converting the list would make them O(n).
    match (name, args) {
        ("list.len", [list]) => {
            if let Some(list) = native_list(heap, *list) {
                *out = NativeValue::int(list.len() as i64);
                return 0;
            }
        }
        ("text.chars", [text]) => {
            if let Some(chars) = native_chars(heap, *text) {
                *out = chars;
                return 0;
            }
        }
        (runtime_tooling::APPEND_ONE, [base, item]) => {
            if let Some(list) = native_list(heap, *base) {
                let joined = list.appended(std::slice::from_ref(item));
                *out = NativeValue {
                    tag: NativeTag::Heap,
                    payload: heap.insert(HeapValue::List(joined)),
                };
                return 0;
            }
            // Not a list (`"s" + [e]`, an error, ...): exactly `+` on `base` and the list `[e]`.
            let one = NativeValue {
                tag: NativeTag::Heap,
                payload: heap.insert(HeapValue::List(NativeList::new(vec![*item]))),
            };
            let operands = [*base, one];
            return fuse_native_add(heap, operands.as_ptr(), 2, out);
        }
        (runtime_tooling::RESULT_OK, [value]) => {
            *out = NativeValue::result_ok(*value, heap);
            return 0;
        }
        (runtime_tooling::RESULT_ERR, [value]) => {
            *out = NativeValue::result_err(*value, heap);
            return 0;
        }
        (runtime_tooling::OPTIONAL_INDEX, [base, index]) => {
            if let Some(list) = native_list(heap, *base) {
                if index.tag == NativeTag::Int {
                    *out = usize::try_from(index.payload as i64)
                        .ok()
                        .and_then(|idx| list.get(idx))
                        .unwrap_or_else(NativeValue::null);
                    return 0;
                }
            }
            // Maps and errors behave exactly like plain indexing.
            return fuse_native_get_index(heap, args.as_ptr(), len, out);
        }
        _ => {}
    }
    let Some(values) = args
        .iter()
        .map(|arg| arg.to_value(heap))
        .collect::<Option<Vec<_>>>()
    else {
        return builtin_runtime_error(out, heap, format!("invalid arguments to {name}"));
    };
    let value = match runtime_tooling::call(name, &values) {
        Ok(value) => value,
        Err(message) => return builtin_runtime_error(out, heap, message),
    };
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, format!("{name} result unsupported"));
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_tx_active(heap: *mut NativeHeap) -> u8 {
    let heap = unsafe { heap.as_ref() };
    u8::from(heap.is_some_and(NativeHeap::db_transaction_active))
}

/// Collection point for JIT code: called when the allocation count has reached the threshold.
/// The caller's live handles are in its frame and registers, which the collector scans.
#[unsafe(no_mangle)]
extern "C" fn fuse_native_gc_safepoint(heap: *mut NativeHeap) {
    if let Some(heap) = unsafe { heap.as_mut() } {
        heap.gc_safepoint();
    }
}

/// Emits a poll for a collection: a call to the safepoint hostcall when the heap has allocated
/// at least `gc_threshold` slots since the last collection.
fn emit_gc_poll(
    builder: &mut FunctionBuilder,
    module: &mut dyn Module,
    hostcalls: &HostCalls,
    heap_ptr: cranelift_codegen::ir::Value,
) {
    let count = builder.ins().load(
        types::I32,
        MemFlags::trusted(),
        heap_ptr,
        super::value::ALLOC_COUNT_OFFSET,
    );
    let threshold = builder.ins().load(
        types::I32,
        MemFlags::trusted(),
        heap_ptr,
        super::value::GC_THRESHOLD_OFFSET,
    );
    let due = builder
        .ins()
        .icmp(IntCC::UnsignedGreaterThanOrEqual, count, threshold);
    let collect_block = builder.create_block();
    let continue_block = builder.create_block();
    builder.set_cold_block(collect_block);
    builder
        .ins()
        .brif(due, collect_block, &[], continue_block, &[]);
    builder.switch_to_block(collect_block);
    let func_ref = module.declare_func_in_func(hostcalls.gc_safepoint, builder.func);
    builder.ins().call(func_ref, &[heap_ptr]);
    builder.ins().jump(continue_block, &[]);
    builder.switch_to_block(continue_block);
}

/// Function boundary of a `Result`-returning callee: a value becomes `Ok`, a propagated
/// error becomes an `Err` value the caller can match on.
#[unsafe(no_mangle)]
extern "C" fn fuse_native_wrap_result(
    heap: *mut NativeHeap,
    status: u8,
    tx_was_active: u8,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let wrapped = match status {
        0 => {
            let is_result = out.tag == NativeTag::Heap
                && matches!(
                    heap.get(out.payload),
                    Some(HeapValue::ResultOk(_) | HeapValue::ResultErr(_))
                );
            if is_result {
                return 0;
            }
            HeapValue::ResultOk(*out)
        }
        1 => {
            // The error left a `transaction:` block opened inside the callee.
            if tx_was_active == 0 {
                if let Err(err) = heap.rollback_db_transaction() {
                    *out = NativeValue::intern_string(format!("db rollback failed: {err}"), heap);
                    return 2;
                }
            }
            HeapValue::ResultErr(*out)
        }
        other => return other,
    };
    *out = NativeValue {
        tag: NativeTag::Heap,
        payload: heap.insert(wrapped),
    };
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_iter_init(
    heap: *mut NativeHeap,
    value: *const NativeValue,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(value) = (unsafe { value.as_ref() }) else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "cannot iterate over value");
    };
    let value = value.unboxed();
    let iter_values = match value {
        Value::List(items) => items,
        Value::Map(items) => Arc::unwrap_or_clone(items)
            .into_values()
            .collect::<Vec<_>>()
            .into(),
        other => {
            return builtin_runtime_error(
                out,
                heap,
                format!("cannot iterate over {}", value_type_name(&other)),
            );
        }
    };
    let mut native_values = Vec::with_capacity(iter_values.len());
    for item in iter_values.to_vec() {
        let Some(native) = NativeValue::from_value(&item, heap) else {
            return builtin_runtime_error(out, heap, "iterator value unsupported");
        };
        native_values.push(native);
    }
    let handle = heap.insert(HeapValue::Iterator(NativeIterator::new(native_values)));
    *out = NativeValue {
        tag: NativeTag::Heap,
        payload: handle,
    };
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_iter_next(
    heap: *mut NativeHeap,
    iter: *const NativeValue,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(iter) = (unsafe { iter.as_ref() }) else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let heap_ref: &NativeHeap = heap;
    let handle = match iter.tag {
        NativeTag::Heap => iter.payload,
        _ => {
            let value = iter.to_value(heap_ref).unwrap_or(Value::Null);
            return builtin_runtime_error(
                out,
                heap,
                format!("expected iterator, got {}", value_type_name(&value)),
            );
        }
    };
    if let Some(HeapValue::Iterator(iter)) = heap.get_mut(handle) {
        if iter.index >= iter.values.len() {
            return 1;
        }
        let item = iter.values[iter.index];
        iter.index += 1;
        *out = item;
        return 0;
    }
    let type_name = iter
        .to_value(heap)
        .map(|value| value_type_name(&value))
        .unwrap_or_else(|| "Unknown".to_string());
    builtin_runtime_error(out, heap, format!("expected iterator, got {type_name}"))
}

/// Dispatch a Fuse function to the thread pool and return a pending-task heap
/// handle.  Called from JIT-compiled `Instr::Spawn` code.
///
/// The function name is passed as an interned heap handle so the JIT can
/// encode it as a compile-time `iconst` without needing a string pointer.
/// The spawned task creates its own `NativeVm` (same as the interpreter path)
/// so there is no shared-heap aliasing between the caller and the task.
#[unsafe(no_mangle)]
extern "C" fn fuse_native_spawn_async(
    heap: *mut NativeHeap,
    name_handle: u64,
    argc: u32,
    args: *const NativeValue,
) -> u64 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return u64::MAX;
    };
    // Resolve the function name from the interned heap handle.
    let name = match heap.get(name_handle) {
        Some(HeapValue::String(s)) => s.clone(),
        _ => return u64::MAX,
    };
    // Convert NativeValue args to interpreter Values before releasing the heap
    // borrow so the spawned closure can own them.
    let heap_ref: &NativeHeap = heap;
    let mut interp_args: Vec<crate::interp::Value> = Vec::with_capacity(argc as usize);
    if argc > 0 {
        let arg_slice = unsafe { std::slice::from_raw_parts(args, argc as usize) };
        for nv in arg_slice {
            let Some(v) = nv.to_value(heap_ref) else {
                return u64::MAX;
            };
            interp_args.push(v);
        }
    }
    // Clone program + configs so the spawned task owns its own copy.
    let Some(vm) = current_vm() else {
        return u64::MAX;
    };
    let program = super::NativeProgram::from_ir(vm.program.ir.clone());
    let configs = vm.heap.clone_configs();
    // Dispatch to the task pool; the spawned task will JIT-compile and execute
    // the function in its own NativeVm.
    let task = crate::interp::Task::spawn_async(move || {
        super::run_native_spawn_task(program, configs, name, interp_args)
    });
    // Store a *pending* TaskValue in the parent heap.  The `done` flag is false
    // and `pending` holds the interpreter Task.  `fuse_native_task_await` will
    // block on this to retrieve the result.
    let tv = TaskValue {
        id: 0,
        done: false,
        cancelled: false,
        result: TaskResultValue::Ok(NativeValue::null()),
        pending: Some(task),
    };
    heap.insert(HeapValue::Task(tv))
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_task_await(
    heap: *mut NativeHeap,
    task_nv: *const NativeValue,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(task_nv) = (unsafe { task_nv.as_ref() }) else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if task_nv.tag != NativeTag::Heap {
        return builtin_runtime_error(out, heap, "await expects a Task value");
    }
    let handle = task_nv.payload;
    // If the task has a pending interpreter-level task (async spawn), resolve
    // it first.  We take the `pending` field out of the heap entry to avoid
    // holding a mutable borrow on the heap while blocking on the result.
    let pending_task: Option<crate::interp::Task> = match heap.get_mut(handle) {
        Some(HeapValue::Task(tv)) if !tv.done => tv.pending.take(),
        _ => None,
    };
    if let Some(pending) = pending_task {
        // Block the current thread until the spawned task finishes.
        let task_result = pending.result_raw();
        // Convert the interpreter-level result into NativeValues in this heap.
        let heap_ref: &mut NativeHeap = heap;
        let native_result = match task_result {
            crate::interp::TaskResult::Ok(value) => {
                match NativeValue::from_value(&value, heap_ref) {
                    Some(nv) => TaskResultValue::Ok(nv),
                    None => TaskResultValue::Runtime("task result conversion failed".to_string()),
                }
            }
            crate::interp::TaskResult::Error(value) => {
                match NativeValue::from_value(&value, heap_ref) {
                    Some(nv) => TaskResultValue::Error(nv),
                    None => TaskResultValue::Runtime("task error conversion failed".to_string()),
                }
            }
            crate::interp::TaskResult::Runtime(msg) => TaskResultValue::Runtime(msg),
        };
        // Write the result back into the heap entry.
        if let Some(HeapValue::Task(tv)) = heap.get_mut(handle) {
            tv.done = true;
            tv.result = native_result;
        }
    }
    // Read the (now-resolved) result.
    let Some((task, _handle)) = task_arg_from_native(heap, task_nv) else {
        return builtin_runtime_error(out, heap, "await expects a Task value");
    };
    match &task.result {
        TaskResultValue::Ok(value) => {
            *out = *value;
            0
        }
        TaskResultValue::Error(value) => {
            *out = *value;
            1
        }
        TaskResultValue::Runtime(message) => {
            *out = NativeValue::string(message.clone(), heap);
            2
        }
    }
}

/// The text of a string value, read in place.
fn native_str(heap: &NativeHeap, value: NativeValue) -> Option<&str> {
    if value.tag != NativeTag::Heap {
        return None;
    }
    match heap.get(value.payload)? {
        HeapValue::String(text) => Some(text),
        _ => None,
    }
}

/// `+` on two plain strings or two Ints, without converting them to `Value`s. `None` for
/// anything else (boxed cells, lists, mixed operands), which takes the general path.
fn native_add_fast(
    heap: &mut NativeHeap,
    left: NativeValue,
    right: NativeValue,
) -> Option<NativeValue> {
    if left.tag == NativeTag::Int && right.tag == NativeTag::Int {
        return Some(NativeValue::int(
            (left.payload as i64).wrapping_add(right.payload as i64),
        ));
    }
    let joined = {
        let (a, b) = (native_str(heap, left)?, native_str(heap, right)?);
        let mut joined = String::with_capacity(a.len() + b.len());
        joined.push_str(a);
        joined.push_str(b);
        joined
    };
    Some(NativeValue::string(joined, heap))
}

/// `==` / `!=` on two Ints, Bools or plain strings, read in place. `None` otherwise.
fn native_compare_fast(
    heap: &NativeHeap,
    op: BinaryOp,
    left: NativeValue,
    right: NativeValue,
) -> Option<NativeValue> {
    let equal = match (left.tag, right.tag) {
        (NativeTag::Int, NativeTag::Int) | (NativeTag::Bool, NativeTag::Bool) => {
            left.payload == right.payload
        }
        (NativeTag::Heap, NativeTag::Heap) => native_str(heap, left)? == native_str(heap, right)?,
        _ => return None,
    };
    match op {
        BinaryOp::Eq => Some(NativeValue::bool(equal)),
        BinaryOp::NotEq => Some(NativeValue::bool(!equal)),
        _ => None,
    }
}

/// The operators `fuse_native_dynamic_op` evaluates most, on Int and Bool operands read in place.
/// `None` for everything else (including division, whose errors the general path reports).
fn native_dynamic_fast(
    op: DynamicOp,
    left: NativeValue,
    right: NativeValue,
) -> Option<NativeValue> {
    match op {
        DynamicOp::Binary(op) => match (left.tag, right.tag) {
            (NativeTag::Int, NativeTag::Int) => {
                let (a, b) = (left.payload as i64, right.payload as i64);
                match op {
                    BinaryOp::Sub => Some(NativeValue::int(a.wrapping_sub(b))),
                    BinaryOp::Mul => Some(NativeValue::int(a.wrapping_mul(b))),
                    BinaryOp::Lt => Some(NativeValue::bool(a < b)),
                    BinaryOp::LtEq => Some(NativeValue::bool(a <= b)),
                    BinaryOp::Gt => Some(NativeValue::bool(a > b)),
                    BinaryOp::GtEq => Some(NativeValue::bool(a >= b)),
                    _ => None,
                }
            }
            (NativeTag::Bool, NativeTag::Bool) => {
                let (a, b) = (left.payload != 0, right.payload != 0);
                match op {
                    BinaryOp::And => Some(NativeValue::bool(a && b)),
                    BinaryOp::Or => Some(NativeValue::bool(a || b)),
                    _ => None,
                }
            }
            _ => None,
        },
        DynamicOp::Not if left.tag == NativeTag::Bool => Some(NativeValue::bool(left.payload == 0)),
        DynamicOp::Condition if left.tag == NativeTag::Bool => Some(left),
        _ => None,
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_add(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "add expects 2 values");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let Some(left) = args.get(0) else {
        return builtin_runtime_error(out, heap, "add expects 2 values");
    };
    let Some(right) = args.get(1) else {
        return builtin_runtime_error(out, heap, "add expects 2 values");
    };
    if let Some(value) = native_add_fast(heap, *left, *right) {
        *out = value;
        return 0;
    }
    let heap_ref: &NativeHeap = heap;
    if let (Some(left), Some(right)) = (native_list(heap_ref, *left), native_list(heap_ref, *right))
    {
        let joined = left.appended_list(&right);
        *out = NativeValue {
            tag: NativeTag::Heap,
            payload: heap.insert(HeapValue::List(joined)),
        };
        return 0;
    }
    let Some(left) = left.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "add expects 2 values");
    };
    let Some(right) = right.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "add expects 2 values");
    };
    let left = left.unboxed();
    let right = right.unboxed();
    let value = match (left, right) {
        (Value::List(a), Value::List(b)) => Value::List(a.appended(&b)),
        (Value::String(a), Value::String(b)) => Value::String(format!("{a}{b}")),
        (Value::String(a), b) => Value::String(format!("{a}{}", b.to_string_value())),
        (a, Value::String(b)) => Value::String(format!("{}{}", a.to_string_value(), b)),
        (Value::Int(a), Value::Int(b)) => Value::Int(a.wrapping_add(b)),
        (Value::Float(a), Value::Float(b)) => Value::Float(a + b),
        (Value::Int(a), Value::Float(b)) => Value::Float(a as f64 + b),
        (Value::Float(a), Value::Int(b)) => Value::Float(a + b as f64),
        _ => return builtin_runtime_error(out, heap, "unsupported + operands"),
    };
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "add result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_range(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "range expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(left) = args.get(0) else {
        return builtin_runtime_error(out, heap, "range expects 2 arguments");
    };
    let Some(right) = args.get(1) else {
        return builtin_runtime_error(out, heap, "range expects 2 arguments");
    };
    let Some(left) = left.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "range expects numeric bounds");
    };
    let Some(right) = right.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "range expects numeric bounds");
    };
    let left = left.unboxed();
    let right = right.unboxed();
    let value = match (left, right) {
        (Value::Int(start), Value::Int(end)) => {
            if start > end {
                return builtin_runtime_error(out, heap, "range start must be <= end");
            }
            let items = (start..=end).map(Value::Int).collect::<Vec<_>>().into();
            Value::List(items)
        }
        (Value::Float(start), Value::Float(end)) => {
            if !start.is_finite() || !end.is_finite() {
                return builtin_runtime_error(out, heap, "invalid range bounds");
            }
            if start > end {
                return builtin_runtime_error(out, heap, "range start must be <= end");
            }
            let mut items = Vec::new();
            let mut current = start;
            let epsilon = 1e-9;
            while current <= end + epsilon {
                items.push(Value::Float(current));
                current += 1.0;
            }
            Value::list(items)
        }
        (Value::Int(start), Value::Float(end)) => {
            if !end.is_finite() {
                return builtin_runtime_error(out, heap, "invalid range bounds");
            }
            let start = start as f64;
            if start > end {
                return builtin_runtime_error(out, heap, "range start must be <= end");
            }
            let mut items = Vec::new();
            let mut current = start;
            let epsilon = 1e-9;
            while current <= end + epsilon {
                items.push(Value::Float(current));
                current += 1.0;
            }
            Value::list(items)
        }
        (Value::Float(start), Value::Int(end)) => {
            if !start.is_finite() {
                return builtin_runtime_error(out, heap, "invalid range bounds");
            }
            let end = end as f64;
            if start > end {
                return builtin_runtime_error(out, heap, "range start must be <= end");
            }
            let mut items = Vec::new();
            let mut current = start;
            let epsilon = 1e-9;
            while current <= end + epsilon {
                items.push(Value::Float(current));
                current += 1.0;
            }
            Value::list(items)
        }
        _ => return builtin_runtime_error(out, heap, "range expects numeric bounds"),
    };
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "range result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_eq(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    native_compare(BinaryOp::Eq, heap, args, len, out)
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_not_eq(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    native_compare(BinaryOp::NotEq, heap, args, len, out)
}

fn native_compare(
    op: BinaryOp,
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "compare expects 2 values");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(left) = args.get(0) else {
        return builtin_runtime_error(out, heap, "compare expects 2 values");
    };
    let Some(right) = args.get(1) else {
        return builtin_runtime_error(out, heap, "compare expects 2 values");
    };
    if let Some(value) = native_compare_fast(heap_ref, op, *left, *right) {
        *out = value;
        return 0;
    }
    let Some(left) = left.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "compare expects 2 values");
    };
    let Some(right) = right.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "compare expects 2 values");
    };
    let left = left.unboxed();
    let right = right.unboxed();
    let value = match (left, right) {
        (Value::Int(a), Value::Int(b)) => match op {
            BinaryOp::Eq => Value::Bool(a == b),
            BinaryOp::NotEq => Value::Bool(a != b),
            _ => return builtin_runtime_error(out, heap, "unsupported comparison"),
        },
        (Value::Float(a), Value::Float(b)) => match op {
            BinaryOp::Eq => Value::Bool(a == b),
            BinaryOp::NotEq => Value::Bool(a != b),
            _ => return builtin_runtime_error(out, heap, "unsupported comparison"),
        },
        (Value::Bool(a), Value::Bool(b)) => match op {
            BinaryOp::Eq => Value::Bool(a == b),
            BinaryOp::NotEq => Value::Bool(a != b),
            _ => return builtin_runtime_error(out, heap, "unsupported comparison"),
        },
        (Value::String(a), Value::String(b)) => match op {
            BinaryOp::Eq => Value::Bool(a == b),
            BinaryOp::NotEq => Value::Bool(a != b),
            _ => return builtin_runtime_error(out, heap, "unsupported comparison"),
        },
        _ => return builtin_runtime_error(out, heap, "unsupported comparison operands"),
    };
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "compare result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_log(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    let mut values = Vec::new();
    if len > 0 {
        let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
        let heap_ref: &NativeHeap = heap;
        for arg in args {
            let value = arg.to_value(heap_ref).unwrap_or(Value::Null);
            values.push(value);
        }
    }

    let mut level = LogLevel::Info;
    let mut start_idx = 0usize;
    if values.len() >= 2 {
        if let Value::String(raw_level) = &values[0] {
            if let Some(parsed) = parse_log_level(raw_level) {
                level = parsed;
                start_idx = 1;
            }
        }
    }

    if level >= min_log_level() {
        let message = values
            .get(start_idx)
            .map(|val| val.to_string_value())
            .unwrap_or_default();
        let data_args = values.get(start_idx.saturating_add(1)..).unwrap_or(&[]);
        if !data_args.is_empty() {
            let data_json = if data_args.len() == 1 {
                value_to_json(&data_args[0])
            } else {
                rt_json::JsonValue::Array(data_args.iter().map(value_to_json).collect())
            };
            let mut obj = BTreeMap::new();
            obj.insert(
                "level".to_string(),
                rt_json::JsonValue::String(level.json_label().to_string()),
            );
            obj.insert("message".to_string(), rt_json::JsonValue::String(message));
            obj.insert("data".to_string(), data_json);
            eprintln!("{}", rt_json::encode(&rt_json::JsonValue::Object(obj)));
        } else {
            let message = values[start_idx..]
                .iter()
                .map(|val| val.to_string_value())
                .collect::<Vec<_>>()
                .join(" ");
            eprintln!(
                "{}",
                crate::runtime_io::format_log_text_line(level.label(), &message)
            );
        }
    }

    *out = NativeValue::int(0);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_print(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let text = if len == 0 {
        String::new()
    } else {
        let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
        let heap_ref: &NativeHeap = heap;
        let Some(value) = args.get(0) else {
            return builtin_runtime_error(out, heap, "print expects a value");
        };
        let Some(value) = value.to_value(heap_ref) else {
            return builtin_runtime_error(out, heap, "print expects a value");
        };
        value.to_string_value()
    };
    println!("{text}");
    *out = NativeValue::int(0);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_input(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len > 1 {
        return builtin_runtime_error(out, heap, "input expects 0 or 1 arguments");
    }

    let prompt = if len == 0 {
        String::new()
    } else {
        let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
        let heap_ref: &NativeHeap = heap;
        let Some(value) = args.first() else {
            return builtin_runtime_error(out, heap, "input expects a string prompt");
        };
        let Some(value) = value.to_value(heap_ref) else {
            return builtin_runtime_error(out, heap, "input expects a string prompt");
        };
        match value {
            Value::String(text) => text,
            _ => return builtin_runtime_error(out, heap, "input expects a string prompt"),
        }
    };

    match crate::runtime_io::read_input_line(&prompt) {
        Ok(text) => {
            *out = NativeValue::string(text, heap);
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_env(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    if len == 0 {
        return builtin_runtime_error(out, heap, "env expects a string argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "env expects a string argument");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "env expects a string argument");
    };
    let key = match value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "env expects a string argument"),
    };
    match std::env::var(key) {
        Ok(value) => {
            *out = NativeValue::string(value, heap);
            0
        }
        Err(_) => {
            *out = NativeValue::null();
            0
        }
    }
}

fn typed_env_native_value(type_name: &str, key: &str, raw: &str) -> Result<NativeValue, String> {
    let parsed = crate::runtime_types::parse_simple_env(type_name, raw.trim())
        .map_err(|err| format!("{err} (env {key})"))?;
    match parsed {
        Value::Int(value) => Ok(NativeValue::int(value)),
        Value::Float(value) => Ok(NativeValue::float(value)),
        Value::Bool(value) => Ok(NativeValue::bool(value)),
        _ => Err(format!(
            "internal error: {type_name} parser returned unexpected value"
        )),
    }
}

fn eval_native_typed_env(
    builtin_name: &str,
    type_name: &str,
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len == 0 {
        return builtin_runtime_error(
            out,
            heap,
            format!("{builtin_name} expects a string argument"),
        );
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first() else {
        return builtin_runtime_error(
            out,
            heap,
            format!("{builtin_name} expects a string argument"),
        );
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(
            out,
            heap,
            format!("{builtin_name} expects a string argument"),
        );
    };
    let key = match value {
        Value::String(text) => text,
        _ => {
            return builtin_runtime_error(
                out,
                heap,
                format!("{builtin_name} expects a string argument"),
            );
        }
    };
    match std::env::var(&key) {
        Ok(raw) => match typed_env_native_value(type_name, &key, &raw) {
            Ok(value) => {
                *out = value;
                0
            }
            Err(err) => builtin_runtime_error(out, heap, err),
        },
        Err(_) => {
            *out = NativeValue::null();
            0
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_env_int(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    eval_native_typed_env("env_int", "Int", heap, args, len, out)
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_env_float(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    eval_native_typed_env("env_float", "Float", heap, args, len, out)
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_env_bool(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    eval_native_typed_env("env_bool", "Bool", heap, args, len, out)
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_asset(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    if len != 1 {
        return builtin_runtime_error(out, heap, "asset expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "asset expects a string path");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "asset expects a string path");
    };
    let path = match value {
        Value::String(path) => path,
        _ => return builtin_runtime_error(out, heap, "asset expects a string path"),
    };
    let resolved = crate::runtime_assets::resolve_asset_href(&path);
    *out = NativeValue::string(resolved, heap);
    0
}

fn decode_http_builtin_args(
    args: &[NativeValue],
    heap: &NativeHeap,
) -> Result<Vec<Value>, &'static str> {
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        let Some(value) = arg.to_value(heap) else {
            return Err("http builtin arguments are invalid");
        };
        values.push(value);
    }
    Ok(values)
}

fn run_http_builtin_hostcall(
    heap: &mut NativeHeap,
    args: &[NativeValue],
    out: &mut NativeValue,
    builtin: crate::http_client::HttpBuiltin,
) -> u8 {
    let values = match decode_http_builtin_args(args, heap) {
        Ok(values) => values,
        Err(message) => return builtin_runtime_error(out, heap, message),
    };
    let request = match crate::http_client::parse_http_builtin_args(builtin, &values) {
        Ok(request) => request,
        Err(message) => return builtin_runtime_error(out, heap, &message),
    };
    let method = request.method.clone();
    let url = request.url.clone();
    let value = match crate::http_client::perform_http_request_with_runtime("native", &request) {
        Ok(response) => Value::ResultOk(Box::new(crate::http_client::http_response_value(
            &method, &url, response,
        ))),
        Err(error) => Value::ResultErr(Box::new(crate::http_client::http_error_value(error))),
    };
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "http builtin result value unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_http_request(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    run_http_builtin_hostcall(heap, args, out, crate::http_client::HttpBuiltin::Request)
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_http_get(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    run_http_builtin_hostcall(heap, args, out, crate::http_client::HttpBuiltin::Get)
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_http_post(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    run_http_builtin_hostcall(heap, args, out, crate::http_client::HttpBuiltin::Post)
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_request_header(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "request.header expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first() else {
        return builtin_runtime_error(out, heap, "request.header expects a string name");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "request.header expects a string name");
    };
    let name = match value {
        Value::String(name) => name,
        _ => return builtin_runtime_error(out, heap, "request.header expects a string name"),
    };
    let Some(vm) = current_vm() else {
        return builtin_runtime_error(out, heap, "request.header requires native runtime context");
    };
    match vm.request_header(&name) {
        Ok(Some(value)) => {
            *out = NativeValue::string(value, heap);
            0
        }
        Ok(None) => {
            *out = NativeValue::null();
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_request_cookie(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "request.cookie expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first() else {
        return builtin_runtime_error(out, heap, "request.cookie expects a string name");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "request.cookie expects a string name");
    };
    let name = match value {
        Value::String(name) => name,
        _ => return builtin_runtime_error(out, heap, "request.cookie expects a string name"),
    };
    let Some(vm) = current_vm() else {
        return builtin_runtime_error(out, heap, "request.cookie requires native runtime context");
    };
    match vm.request_cookie(&name) {
        Ok(Some(value)) => {
            *out = NativeValue::string(value, heap);
            0
        }
        Ok(None) => {
            *out = NativeValue::null();
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_response_header(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "response.header expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(name_val) = args.first() else {
        return builtin_runtime_error(out, heap, "response.header expects string name and value");
    };
    let Some(value_val) = args.get(1) else {
        return builtin_runtime_error(out, heap, "response.header expects string name and value");
    };
    let Some(name_val) = name_val.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "response.header expects string name and value");
    };
    let Some(value_val) = value_val.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "response.header expects string name and value");
    };
    let (name, value) = match (name_val, value_val) {
        (Value::String(name), Value::String(value)) => (name, value),
        _ => {
            return builtin_runtime_error(
                out,
                heap,
                "response.header expects string name and value",
            );
        }
    };
    let Some(vm) = current_vm() else {
        return builtin_runtime_error(out, heap, "response.header requires native runtime context");
    };
    match vm.response_add_header(&name, &value) {
        Ok(()) => {
            *out = NativeValue::unit();
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_response_cookie(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "response.cookie expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(name_val) = args.first() else {
        return builtin_runtime_error(out, heap, "response.cookie expects string name and value");
    };
    let Some(value_val) = args.get(1) else {
        return builtin_runtime_error(out, heap, "response.cookie expects string name and value");
    };
    let Some(name_val) = name_val.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "response.cookie expects string name and value");
    };
    let Some(value_val) = value_val.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "response.cookie expects string name and value");
    };
    let (name, value) = match (name_val, value_val) {
        (Value::String(name), Value::String(value)) => (name, value),
        _ => {
            return builtin_runtime_error(
                out,
                heap,
                "response.cookie expects string name and value",
            );
        }
    };
    let Some(vm) = current_vm() else {
        return builtin_runtime_error(out, heap, "response.cookie requires native runtime context");
    };
    match vm.response_set_cookie(&name, &value) {
        Ok(()) => {
            *out = NativeValue::unit();
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_response_delete_cookie(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "response.delete_cookie expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first() else {
        return builtin_runtime_error(out, heap, "response.delete_cookie expects a string name");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "response.delete_cookie expects a string name");
    };
    let name = match value {
        Value::String(name) => name,
        _ => {
            return builtin_runtime_error(
                out,
                heap,
                "response.delete_cookie expects a string name",
            );
        }
    };
    let Some(vm) = current_vm() else {
        return builtin_runtime_error(
            out,
            heap,
            "response.delete_cookie requires native runtime context",
        );
    };
    match vm.response_delete_cookie(&name) {
        Ok(()) => {
            *out = NativeValue::unit();
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_time_now(
    heap: *mut NativeHeap,
    _args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 0 {
        return builtin_runtime_error(out, heap, "time.now expects 0 arguments");
    }
    match crate::runtime_capabilities::time_now_unix_ms() {
        Ok(now) => {
            *out = NativeValue::int(now);
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_time_sleep(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "time.sleep expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "time.sleep expects an Int");
    };
    let ms = match value {
        Value::Int(v) => v,
        Value::Float(v) => v as i64,
        _ => return builtin_runtime_error(out, heap, "time.sleep expects an Int"),
    };
    match crate::runtime_capabilities::time_sleep_ms(ms) {
        Ok(()) => {
            *out = NativeValue::unit();
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_time_format(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "time.format expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(epoch_value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "time.format expects epoch as Int");
    };
    let Some(fmt_value) = args.get(1).and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "time.format expects format as String");
    };
    let epoch_ms = match epoch_value {
        Value::Int(v) => v,
        Value::Float(v) => v as i64,
        _ => return builtin_runtime_error(out, heap, "time.format expects epoch as Int"),
    };
    let fmt = match fmt_value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "time.format expects format as String"),
    };
    match crate::runtime_capabilities::time_format_epoch_ms(epoch_ms, &fmt) {
        Ok(formatted) => {
            *out = NativeValue::string(formatted, heap);
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_time_parse(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "time.parse expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(text_value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "time.parse expects text as String");
    };
    let Some(fmt_value) = args.get(1).and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "time.parse expects format as String");
    };
    let text = match text_value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "time.parse expects text as String"),
    };
    let fmt = match fmt_value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "time.parse expects format as String"),
    };
    match crate::runtime_capabilities::time_parse_epoch_ms(&text, &fmt) {
        Ok(epoch_ms) => {
            *out = NativeValue::result_ok(NativeValue::int(epoch_ms), heap);
            0
        }
        Err(message) => {
            let err_value = native_default_error_value(message);
            let Some(err_native) = NativeValue::from_value(&err_value, heap) else {
                return builtin_runtime_error(out, heap, "time.parse error value unsupported");
            };
            *out = NativeValue::result_err(err_native, heap);
            0
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_crypto_hash(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "crypto.hash expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(algo_value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "crypto.hash expects algorithm as String");
    };
    let Some(data_value) = args.get(1).and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "crypto.hash expects data as Bytes");
    };
    let algo = match algo_value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "crypto.hash expects algorithm as String"),
    };
    let data = match data_value {
        Value::Bytes(bytes) => bytes,
        _ => return builtin_runtime_error(out, heap, "crypto.hash expects data as Bytes"),
    };
    match crate::runtime_capabilities::crypto_hash(&algo, &data) {
        Ok(digest) => {
            *out = NativeValue::bytes(digest, heap);
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_crypto_hmac(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 3 {
        return builtin_runtime_error(out, heap, "crypto.hmac expects 3 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(algo_value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "crypto.hmac expects algorithm as String");
    };
    let Some(key_value) = args.get(1).and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "crypto.hmac expects key as Bytes");
    };
    let Some(data_value) = args.get(2).and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "crypto.hmac expects data as Bytes");
    };
    let algo = match algo_value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "crypto.hmac expects algorithm as String"),
    };
    let key = match key_value {
        Value::Bytes(bytes) => bytes,
        _ => return builtin_runtime_error(out, heap, "crypto.hmac expects key as Bytes"),
    };
    let data = match data_value {
        Value::Bytes(bytes) => bytes,
        _ => return builtin_runtime_error(out, heap, "crypto.hmac expects data as Bytes"),
    };
    match crate::runtime_capabilities::crypto_hmac(&algo, &key, &data) {
        Ok(digest) => {
            *out = NativeValue::bytes(digest, heap);
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_crypto_random_bytes(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "crypto.random_bytes expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "crypto.random_bytes expects an Int");
    };
    let len = match value {
        Value::Int(v) => v,
        Value::Float(v) => v as i64,
        _ => return builtin_runtime_error(out, heap, "crypto.random_bytes expects an Int"),
    };
    match crate::runtime_capabilities::crypto_random_bytes(len) {
        Ok(bytes) => {
            *out = NativeValue::bytes(bytes, heap);
            0
        }
        Err(err) => builtin_runtime_error(out, heap, err),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_crypto_constant_time_eq(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "crypto.constant_time_eq expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(left_value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "crypto.constant_time_eq expects Bytes arguments");
    };
    let Some(right_value) = args.get(1).and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "crypto.constant_time_eq expects Bytes arguments");
    };
    let left = match left_value {
        Value::Bytes(bytes) => bytes,
        _ => {
            return builtin_runtime_error(
                out,
                heap,
                "crypto.constant_time_eq expects Bytes arguments",
            );
        }
    };
    let right = match right_value {
        Value::Bytes(bytes) => bytes,
        _ => {
            return builtin_runtime_error(
                out,
                heap,
                "crypto.constant_time_eq expects Bytes arguments",
            );
        }
    };
    *out = NativeValue::bool(crate::runtime_capabilities::crypto_constant_time_eq(
        &left, &right,
    ));
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_serve(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap_ptr = heap;
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let Some(heap_ref) = (unsafe { heap_ptr.as_ref() }) else {
        return 2;
    };
    if len == 0 {
        let Some(heap_mut) = (unsafe { heap_ptr.as_mut() }) else {
            return 2;
        };
        return builtin_runtime_error(out, heap_mut, "serve expects a port number");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let Some(value) = args.get(0) else {
        let Some(heap_mut) = (unsafe { heap_ptr.as_mut() }) else {
            return 2;
        };
        return builtin_runtime_error(out, heap_mut, "serve expects a port number");
    };
    let Some(value) = value.to_value(heap_ref) else {
        let Some(heap_mut) = (unsafe { heap_ptr.as_mut() }) else {
            return 2;
        };
        return builtin_runtime_error(out, heap_mut, "serve expects a port number");
    };
    let port = match value.unboxed() {
        Value::Int(v) => v,
        Value::Float(v) => v as i64,
        Value::String(s) => s.parse::<i64>().unwrap_or(0),
        _ => {
            let Some(heap_mut) = (unsafe { heap_ptr.as_mut() }) else {
                return 2;
            };
            return builtin_runtime_error(out, heap_mut, "serve expects a port number");
        }
    };
    let Some(vm) = current_vm() else {
        let Some(heap_mut) = (unsafe { heap_ptr.as_mut() }) else {
            return 2;
        };
        return builtin_runtime_error(out, heap_mut, "serve requires native runtime context");
    };
    match vm.eval_serve_native_inner(port) {
        Ok(_) => {
            *out = NativeValue::unit();
            0
        }
        Err(err) => {
            let Some(heap_mut) = (unsafe { heap_ptr.as_mut() }) else {
                return 2;
            };
            builtin_runtime_error(out, heap_mut, super::render_native_error(err))
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_builtin_assert(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    if len == 0 {
        return builtin_runtime_error(out, heap, "assert expects a Bool as the first argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "assert expects a Bool as the first argument");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "assert expects a Bool as the first argument");
    };
    let cond = match value {
        Value::Bool(value) => value,
        _ => {
            return builtin_runtime_error(out, heap, "assert expects a Bool as the first argument");
        }
    };
    if cond {
        *out = NativeValue::int(0);
        return 0;
    }
    let message = args
        .get(1)
        .and_then(|value| value.to_value(heap_ref))
        .map(|val| val.to_string_value())
        .unwrap_or_else(|| "assertion failed".to_string());
    builtin_runtime_error(out, heap, format!("assert failed: {message}"))
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_config_get(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    if len < 2 {
        return builtin_runtime_error(out, heap, "config.get expects config and field");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(config_val) = args.get(0) else {
        return builtin_runtime_error(out, heap, "config.get expects config and field");
    };
    let Some(field_val) = args.get(1) else {
        return builtin_runtime_error(out, heap, "config.get expects config and field");
    };
    let Some(config_val) = config_val.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "config.get expects config and field");
    };
    let Some(field_val) = field_val.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "config.get expects config and field");
    };
    let config = match config_val {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "config.get expects config and field"),
    };
    let field = match field_val {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "config.get expects config and field"),
    };
    if !heap.has_config(&config) {
        return builtin_runtime_error(out, heap, format!("unknown config {config}"));
    }
    let Some(value) = heap.config_field(&config, &field) else {
        return builtin_runtime_error(out, heap, format!("unknown config field {config}.{field}"));
    };
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "config value unsupported");
    };
    *out = native;
    0
}

fn task_arg_from_native<'a>(
    heap: &'a NativeHeap,
    value: &NativeValue,
) -> Option<(&'a TaskValue, u64)> {
    if value.tag != NativeTag::Heap {
        return None;
    }
    let handle = value.payload;
    match heap.get(handle)? {
        HeapValue::Task(task) => Some((task, handle)),
        _ => None,
    }
}

fn task_arg_from_native_mut<'a>(
    heap: &'a mut NativeHeap,
    value: &NativeValue,
) -> Option<(&'a mut TaskValue, u64)> {
    if value.tag != NativeTag::Heap {
        return None;
    }
    let handle = value.payload;
    match heap.get_mut(handle)? {
        HeapValue::Task(task) => Some((task, handle)),
        _ => None,
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_task_id(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len == 0 {
        return builtin_runtime_error(out, heap, "task.id expects a Task argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "task.id expects a Task argument");
    };
    let Some((task, handle)) = task_arg_from_native(heap, value) else {
        return builtin_runtime_error(out, heap, "task.id expects a Task argument");
    };
    let id = if task.id == 0 { handle } else { task.id };
    *out = NativeValue::string(format!("task-{id}"), heap);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_task_done(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len == 0 {
        return builtin_runtime_error(out, heap, "task.done expects a Task argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "task.done expects a Task argument");
    };
    let Some((task, _handle)) = task_arg_from_native(heap, value) else {
        return builtin_runtime_error(out, heap, "task.done expects a Task argument");
    };
    *out = NativeValue::bool(task.done);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_task_cancel(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len == 0 {
        return builtin_runtime_error(out, heap, "task.cancel expects a Task argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "task.cancel expects a Task argument");
    };
    let Some((task, _handle)) = task_arg_from_native_mut(heap, value) else {
        return builtin_runtime_error(out, heap, "task.cancel expects a Task argument");
    };
    let cancelled = if task.done || task.cancelled {
        false
    } else {
        task.cancelled = true;
        true
    };
    *out = NativeValue::bool(cancelled);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_json_encode(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    if len == 0 {
        return builtin_runtime_error(out, heap, "json.encode expects a value");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "json.encode expects a value");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "json.encode expects a value");
    };
    let json = value_to_json(&value);
    let encoded = rt_json::encode(&json);
    *out = NativeValue::string(encoded, heap);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_json_decode(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    if len == 0 {
        return builtin_runtime_error(out, heap, "json.decode expects a string argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "json.decode expects a string argument");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "json.decode expects a string argument");
    };
    let text = match value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "json.decode expects a string argument"),
    };
    let json = match rt_json::decode(&text) {
        Ok(json) => json,
        Err(msg) => return builtin_runtime_error(out, heap, format!("invalid json: {msg}")),
    };
    let value = json_to_value(&json);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "json.decode result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_json_is_valid(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len == 0 {
        return builtin_runtime_error(out, heap, "json.is_valid expects a string argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "json.is_valid expects a string argument");
    };
    let text = match value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "json.is_valid expects a string argument"),
    };
    *out = NativeValue::bool(rt_json::decode(&text).is_ok());
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_html_text(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "html.text expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "html.text expects a String");
    };
    let Value::String(text) = value else {
        return builtin_runtime_error(out, heap, "html.text expects a String");
    };
    let value = Value::Html(HtmlNode::Text(text));
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "html.text result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_html_raw(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "html.raw expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "html.raw expects a String");
    };
    let Value::String(text) = value else {
        return builtin_runtime_error(out, heap, "html.raw expects a String");
    };
    let value = Value::Html(HtmlNode::Raw(text));
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "html.raw result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_html_node(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 3 {
        return builtin_runtime_error(out, heap, "html.node expects 3 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;

    let Some(tag_value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "html.node expects a String tag");
    };
    let Value::String(tag) = tag_value else {
        return builtin_runtime_error(out, heap, "html.node expects a String tag");
    };

    let Some(attrs_value) = args.get(1).and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "html.node expects attrs as Map<String, String>");
    };
    let attrs = match attrs_value {
        Value::Map(map) => {
            let mut attrs = HashMap::with_capacity(map.len());
            for (key, value) in Arc::unwrap_or_clone(map) {
                let Value::String(text) = value else {
                    return builtin_runtime_error(
                        out,
                        heap,
                        "html.node attrs must be Map<String, String>",
                    );
                };
                attrs.insert(key, text);
            }
            attrs
        }
        _ => {
            return builtin_runtime_error(
                out,
                heap,
                "html.node expects attrs as Map<String, String>",
            );
        }
    };

    let Some(children_value) = args.get(2).and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "html.node expects children as List<Html>");
    };
    let children = match children_value {
        Value::List(items) => {
            let mut children = Vec::with_capacity(items.len());
            for item in items.to_vec() {
                match item {
                    Value::Html(node) => children.push(node),
                    Value::String(text) => children.push(HtmlNode::Text(text)),
                    Value::List(subitems) => {
                        for subitem in subitems.to_vec() {
                            match subitem {
                                Value::Html(node) => children.push(node),
                                Value::String(text) => children.push(HtmlNode::Text(text)),
                                _ => {
                                    return builtin_runtime_error(
                                        out,
                                        heap,
                                        "html.node children must be Html or String",
                                    );
                                }
                            }
                        }
                    }
                    _ => {
                        return builtin_runtime_error(
                            out,
                            heap,
                            "html.node children must be Html or String",
                        );
                    }
                }
            }
            children
        }
        _ => {
            return builtin_runtime_error(out, heap, "html.node expects children as List<Html>");
        }
    };

    let value = Value::Html(HtmlNode::Element {
        tag,
        attrs,
        children,
    });
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "html.node result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_html_render(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "html.render expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "html.render expects an Html value");
    };
    let Value::Html(node) = value else {
        return builtin_runtime_error(out, heap, "html.render expects an Html value");
    };
    *out = NativeValue::string(node.render_to_string(), heap);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_svg_inline(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "svg.inline expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.first().and_then(|arg| arg.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "svg.inline expects a String path");
    };
    let Value::String(path) = value else {
        return builtin_runtime_error(out, heap, "svg.inline expects a String path");
    };
    let svg = match crate::runtime_svg::load_svg_inline(&path) {
        Ok(svg) => svg,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::Html(HtmlNode::Raw(svg));
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "svg.inline result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_validate_struct(
    heap: *mut NativeHeap,
    name_handle: u64,
    pairs: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let Some(name_value) = heap.get(name_handle) else {
        return builtin_runtime_error(out, heap, "invalid struct name");
    };
    let HeapValue::String(type_name) = name_value else {
        return builtin_runtime_error(out, heap, "invalid struct name");
    };
    let Some(type_info) = heap.type_info(type_name) else {
        return builtin_runtime_error(out, heap, "unknown struct type");
    };

    if len == 0 {
        *out = NativeValue::int(0);
        return 0;
    }
    let pairs = unsafe { std::slice::from_raw_parts(pairs, len as usize * 2) };
    let heap_ref: &NativeHeap = heap;
    for idx in 0..len as usize {
        let key_val = pairs[idx * 2];
        let value_val = pairs[idx * 2 + 1];
        // Read the field name in place: converting it to a `Value` allocated a String per field
        // on every struct construction.
        let key_text = if key_val.tag == NativeTag::Heap {
            heap_ref.get(key_val.payload)
        } else {
            None
        };
        let Some(HeapValue::String(key_value)) = key_text else {
            return builtin_runtime_error(out, heap, "struct field names must be strings");
        };
        let Some(field_info) = type_info
            .fields
            .iter()
            .find(|field| field.name == *key_value)
        else {
            let message = format!("unknown field {}.{}", type_info.name, key_value);
            return builtin_runtime_error(out, heap, message);
        };
        if native_value_matches(heap_ref, value_val, &field_info.ty) {
            continue;
        }
        let path = format!("{}.{}", type_info.name, key_value);
        let checked = match validate_list_tail(heap_ref, value_val, &field_info.ty, &path) {
            Some(result) => result,
            None => {
                let Some(value) = value_val.to_value(heap_ref) else {
                    return builtin_runtime_error(out, heap, "invalid field value");
                };
                validate_value(&value, &field_info.ty, &path)
            }
        };
        match checked {
            ValidateResult::Ok => {}
            ValidateResult::Error(err_value) => {
                let Some(native) = NativeValue::from_value(&err_value, heap) else {
                    return builtin_runtime_error(out, heap, "validation error");
                };
                *out = native;
                return 1;
            }
            ValidateResult::Runtime(message) => {
                return builtin_runtime_error(out, heap, message);
            }
        }
    }

    *out = NativeValue::int(0);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_db_exec(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    if len == 0 || len > 2 {
        return builtin_runtime_error(out, heap, "db.exec expects 1 or 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "db.exec expects a SQL string");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "db.exec expects a SQL string");
    };
    let sql = match value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "db.exec expects a SQL string"),
    };
    let params = if len > 1 {
        let Some(params_value) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
            return builtin_runtime_error(out, heap, "db.exec params must be a list");
        };
        match params_value {
            Value::List(items) => items,
            _ => return builtin_runtime_error(out, heap, "db.exec params must be a list"),
        }
    } else {
        ListValue::default()
    };
    let pool_size = match db_pool_size(heap) {
        Ok(size) => size,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let url = match db_url() {
        Ok(url) => url,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let db = match heap.db_mut(url, pool_size) {
        Ok(db) => db,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    if let Err(err) = db.exec_params(&sql, &params) {
        return builtin_runtime_error(out, heap, err);
    }
    *out = NativeValue::int(0);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_db_query(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    if len == 0 || len > 2 {
        return builtin_runtime_error(out, heap, "db.query expects 1 or 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "db.query expects a SQL string");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "db.query expects a SQL string");
    };
    let sql = match value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "db.query expects a SQL string"),
    };
    let params = if len > 1 {
        let Some(params_value) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
            return builtin_runtime_error(out, heap, "db.query params must be a list");
        };
        match params_value {
            Value::List(items) => items,
            _ => return builtin_runtime_error(out, heap, "db.query params must be a list"),
        }
    } else {
        ListValue::default()
    };
    let pool_size = match db_pool_size(heap) {
        Ok(size) => size,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let url = match db_url() {
        Ok(url) => url,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let db = match heap.db_mut(url, pool_size) {
        Ok(db) => db,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let rows = match db.query_params(&sql, &params) {
        Ok(rows) => rows,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let list: Vec<Value> = rows.into_iter().map(Value::map).collect();
    let value = Value::list(list);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "db.query result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_db_one(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };

    if len == 0 || len > 2 {
        return builtin_runtime_error(out, heap, "db.one expects 1 or 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "db.one expects a SQL string");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "db.one expects a SQL string");
    };
    let sql = match value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "db.one expects a SQL string"),
    };
    let params = if len > 1 {
        let Some(params_value) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
            return builtin_runtime_error(out, heap, "db.one params must be a list");
        };
        match params_value {
            Value::List(items) => items,
            _ => return builtin_runtime_error(out, heap, "db.one params must be a list"),
        }
    } else {
        ListValue::default()
    };
    let pool_size = match db_pool_size(heap) {
        Ok(size) => size,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let url = match db_url() {
        Ok(url) => url,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let db = match heap.db_mut(url, pool_size) {
        Ok(db) => db,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let rows = match db.query_params(&sql, &params) {
        Ok(rows) => rows,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    if let Some(row) = rows.into_iter().next() {
        let value = Value::map(row);
        let Some(native) = NativeValue::from_value(&value, heap) else {
            return builtin_runtime_error(out, heap, "db.one result unsupported");
        };
        *out = native;
        0
    } else {
        *out = NativeValue::null();
        0
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_db_from(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "db.from expects a table name");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(value) = args.get(0) else {
        return builtin_runtime_error(out, heap, "db.from expects a table name");
    };
    let Some(value) = value.to_value(heap_ref) else {
        return builtin_runtime_error(out, heap, "db.from expects a table name");
    };
    let table = match value {
        Value::String(text) => text,
        _ => return builtin_runtime_error(out, heap, "db.from expects a table name"),
    };
    let query = match crate::db::Query::new(table) {
        Ok(query) => query,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::Query(query);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "db.from result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_db_tx_begin(
    heap: *mut NativeHeap,
    _args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 0 {
        return builtin_runtime_error(out, heap, "db.tx_begin expects no arguments");
    }
    let pool_size = match db_pool_size(heap) {
        Ok(size) => size,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let url = match db_url() {
        Ok(url) => url,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    if let Err(err) = heap.begin_db_transaction(url, pool_size) {
        return builtin_runtime_error(out, heap, err);
    }
    *out = NativeValue::int(0);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_db_tx_commit(
    heap: *mut NativeHeap,
    _args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 0 {
        return builtin_runtime_error(out, heap, "db.tx_commit expects no arguments");
    }
    if let Err(err) = heap.commit_db_transaction() {
        let _ = heap.rollback_db_transaction();
        return builtin_runtime_error(out, heap, err);
    }
    *out = NativeValue::int(0);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_db_tx_rollback(
    heap: *mut NativeHeap,
    _args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 0 {
        return builtin_runtime_error(out, heap, "db.tx_rollback expects no arguments");
    }
    if let Err(err) = heap.rollback_db_transaction() {
        return builtin_runtime_error(out, heap, err);
    }
    *out = NativeValue::int(0);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_select(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "query.select expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.select expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.select expects a Query");
    };
    let Some(cols_val) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.select expects a list of strings");
    };
    let Value::List(items) = cols_val else {
        return builtin_runtime_error(out, heap, "query.select expects a list of strings");
    };
    let mut columns = Vec::with_capacity(items.len());
    for item in items.to_vec() {
        match item {
            Value::String(text) => columns.push(text),
            _ => {
                return builtin_runtime_error(out, heap, "query.select expects a list of strings");
            }
        }
    }
    let next = match query.select(columns) {
        Ok(next) => next,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::Query(next);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.select result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_where(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 4 {
        return builtin_runtime_error(out, heap, "query.where expects 4 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.where expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.where expects a Query");
    };
    let Some(column_val) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.where expects a column string");
    };
    let Value::String(column) = column_val else {
        return builtin_runtime_error(out, heap, "query.where expects a column string");
    };
    let Some(op_val) = args.get(2).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.where expects an operator string");
    };
    let Value::String(op) = op_val else {
        return builtin_runtime_error(out, heap, "query.where expects an operator string");
    };
    let Some(value) = args.get(3).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.where expects a value");
    };
    let next = match query.where_clause(column, op, value) {
        Ok(next) => next,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::Query(next);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.where result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_order_by(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 3 {
        return builtin_runtime_error(out, heap, "query.order_by expects 3 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.order_by expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.order_by expects a Query");
    };
    let Some(column_val) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.order_by expects a column string");
    };
    let Value::String(column) = column_val else {
        return builtin_runtime_error(out, heap, "query.order_by expects a column string");
    };
    let Some(dir_val) = args.get(2).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.order_by expects a direction string");
    };
    let Value::String(dir) = dir_val else {
        return builtin_runtime_error(out, heap, "query.order_by expects a direction string");
    };
    let next = match query.order_by(column, dir) {
        Ok(next) => next,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::Query(next);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.order_by result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_limit(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "query.limit expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.limit expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.limit expects a Query");
    };
    let Some(limit_val) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.limit expects an Int");
    };
    let limit = match limit_val {
        Value::Int(v) => v,
        Value::Float(v) => v as i64,
        _ => return builtin_runtime_error(out, heap, "query.limit expects an Int"),
    };
    let next = match query.limit(limit) {
        Ok(next) => next,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::Query(next);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.limit result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_insert(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "query.insert expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.insert expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.insert expects a Query");
    };
    let Some(value) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.insert expects a struct");
    };
    let next = match query.insert_struct(value) {
        Ok(next) => next,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::Query(next);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.insert result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_upsert(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "query.upsert expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.upsert expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.upsert expects a Query");
    };
    let Some(value) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.upsert expects a struct");
    };
    let next = match query.upsert_struct(value) {
        Ok(next) => next,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::Query(next);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.upsert result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_update(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 3 {
        return builtin_runtime_error(out, heap, "query.update expects 3 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.update expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.update expects a Query");
    };
    let Some(column_val) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.update expects a column string");
    };
    let Value::String(column) = column_val else {
        return builtin_runtime_error(out, heap, "query.update expects a column string");
    };
    let Some(value) = args.get(2).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.update expects a value");
    };
    let next = match query.update_set(column, value) {
        Ok(next) => next,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::Query(next);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.update result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_delete(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "query.delete expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.delete expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.delete expects a Query");
    };
    let next = match query.delete_rows() {
        Ok(next) => next,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::Query(next);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.delete result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_count(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "query.count expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.count expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.count expects a Query");
    };
    let count_query = match query.count() {
        Ok(next) => next,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let (sql, params) = match count_query.build_sql(None) {
        Ok(result) => result,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let pool_size = match db_pool_size(heap) {
        Ok(size) => size,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let url = match db_url() {
        Ok(url) => url,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let db = match heap.db_mut(url, pool_size) {
        Ok(db) => db,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let rows = match db.query_params(&sql, &params) {
        Ok(rows) => rows,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let count = rows
        .first()
        .and_then(|row| row.get("c"))
        .and_then(|value| match value {
            Value::Int(v) => Some(*v),
            _ => None,
        })
        .unwrap_or(0);
    *out = NativeValue::int(count);
    0
}

fn decode_query_row_typed(
    mut row: HashMap<String, Value>,
    type_name: &str,
    heap: &mut NativeHeap,
    out: &mut NativeValue,
) -> Result<Value, u8> {
    let Some(type_info) = heap.type_info(type_name) else {
        return Err(builtin_runtime_error(
            out,
            heap,
            format!("unknown typed query result type {type_name}"),
        ));
    };
    let decl_name = type_info.name.clone();
    let decl_fields = type_info.fields.clone();

    for key in row.keys() {
        if decl_fields.iter().all(|field| field.name != *key) {
            let err_value =
                validation_error_value(&format!("$.{key}"), "unknown_field", "unknown field");
            let Some(native) = NativeValue::from_value(&err_value, heap) else {
                return Err(builtin_runtime_error(out, heap, "validation error"));
            };
            *out = native;
            return Err(1);
        }
    }

    let mut fields = HashMap::with_capacity(decl_fields.len());
    for field in &decl_fields {
        let Some(value) = row.remove(&field.name) else {
            let err_value = validation_error_value(
                &format!("$.{}", field.name),
                "missing_field",
                "missing field",
            );
            let Some(native) = NativeValue::from_value(&err_value, heap) else {
                return Err(builtin_runtime_error(out, heap, "validation error"));
            };
            *out = native;
            return Err(1);
        };
        let path = format!("{decl_name}.{}", field.name);
        match validate_value(&value, &field.ty, &path) {
            ValidateResult::Ok => {}
            ValidateResult::Error(err_value) => {
                let Some(native) = NativeValue::from_value(&err_value, heap) else {
                    return Err(builtin_runtime_error(out, heap, "validation error"));
                };
                *out = native;
                return Err(1);
            }
            ValidateResult::Runtime(message) => {
                return Err(builtin_runtime_error(out, heap, message));
            }
        }
        fields.insert(field.name.clone(), value);
    }
    Ok(Value::Struct {
        name: decl_name,
        fields,
    })
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_one(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "query.one expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.one expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.one expects a Query");
    };
    let (sql, params) = match query.build_sql(Some(1)) {
        Ok(result) => result,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let pool_size = match db_pool_size(heap) {
        Ok(size) => size,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let url = match db_url() {
        Ok(url) => url,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let db = match heap.db_mut(url, pool_size) {
        Ok(db) => db,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let rows = match db.query_params(&sql, &params) {
        Ok(rows) => rows,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    if let Some(row) = rows.into_iter().next() {
        let value = Value::map(row);
        let Some(native) = NativeValue::from_value(&value, heap) else {
            return builtin_runtime_error(out, heap, "query.one result unsupported");
        };
        *out = native;
    } else {
        *out = NativeValue::null();
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_one_typed(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "query.one_typed expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.one_typed expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.one_typed expects a Query");
    };
    let Some(type_name_val) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.one_typed expects a type name string");
    };
    let Value::String(type_name) = type_name_val else {
        return builtin_runtime_error(out, heap, "query.one_typed expects a type name string");
    };
    let (sql, params) = match query.build_sql(Some(1)) {
        Ok(result) => result,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let pool_size = match db_pool_size(heap) {
        Ok(size) => size,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let url = match db_url() {
        Ok(url) => url,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let db = match heap.db_mut(url, pool_size) {
        Ok(db) => db,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let rows = match db.query_params(&sql, &params) {
        Ok(rows) => rows,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    if let Some(row) = rows.into_iter().next() {
        let value = match decode_query_row_typed(row, &type_name, heap, out) {
            Ok(value) => value,
            Err(status) => return status,
        };
        let Some(native) = NativeValue::from_value(&value, heap) else {
            return builtin_runtime_error(out, heap, "query.one_typed result unsupported");
        };
        *out = native;
    } else {
        *out = NativeValue::null();
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_all(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "query.all expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.all expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.all expects a Query");
    };
    let (sql, params) = match query.build_sql(None) {
        Ok(result) => result,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let pool_size = match db_pool_size(heap) {
        Ok(size) => size,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let url = match db_url() {
        Ok(url) => url,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let db = match heap.db_mut(url, pool_size) {
        Ok(db) => db,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let rows = match db.query_params(&sql, &params) {
        Ok(rows) => rows,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let list: Vec<Value> = rows.into_iter().map(Value::map).collect();
    let value = Value::list(list);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.all result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_all_typed(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 2 {
        return builtin_runtime_error(out, heap, "query.all_typed expects 2 arguments");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.all_typed expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.all_typed expects a Query");
    };
    let Some(type_name_val) = args.get(1).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.all_typed expects a type name string");
    };
    let Value::String(type_name) = type_name_val else {
        return builtin_runtime_error(out, heap, "query.all_typed expects a type name string");
    };
    let (sql, params) = match query.build_sql(None) {
        Ok(result) => result,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let pool_size = match db_pool_size(heap) {
        Ok(size) => size,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let url = match db_url() {
        Ok(url) => url,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let db = match heap.db_mut(url, pool_size) {
        Ok(db) => db,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let rows = match db.query_params(&sql, &params) {
        Ok(rows) => rows,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let mut list = Vec::with_capacity(rows.len());
    for row in rows {
        let value = match decode_query_row_typed(row, &type_name, heap, out) {
            Ok(value) => value,
            Err(status) => return status,
        };
        list.push(value);
    }
    let value = Value::list(list);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.all_typed result unsupported");
    };
    *out = native;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_exec(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "query.exec expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.exec expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.exec expects a Query");
    };
    let (sql, params) = match query.build_sql(None) {
        Ok(result) => result,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let pool_size = match db_pool_size(heap) {
        Ok(size) => size,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let url = match db_url() {
        Ok(url) => url,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let db = match heap.db_mut(url, pool_size) {
        Ok(db) => db,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    if let Err(err) = db.exec_params(&sql, &params) {
        return builtin_runtime_error(out, heap, err);
    }
    *out = NativeValue::int(0);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_sql(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "query.sql expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.sql expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.sql expects a Query");
    };
    let sql = match query.sql() {
        Ok(sql) => sql,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    *out = NativeValue::string(sql, heap);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_query_params(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    len: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    if len != 1 {
        return builtin_runtime_error(out, heap, "query.params expects 1 argument");
    }
    let args = unsafe { std::slice::from_raw_parts(args, len as usize) };
    let heap_ref: &NativeHeap = heap;
    let Some(query_val) = args.get(0).and_then(|v| v.to_value(heap_ref)) else {
        return builtin_runtime_error(out, heap, "query.params expects a Query");
    };
    let Value::Query(query) = query_val else {
        return builtin_runtime_error(out, heap, "query.params expects a Query");
    };
    let params = match query.params() {
        Ok(params) => params,
        Err(err) => return builtin_runtime_error(out, heap, err),
    };
    let value = Value::list(params);
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "query.params result unsupported");
    };
    *out = native;
    0
}

fn entry_signature<M: Module>(module: &mut M) -> cranelift_codegen::ir::Signature {
    let pointer_ty = module.target_config().pointer_type();
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(pointer_ty));
    signature.params.push(AbiParam::new(pointer_ty));
    signature.params.push(AbiParam::new(pointer_ty));
    signature.returns.push(AbiParam::new(types::I8));
    signature
}

fn compile_function<M: Module>(
    module: &mut M,
    hostcalls: &HostCalls,
    program: &IrProgram,
    name: &str,
    func: &Function,
    param_types: &[JitType],
    linkage: Linkage,
    heap: &mut NativeHeap,
    state: &mut CompileState,
    pending: &mut Vec<PendingCompiled>,
) -> Option<FuncId> {
    let ret = if let Some(ret) = func.ret.as_ref() {
        match return_kind(ret, program) {
            Some(kind) => kind,
            None => jit_fail!(
                func,
                None::<usize>,
                None::<&Instr>,
                "unsupported return type"
            ),
        }
    } else {
        ReturnKind::Value
    };
    if func.code.is_empty() {
        jit_fail!(func, None::<usize>, None::<&Instr>, "empty function body");
    }
    if func.params.len() != param_types.len() {
        jit_fail!(
            func,
            None::<usize>,
            None::<&Instr>,
            "parameter arity mismatch"
        );
    }
    if std::env::var("FUSE_NATIVE_DEBUG").is_ok() {
        let debug_func = std::env::var("FUSE_NATIVE_DEBUG_FUNC").ok();
        if debug_func.as_deref().map_or(true, |name| name == func.name) {
            eprintln!("native compile {} code:", func.name);
            for (idx, instr) in func.code.iter().enumerate() {
                eprintln!("  {idx}: {instr:?}");
            }
        }
    }

    let (key, id) = match state.ensure_declared(module, name, param_types, linkage) {
        Ok(result) => result,
        Err(reason) => jit_fail!(func, None::<usize>, None::<&Instr>, reason),
    };
    if state.compiled.contains(&key) {
        return Some(id);
    }
    if state.in_progress.contains(&key) {
        return Some(id);
    }
    state.in_progress.insert(key.clone());

    let starts = match block_starts(&func.code) {
        Some(starts) => starts,
        None => jit_fail!(func, None::<usize>, None::<&Instr>, "invalid control flow"),
    };
    let (local_types, entry_stacks, reachable) =
        match analyze_types(func, param_types, &starts, program) {
            Some(result) => result,
            None => jit_fail!(func, None::<usize>, None::<&Instr>, "type analysis failed"),
        };
    let mut ctx = module.make_context();
    let pointer_ty = module.target_config().pointer_type();
    ctx.func.signature = entry_signature(module);
    let mut builder_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);

    let blocks: Vec<_> = starts.iter().map(|_| builder.create_block()).collect();
    let mut block_for_start = HashMap::new();
    for (idx, start) in starts.iter().enumerate() {
        block_for_start.insert(*start, idx);
    }

    for (idx, block) in blocks.iter().enumerate() {
        if idx == 0 {
            continue;
        }
        if let Some(stack_types) = entry_stacks.get(idx) {
            for kind in stack_types {
                builder.append_block_param(*block, clif_type(kind, pointer_ty));
            }
        }
    }

    builder.switch_to_block(blocks[0]);
    builder.append_block_params_for_function_params(blocks[0]);
    let args_ptr = builder.block_params(blocks[0])[0];
    let out_ptr = builder.block_params(blocks[0])[1];
    let heap_ptr = builder.block_params(blocks[0])[2];
    let ctx_dynamic = DynamicOpContext {
        hostcall: hostcalls.dynamic_op,
        pointer_ty,
        heap_ptr,
        out_ptr,
    };

    let mut locals = Vec::with_capacity(func.locals);
    let mut local_value_slots: Vec<Option<cranelift_codegen::ir::StackSlot>> =
        vec![None; func.locals];
    for slot in 0..func.locals {
        let kind = *local_types.get(slot)?;
        let local_ty = clif_type(&kind, pointer_ty);
        let var = builder.declare_var(local_ty);
        if kind == JitType::Value {
            let slot_id = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                NATIVE_VALUE_SIZE as u32,
                NATIVE_VALUE_ALIGN_SHIFT,
            ));
            local_value_slots[slot] = Some(slot_id);
            let ptr = builder.ins().stack_addr(pointer_ty, slot_id, 0);
            if slot < func.params.len() {
                let slot_idx = i32::try_from(slot).ok()?;
                let base = slot_idx.checked_mul(NATIVE_VALUE_SIZE)?;
                let tag = builder
                    .ins()
                    .load(types::I64, MemFlags::new(), args_ptr, base);
                let payload = builder.ins().load(
                    types::I64,
                    MemFlags::new(),
                    args_ptr,
                    base + NATIVE_VALUE_PAYLOAD_OFFSET,
                );
                builder.ins().store(MemFlags::new(), tag, ptr, 0);
                builder
                    .ins()
                    .store(MemFlags::new(), payload, ptr, NATIVE_VALUE_PAYLOAD_OFFSET);
            } else {
                let tag = builder.ins().iconst(types::I64, NativeTag::Null as i64);
                let payload = builder.ins().iconst(types::I64, 0);
                builder.ins().store(MemFlags::new(), tag, ptr, 0);
                builder
                    .ins()
                    .store(MemFlags::new(), payload, ptr, NATIVE_VALUE_PAYLOAD_OFFSET);
            }
            builder.def_var(var, ptr);
        } else {
            let init = if slot < func.params.len() {
                let slot = i32::try_from(slot).ok()?;
                let offset = slot
                    .checked_mul(NATIVE_VALUE_SIZE)?
                    .checked_add(NATIVE_VALUE_PAYLOAD_OFFSET)?;
                builder
                    .ins()
                    .load(local_ty, MemFlags::new(), args_ptr, offset)
            } else if local_ty == types::F64 {
                builder.ins().f64const(0.0)
            } else {
                builder.ins().iconst(types::I64, 0)
            };
            builder.def_var(var, init);
        }
        locals.push(var);
    }

    for (block_idx, start) in starts.iter().enumerate() {
        let block = blocks[block_idx];
        if block_idx != 0 {
            builder.switch_to_block(block);
        }
        // Code after `break`, `continue` or `return` has no predecessors and no entry stack.
        if !*reachable.get(block_idx)? {
            builder.ins().trap(TrapCode::user(1)?);
            continue;
        }
        let end = if block_idx + 1 < starts.len() {
            starts[block_idx + 1]
        } else {
            func.code.len()
        };
        let mut stack: Vec<StackValue> = Vec::new();
        if let Some(stack_types) = entry_stacks.get(block_idx) {
            if !stack_types.is_empty() {
                let params = builder.block_params(block);
                let offset = if block_idx == 0 { 3 } else { 0 };
                for (idx, kind) in stack_types.iter().enumerate() {
                    let value = params.get(offset + idx).copied()?;
                    stack.push(StackValue { value, kind: *kind });
                }
            }
        }
        let mut terminated = false;
        for ip in *start..end {
            match &func.code[ip] {
                Instr::Push(Const::Unit) => {
                    stack.push(StackValue {
                        value: builder.ins().iconst(types::I64, 0),
                        kind: JitType::Unit,
                    });
                }
                Instr::Push(Const::Int(v)) => {
                    stack.push(StackValue {
                        value: builder.ins().iconst(types::I64, *v),
                        kind: JitType::Int,
                    });
                }
                Instr::Push(Const::Bool(v)) => {
                    stack.push(StackValue {
                        value: builder.ins().iconst(types::I64, if *v { 1 } else { 0 }),
                        kind: JitType::Bool,
                    });
                }
                Instr::Push(Const::Float(v)) => {
                    stack.push(StackValue {
                        value: builder.ins().f64const(*v),
                        kind: JitType::Float,
                    });
                }
                Instr::Push(Const::Null) => {
                    stack.push(StackValue {
                        value: builder.ins().iconst(types::I64, 0),
                        kind: JitType::Null,
                    });
                }
                Instr::Push(Const::String(value)) => {
                    let handle = NativeValue::intern_string(value.clone(), heap).payload;
                    stack.push(StackValue {
                        value: builder.ins().iconst(types::I64, handle as i64),
                        kind: JitType::Heap,
                    });
                }
                Instr::MakeList { len } => {
                    let mut items = Vec::with_capacity(*len);
                    for _ in 0..*len {
                        items.push(stack.pop()?);
                    }
                    items.reverse();
                    let count = u32::try_from(items.len()).ok()?;
                    let base = if count == 0 {
                        builder.ins().iconst(pointer_ty, 0)
                    } else {
                        let slot_size = count.checked_mul(NATIVE_VALUE_SIZE as u32)?;
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            slot_size,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                        for (idx, item) in items.into_iter().enumerate() {
                            let offset = i32::try_from(idx).ok()?.checked_mul(NATIVE_VALUE_SIZE)?;
                            store_native_value(&mut builder, base, offset, item)?;
                        }
                        base
                    };
                    let len_val = builder.ins().iconst(types::I64, count as i64);
                    let func_ref = module.declare_func_in_func(hostcalls.make_list, builder.func);
                    let call = builder.ins().call(func_ref, &[heap_ptr, base, len_val]);
                    let handle = builder.inst_results(call)[0];
                    stack.push(StackValue {
                        value: handle,
                        kind: JitType::Heap,
                    });
                }
                Instr::MakeMap { len } => {
                    let mut pairs = Vec::with_capacity(*len);
                    for _ in 0..*len {
                        let value = stack.pop()?;
                        let key = stack.pop()?;
                        pairs.push((key, value));
                    }
                    pairs.reverse();
                    let count = u32::try_from(pairs.len()).ok()?;
                    let base = if count == 0 {
                        builder.ins().iconst(pointer_ty, 0)
                    } else {
                        let slot_size = count
                            .checked_mul(2)?
                            .checked_mul(NATIVE_VALUE_SIZE as u32)?;
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            slot_size,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                        for (idx, (key, value)) in pairs.into_iter().enumerate() {
                            let pair_idx = i32::try_from(idx).ok()?.checked_mul(2)?;
                            let key_offset = pair_idx.checked_mul(NATIVE_VALUE_SIZE)?;
                            let value_offset = key_offset.checked_add(NATIVE_VALUE_SIZE)?;
                            store_native_value(&mut builder, base, key_offset, key)?;
                            store_native_value(&mut builder, base, value_offset, value)?;
                        }
                        base
                    };
                    let len_val = builder.ins().iconst(types::I64, count as i64);
                    let func_ref = module.declare_func_in_func(hostcalls.make_map, builder.func);
                    let call = builder.ins().call(func_ref, &[heap_ptr, base, len_val]);
                    let handle = builder.inst_results(call)[0];
                    stack.push(StackValue {
                        value: handle,
                        kind: JitType::Heap,
                    });
                }
                Instr::MakeStruct { name, fields } => {
                    let mut values = Vec::with_capacity(fields.len());
                    for _ in 0..fields.len() {
                        values.push(stack.pop()?);
                    }
                    values.reverse();
                    let name_handle = NativeValue::intern_string(name.clone(), heap).payload;
                    let field_handles: Vec<u64> = fields
                        .iter()
                        .map(|field| NativeValue::intern_string(field.clone(), heap).payload)
                        .collect();
                    let count = u32::try_from(field_handles.len()).ok()?;
                    let base = if count == 0 {
                        builder.ins().iconst(pointer_ty, 0)
                    } else {
                        let slot_size = count
                            .checked_mul(2)?
                            .checked_mul(NATIVE_VALUE_SIZE as u32)?;
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            slot_size,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                        for (idx, (field_handle, value)) in field_handles
                            .into_iter()
                            .zip(values.into_iter())
                            .enumerate()
                        {
                            let pair_idx = i32::try_from(idx).ok()?.checked_mul(2)?;
                            let key_offset = pair_idx.checked_mul(NATIVE_VALUE_SIZE)?;
                            let value_offset = key_offset.checked_add(NATIVE_VALUE_SIZE)?;
                            let key = StackValue {
                                value: builder.ins().iconst(types::I64, field_handle as i64),
                                kind: JitType::Heap,
                            };
                            store_native_value(&mut builder, base, key_offset, key)?;
                            store_native_value(&mut builder, base, value_offset, value)?;
                        }
                        base
                    };
                    let validate_out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let validate_out_ptr =
                        builder.ins().stack_addr(pointer_ty, validate_out_slot, 0);
                    let validate_func =
                        module.declare_func_in_func(hostcalls.validate_struct, builder.func);
                    let len_val = builder.ins().iconst(types::I64, count as i64);
                    let name_val = builder.ins().iconst(types::I64, name_handle as i64);
                    let validate_call = builder.ins().call(
                        validate_func,
                        &[heap_ptr, name_val, base, len_val, validate_out_ptr],
                    );
                    let status = builder.inst_results(validate_call)[0];
                    let ok_block = builder.create_block();
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let ok_args: [BlockArg; 0] = [];
                    let err_args = [BlockArg::Value(status), BlockArg::Value(validate_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, ok_block, &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    builder.switch_to_block(ok_block);
                    let func_ref = module.declare_func_in_func(hostcalls.make_struct, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, name_val, base, len_val]);
                    let handle = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(StackValue {
                        value: handle,
                        kind: JitType::Struct,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    builder.ins().jump(blocks[ok_idx], &ok_args);
                    terminated = true;
                    break;
                }
                Instr::MakeEnum {
                    name,
                    variant,
                    argc,
                } => {
                    let mut payload = Vec::with_capacity(*argc);
                    for _ in 0..*argc {
                        payload.push(stack.pop()?);
                    }
                    payload.reverse();
                    let name_handle = NativeValue::intern_string(name.clone(), heap).payload;
                    let variant_handle = NativeValue::intern_string(variant.clone(), heap).payload;
                    let count = u32::try_from(payload.len()).ok()?;
                    let base = if count == 0 {
                        builder.ins().iconst(pointer_ty, 0)
                    } else {
                        let slot_size = count.checked_mul(NATIVE_VALUE_SIZE as u32)?;
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            slot_size,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                        for (idx, item) in payload.into_iter().enumerate() {
                            let offset = i32::try_from(idx).ok()?.checked_mul(NATIVE_VALUE_SIZE)?;
                            store_native_value(&mut builder, base, offset, item)?;
                        }
                        base
                    };
                    let name_val = builder.ins().iconst(types::I64, name_handle as i64);
                    let variant_val = builder.ins().iconst(types::I64, variant_handle as i64);
                    let len_val = builder.ins().iconst(types::I64, count as i64);
                    let func_ref = module.declare_func_in_func(hostcalls.make_enum, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, name_val, variant_val, base, len_val]);
                    let handle = builder.inst_results(call)[0];
                    stack.push(StackValue {
                        value: handle,
                        kind: JitType::Enum,
                    });
                }
                Instr::MakeBox => {
                    let value = stack.pop()?;
                    if value.kind == JitType::Boxed {
                        stack.push(value);
                    } else {
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            NATIVE_VALUE_SIZE as u32,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                        store_native_value(&mut builder, base, 0, value)?;
                        let func_ref =
                            module.declare_func_in_func(hostcalls.make_box, builder.func);
                        let call = builder.ins().call(func_ref, &[heap_ptr, base]);
                        let handle = builder.inst_results(call)[0];
                        stack.push(StackValue {
                            value: handle,
                            kind: JitType::Boxed,
                        });
                    }
                }
                Instr::WriteThrough => {
                    let current = stack.pop()?;
                    let value = stack.pop()?;
                    match write_through_kind(current.kind, value.kind) {
                        None => stack.push(value),
                        Some(kind) => {
                            let slot_data = StackSlotData::new(
                                StackSlotKind::ExplicitSlot,
                                NATIVE_VALUE_SIZE as u32,
                                NATIVE_VALUE_ALIGN_SHIFT,
                            );
                            let current_slot = builder.create_sized_stack_slot(slot_data.clone());
                            let current_ptr = builder.ins().stack_addr(pointer_ty, current_slot, 0);
                            store_native_value(&mut builder, current_ptr, 0, current)?;
                            let value_slot = builder.create_sized_stack_slot(slot_data.clone());
                            let value_ptr = builder.ins().stack_addr(pointer_ty, value_slot, 0);
                            store_native_value(&mut builder, value_ptr, 0, value)?;
                            let out_slot = builder.create_sized_stack_slot(slot_data);
                            let out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                            let func_ref =
                                module.declare_func_in_func(hostcalls.write_through, builder.func);
                            builder
                                .ins()
                                .call(func_ref, &[heap_ptr, current_ptr, value_ptr, out_ptr]);
                            stack.push(load_call_result(&mut builder, out_ptr, kind)?);
                        }
                    }
                }
                Instr::InterpString { parts } => {
                    let mut items = Vec::with_capacity(*parts);
                    for _ in 0..*parts {
                        items.push(stack.pop()?);
                    }
                    items.reverse();
                    let count = u32::try_from(items.len()).ok()?;
                    let base = if count == 0 {
                        builder.ins().iconst(pointer_ty, 0)
                    } else {
                        let slot_size = count.checked_mul(NATIVE_VALUE_SIZE as u32)?;
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            slot_size,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                        for (idx, item) in items.into_iter().enumerate() {
                            let offset = i32::try_from(idx).ok()?.checked_mul(NATIVE_VALUE_SIZE)?;
                            store_native_value(&mut builder, base, offset, item)?;
                        }
                        base
                    };
                    let len_val = builder.ins().iconst(types::I64, count as i64);
                    let func_ref =
                        module.declare_func_in_func(hostcalls.interp_string, builder.func);
                    let call = builder.ins().call(func_ref, &[heap_ptr, base, len_val]);
                    let handle = builder.inst_results(call)[0];
                    stack.push(StackValue {
                        value: handle,
                        kind: JitType::Heap,
                    });
                }
                Instr::MatchLocal {
                    slot,
                    pat,
                    bindings,
                    jump,
                } => {
                    let local_kind = *local_types.get(*slot)?;
                    let local_var = *locals.get(*slot)?;
                    let binding_map: HashMap<&str, usize> = bindings
                        .iter()
                        .map(|(name, slot)| (name.as_str(), *slot))
                        .collect();
                    // `T?` holds `null` or a bare `T`, so `None` / `Some` test for null
                    // rather than for an enum variant, unless a user enum declares the name.
                    let optional = match &pat.kind {
                        PatternKind::Ident(ident) => Some((ident.name.as_str(), &[][..])),
                        PatternKind::EnumVariant { name, args } => {
                            Some((name.name.as_str(), args.as_slice()))
                        }
                        _ => None,
                    }
                    .filter(|(name, args)| {
                        matches!((*name, args.len()), ("None", 0) | ("Some", 0 | 1))
                    });
                    // The enums that declare the name; non-empty means the value decides.
                    let declaring: Vec<&str> = optional
                        .map(|(name, _)| {
                            program
                                .enums
                                .iter()
                                .filter(|(_, decl)| decl.variants.iter().any(|v| v.name == name))
                                .map(|(enum_name, _)| enum_name.as_str())
                                .collect()
                        })
                        .unwrap_or_default();
                    match &pat.kind {
                        _ if optional.is_some() && !declaring.is_empty() => {
                            let (name, args) = optional?;
                            let ok_idx = *block_for_start.get(&(ip + 1))?;
                            let fail_idx = *block_for_start.get(jump)?;
                            let fail_args = coerce_stack_args(
                                &mut builder,
                                pointer_ty,
                                &stack,
                                entry_stacks.get(fail_idx)?,
                            )?;
                            let ok_args = coerce_stack_args(
                                &mut builder,
                                pointer_ty,
                                &stack,
                                entry_stacks.get(ok_idx)?,
                            )?;
                            let value = StackValue {
                                value: builder.use_var(local_var),
                                kind: local_kind,
                            };
                            let value_ptr = ensure_value_ptr(&mut builder, pointer_ty, value)?;
                            let variant_handle =
                                NativeValue::intern_string(name.to_string(), heap).payload;
                            let enums_handle =
                                NativeValue::intern_string(declaring.join("\n"), heap).payload;
                            let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                                StackSlotKind::ExplicitSlot,
                                NATIVE_VALUE_SIZE as u32,
                                NATIVE_VALUE_ALIGN_SHIFT,
                            ));
                            let out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                            let variant_val =
                                builder.ins().iconst(types::I64, variant_handle as i64);
                            let enums_val = builder.ins().iconst(types::I64, enums_handle as i64);
                            let nargs_val = builder.ins().iconst(types::I64, args.len() as i64);
                            let func_ref =
                                module.declare_func_in_func(hostcalls.match_optional, builder.func);
                            let call = builder.ins().call(
                                func_ref,
                                &[
                                    heap_ptr,
                                    value_ptr,
                                    variant_val,
                                    enums_val,
                                    out_ptr,
                                    nargs_val,
                                ],
                            );
                            let matched = builder.inst_results(call)[0];
                            let is_match = builder.ins().icmp_imm(IntCC::NotEqual, matched, 0);
                            let bind_block = builder.create_block();
                            builder.ins().brif(
                                is_match,
                                bind_block,
                                &[],
                                blocks[fail_idx],
                                &fail_args,
                            );
                            builder.switch_to_block(bind_block);
                            if let [inner] = args {
                                match &inner.kind {
                                    PatternKind::Wildcard => {}
                                    PatternKind::Ident(ident)
                                        if binding_map.contains_key(ident.name.as_str()) =>
                                    {
                                        let bind_slot = *binding_map.get(ident.name.as_str())?;
                                        if *local_types.get(bind_slot)? != JitType::Value {
                                            jit_fail!(
                                                func,
                                                Some(ip),
                                                Some(&func.code[ip]),
                                                "match binding type mismatch"
                                            );
                                        }
                                        let dst_ptr = builder.use_var(*locals.get(bind_slot)?);
                                        copy_native_value(&mut builder, out_ptr, dst_ptr);
                                    }
                                    _ => jit_fail!(
                                        func,
                                        Some(ip),
                                        Some(&func.code[ip]),
                                        "unsupported match arg"
                                    ),
                                }
                            }
                            builder.ins().jump(blocks[ok_idx], &ok_args);
                            terminated = true;
                            break;
                        }
                        _ if optional.is_some() => {
                            let (name, args) = optional?;
                            let ok_idx = *block_for_start.get(&(ip + 1))?;
                            let fail_idx = *block_for_start.get(jump)?;
                            let fail_args = coerce_stack_args(
                                &mut builder,
                                pointer_ty,
                                &stack,
                                entry_stacks.get(fail_idx)?,
                            )?;
                            let ok_args = coerce_stack_args(
                                &mut builder,
                                pointer_ty,
                                &stack,
                                entry_stacks.get(ok_idx)?,
                            )?;
                            let value = StackValue {
                                value: builder.use_var(local_var),
                                kind: local_kind,
                            };
                            let is_null = native_is_null(&mut builder, value);
                            if name == "None" {
                                builder.ins().brif(
                                    is_null,
                                    blocks[ok_idx],
                                    &ok_args,
                                    blocks[fail_idx],
                                    &fail_args,
                                );
                            } else if let [inner] = args {
                                let bind_block = builder.create_block();
                                builder.ins().brif(
                                    is_null,
                                    blocks[fail_idx],
                                    &fail_args,
                                    bind_block,
                                    &[],
                                );
                                builder.switch_to_block(bind_block);
                                match &inner.kind {
                                    PatternKind::Wildcard => {}
                                    PatternKind::Ident(ident)
                                        if binding_map.contains_key(ident.name.as_str()) =>
                                    {
                                        let bind_slot = *binding_map.get(ident.name.as_str())?;
                                        if *local_types.get(bind_slot)? != JitType::Value {
                                            jit_fail!(
                                                func,
                                                Some(ip),
                                                Some(&func.code[ip]),
                                                "match binding type mismatch"
                                            );
                                        }
                                        let src_ptr =
                                            ensure_value_ptr(&mut builder, pointer_ty, value)?;
                                        let dst_ptr = builder.use_var(*locals.get(bind_slot)?);
                                        copy_native_value(&mut builder, src_ptr, dst_ptr);
                                    }
                                    _ => jit_fail!(
                                        func,
                                        Some(ip),
                                        Some(&func.code[ip]),
                                        "unsupported match arg"
                                    ),
                                }
                                builder.ins().jump(blocks[ok_idx], &ok_args);
                            } else {
                                // A bare `Some` matches nothing, as in the interpreter.
                                builder.ins().jump(blocks[fail_idx], &fail_args);
                            }
                            terminated = true;
                            break;
                        }
                        PatternKind::Wildcard => {
                            // Always matches, no bindings to apply.
                        }
                        PatternKind::Literal(lit) => {
                            let ok_idx = *block_for_start.get(&(ip + 1))?;
                            let fail_idx = *block_for_start.get(jump)?;
                            let fail_args = coerce_stack_args(
                                &mut builder,
                                pointer_ty,
                                &stack,
                                entry_stacks.get(fail_idx)?,
                            )?;
                            let ok_args = coerce_stack_args(
                                &mut builder,
                                pointer_ty,
                                &stack,
                                entry_stacks.get(ok_idx)?,
                            )?;
                            match lit {
                                Literal::Int(value) => {
                                    let is_match = match local_kind {
                                        JitType::Int => {
                                            let local_val = builder.use_var(local_var);
                                            builder.ins().icmp_imm(IntCC::Equal, local_val, *value)
                                        }
                                        JitType::Value => {
                                            let value_ptr = builder.use_var(local_var);
                                            let tag = builder.ins().load(
                                                types::I64,
                                                MemFlags::new(),
                                                value_ptr,
                                                0,
                                            );
                                            let payload = builder.ins().load(
                                                types::I64,
                                                MemFlags::new(),
                                                value_ptr,
                                                NATIVE_VALUE_PAYLOAD_OFFSET,
                                            );
                                            let tag_ok = builder.ins().icmp_imm(
                                                IntCC::Equal,
                                                tag,
                                                NativeTag::Int as i64,
                                            );
                                            let match_block = builder.create_block();
                                            builder.ins().brif(
                                                tag_ok,
                                                match_block,
                                                &[],
                                                blocks[fail_idx],
                                                &fail_args,
                                            );
                                            builder.switch_to_block(match_block);
                                            builder.ins().icmp_imm(IntCC::Equal, payload, *value)
                                        }
                                        _ => builder.ins().iconst(types::I8, 0),
                                    };
                                    builder.ins().brif(
                                        is_match,
                                        blocks[ok_idx],
                                        &ok_args,
                                        blocks[fail_idx],
                                        &fail_args,
                                    );
                                    terminated = true;
                                    break;
                                }
                                Literal::Bool(value) => {
                                    let bool_val = if *value { 1 } else { 0 };
                                    let is_match = match local_kind {
                                        JitType::Bool => {
                                            let local_val = builder.use_var(local_var);
                                            builder.ins().icmp_imm(
                                                IntCC::Equal,
                                                local_val,
                                                bool_val,
                                            )
                                        }
                                        JitType::Value => {
                                            let value_ptr = builder.use_var(local_var);
                                            let tag = builder.ins().load(
                                                types::I64,
                                                MemFlags::new(),
                                                value_ptr,
                                                0,
                                            );
                                            let payload = builder.ins().load(
                                                types::I64,
                                                MemFlags::new(),
                                                value_ptr,
                                                NATIVE_VALUE_PAYLOAD_OFFSET,
                                            );
                                            let tag_ok = builder.ins().icmp_imm(
                                                IntCC::Equal,
                                                tag,
                                                NativeTag::Bool as i64,
                                            );
                                            let match_block = builder.create_block();
                                            builder.ins().brif(
                                                tag_ok,
                                                match_block,
                                                &[],
                                                blocks[fail_idx],
                                                &fail_args,
                                            );
                                            builder.switch_to_block(match_block);
                                            builder.ins().icmp_imm(IntCC::Equal, payload, bool_val)
                                        }
                                        _ => builder.ins().iconst(types::I8, 0),
                                    };
                                    builder.ins().brif(
                                        is_match,
                                        blocks[ok_idx],
                                        &ok_args,
                                        blocks[fail_idx],
                                        &fail_args,
                                    );
                                    terminated = true;
                                    break;
                                }
                                Literal::Float(value) => {
                                    let is_match = match local_kind {
                                        JitType::Float => {
                                            let local_val = builder.use_var(local_var);
                                            let const_val = builder.ins().f64const(*value);
                                            builder.ins().fcmp(FloatCC::Equal, local_val, const_val)
                                        }
                                        JitType::Value => {
                                            let value_ptr = builder.use_var(local_var);
                                            let tag = builder.ins().load(
                                                types::I64,
                                                MemFlags::new(),
                                                value_ptr,
                                                0,
                                            );
                                            let payload = builder.ins().load(
                                                types::I64,
                                                MemFlags::new(),
                                                value_ptr,
                                                NATIVE_VALUE_PAYLOAD_OFFSET,
                                            );
                                            let tag_ok = builder.ins().icmp_imm(
                                                IntCC::Equal,
                                                tag,
                                                NativeTag::Float as i64,
                                            );
                                            let match_block = builder.create_block();
                                            builder.ins().brif(
                                                tag_ok,
                                                match_block,
                                                &[],
                                                blocks[fail_idx],
                                                &fail_args,
                                            );
                                            builder.switch_to_block(match_block);
                                            let left = builder.ins().bitcast(
                                                types::F64,
                                                MemFlags::new(),
                                                payload,
                                            );
                                            let const_val = builder.ins().f64const(*value);
                                            builder.ins().fcmp(FloatCC::Equal, left, const_val)
                                        }
                                        _ => builder.ins().iconst(types::I8, 0),
                                    };
                                    builder.ins().brif(
                                        is_match,
                                        blocks[ok_idx],
                                        &ok_args,
                                        blocks[fail_idx],
                                        &fail_args,
                                    );
                                    terminated = true;
                                    break;
                                }
                                Literal::String(value) => {
                                    let slot = builder.create_sized_stack_slot(StackSlotData::new(
                                        StackSlotKind::ExplicitSlot,
                                        (NATIVE_VALUE_SIZE * 2) as u32,
                                        NATIVE_VALUE_ALIGN_SHIFT,
                                    ));
                                    let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                                    let local_value = StackValue {
                                        value: builder.use_var(local_var),
                                        kind: local_kind,
                                    };
                                    store_native_value(&mut builder, base, 0, local_value)?;
                                    let literal_handle =
                                        NativeValue::intern_string(value.clone(), heap).payload;
                                    let literal_value = StackValue {
                                        value: builder
                                            .ins()
                                            .iconst(types::I64, literal_handle as i64),
                                        kind: JitType::Heap,
                                    };
                                    store_native_value(
                                        &mut builder,
                                        base,
                                        NATIVE_VALUE_SIZE,
                                        literal_value,
                                    )?;
                                    let len_val = builder.ins().iconst(types::I64, 2);
                                    let out_slot =
                                        builder.create_sized_stack_slot(StackSlotData::new(
                                            StackSlotKind::ExplicitSlot,
                                            NATIVE_VALUE_SIZE as u32,
                                            NATIVE_VALUE_ALIGN_SHIFT,
                                        ));
                                    let cmp_out_ptr =
                                        builder.ins().stack_addr(pointer_ty, out_slot, 0);
                                    let func_ref =
                                        module.declare_func_in_func(hostcalls.eq, builder.func);
                                    let call = builder
                                        .ins()
                                        .call(func_ref, &[heap_ptr, base, len_val, cmp_out_ptr]);
                                    let status = builder.inst_results(call)[0];
                                    let ok_block = builder.create_block();
                                    let status_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                                    builder.ins().brif(
                                        status_ok,
                                        ok_block,
                                        &[],
                                        blocks[fail_idx],
                                        &fail_args,
                                    );
                                    builder.switch_to_block(ok_block);
                                    let payload = builder.ins().load(
                                        types::I64,
                                        MemFlags::new(),
                                        cmp_out_ptr,
                                        NATIVE_VALUE_PAYLOAD_OFFSET,
                                    );
                                    let is_match =
                                        builder.ins().icmp_imm(IntCC::NotEqual, payload, 0);
                                    builder.ins().brif(
                                        is_match,
                                        blocks[ok_idx],
                                        &ok_args,
                                        blocks[fail_idx],
                                        &fail_args,
                                    );
                                    terminated = true;
                                    break;
                                }
                                Literal::Null => {
                                    let is_match = match local_kind {
                                        JitType::Null => builder.ins().iconst(types::I8, 1),
                                        JitType::Value => {
                                            let value_ptr = builder.use_var(local_var);
                                            let tag = builder.ins().load(
                                                types::I64,
                                                MemFlags::new(),
                                                value_ptr,
                                                0,
                                            );
                                            builder.ins().icmp_imm(
                                                IntCC::Equal,
                                                tag,
                                                NativeTag::Null as i64,
                                            )
                                        }
                                        _ => builder.ins().iconst(types::I8, 0),
                                    };
                                    builder.ins().brif(
                                        is_match,
                                        blocks[ok_idx],
                                        &ok_args,
                                        blocks[fail_idx],
                                        &fail_args,
                                    );
                                    terminated = true;
                                    break;
                                }
                            }
                        }
                        PatternKind::Ident(ident) => {
                            if let Some(bind_slot) = binding_map.get(ident.name.as_str()) {
                                let target_var = *locals.get(*bind_slot)?;
                                if *local_types.get(*bind_slot)? != JitType::Value {
                                    jit_fail!(
                                        func,
                                        Some(ip),
                                        Some(&func.code[ip]),
                                        "match binding type mismatch"
                                    );
                                }
                                let value = StackValue {
                                    value: builder.use_var(local_var),
                                    kind: local_kind,
                                };
                                let src_ptr = ensure_value_ptr(&mut builder, pointer_ty, value)?;
                                let dst_ptr = builder.use_var(target_var);
                                copy_native_value(&mut builder, src_ptr, dst_ptr);
                            } else {
                                let ok_idx = *block_for_start.get(&(ip + 1))?;
                                let fail_idx = *block_for_start.get(jump)?;
                                let fail_args = coerce_stack_args(
                                    &mut builder,
                                    pointer_ty,
                                    &stack,
                                    entry_stacks.get(fail_idx)?,
                                )?;
                                let enum_handle = match local_kind {
                                    JitType::Enum => builder.use_var(local_var),
                                    JitType::Value => {
                                        let value_ptr = builder.use_var(local_var);
                                        let tag = builder.ins().load(
                                            types::I64,
                                            MemFlags::new(),
                                            value_ptr,
                                            0,
                                        );
                                        let payload = builder.ins().load(
                                            types::I64,
                                            MemFlags::new(),
                                            value_ptr,
                                            NATIVE_VALUE_PAYLOAD_OFFSET,
                                        );
                                        let is_heap = builder.ins().icmp_imm(
                                            IntCC::Equal,
                                            tag,
                                            NativeTag::Heap as i64,
                                        );
                                        let match_block = builder.create_block();
                                        builder.ins().brif(
                                            is_heap,
                                            match_block,
                                            &[],
                                            blocks[fail_idx],
                                            &fail_args,
                                        );
                                        builder.switch_to_block(match_block);
                                        payload
                                    }
                                    _ => {
                                        jit_fail!(
                                            func,
                                            Some(ip),
                                            Some(&func.code[ip]),
                                            "match on non-enum"
                                        );
                                    }
                                };
                                let variant_handle =
                                    NativeValue::intern_string(ident.name.clone(), heap).payload;
                                let func_ref =
                                    module.declare_func_in_func(hostcalls.match_enum, builder.func);
                                let variant_val =
                                    builder.ins().iconst(types::I64, variant_handle as i64);
                                let len_val = builder.ins().iconst(types::I64, 0);
                                let payload_ptr = builder.ins().iconst(pointer_ty, 0);
                                let call = builder.ins().call(
                                    func_ref,
                                    &[heap_ptr, enum_handle, variant_val, payload_ptr, len_val],
                                );
                                let matched = builder.inst_results(call)[0];
                                let is_match = builder.ins().icmp_imm(IntCC::NotEqual, matched, 0);
                                let bind_block = builder.create_block();
                                builder.ins().brif(
                                    is_match,
                                    bind_block,
                                    &[],
                                    blocks[fail_idx],
                                    &fail_args,
                                );
                                builder.switch_to_block(bind_block);
                                let ok_args = coerce_stack_args(
                                    &mut builder,
                                    pointer_ty,
                                    &stack,
                                    entry_stacks.get(ok_idx)?,
                                )?;
                                builder.ins().jump(blocks[ok_idx], &ok_args);
                                terminated = true;
                                break;
                            }
                        }
                        PatternKind::EnumVariant { name, args } => {
                            let ok_idx = *block_for_start.get(&(ip + 1))?;
                            let fail_idx = *block_for_start.get(jump)?;
                            let fail_args = coerce_stack_args(
                                &mut builder,
                                pointer_ty,
                                &stack,
                                entry_stacks.get(fail_idx)?,
                            )?;
                            let enum_handle = match local_kind {
                                JitType::Enum => builder.use_var(local_var),
                                JitType::Value => {
                                    let value_ptr = builder.use_var(local_var);
                                    let tag = builder.ins().load(
                                        types::I64,
                                        MemFlags::new(),
                                        value_ptr,
                                        0,
                                    );
                                    let payload = builder.ins().load(
                                        types::I64,
                                        MemFlags::new(),
                                        value_ptr,
                                        NATIVE_VALUE_PAYLOAD_OFFSET,
                                    );
                                    let is_heap = builder.ins().icmp_imm(
                                        IntCC::Equal,
                                        tag,
                                        NativeTag::Heap as i64,
                                    );
                                    let match_block = builder.create_block();
                                    builder.ins().brif(
                                        is_heap,
                                        match_block,
                                        &[],
                                        blocks[fail_idx],
                                        &fail_args,
                                    );
                                    builder.switch_to_block(match_block);
                                    payload
                                }
                                _ => {
                                    jit_fail!(
                                        func,
                                        Some(ip),
                                        Some(&func.code[ip]),
                                        "match on non-enum"
                                    );
                                }
                            };
                            let variant_handle =
                                NativeValue::intern_string(name.name.clone(), heap).payload;
                            let count = u32::try_from(args.len()).ok()?;
                            let payload_ptr = if count == 0 {
                                builder.ins().iconst(pointer_ty, 0)
                            } else {
                                let slot_size = count.checked_mul(NATIVE_VALUE_SIZE as u32)?;
                                let slot = builder.create_sized_stack_slot(StackSlotData::new(
                                    StackSlotKind::ExplicitSlot,
                                    slot_size,
                                    NATIVE_VALUE_ALIGN_SHIFT,
                                ));
                                builder.ins().stack_addr(pointer_ty, slot, 0)
                            };
                            let func_ref =
                                module.declare_func_in_func(hostcalls.match_enum, builder.func);
                            let variant_val =
                                builder.ins().iconst(types::I64, variant_handle as i64);
                            let len_val = builder.ins().iconst(types::I64, count as i64);
                            let call = builder.ins().call(
                                func_ref,
                                &[heap_ptr, enum_handle, variant_val, payload_ptr, len_val],
                            );
                            let matched = builder.inst_results(call)[0];
                            let is_match = builder.ins().icmp_imm(IntCC::NotEqual, matched, 0);
                            let bind_block = builder.create_block();
                            builder.ins().brif(
                                is_match,
                                bind_block,
                                &[],
                                blocks[fail_idx],
                                &fail_args,
                            );
                            builder.switch_to_block(bind_block);
                            for (idx, arg) in args.iter().enumerate() {
                                match &arg.kind {
                                    PatternKind::Wildcard => {}
                                    PatternKind::Ident(ident) => {
                                        let Some(bind_slot) = binding_map.get(ident.name.as_str())
                                        else {
                                            continue;
                                        };
                                        if *local_types.get(*bind_slot)? != JitType::Value {
                                            jit_fail!(
                                                func,
                                                Some(ip),
                                                Some(&func.code[ip]),
                                                "match binding type mismatch"
                                            );
                                        }
                                        let target_var = *locals.get(*bind_slot)?;
                                        let offset = i32::try_from(idx)
                                            .ok()?
                                            .checked_mul(NATIVE_VALUE_SIZE)?;
                                        let src_ptr =
                                            builder.ins().iadd_imm(payload_ptr, i64::from(offset));
                                        let dst_ptr = builder.use_var(target_var);
                                        copy_native_value(&mut builder, src_ptr, dst_ptr);
                                    }
                                    _ => jit_fail!(
                                        func,
                                        Some(ip),
                                        Some(&func.code[ip]),
                                        "unsupported match arg"
                                    ),
                                }
                            }
                            let ok_args = coerce_stack_args(
                                &mut builder,
                                pointer_ty,
                                &stack,
                                entry_stacks.get(ok_idx)?,
                            )?;
                            builder.ins().jump(blocks[ok_idx], &ok_args);
                            terminated = true;
                            break;
                        }
                        _ => jit_fail!(
                            func,
                            Some(ip),
                            Some(&func.code[ip]),
                            "unsupported match pattern"
                        ),
                    }
                }
                Instr::LoadConfigField { config, field } => {
                    let config_handle = NativeValue::intern_string(config.clone(), heap).payload;
                    let field_handle = NativeValue::intern_string(field.clone(), heap).payload;
                    let result_kind =
                        config_field_jit_kind(program, config, field).unwrap_or(JitType::Value);
                    let slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        (NATIVE_VALUE_SIZE * 2) as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                    let config_val = StackValue {
                        value: builder.ins().iconst(types::I64, config_handle as i64),
                        kind: JitType::Heap,
                    };
                    store_native_value(&mut builder, base, 0, config_val)?;
                    let field_val = StackValue {
                        value: builder.ins().iconst(types::I64, field_handle as i64),
                        kind: JitType::Heap,
                    };
                    store_native_value(&mut builder, base, NATIVE_VALUE_SIZE, field_val)?;
                    let len_val = builder.ins().iconst(types::I64, 2);
                    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let builtin_out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                    let func_ref = module.declare_func_in_func(hostcalls.config_get, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, base, len_val, builtin_out_ptr]);
                    let status = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(load_call_result(
                        &mut builder,
                        builtin_out_ptr,
                        result_kind,
                    )?);
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(builtin_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::IterInit => {
                    let value = stack.pop()?;
                    let value_ptr = if value.kind == JitType::Value {
                        value.value
                    } else {
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            NATIVE_VALUE_SIZE as u32,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let ptr = builder.ins().stack_addr(pointer_ty, slot, 0);
                        store_native_value(&mut builder, ptr, 0, value)?;
                        ptr
                    };
                    let iter_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let iter_out_ptr = builder.ins().stack_addr(pointer_ty, iter_slot, 0);
                    let func_ref = module.declare_func_in_func(hostcalls.iter_init, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, value_ptr, iter_out_ptr]);
                    let status = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(StackValue {
                        value: iter_out_ptr,
                        kind: JitType::Value,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(iter_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::IterNext { jump } => {
                    let iter_value = stack.pop()?;
                    let iter_ptr = if iter_value.kind == JitType::Value {
                        iter_value.value
                    } else {
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            NATIVE_VALUE_SIZE as u32,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let ptr = builder.ins().stack_addr(pointer_ty, slot, 0);
                        store_native_value(&mut builder, ptr, 0, iter_value)?;
                        ptr
                    };
                    let item_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let item_out_ptr = builder.ins().stack_addr(pointer_ty, item_slot, 0);
                    let func_ref = module.declare_func_in_func(hostcalls.iter_next, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, iter_ptr, item_out_ptr]);
                    let status = builder.inst_results(call)[0];

                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let done_idx = *block_for_start.get(jump)?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(StackValue {
                        value: item_out_ptr,
                        kind: JitType::Value,
                    });
                    ok_stack.push(StackValue {
                        value: iter_ptr,
                        kind: JitType::Value,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let done_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &stack,
                        entry_stacks.get(done_idx)?,
                    )?;

                    let not_ok_block = builder.create_block();
                    builder.append_block_param(not_ok_block, types::I8);
                    builder.append_block_param(not_ok_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let not_ok_args = [BlockArg::Value(status), BlockArg::Value(item_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, not_ok_block, &not_ok_args);
                    builder.switch_to_block(not_ok_block);
                    let status_val = builder.block_params(not_ok_block)[0];
                    let err_out_ptr = builder.block_params(not_ok_block)[1];
                    let is_done = builder.ins().icmp_imm(IntCC::Equal, status_val, 1);
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let err_args = [BlockArg::Value(status_val), BlockArg::Value(err_out_ptr)];
                    builder
                        .ins()
                        .brif(is_done, blocks[done_idx], &done_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::Spawn { name, argc } => {
                    // Async spawn: dispatch to the thread pool via
                    // fuse_native_spawn_async rather than calling the callee
                    // inline.  The callee is identified by an interned heap
                    // handle (stable compile-time constant) so the JIT can
                    // encode it as an iconst without embedding a string pointer
                    // in the machine code.
                    let mut args = Vec::with_capacity(*argc);
                    for _ in 0..*argc {
                        args.push(stack.pop()?);
                    }
                    args.reverse();
                    let count = u32::try_from(args.len()).ok()?;
                    let base = if count == 0 {
                        builder.ins().iconst(pointer_ty, 0)
                    } else {
                        let slot_size = count.checked_mul(NATIVE_VALUE_SIZE as u32)?;
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            slot_size,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                        for (idx, arg) in args.iter().cloned().enumerate() {
                            let offset = i32::try_from(idx).ok()?.checked_mul(NATIVE_VALUE_SIZE)?;
                            store_native_value(&mut builder, base, offset, arg)?;
                        }
                        base
                    };
                    // Intern the function name in the heap at JIT-compile time
                    // so we can pass a stable u64 handle to the hostcall.
                    let name_handle = heap.intern_string(name.clone()) as i64;
                    let name_handle_val = builder.ins().iconst(types::I64, name_handle);
                    let argc_val = builder.ins().iconst(types::I32, count as i64);
                    let spawn_async_ref =
                        module.declare_func_in_func(hostcalls.spawn_async, builder.func);
                    let task_handle_inst = builder.ins().call(
                        spawn_async_ref,
                        &[heap_ptr, name_handle_val, argc_val, base],
                    );
                    let task_handle = builder.inst_results(task_handle_inst)[0];
                    let task_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let task_ptr = builder.ins().stack_addr(pointer_ty, task_slot, 0);
                    let tag = builder.ins().iconst(types::I64, NativeTag::Heap as i64);
                    builder.ins().store(MemFlags::new(), tag, task_ptr, 0);
                    builder.ins().store(
                        MemFlags::new(),
                        task_handle,
                        task_ptr,
                        NATIVE_VALUE_PAYLOAD_OFFSET,
                    );
                    stack.push(StackValue {
                        value: task_ptr,
                        kind: JitType::Value,
                    });
                }
                Instr::Call { name, argc, kind } => {
                    let mut args = Vec::with_capacity(*argc);
                    for _ in 0..*argc {
                        args.push(stack.pop()?);
                    }
                    args.reverse();
                    let count = u32::try_from(args.len()).ok()?;
                    let base = if count == 0 {
                        builder.ins().iconst(pointer_ty, 0)
                    } else {
                        let slot_size = count.checked_mul(NATIVE_VALUE_SIZE as u32)?;
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            slot_size,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                        for (idx, arg) in args.iter().cloned().enumerate() {
                            let offset = i32::try_from(idx).ok()?.checked_mul(NATIVE_VALUE_SIZE)?;
                            store_native_value(&mut builder, base, offset, arg)?;
                        }
                        base
                    };
                    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let call_out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                    let (status, result_kind) = match kind {
                        CallKind::Builtin => {
                            let builtin = match name.as_str() {
                                "print" => hostcalls.builtin_print,
                                "input" => hostcalls.builtin_input,
                                "log" => hostcalls.builtin_log,
                                "env" => hostcalls.builtin_env,
                                "env_int" => hostcalls.builtin_env_int,
                                "env_float" => hostcalls.builtin_env_float,
                                "env_bool" => hostcalls.builtin_env_bool,
                                "serve" => hostcalls.builtin_serve,
                                "assert" => hostcalls.builtin_assert,
                                "asset" => hostcalls.builtin_asset,
                                "http.request" => hostcalls.builtin_http_request,
                                "http.get" => hostcalls.builtin_http_get,
                                "http.post" => hostcalls.builtin_http_post,
                                "request.header" => hostcalls.builtin_request_header,
                                "request.cookie" => hostcalls.builtin_request_cookie,
                                "response.header" => hostcalls.builtin_response_header,
                                "response.cookie" => hostcalls.builtin_response_cookie,
                                "response.delete_cookie" => {
                                    hostcalls.builtin_response_delete_cookie
                                }
                                "time.now" => hostcalls.builtin_time_now,
                                "time.sleep" => hostcalls.builtin_time_sleep,
                                "time.format" => hostcalls.builtin_time_format,
                                "time.parse" => hostcalls.builtin_time_parse,
                                "crypto.hash" => hostcalls.builtin_crypto_hash,
                                "crypto.hmac" => hostcalls.builtin_crypto_hmac,
                                "crypto.random_bytes" => hostcalls.builtin_crypto_random_bytes,
                                "crypto.constant_time_eq" => {
                                    hostcalls.builtin_crypto_constant_time_eq
                                }
                                "range" => hostcalls.range,
                                "db.exec" => hostcalls.db_exec,
                                "db.query" => hostcalls.db_query,
                                "db.one" => hostcalls.db_one,
                                "db.from" => hostcalls.db_from,
                                "db.tx_begin" => hostcalls.db_tx_begin,
                                "db.tx_commit" => hostcalls.db_tx_commit,
                                "db.tx_rollback" => hostcalls.db_tx_rollback,
                                "query.select" => hostcalls.query_select,
                                "query.where" => hostcalls.query_where,
                                "query.order_by" => hostcalls.query_order_by,
                                "query.limit" => hostcalls.query_limit,
                                "query.insert" => hostcalls.query_insert,
                                "query.upsert" => hostcalls.query_upsert,
                                "query.update" => hostcalls.query_update,
                                "query.delete" => hostcalls.query_delete,
                                "query.count" => hostcalls.query_count,
                                "query.one" => hostcalls.query_one,
                                "query.one_typed" => hostcalls.query_one_typed,
                                "query.all" => hostcalls.query_all,
                                "query.all_typed" => hostcalls.query_all_typed,
                                "query.exec" => hostcalls.query_exec,
                                "query.sql" => hostcalls.query_sql,
                                "query.params" => hostcalls.query_params,
                                "json.encode" => hostcalls.json_encode,
                                "json.decode" => hostcalls.json_decode,
                                "json.is_valid" => hostcalls.json_is_valid,
                                "html.text" => hostcalls.html_text,
                                "html.raw" => hostcalls.html_raw,
                                "html.node" => hostcalls.html_node,
                                "html.render" => hostcalls.html_render,
                                "svg.inline" => hostcalls.svg_inline,
                                other if hostcalls.tooling.contains_key(other) => {
                                    hostcalls.tooling[other]
                                }
                                _ => jit_fail!(
                                    func,
                                    Some(ip),
                                    Some(&func.code[ip]),
                                    "unknown builtin"
                                ),
                            };
                            let result_kind = builtin_result_kind(name);
                            let len_val = builder.ins().iconst(types::I64, count as i64);
                            let func_ref = module.declare_func_in_func(builtin, builder.func);
                            let call = builder
                                .ins()
                                .call(func_ref, &[heap_ptr, base, len_val, call_out_ptr]);
                            (builder.inst_results(call)[0], result_kind)
                        }
                        CallKind::Function => {
                            let mut param_kinds = Vec::with_capacity(args.len());
                            for arg in &args {
                                param_kinds.push(canonical_param_kind(arg.kind));
                            }
                            let callee = match program
                                .functions
                                .get(name)
                                .or_else(|| program.apps.get(name))
                                .or_else(|| {
                                    program
                                        .apps
                                        .values()
                                        .find(|func| func.name == name.as_str())
                                }) {
                                Some(callee) => callee,
                                None => jit_fail!(
                                    func,
                                    Some(ip),
                                    Some(&func.code[ip]),
                                    "unknown callee"
                                ),
                            };
                            if callee.params.len() != args.len() {
                                jit_fail!(
                                    func,
                                    Some(ip),
                                    Some(&func.code[ip]),
                                    "callee arity mismatch"
                                );
                            }
                            let result_kind = match return_jit_kind(callee.ret.as_ref(), program) {
                                Some(kind) => kind,
                                None => jit_fail!(
                                    func,
                                    Some(ip),
                                    Some(&func.code[ip]),
                                    "callee return type unsupported"
                                ),
                            };
                            let callee_id = match compile_function(
                                module,
                                hostcalls,
                                program,
                                name,
                                callee,
                                &param_kinds,
                                Linkage::Local,
                                heap,
                                state,
                                pending,
                            ) {
                                Some(id) => id,
                                None => {
                                    let nested = take_last_jit_compile_error()
                                        .unwrap_or_else(|| "callee compile failed".to_string());
                                    jit_fail!(
                                        func,
                                        Some(ip),
                                        Some(&func.code[ip]),
                                        format!("callee compile failed: {nested}")
                                    )
                                }
                            };
                            emit_gc_poll(&mut builder, module, hostcalls, heap_ptr);
                            let func_ref = module.declare_func_in_func(callee_id, builder.func);
                            if is_result_type(callee.ret.as_ref()) {
                                let tx_ref =
                                    module.declare_func_in_func(hostcalls.tx_active, builder.func);
                                let tx_call = builder.ins().call(tx_ref, &[heap_ptr]);
                                let tx_was_active = builder.inst_results(tx_call)[0];
                                let call = builder
                                    .ins()
                                    .call(func_ref, &[base, call_out_ptr, heap_ptr]);
                                let status = builder.inst_results(call)[0];
                                let wrap_ref = module
                                    .declare_func_in_func(hostcalls.wrap_result, builder.func);
                                let wrap_call = builder.ins().call(
                                    wrap_ref,
                                    &[heap_ptr, status, tx_was_active, call_out_ptr],
                                );
                                (builder.inst_results(wrap_call)[0], result_kind)
                            } else {
                                let call = builder
                                    .ins()
                                    .call(func_ref, &[base, call_out_ptr, heap_ptr]);
                                (builder.inst_results(call)[0], result_kind)
                            }
                        }
                    };
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(load_call_result(&mut builder, call_out_ptr, result_kind)?);
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(call_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::LoadLocal(slot) => {
                    let var = *locals.get(*slot)?;
                    let kind = *local_types.get(*slot)?;
                    stack.push(StackValue {
                        value: builder.use_var(var),
                        kind,
                    });
                }
                Instr::StoreLocal(slot) => {
                    let value = stack.pop()?;
                    let var = *locals.get(*slot)?;
                    let kind = *local_types.get(*slot)?;
                    if kind == JitType::Value {
                        let slot_id = *local_value_slots.get(*slot)?.as_ref()?;
                        let ptr = builder.ins().stack_addr(pointer_ty, slot_id, 0);
                        store_native_value(&mut builder, ptr, 0, value)?;
                        builder.def_var(var, ptr);
                    } else {
                        if value.kind != kind {
                            jit_fail!(func, Some(ip), Some(&func.code[ip]), "store kind mismatch");
                        }
                        builder.def_var(var, value.value);
                    }
                }
                Instr::GetField { field } => {
                    let base = stack.pop()?;
                    let base_handle = match base.kind {
                        JitType::Struct => base.value,
                        JitType::Heap => base.value,
                        JitType::Value => builder.ins().load(
                            types::I64,
                            MemFlags::new(),
                            base.value,
                            NATIVE_VALUE_PAYLOAD_OFFSET,
                        ),
                        _ => return None,
                    };
                    let field_handle = NativeValue::intern_string(field.clone(), heap).payload;
                    let field_val = builder.ins().iconst(types::I64, field_handle as i64);
                    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let field_out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                    let func_ref =
                        module.declare_func_in_func(hostcalls.get_struct_field, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, base_handle, field_val, field_out_ptr]);
                    let status = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(StackValue {
                        value: field_out_ptr,
                        kind: JitType::Value,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(field_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::GetIndex => {
                    let index = stack.pop()?;
                    let base = stack.pop()?;
                    let slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        (NATIVE_VALUE_SIZE * 2) as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let base_ptr = builder.ins().stack_addr(pointer_ty, slot, 0);
                    store_native_value(&mut builder, base_ptr, 0, base)?;
                    store_native_value(&mut builder, base_ptr, NATIVE_VALUE_SIZE, index)?;
                    let len_val = builder.ins().iconst(types::I64, 2);
                    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let idx_out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                    let func_ref = module.declare_func_in_func(hostcalls.get_index, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, base_ptr, len_val, idx_out_ptr]);
                    let status = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(StackValue {
                        value: idx_out_ptr,
                        kind: JitType::Value,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(idx_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::SetIndex => {
                    let value = stack.pop()?;
                    let index = stack.pop()?;
                    let base = stack.pop()?;
                    let slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        (NATIVE_VALUE_SIZE * 3) as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let base_ptr = builder.ins().stack_addr(pointer_ty, slot, 0);
                    store_native_value(&mut builder, base_ptr, 0, base)?;
                    store_native_value(&mut builder, base_ptr, NATIVE_VALUE_SIZE, index)?;
                    store_native_value(&mut builder, base_ptr, NATIVE_VALUE_SIZE * 2, value)?;
                    let len_val = builder.ins().iconst(types::I64, 3);
                    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let set_out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                    let func_ref = module.declare_func_in_func(hostcalls.set_index, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, base_ptr, len_val, set_out_ptr]);
                    let status = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(StackValue {
                        value: set_out_ptr,
                        kind: JitType::Value,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(set_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::SetField { field } => {
                    let value = stack.pop()?;
                    let base = stack.pop()?;
                    let slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        (NATIVE_VALUE_SIZE * 3) as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let base_ptr = builder.ins().stack_addr(pointer_ty, slot, 0);
                    store_native_value(&mut builder, base_ptr, 0, base)?;
                    let field_handle = NativeValue::intern_string(field.clone(), heap).payload;
                    let field_val = StackValue {
                        value: builder.ins().iconst(types::I64, field_handle as i64),
                        kind: JitType::Heap,
                    };
                    store_native_value(&mut builder, base_ptr, NATIVE_VALUE_SIZE, field_val)?;
                    store_native_value(&mut builder, base_ptr, NATIVE_VALUE_SIZE * 2, value)?;
                    let len_val = builder.ins().iconst(types::I64, 3);
                    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let set_out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                    let func_ref = module.declare_func_in_func(hostcalls.set_field, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, base_ptr, len_val, set_out_ptr]);
                    let status = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(StackValue {
                        value: set_out_ptr,
                        kind: JitType::Value,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(set_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::Pop => {
                    stack.pop()?;
                }
                Instr::Dup => {
                    let value = *stack.last()?;
                    stack.push(value);
                }
                Instr::Neg => {
                    let value = stack.pop()?;
                    match value.kind {
                        JitType::Int => stack.push(StackValue {
                            value: builder.ins().ineg(value.value),
                            kind: JitType::Int,
                        }),
                        JitType::Float => stack.push(StackValue {
                            value: builder.ins().fneg(value.value),
                            kind: JitType::Float,
                        }),
                        JitType::Value => stack.push(emit_dynamic_op(
                            &mut builder,
                            module,
                            &ctx_dynamic,
                            DynamicOp::Neg,
                            value,
                            None,
                        )?),
                        _ => return None,
                    }
                }
                Instr::Not => {
                    let value = stack.pop()?;
                    if value.kind == JitType::Value {
                        stack.push(emit_dynamic_op(
                            &mut builder,
                            module,
                            &ctx_dynamic,
                            DynamicOp::Not,
                            value,
                            None,
                        )?);
                        continue;
                    }
                    if value.kind != JitType::Bool {
                        return None;
                    }
                    let is_zero = builder.ins().icmp_imm(IntCC::Equal, value.value, 0);
                    stack.push(StackValue {
                        value: bool_to_i64(&mut builder, is_zero),
                        kind: JitType::Bool,
                    });
                }
                Instr::Add => {
                    let rhs = stack.pop()?;
                    let lhs = stack.pop()?;
                    if let Some(out) = numeric_binop(&mut builder, &lhs, &rhs, &func.code[ip]) {
                        stack.push(out);
                        continue;
                    }
                    let slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        (NATIVE_VALUE_SIZE * 2) as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                    store_native_value(&mut builder, base, 0, lhs)?;
                    store_native_value(&mut builder, base, NATIVE_VALUE_SIZE, rhs)?;
                    let len_val = builder.ins().iconst(types::I64, 2);
                    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let add_out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                    let func_ref = module.declare_func_in_func(hostcalls.add, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, base, len_val, add_out_ptr]);
                    let status = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(StackValue {
                        value: add_out_ptr,
                        kind: JitType::Value,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(add_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod => {
                    let rhs = stack.pop()?;
                    let lhs = stack.pop()?;
                    if matches!(func.code[ip], Instr::Div | Instr::Mod)
                        && lhs.kind == JitType::Int
                        && rhs.kind == JitType::Int
                    {
                        let out = emit_int_div_mod(
                            &mut builder,
                            module,
                            &ctx_dynamic,
                            &func.code[ip],
                            lhs,
                            rhs,
                        )?;
                        stack.push(out);
                        continue;
                    }
                    let out = match numeric_binop(&mut builder, &lhs, &rhs, &func.code[ip]) {
                        Some(out) => out,
                        None if either_value(lhs.kind, rhs.kind) => emit_dynamic_op(
                            &mut builder,
                            module,
                            &ctx_dynamic,
                            dynamic_binary(&func.code[ip])?,
                            lhs,
                            Some(rhs),
                        )?,
                        None => return None,
                    };
                    stack.push(out);
                }
                Instr::Eq | Instr::NotEq | Instr::Lt | Instr::LtEq | Instr::Gt | Instr::GtEq => {
                    let rhs = stack.pop()?;
                    let lhs = stack.pop()?;
                    if let Some(out) = compare_op(&mut builder, &lhs, &rhs, &func.code[ip]) {
                        stack.push(out);
                        continue;
                    }
                    if !matches!(func.code[ip], Instr::Eq | Instr::NotEq) {
                        if !either_value(lhs.kind, rhs.kind) {
                            return None;
                        }
                        stack.push(emit_dynamic_op(
                            &mut builder,
                            module,
                            &ctx_dynamic,
                            dynamic_binary(&func.code[ip])?,
                            lhs,
                            Some(rhs),
                        )?);
                        continue;
                    }
                    let slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        (NATIVE_VALUE_SIZE * 2) as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let base = builder.ins().stack_addr(pointer_ty, slot, 0);
                    store_native_value(&mut builder, base, 0, lhs)?;
                    store_native_value(&mut builder, base, NATIVE_VALUE_SIZE, rhs)?;
                    let len_val = builder.ins().iconst(types::I64, 2);
                    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let cmp_out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                    let func_ref = match func.code[ip] {
                        Instr::Eq => module.declare_func_in_func(hostcalls.eq, builder.func),
                        _ => module.declare_func_in_func(hostcalls.not_eq, builder.func),
                    };
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, base, len_val, cmp_out_ptr]);
                    let status = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    let payload = builder.ins().load(
                        types::I64,
                        MemFlags::new(),
                        cmp_out_ptr,
                        NATIVE_VALUE_PAYLOAD_OFFSET,
                    );
                    ok_stack.push(StackValue {
                        value: payload,
                        kind: JitType::Bool,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(cmp_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::And => {
                    let rhs = stack.pop()?;
                    let lhs = stack.pop()?;
                    if either_value(lhs.kind, rhs.kind) {
                        stack.push(emit_dynamic_op(
                            &mut builder,
                            module,
                            &ctx_dynamic,
                            dynamic_binary(&func.code[ip])?,
                            lhs,
                            Some(rhs),
                        )?);
                        continue;
                    }
                    if lhs.kind != JitType::Bool || rhs.kind != JitType::Bool {
                        return None;
                    }
                    let lhs_b = builder.ins().icmp_imm(IntCC::NotEqual, lhs.value, 0);
                    let rhs_b = builder.ins().icmp_imm(IntCC::NotEqual, rhs.value, 0);
                    let value = builder.ins().band(lhs_b, rhs_b);
                    stack.push(StackValue {
                        value: bool_to_i64(&mut builder, value),
                        kind: JitType::Bool,
                    });
                }
                Instr::Or => {
                    let rhs = stack.pop()?;
                    let lhs = stack.pop()?;
                    if either_value(lhs.kind, rhs.kind) {
                        stack.push(emit_dynamic_op(
                            &mut builder,
                            module,
                            &ctx_dynamic,
                            dynamic_binary(&func.code[ip])?,
                            lhs,
                            Some(rhs),
                        )?);
                        continue;
                    }
                    if lhs.kind != JitType::Bool || rhs.kind != JitType::Bool {
                        return None;
                    }
                    let lhs_b = builder.ins().icmp_imm(IntCC::NotEqual, lhs.value, 0);
                    let rhs_b = builder.ins().icmp_imm(IntCC::NotEqual, rhs.value, 0);
                    let value = builder.ins().bor(lhs_b, rhs_b);
                    stack.push(StackValue {
                        value: bool_to_i64(&mut builder, value),
                        kind: JitType::Bool,
                    });
                }
                Instr::Jump(target) => {
                    let idx = *block_for_start.get(target)?;
                    if *target <= ip {
                        emit_gc_poll(&mut builder, module, hostcalls, heap_ptr);
                    }
                    let args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &stack,
                        entry_stacks.get(idx)?,
                    )?;
                    builder.ins().jump(blocks[idx], &args);
                    terminated = true;
                    break;
                }
                Instr::JumpIfFalse(target) => {
                    let mut cond = stack.pop()?;
                    if cond.kind == JitType::Value {
                        cond = emit_dynamic_op(
                            &mut builder,
                            module,
                            &ctx_dynamic,
                            DynamicOp::Condition,
                            cond,
                            None,
                        )?;
                    }
                    if cond.kind != JitType::Bool {
                        return None;
                    }
                    let is_false = builder.ins().icmp_imm(IntCC::Equal, cond.value, 0);
                    let then_idx = *block_for_start.get(target)?;
                    let else_ip = ip + 1;
                    let else_idx = *block_for_start.get(&else_ip)?;
                    let then_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &stack,
                        entry_stacks.get(then_idx)?,
                    )?;
                    let else_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &stack,
                        entry_stacks.get(else_idx)?,
                    )?;
                    builder.ins().brif(
                        is_false,
                        blocks[then_idx],
                        &then_args,
                        blocks[else_idx],
                        &else_args,
                    );
                    terminated = true;
                    break;
                }
                Instr::JumpIfNull(target) => {
                    let value = stack.pop()?;
                    let is_null = native_is_null(&mut builder, value);
                    let then_idx = *block_for_start.get(target)?;
                    let else_ip = ip + 1;
                    let else_idx = *block_for_start.get(&else_ip)?;
                    let cond = is_null;
                    let then_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &stack,
                        entry_stacks.get(then_idx)?,
                    )?;
                    let else_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &stack,
                        entry_stacks.get(else_idx)?,
                    )?;
                    builder.ins().brif(
                        cond,
                        blocks[then_idx],
                        &then_args,
                        blocks[else_idx],
                        &else_args,
                    );
                    terminated = true;
                    break;
                }
                Instr::Return => {
                    let value = stack.pop()?;
                    stack.clear();
                    write_native_return(&mut builder, out_ptr, ret, value)?;
                    let status = builder.ins().iconst(types::I8, 0);
                    builder.ins().return_(&[status]);
                    terminated = true;
                    break;
                }
                Instr::Bang { has_error } => {
                    let err_value = if *has_error { Some(stack.pop()?) } else { None };
                    let value = stack.pop()?;
                    let value_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let value_ptr = builder.ins().stack_addr(pointer_ty, value_slot, 0);
                    store_native_value(&mut builder, value_ptr, 0, value)?;

                    let err_ptr = if let Some(err_value) = err_value {
                        let err_slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            NATIVE_VALUE_SIZE as u32,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let err_ptr = builder.ins().stack_addr(pointer_ty, err_slot, 0);
                        store_native_value(&mut builder, err_ptr, 0, err_value)?;
                        err_ptr
                    } else {
                        builder.ins().iconst(pointer_ty, 0)
                    };
                    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let out_slot_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                    let has_err_flag = builder
                        .ins()
                        .iconst(types::I64, if *has_error { 1 } else { 0 });
                    let func_ref = module.declare_func_in_func(hostcalls.bang, builder.func);
                    let call = builder.ins().call(
                        func_ref,
                        &[heap_ptr, value_ptr, err_ptr, has_err_flag, out_slot_ptr],
                    );
                    let status = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(StackValue {
                        value: out_slot_ptr,
                        kind: JitType::Value,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(out_slot_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::Await => {
                    let value = stack.pop()?;
                    let value_ptr = if value.kind == JitType::Value {
                        value.value
                    } else {
                        let slot = builder.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            NATIVE_VALUE_SIZE as u32,
                            NATIVE_VALUE_ALIGN_SHIFT,
                        ));
                        let ptr = builder.ins().stack_addr(pointer_ty, slot, 0);
                        store_native_value(&mut builder, ptr, 0, value)?;
                        ptr
                    };
                    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        NATIVE_VALUE_SIZE as u32,
                        NATIVE_VALUE_ALIGN_SHIFT,
                    ));
                    let await_out_ptr = builder.ins().stack_addr(pointer_ty, out_slot, 0);
                    let func_ref = module.declare_func_in_func(hostcalls.task_await, builder.func);
                    let call = builder
                        .ins()
                        .call(func_ref, &[heap_ptr, value_ptr, await_out_ptr]);
                    let status = builder.inst_results(call)[0];
                    let ok_idx = *block_for_start.get(&(ip + 1))?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(StackValue {
                        value: await_out_ptr,
                        kind: JitType::Value,
                    });
                    let ok_args = coerce_stack_args(
                        &mut builder,
                        pointer_ty,
                        &ok_stack,
                        entry_stacks.get(ok_idx)?,
                    )?;
                    let err_block = builder.create_block();
                    builder.append_block_param(err_block, types::I8);
                    builder.append_block_param(err_block, pointer_ty);
                    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
                    let err_args = [BlockArg::Value(status), BlockArg::Value(await_out_ptr)];
                    builder
                        .ins()
                        .brif(is_ok, blocks[ok_idx], &ok_args, err_block, &err_args);
                    builder.switch_to_block(err_block);
                    let status_val = builder.block_params(err_block)[0];
                    let err_out_ptr = builder.block_params(err_block)[1];
                    copy_native_value(&mut builder, err_out_ptr, out_ptr);
                    builder.ins().return_(&[status_val]);
                    terminated = true;
                    break;
                }
                Instr::RuntimeError(message) => {
                    let handle = NativeValue::intern_string(message.clone(), heap).payload;
                    let tag = builder.ins().iconst(types::I64, NativeTag::Heap as i64);
                    let payload = builder.ins().iconst(types::I64, handle as i64);
                    builder.ins().store(MemFlags::new(), tag, out_ptr, 0);
                    builder.ins().store(
                        MemFlags::new(),
                        payload,
                        out_ptr,
                        NATIVE_VALUE_PAYLOAD_OFFSET,
                    );
                    let status = builder.ins().iconst(types::I8, 2);
                    builder.ins().return_(&[status]);
                    terminated = true;
                    break;
                }
            }
        }

        if !terminated {
            if block_idx + 1 < blocks.len() {
                let next_idx = block_idx + 1;
                let args = coerce_stack_args(
                    &mut builder,
                    pointer_ty,
                    &stack,
                    entry_stacks.get(next_idx)?,
                )?;
                builder.ins().jump(blocks[next_idx], &args);
            } else if stack.len() == 1 {
                let value = stack.pop()?;
                write_native_return(&mut builder, out_ptr, ret, value)?;
                let status = builder.ins().iconst(types::I8, 0);
                builder.ins().return_(&[status]);
            } else if stack.is_empty() {
                return None;
            } else {
                return None;
            }
        }
    }

    builder.seal_all_blocks();
    builder.finalize();

    module.define_function(id, &mut ctx).ok()?;
    module.clear_context(&mut ctx);
    state.in_progress.remove(&key);
    state.compiled.insert(key.clone());
    pending.push(PendingCompiled {
        id,
        arity: func.params.len(),
        key,
    });
    Some(id)
}

fn block_starts(code: &[Instr]) -> Option<Vec<usize>> {
    let mut starts = BTreeSet::new();
    starts.insert(0usize);
    for (ip, instr) in code.iter().enumerate() {
        match instr {
            Instr::Jump(target)
            | Instr::JumpIfFalse(target)
            | Instr::JumpIfNull(target)
            | Instr::MatchLocal { jump: target, .. } => {
                if *target >= code.len() {
                    return None;
                }
                starts.insert(*target);
                if ip + 1 < code.len() {
                    starts.insert(ip + 1);
                }
            }
            Instr::Bang { .. } => {
                if ip + 1 < code.len() {
                    starts.insert(ip + 1);
                }
            }
            Instr::Await => {
                if ip + 1 < code.len() {
                    starts.insert(ip + 1);
                }
            }
            Instr::IterInit => {
                if ip + 1 < code.len() {
                    starts.insert(ip + 1);
                }
            }
            Instr::IterNext { jump } => {
                if *jump >= code.len() {
                    return None;
                }
                starts.insert(*jump);
                if ip + 1 < code.len() {
                    starts.insert(ip + 1);
                }
            }
            Instr::MakeStruct { .. } => {
                if ip + 1 < code.len() {
                    starts.insert(ip + 1);
                }
            }
            Instr::Add
            | Instr::Eq
            | Instr::NotEq
            | Instr::GetField { .. }
            | Instr::GetIndex
            | Instr::SetIndex
            | Instr::SetField { .. } => {
                if ip + 1 < code.len() {
                    starts.insert(ip + 1);
                }
            }
            Instr::Call {
                kind: CallKind::Function,
                ..
            } => {
                if ip + 1 < code.len() {
                    starts.insert(ip + 1);
                }
            }
            Instr::Call {
                kind: CallKind::Builtin,
                name,
                ..
            } if matches!(
                name.as_str(),
                "print"
                    | "input"
                    | "log"
                    | "env"
                    | "env_int"
                    | "env_float"
                    | "env_bool"
                    | "serve"
                    | "assert"
                    | "asset"
                    | "http.request"
                    | "http.get"
                    | "http.post"
                    | "request.header"
                    | "request.cookie"
                    | "response.header"
                    | "response.cookie"
                    | "response.delete_cookie"
                    | "time.now"
                    | "time.sleep"
                    | "time.format"
                    | "time.parse"
                    | "crypto.hash"
                    | "crypto.hmac"
                    | "crypto.random_bytes"
                    | "crypto.constant_time_eq"
                    | "range"
                    | "db.exec"
                    | "db.query"
                    | "db.one"
                    | "db.from"
                    | "db.tx_begin"
                    | "db.tx_commit"
                    | "db.tx_rollback"
                    | "query.select"
                    | "query.where"
                    | "query.order_by"
                    | "query.limit"
                    | "query.insert"
                    | "query.upsert"
                    | "query.update"
                    | "query.delete"
                    | "query.count"
                    | "query.one"
                    | "query.one_typed"
                    | "query.all"
                    | "query.all_typed"
                    | "query.exec"
                    | "query.sql"
                    | "query.params"
                    | "json.encode"
                    | "json.decode"
                    | "json.is_valid"
                    | "html.text"
                    | "html.raw"
                    | "html.node"
                    | "html.render"
                    | "svg.inline"
            ) || is_tooling_builtin(name) =>
            {
                if ip + 1 < code.len() {
                    starts.insert(ip + 1);
                }
            }
            Instr::LoadConfigField { .. } => {
                if ip + 1 < code.len() {
                    starts.insert(ip + 1);
                }
            }
            _ => {}
        }
    }
    Some(starts.into_iter().collect())
}

fn bool_to_i64(builder: &mut FunctionBuilder<'_>, value: ClifValue) -> ClifValue {
    let one = builder.ins().iconst(types::I64, 1);
    let zero = builder.ins().iconst(types::I64, 0);
    builder.ins().select(value, one, zero)
}

fn write_native_return(
    builder: &mut FunctionBuilder<'_>,
    out_ptr: ClifValue,
    ret: ReturnKind,
    value: StackValue,
) -> Option<()> {
    let (tag_value, payload) = match ret {
        _ if value.kind == JitType::Unit => stack_tag_payload(builder, value)?,
        _ if value.kind == JitType::Value => stack_tag_payload(builder, value)?,
        ReturnKind::Int if value.kind == JitType::Int => stack_tag_payload(builder, value)?,
        ReturnKind::Bool if value.kind == JitType::Bool => stack_tag_payload(builder, value)?,
        ReturnKind::Float if value.kind == JitType::Float => stack_tag_payload(builder, value)?,
        ReturnKind::Heap
            if matches!(
                value.kind,
                JitType::Heap | JitType::Struct | JitType::Enum | JitType::Boxed | JitType::Null
            ) =>
        {
            stack_tag_payload(builder, value)?
        }
        ReturnKind::Value => stack_tag_payload(builder, value)?,
        _ => return None,
    };
    builder.ins().store(MemFlags::new(), tag_value, out_ptr, 0);
    builder.ins().store(
        MemFlags::new(),
        payload,
        out_ptr,
        NATIVE_VALUE_PAYLOAD_OFFSET,
    );
    Some(())
}

fn load_call_result(
    builder: &mut FunctionBuilder<'_>,
    result_ptr: ClifValue,
    kind: JitType,
) -> Option<StackValue> {
    match kind {
        JitType::Value => Some(StackValue {
            value: result_ptr,
            kind,
        }),
        JitType::Unit => Some(StackValue {
            value: builder.ins().iconst(types::I64, 0),
            kind,
        }),
        JitType::Float => {
            let payload = builder.ins().load(
                types::I64,
                MemFlags::new(),
                result_ptr,
                NATIVE_VALUE_PAYLOAD_OFFSET,
            );
            let value = builder.ins().bitcast(types::F64, MemFlags::new(), payload);
            Some(StackValue { value, kind })
        }
        JitType::Int
        | JitType::Bool
        | JitType::Null
        | JitType::Heap
        | JitType::Struct
        | JitType::Enum
        | JitType::Boxed => {
            let payload = builder.ins().load(
                types::I64,
                MemFlags::new(),
                result_ptr,
                NATIVE_VALUE_PAYLOAD_OFFSET,
            );
            Some(StackValue {
                value: payload,
                kind,
            })
        }
    }
}

fn native_is_null(builder: &mut FunctionBuilder<'_>, value: StackValue) -> ClifValue {
    match value.kind {
        JitType::Null => {
            let one = builder.ins().iconst(types::I64, 1);
            builder.ins().icmp_imm(IntCC::Equal, one, 1)
        }
        JitType::Value => {
            let tag = builder
                .ins()
                .load(types::I64, MemFlags::new(), value.value, 0);
            builder
                .ins()
                .icmp_imm(IntCC::Equal, tag, NativeTag::Null as i64)
        }
        _ => {
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().icmp_imm(IntCC::Equal, zero, 1)
        }
    }
}

fn stack_tag_payload(
    builder: &mut FunctionBuilder<'_>,
    value: StackValue,
) -> Option<(ClifValue, ClifValue)> {
    match value.kind {
        JitType::Int => Some((
            builder.ins().iconst(types::I64, NativeTag::Int as i64),
            value.value,
        )),
        JitType::Bool => Some((
            builder.ins().iconst(types::I64, NativeTag::Bool as i64),
            value.value,
        )),
        JitType::Float => Some((
            builder.ins().iconst(types::I64, NativeTag::Float as i64),
            builder
                .ins()
                .bitcast(types::I64, MemFlags::new(), value.value),
        )),
        JitType::Null => Some((
            builder.ins().iconst(types::I64, NativeTag::Null as i64),
            builder.ins().iconst(types::I64, 0),
        )),
        JitType::Unit => Some((
            builder.ins().iconst(types::I64, NativeTag::Unit as i64),
            builder.ins().iconst(types::I64, 0),
        )),
        JitType::Heap | JitType::Struct | JitType::Enum | JitType::Boxed => Some((
            builder.ins().iconst(types::I64, NativeTag::Heap as i64),
            value.value,
        )),
        JitType::Value => {
            let tag = builder
                .ins()
                .load(types::I64, MemFlags::new(), value.value, 0);
            let payload = builder.ins().load(
                types::I64,
                MemFlags::new(),
                value.value,
                NATIVE_VALUE_PAYLOAD_OFFSET,
            );
            Some((tag, payload))
        }
    }
}

fn store_native_value(
    builder: &mut FunctionBuilder<'_>,
    base_ptr: ClifValue,
    offset: i32,
    value: StackValue,
) -> Option<()> {
    let (tag_value, payload) = stack_tag_payload(builder, value)?;
    builder
        .ins()
        .store(MemFlags::new(), tag_value, base_ptr, offset);
    builder.ins().store(
        MemFlags::new(),
        payload,
        base_ptr,
        offset + NATIVE_VALUE_PAYLOAD_OFFSET,
    );
    Some(())
}

fn return_kind(ty: &TypeRef, program: &IrProgram) -> Option<ReturnKind> {
    match &ty.kind {
        TypeRefKind::Simple(name) if name.name == "Int" => Some(ReturnKind::Int),
        TypeRefKind::Simple(name) if name.name == "Bool" => Some(ReturnKind::Bool),
        TypeRefKind::Simple(name) if name.name == "Float" => Some(ReturnKind::Float),
        TypeRefKind::Simple(name) if name.name == "Unit" => Some(ReturnKind::Value),
        TypeRefKind::Simple(name) if name.name == "String" => Some(ReturnKind::Heap),
        TypeRefKind::Simple(name) if name.name == "Bytes" => Some(ReturnKind::Heap),
        TypeRefKind::Simple(name) if name.name == "Html" => Some(ReturnKind::Heap),
        TypeRefKind::Simple(name) if program.types.contains_key(&name.name) => {
            Some(ReturnKind::Heap)
        }
        TypeRefKind::Simple(name) if program.enums.contains_key(&name.name) => {
            Some(ReturnKind::Heap)
        }
        TypeRefKind::Simple(name)
            if matches!(
                name.name.as_str(),
                "http.response" | "http.error" | "fs.error"
            ) =>
        {
            Some(ReturnKind::Value)
        }
        TypeRefKind::Optional(_) => Some(ReturnKind::Value),
        TypeRefKind::Result { ok, .. } => return_kind(ok, program),
        TypeRefKind::Refined { base, .. } if base.name == "Int" => Some(ReturnKind::Int),
        TypeRefKind::Refined { base, .. } if base.name == "Float" => Some(ReturnKind::Float),
        TypeRefKind::Refined { base, .. } if base.name == "Unit" => Some(ReturnKind::Value),
        TypeRefKind::Refined { base, .. } if base.name == "String" => Some(ReturnKind::Heap),
        TypeRefKind::Refined { base, .. } if base.name == "Bytes" => Some(ReturnKind::Heap),
        TypeRefKind::Refined { base, .. } if base.name == "Html" => Some(ReturnKind::Heap),
        TypeRefKind::Refined { base, .. } if program.types.contains_key(&base.name) => {
            Some(ReturnKind::Heap)
        }
        TypeRefKind::Generic { base, .. }
            if base.name == "List" || base.name == "Map" || base.name == "Task" =>
        {
            Some(ReturnKind::Heap)
        }
        TypeRefKind::Generic { base, args } if base.name == "Option" => {
            let _ = args;
            Some(ReturnKind::Value)
        }
        TypeRefKind::Generic { base, args } if base.name == "Result" => {
            let ok = args.get(0)?;
            return_kind(ok, program)
        }
        _ => None,
    }
}

fn return_jit_kind(ret: Option<&TypeRef>, program: &IrProgram) -> Option<JitType> {
    let ty = match ret {
        Some(ty) => ty,
        None => return Some(JitType::Value),
    };
    Some(jit_kind_for_type_ref(ty, program))
}

fn builtin_result_kind(name: &str) -> JitType {
    match name {
        "time.now" => JitType::Int,
        "query.count" => JitType::Int,
        "crypto.constant_time_eq" => JitType::Bool,
        "json.is_valid" => JitType::Bool,
        "text.len" | "text.byte_len" | "list.len" => JitType::Int,
        "text.chars" | "text.slice" => JitType::Heap,
        "process.exit" => JitType::Unit,
        _ => JitType::Value,
    }
}

fn jit_kind_for_type_ref(ty: &TypeRef, program: &IrProgram) -> JitType {
    match &ty.kind {
        TypeRefKind::Simple(name) => jit_kind_for_name(&name.name, program),
        TypeRefKind::Optional(_) => JitType::Value,
        TypeRefKind::Result { .. } => JitType::Value,
        TypeRefKind::Refined { base, .. } => jit_kind_for_name(&base.name, program),
        TypeRefKind::Generic { base, .. }
            if base.name == "List" || base.name == "Map" || base.name == "Task" =>
        {
            JitType::Heap
        }
        TypeRefKind::Generic { base, .. } if base.name == "Option" => JitType::Value,
        TypeRefKind::Generic { base, .. } if base.name == "Result" => JitType::Value,
        _ => JitType::Value,
    }
}

fn jit_kind_for_name(name: &str, program: &IrProgram) -> JitType {
    match name {
        "Int" => JitType::Int,
        "Bool" => JitType::Bool,
        "Float" => JitType::Float,
        "Unit" => JitType::Unit,
        "String" => JitType::Heap,
        "Bytes" => JitType::Heap,
        "Html" => JitType::Heap,
        _ if program.types.contains_key(name) => JitType::Struct,
        _ if program.enums.contains_key(name) => JitType::Enum,
        _ => JitType::Value,
    }
}

fn config_field_jit_kind(program: &IrProgram, config: &str, field: &str) -> Option<JitType> {
    let config = program.configs.get(config)?;
    let field_info = config.fields.iter().find(|info| info.name == field)?;
    Some(jit_kind_for_type_ref(&field_info.ty, program))
}

fn value_kind(value: &Value) -> Option<JitType> {
    match value {
        Value::Unit => Some(JitType::Unit),
        Value::Int(_) => Some(JitType::Int),
        Value::Bool(_) => Some(JitType::Bool),
        Value::Float(_) => Some(JitType::Float),
        Value::Null
        | Value::String(_)
        | Value::Bytes(_)
        | Value::Html(_)
        | Value::List(_)
        | Value::Map(_)
        | Value::Struct { .. }
        | Value::Enum { .. }
        | Value::ResultOk(_)
        | Value::ResultErr(_)
        | Value::Boxed(_)
        | Value::Task(_)
        | Value::Query(_)
        | Value::Iterator(_) => Some(JitType::Value),
        _ => None,
    }
}

fn clif_type(kind: &JitType, pointer_ty: types::Type) -> types::Type {
    match kind {
        JitType::Float => types::F64,
        JitType::Value => pointer_ty,
        JitType::Unit => types::I64,
        _ => types::I64,
    }
}

fn analyze_types(
    func: &Function,
    param_types: &[JitType],
    starts: &[usize],
    program: &IrProgram,
) -> Option<(Vec<JitType>, Vec<Vec<JitType>>, Vec<bool>)> {
    let mut locals: Vec<Option<JitType>> = vec![None; func.locals];
    for (idx, kind) in param_types.iter().enumerate() {
        if idx < locals.len() {
            locals[idx] = Some(*kind);
        }
    }
    let mut block_for_start = HashMap::new();
    for (idx, start) in starts.iter().enumerate() {
        block_for_start.insert(*start, idx);
    }
    let mut entry_stacks: Vec<Option<Vec<JitType>>> = vec![None; starts.len()];
    entry_stacks[0] = Some(Vec::new());
    let mut worklist: Vec<usize> = vec![0];
    while let Some(block_idx) = worklist.pop() {
        let start = *starts.get(block_idx)?;
        let end = if block_idx + 1 < starts.len() {
            starts[block_idx + 1]
        } else {
            func.code.len()
        };
        let mut stack = entry_stacks.get(block_idx)?.as_ref()?.clone();
        let mut terminated = false;
        let mut ip = start;
        while ip < end {
            match &func.code[ip] {
                Instr::Push(Const::Unit) => stack.push(JitType::Unit),
                Instr::Push(Const::Int(_)) => stack.push(JitType::Int),
                Instr::Push(Const::Bool(_)) => stack.push(JitType::Bool),
                Instr::Push(Const::Float(_)) => stack.push(JitType::Float),
                Instr::Push(Const::String(_)) => stack.push(JitType::Heap),
                Instr::Push(Const::Null) => stack.push(JitType::Null),
                Instr::MakeList { len } => {
                    for _ in 0..*len {
                        stack.pop()?;
                    }
                    stack.push(JitType::Heap);
                }
                Instr::MakeMap { len } => {
                    for _ in 0..*len {
                        let _value = stack.pop()?;
                        let _key = stack.pop()?;
                    }
                    stack.push(JitType::Heap);
                }
                Instr::MakeStruct { fields, .. } => {
                    for _ in 0..fields.len() {
                        let _ = stack.pop()?;
                    }
                    stack.push(JitType::Struct);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
                Instr::MakeEnum { argc, .. } => {
                    for _ in 0..*argc {
                        stack.pop()?;
                    }
                    stack.push(JitType::Enum);
                }
                Instr::MakeBox => {
                    let _value = stack.pop()?;
                    stack.push(JitType::Boxed);
                }
                Instr::WriteThrough => {
                    let current = stack.pop()?;
                    let value = stack.pop()?;
                    stack.push(write_through_kind(current, value).unwrap_or(value));
                }
                Instr::InterpString { parts } => {
                    for _ in 0..*parts {
                        stack.pop()?;
                    }
                    stack.push(JitType::Heap);
                }
                Instr::LoadLocal(slot) => {
                    let kind = match locals.get(*slot)? {
                        Some(kind) => *kind,
                        None => {
                            let slot_entry = locals.get_mut(*slot)?;
                            *slot_entry = Some(JitType::Value);
                            JitType::Value
                        }
                    };
                    stack.push(kind);
                }
                Instr::LoadConfigField { config, field } => {
                    let result_kind =
                        config_field_jit_kind(program, config, field).unwrap_or(JitType::Value);
                    stack.push(result_kind);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
                Instr::IterInit => {
                    let _ = stack.pop()?;
                    stack.push(JitType::Value);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
                Instr::IterNext { jump } => {
                    let _ = stack.pop()?;
                    let done_idx = *block_for_start.get(jump)?;
                    merge_block_stack(
                        &mut entry_stacks[done_idx],
                        &stack,
                        &mut worklist,
                        done_idx,
                    )?;
                    let mut ok_stack = stack.clone();
                    ok_stack.push(JitType::Value);
                    ok_stack.push(JitType::Value);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &ok_stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
                Instr::StoreLocal(slot) => {
                    let kind = stack.pop()?;
                    match locals.get_mut(*slot)? {
                        Some(existing) => {
                            let merged = merge_kind(*existing, kind)?;
                            if merged != *existing {
                                *existing = merged;
                                // Re-process all previously-visited blocks:
                                // earlier blocks may read this local via
                                // LoadLocal and their outgoing stacks must
                                // reflect the widened type.
                                for idx in 0..starts.len() {
                                    if entry_stacks.get(idx).map_or(false, |s| s.is_some())
                                        && !worklist.contains(&idx)
                                    {
                                        worklist.push(idx);
                                    }
                                }
                            }
                        }
                        slot_entry @ None => {
                            *slot_entry = Some(kind);
                        }
                    }
                }
                Instr::Pop => {
                    stack.pop()?;
                }
                Instr::Dup => {
                    let kind = *stack.last()?;
                    stack.push(kind);
                }
                Instr::Neg => {
                    let kind = stack.pop()?;
                    match kind {
                        JitType::Int | JitType::Float | JitType::Value => stack.push(kind),
                        _ => return None,
                    }
                }
                Instr::Not => {
                    let kind = stack.pop()?;
                    if !matches!(kind, JitType::Bool | JitType::Value) {
                        return None;
                    }
                    stack.push(JitType::Bool);
                }
                Instr::Add => {
                    let rhs = stack.pop()?;
                    let lhs = stack.pop()?;
                    if let Some(out) = numeric_kind(lhs, rhs, &func.code[ip]) {
                        stack.push(out);
                    } else {
                        stack.push(JitType::Value);
                        let ok_ip = ip + 1;
                        let ok_idx = *block_for_start.get(&ok_ip)?;
                        merge_block_stack(
                            &mut entry_stacks[ok_idx],
                            &stack,
                            &mut worklist,
                            ok_idx,
                        )?;
                        terminated = true;
                        break;
                    }
                }
                Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod => {
                    let rhs = stack.pop()?;
                    let lhs = stack.pop()?;
                    let out = match numeric_kind(lhs, rhs, &func.code[ip]) {
                        Some(out) => out,
                        None if either_value(lhs, rhs) => JitType::Value,
                        None => return None,
                    };
                    stack.push(out);
                }
                Instr::Eq | Instr::NotEq | Instr::Lt | Instr::LtEq | Instr::Gt | Instr::GtEq => {
                    let rhs = stack.pop()?;
                    let lhs = stack.pop()?;
                    if let Some(out) = compare_kind(lhs, rhs, &func.code[ip]) {
                        stack.push(out);
                    } else if matches!(func.code[ip], Instr::Eq | Instr::NotEq)
                        || either_value(lhs, rhs)
                    {
                        stack.push(JitType::Bool);
                    } else {
                        return None;
                    }
                }
                Instr::And | Instr::Or => {
                    let rhs = stack.pop()?;
                    let lhs = stack.pop()?;
                    let boolish = |kind| matches!(kind, JitType::Bool | JitType::Value);
                    if !boolish(lhs) || !boolish(rhs) {
                        return None;
                    }
                    stack.push(JitType::Bool);
                }
                Instr::Jump(target) => {
                    let target_idx = *block_for_start.get(target)?;
                    merge_block_stack(
                        &mut entry_stacks[target_idx],
                        &stack,
                        &mut worklist,
                        target_idx,
                    )?;
                    terminated = true;
                    break;
                }
                Instr::Call { name, argc, kind } => {
                    let result_kind = match kind {
                        CallKind::Builtin => {
                            match name.as_str() {
                                "print"
                                | "input"
                                | "log"
                                | "env"
                                | "env_int"
                                | "env_float"
                                | "env_bool"
                                | "serve"
                                | "assert"
                                | "asset"
                                | "http.request"
                                | "http.get"
                                | "http.post"
                                | "request.header"
                                | "request.cookie"
                                | "response.header"
                                | "response.cookie"
                                | "response.delete_cookie"
                                | "time.now"
                                | "time.sleep"
                                | "time.format"
                                | "time.parse"
                                | "crypto.hash"
                                | "crypto.hmac"
                                | "crypto.random_bytes"
                                | "crypto.constant_time_eq"
                                | "range"
                                | "db.exec"
                                | "db.query"
                                | "db.one"
                                | "db.from"
                                | "db.tx_begin"
                                | "db.tx_commit"
                                | "db.tx_rollback"
                                | "query.select"
                                | "query.where"
                                | "query.order_by"
                                | "query.limit"
                                | "query.insert"
                                | "query.upsert"
                                | "query.update"
                                | "query.delete"
                                | "query.count"
                                | "query.one"
                                | "query.one_typed"
                                | "query.all"
                                | "query.all_typed"
                                | "query.exec"
                                | "query.sql"
                                | "query.params"
                                | "json.encode"
                                | "json.decode"
                                | "json.is_valid"
                                | "html.text"
                                | "html.raw"
                                | "html.node"
                                | "html.render"
                                | "svg.inline" => {}
                                other if is_tooling_builtin(other) => {}
                                _ => return None,
                            }
                            builtin_result_kind(name)
                        }
                        CallKind::Function => {
                            if let Some(callee) = program
                                .functions
                                .get(name)
                                .or_else(|| program.apps.get(name))
                                .or_else(|| {
                                    program
                                        .apps
                                        .values()
                                        .find(|func| func.name == name.as_str())
                                })
                            {
                                return_jit_kind(callee.ret.as_ref(), program)
                                    .unwrap_or(JitType::Value)
                            } else {
                                // Unknown callee — will produce a runtime error
                                // during codegen; treat as returning Value so
                                // type analysis does not bail out.
                                JitType::Value
                            }
                        }
                    };
                    for _ in 0..*argc {
                        let _ = stack.pop()?;
                    }
                    stack.push(result_kind);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
                Instr::Spawn { argc, .. } => {
                    for _ in 0..*argc {
                        let _ = stack.pop()?;
                    }
                    stack.push(JitType::Value);
                }
                Instr::JumpIfFalse(target) => {
                    let cond = stack.pop()?;
                    if !matches!(cond, JitType::Bool | JitType::Value) {
                        return None;
                    }
                    let target_idx = *block_for_start.get(target)?;
                    merge_block_stack(
                        &mut entry_stacks[target_idx],
                        &stack,
                        &mut worklist,
                        target_idx,
                    )?;
                    let else_ip = ip + 1;
                    let else_idx = *block_for_start.get(&else_ip)?;
                    merge_block_stack(
                        &mut entry_stacks[else_idx],
                        &stack,
                        &mut worklist,
                        else_idx,
                    )?;
                    terminated = true;
                    break;
                }
                Instr::MatchLocal { bindings, jump, .. } => {
                    for (_, slot) in bindings {
                        let entry = locals.get_mut(*slot)?;
                        if entry.is_none() {
                            *entry = Some(JitType::Value);
                        }
                    }
                    let target_idx = *block_for_start.get(jump)?;
                    merge_block_stack(
                        &mut entry_stacks[target_idx],
                        &stack,
                        &mut worklist,
                        target_idx,
                    )?;
                    let else_ip = ip + 1;
                    let else_idx = *block_for_start.get(&else_ip)?;
                    merge_block_stack(
                        &mut entry_stacks[else_idx],
                        &stack,
                        &mut worklist,
                        else_idx,
                    )?;
                    terminated = true;
                    break;
                }
                Instr::JumpIfNull(target) => {
                    let _value = stack.pop()?;
                    let target_idx = *block_for_start.get(target)?;
                    merge_block_stack(
                        &mut entry_stacks[target_idx],
                        &stack,
                        &mut worklist,
                        target_idx,
                    )?;
                    let else_ip = ip + 1;
                    let else_idx = *block_for_start.get(&else_ip)?;
                    merge_block_stack(
                        &mut entry_stacks[else_idx],
                        &stack,
                        &mut worklist,
                        else_idx,
                    )?;
                    terminated = true;
                    break;
                }
                Instr::Bang { has_error } => {
                    if *has_error {
                        let _ = stack.pop()?;
                    }
                    let _ = stack.pop()?;
                    stack.push(JitType::Value);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
                Instr::Await => {
                    let _ = stack.pop()?;
                    stack.push(JitType::Value);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
                Instr::Return => {
                    let _ = stack.pop()?;
                    terminated = true;
                    break;
                }
                Instr::RuntimeError(_) => {
                    terminated = true;
                    break;
                }
                Instr::GetField { .. } => {
                    let base = stack.pop()?;
                    match base {
                        JitType::Struct | JitType::Heap | JitType::Value => {}
                        _ => return None,
                    }
                    stack.push(JitType::Value);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
                Instr::GetIndex => {
                    let _ = stack.pop()?;
                    let _ = stack.pop()?;
                    stack.push(JitType::Value);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
                Instr::SetIndex => {
                    let _ = stack.pop()?;
                    let _ = stack.pop()?;
                    let _ = stack.pop()?;
                    stack.push(JitType::Value);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
                Instr::SetField { .. } => {
                    let _ = stack.pop()?;
                    let _ = stack.pop()?;
                    stack.push(JitType::Value);
                    let ok_ip = ip + 1;
                    let ok_idx = *block_for_start.get(&ok_ip)?;
                    merge_block_stack(&mut entry_stacks[ok_idx], &stack, &mut worklist, ok_idx)?;
                    terminated = true;
                    break;
                }
            }
            ip += 1;
        }
        if !terminated && block_idx + 1 < starts.len() {
            let next_idx = block_idx + 1;
            merge_block_stack(&mut entry_stacks[next_idx], &stack, &mut worklist, next_idx)?;
        }
    }

    let locals = locals
        .into_iter()
        .map(|kind| kind.unwrap_or(JitType::Int))
        .collect();
    let reachable = entry_stacks.iter().map(Option::is_some).collect();
    let entry_stacks = entry_stacks
        .into_iter()
        .map(|stack| stack.unwrap_or_default())
        .collect();
    Some((locals, entry_stacks, reachable))
}

fn merge_block_stack(
    existing: &mut Option<Vec<JitType>>,
    incoming: &[JitType],
    worklist: &mut Vec<usize>,
    block_idx: usize,
) -> Option<()> {
    match existing {
        Some(stack) => {
            if stack.len() != incoming.len() {
                return None;
            }
            let mut changed = false;
            for (slot, next) in stack.iter_mut().zip(incoming.iter()) {
                let merged = merge_kind(*slot, *next)?;
                if merged != *slot {
                    *slot = merged;
                    changed = true;
                }
            }
            if changed && !worklist.contains(&block_idx) {
                worklist.push(block_idx);
            }
        }
        slot @ None => {
            *slot = Some(incoming.to_vec());
            if !worklist.contains(&block_idx) {
                worklist.push(block_idx);
            }
        }
    }
    Some(())
}

/// Result kind of `Instr::WriteThrough`, or `None` when `current` cannot be a box
/// and the assigned value passes through unchanged.
fn write_through_kind(current: JitType, value: JitType) -> Option<JitType> {
    match current {
        JitType::Boxed => Some(JitType::Boxed),
        JitType::Value => Some(JitType::Value),
        // A `String`, list or struct typed local may hold a box at runtime.
        JitType::Heap | JitType::Struct | JitType::Enum if current == value => Some(current),
        JitType::Heap | JitType::Struct | JitType::Enum => Some(JitType::Value),
        _ => None,
    }
}

fn merge_kind(lhs: JitType, rhs: JitType) -> Option<JitType> {
    if lhs == rhs {
        return Some(lhs);
    }
    if lhs == JitType::Value || rhs == JitType::Value {
        return Some(JitType::Value);
    }
    if lhs == JitType::Unit || rhs == JitType::Unit {
        return Some(JitType::Value);
    }
    if lhs == JitType::Null || rhs == JitType::Null {
        return Some(JitType::Value);
    }
    if lhs == JitType::Boxed || rhs == JitType::Boxed {
        return Some(JitType::Value);
    }
    None
}

fn coerce_stack_args(
    builder: &mut FunctionBuilder<'_>,
    pointer_ty: types::Type,
    stack: &[StackValue],
    target: &[JitType],
) -> Option<Vec<BlockArg>> {
    if stack.len() != target.len() {
        return None;
    }
    let mut args = Vec::with_capacity(stack.len());
    for (value, target_kind) in stack.iter().zip(target.iter()) {
        if value.kind == *target_kind {
            args.push(BlockArg::Value(value.value));
        } else if *target_kind == JitType::Value {
            let ptr = ensure_value_ptr(builder, pointer_ty, *value)?;
            args.push(BlockArg::Value(ptr));
        } else {
            return None;
        }
    }
    Some(args)
}

fn ensure_value_ptr(
    builder: &mut FunctionBuilder<'_>,
    pointer_ty: types::Type,
    value: StackValue,
) -> Option<ClifValue> {
    if value.kind == JitType::Value {
        return Some(value.value);
    }
    let slot = builder.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        NATIVE_VALUE_SIZE as u32,
        NATIVE_VALUE_ALIGN_SHIFT,
    ));
    let ptr = builder.ins().stack_addr(pointer_ty, slot, 0);
    store_native_value(builder, ptr, 0, value)?;
    Some(ptr)
}

fn canonical_param_kind(kind: JitType) -> JitType {
    match kind {
        JitType::Int | JitType::Bool | JitType::Float | JitType::Unit => kind,
        _ => JitType::Value,
    }
}

fn copy_native_value(builder: &mut FunctionBuilder<'_>, src: ClifValue, dst: ClifValue) {
    let tag = builder.ins().load(types::I64, MemFlags::new(), src, 0);
    let payload = builder.ins().load(
        types::I64,
        MemFlags::new(),
        src,
        NATIVE_VALUE_PAYLOAD_OFFSET,
    );
    builder.ins().store(MemFlags::new(), tag, dst, 0);
    builder
        .ins()
        .store(MemFlags::new(), payload, dst, NATIVE_VALUE_PAYLOAD_OFFSET);
}

fn numeric_kind(lhs: JitType, rhs: JitType, op: &Instr) -> Option<JitType> {
    match (lhs, rhs) {
        (JitType::Int, JitType::Int) => Some(JitType::Int),
        (JitType::Float, JitType::Float) => match op {
            Instr::Mod => None,
            _ => Some(JitType::Float),
        },
        (JitType::Float, JitType::Int) | (JitType::Int, JitType::Float) => match op {
            Instr::Mod => None,
            _ => Some(JitType::Float),
        },
        _ => None,
    }
}

fn compare_kind(lhs: JitType, rhs: JitType, op: &Instr) -> Option<JitType> {
    match (lhs, rhs) {
        (JitType::Int, JitType::Int) => Some(JitType::Bool),
        (JitType::Float, JitType::Float) => Some(JitType::Bool),
        (JitType::Int, JitType::Float) | (JitType::Float, JitType::Int) => Some(JitType::Bool),
        (JitType::Bool, JitType::Bool) => match op {
            Instr::Eq | Instr::NotEq => Some(JitType::Bool),
            _ => None,
        },
        _ => None,
    }
}

/// Integer `/` and `%` with the language semantics (spec/runtime.md, "Integer arithmetic"):
/// a zero divisor raises the runtime error `integer division by zero` (through the same
/// host path as dynamic operands, so the message matches the AST backend), and
/// `i64::MIN / -1` wraps to `i64::MIN` and `i64::MIN % -1` is `0`. Plain `sdiv`/`srem` trap
/// the process in both cases.
fn emit_int_div_mod<M: Module>(
    builder: &mut FunctionBuilder<'_>,
    module: &mut M,
    ctx: &DynamicOpContext,
    op: &Instr,
    lhs: StackValue,
    rhs: StackValue,
) -> Option<StackValue> {
    let zero_block = builder.create_block();
    let ok_block = builder.create_block();
    let is_zero = builder.ins().icmp_imm(IntCC::Equal, rhs.value, 0);
    builder.ins().brif(is_zero, zero_block, &[], ok_block, &[]);

    builder.switch_to_block(zero_block);
    // The host operation fails for a zero divisor and returns from the function.
    emit_dynamic_op(builder, module, ctx, dynamic_binary(op)?, lhs, Some(rhs))?;
    builder.ins().trap(TrapCode::user(1)?);

    builder.switch_to_block(ok_block);
    let is_minus_one = builder.ins().icmp_imm(IntCC::Equal, rhs.value, -1);
    let one = builder.ins().iconst(types::I64, 1);
    let safe_rhs = builder.ins().select(is_minus_one, one, rhs.value);
    let value = match op {
        Instr::Div => {
            let quotient = builder.ins().sdiv(lhs.value, safe_rhs);
            let negated = builder.ins().ineg(lhs.value);
            builder.ins().select(is_minus_one, negated, quotient)
        }
        Instr::Mod => builder.ins().srem(lhs.value, safe_rhs),
        _ => return None,
    };
    Some(StackValue {
        value,
        kind: JitType::Int,
    })
}

fn numeric_binop(
    builder: &mut FunctionBuilder<'_>,
    lhs: &StackValue,
    rhs: &StackValue,
    op: &Instr,
) -> Option<StackValue> {
    match (lhs.kind, rhs.kind) {
        (JitType::Int, JitType::Int) => {
            let value = match op {
                Instr::Add => builder.ins().iadd(lhs.value, rhs.value),
                Instr::Sub => builder.ins().isub(lhs.value, rhs.value),
                Instr::Mul => builder.ins().imul(lhs.value, rhs.value),
                Instr::Div => builder.ins().sdiv(lhs.value, rhs.value),
                Instr::Mod => builder.ins().srem(lhs.value, rhs.value),
                _ => return None,
            };
            Some(StackValue {
                value,
                kind: JitType::Int,
            })
        }
        (JitType::Float, JitType::Float) => {
            if matches!(op, Instr::Mod) {
                return None;
            }
            let value = match op {
                Instr::Add => builder.ins().fadd(lhs.value, rhs.value),
                Instr::Sub => builder.ins().fsub(lhs.value, rhs.value),
                Instr::Mul => builder.ins().fmul(lhs.value, rhs.value),
                Instr::Div => builder.ins().fdiv(lhs.value, rhs.value),
                _ => return None,
            };
            Some(StackValue {
                value,
                kind: JitType::Float,
            })
        }
        (JitType::Float, JitType::Int) | (JitType::Int, JitType::Float) => {
            if matches!(op, Instr::Mod) {
                return None;
            }
            let lhs_f = to_float(builder, lhs)?;
            let rhs_f = to_float(builder, rhs)?;
            let value = match op {
                Instr::Add => builder.ins().fadd(lhs_f, rhs_f),
                Instr::Sub => builder.ins().fsub(lhs_f, rhs_f),
                Instr::Mul => builder.ins().fmul(lhs_f, rhs_f),
                Instr::Div => builder.ins().fdiv(lhs_f, rhs_f),
                _ => return None,
            };
            Some(StackValue {
                value,
                kind: JitType::Float,
            })
        }
        _ => None,
    }
}

fn either_value(lhs: JitType, rhs: JitType) -> bool {
    lhs == JitType::Value || rhs == JitType::Value
}

fn dynamic_binary(instr: &Instr) -> Option<DynamicOp> {
    Some(DynamicOp::Binary(match instr {
        Instr::Sub => BinaryOp::Sub,
        Instr::Mul => BinaryOp::Mul,
        Instr::Div => BinaryOp::Div,
        Instr::Mod => BinaryOp::Mod,
        Instr::Lt => BinaryOp::Lt,
        Instr::LtEq => BinaryOp::LtEq,
        Instr::Gt => BinaryOp::Gt,
        Instr::GtEq => BinaryOp::GtEq,
        Instr::And => BinaryOp::And,
        Instr::Or => BinaryOp::Or,
        _ => return None,
    }))
}

/// What a dynamic operator needs from the function being compiled.
struct DynamicOpContext {
    hostcall: FuncId,
    pointer_ty: types::Type,
    heap_ptr: ClifValue,
    out_ptr: ClifValue,
}

/// Evaluates an operator whose operand types are only known at run time, returning from
/// the function on error. Stays within the caller's control flow, so it needs no block
/// split in `block_starts`.
fn emit_dynamic_op<M: Module>(
    builder: &mut FunctionBuilder<'_>,
    module: &mut M,
    ctx: &DynamicOpContext,
    op: DynamicOp,
    lhs: StackValue,
    rhs: Option<StackValue>,
) -> Option<StackValue> {
    let code = DYNAMIC_OPS
        .iter()
        .position(|candidate| dynamic_op_eq(*candidate, op))?;
    let slot = builder.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        (NATIVE_VALUE_SIZE * 2) as u32,
        NATIVE_VALUE_ALIGN_SHIFT,
    ));
    let args = builder.ins().stack_addr(ctx.pointer_ty, slot, 0);
    store_native_value(builder, args, 0, lhs)?;
    let rhs = match rhs {
        Some(rhs) => rhs,
        None => StackValue {
            value: builder.ins().iconst(types::I64, 0),
            kind: JitType::Unit,
        },
    };
    store_native_value(builder, args, NATIVE_VALUE_SIZE, rhs)?;
    let out_slot = builder.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        NATIVE_VALUE_SIZE as u32,
        NATIVE_VALUE_ALIGN_SHIFT,
    ));
    let result = builder.ins().stack_addr(ctx.pointer_ty, out_slot, 0);
    let code = builder.ins().iconst(types::I64, code as i64);
    let func_ref = module.declare_func_in_func(ctx.hostcall, builder.func);
    let call = builder
        .ins()
        .call(func_ref, &[ctx.heap_ptr, args, code, result]);
    let status = builder.inst_results(call)[0];
    let ok_block = builder.create_block();
    let err_block = builder.create_block();
    let is_ok = builder.ins().icmp_imm(IntCC::Equal, status, 0);
    builder.ins().brif(is_ok, ok_block, &[], err_block, &[]);
    builder.switch_to_block(err_block);
    copy_native_value(builder, result, ctx.out_ptr);
    builder.ins().return_(&[status]);
    builder.switch_to_block(ok_block);
    let is_bool = match op {
        DynamicOp::Not | DynamicOp::Condition => true,
        DynamicOp::Neg => false,
        DynamicOp::Binary(op) => !matches!(
            op,
            BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod
        ),
    };
    load_call_result(
        builder,
        result,
        if is_bool {
            JitType::Bool
        } else {
            JitType::Value
        },
    )
}

fn dynamic_op_eq(lhs: DynamicOp, rhs: DynamicOp) -> bool {
    match (lhs, rhs) {
        (DynamicOp::Binary(lhs), DynamicOp::Binary(rhs)) => {
            std::mem::discriminant(&lhs) == std::mem::discriminant(&rhs)
        }
        _ => std::mem::discriminant(&lhs) == std::mem::discriminant(&rhs),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fuse_native_dynamic_op(
    heap: *mut NativeHeap,
    args: *const NativeValue,
    code: u64,
    out: *mut NativeValue,
) -> u8 {
    let heap = unsafe { heap.as_mut() };
    let Some(heap) = heap else {
        return 2;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 2;
    };
    let args = unsafe { std::slice::from_raw_parts(args, 2) };
    if let Some(op) = usize::try_from(code)
        .ok()
        .and_then(|code| DYNAMIC_OPS.get(code))
    {
        if let Some(value) = native_dynamic_fast(*op, args[0], args[1]) {
            *out = value;
            return 0;
        }
    }
    let (Some(op), Some(lhs), Some(rhs)) = (
        usize::try_from(code)
            .ok()
            .and_then(|code| DYNAMIC_OPS.get(code)),
        args[0].to_value(heap),
        args[1].to_value(heap),
    ) else {
        return builtin_runtime_error(out, heap, "unsupported operands");
    };
    let value = match Interpreter::eval_dynamic_op(*op, lhs, rhs) {
        Ok(value) => value,
        Err(message) => return builtin_runtime_error(out, heap, message),
    };
    let Some(native) = NativeValue::from_value(&value, heap) else {
        return builtin_runtime_error(out, heap, "operator result unsupported");
    };
    *out = native;
    0
}

fn compare_op(
    builder: &mut FunctionBuilder<'_>,
    lhs: &StackValue,
    rhs: &StackValue,
    op: &Instr,
) -> Option<StackValue> {
    let cmp = match (lhs.kind, rhs.kind) {
        (JitType::Int, JitType::Int) => {
            let cc = match op {
                Instr::Eq => IntCC::Equal,
                Instr::NotEq => IntCC::NotEqual,
                Instr::Lt => IntCC::SignedLessThan,
                Instr::LtEq => IntCC::SignedLessThanOrEqual,
                Instr::Gt => IntCC::SignedGreaterThan,
                Instr::GtEq => IntCC::SignedGreaterThanOrEqual,
                _ => return None,
            };
            builder.ins().icmp(cc, lhs.value, rhs.value)
        }
        (JitType::Float, JitType::Float) => {
            let cc = match op {
                Instr::Eq => FloatCC::Equal,
                Instr::NotEq => FloatCC::NotEqual,
                Instr::Lt => FloatCC::LessThan,
                Instr::LtEq => FloatCC::LessThanOrEqual,
                Instr::Gt => FloatCC::GreaterThan,
                Instr::GtEq => FloatCC::GreaterThanOrEqual,
                _ => return None,
            };
            builder.ins().fcmp(cc, lhs.value, rhs.value)
        }
        (JitType::Int, JitType::Float) | (JitType::Float, JitType::Int) => {
            let cc = match op {
                Instr::Eq => FloatCC::Equal,
                Instr::NotEq => FloatCC::NotEqual,
                Instr::Lt => FloatCC::LessThan,
                Instr::LtEq => FloatCC::LessThanOrEqual,
                Instr::Gt => FloatCC::GreaterThan,
                Instr::GtEq => FloatCC::GreaterThanOrEqual,
                _ => return None,
            };
            let lhs_f = to_float(builder, lhs)?;
            let rhs_f = to_float(builder, rhs)?;
            builder.ins().fcmp(cc, lhs_f, rhs_f)
        }
        (JitType::Bool, JitType::Bool) => {
            let cc = match op {
                Instr::Eq => IntCC::Equal,
                Instr::NotEq => IntCC::NotEqual,
                _ => return None,
            };
            builder.ins().icmp(cc, lhs.value, rhs.value)
        }
        _ => return None,
    };
    Some(StackValue {
        value: bool_to_i64(builder, cmp),
        kind: JitType::Bool,
    })
}

fn to_float(builder: &mut FunctionBuilder<'_>, value: &StackValue) -> Option<ClifValue> {
    match value.kind {
        JitType::Float => Some(value.value),
        JitType::Int => Some(builder.ins().fcvt_from_sint(types::F64, value.value)),
        _ => None,
    }
}

pub(crate) fn jit_symbol(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 16);
    out.push_str("__fuse_jit_");
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}
