use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crate::db::Db;
use crate::interp::{HtmlNode, IteratorValue, Task, TaskResult, Value};
use crate::ir::TypeInfo;

/// The fields of a struct value, in declaration order of the literal. Records are built once per
/// token by the FUSE lexer and similar code, so construction is the hot path: a short vector of
/// shared (`Arc<str>`) names replaces a hash map that cloned every name into a new `String`.
/// Structs have few fields, so a linear scan beats hashing.
#[derive(Clone, Debug, Default)]
pub struct NativeFields(Vec<(Arc<str>, NativeValue)>);

impl NativeFields {
    pub fn with_capacity(capacity: usize) -> Self {
        Self(Vec::with_capacity(capacity))
    }

    pub fn from_map(map: HashMap<String, NativeValue>) -> Self {
        Self(
            map.into_iter()
                .map(|(key, value)| (Arc::from(key), value))
                .collect(),
        )
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&NativeValue> {
        self.0
            .iter()
            .find(|(name, _)| &**name == key)
            .map(|(_, value)| value)
    }

    pub fn values(&self) -> impl Iterator<Item = &NativeValue> {
        self.0.iter().map(|(_, value)| value)
    }

    /// Sets `key`, replacing an existing field of that name.
    pub fn insert(&mut self, key: Arc<str>, value: NativeValue) {
        match self.0.iter_mut().find(|(name, _)| **name == *key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((key, value)),
        }
    }

    /// `insert` for a name that is not already shared.
    pub fn set(&mut self, key: &str, value: NativeValue) {
        match self.0.iter_mut().find(|(name, _)| &**name == key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((Arc::from(key), value)),
        }
    }
}

impl<'a> IntoIterator for &'a NativeFields {
    type Item = (&'a Arc<str>, &'a NativeValue);
    type IntoIter = std::iter::Map<
        std::slice::Iter<'a, (Arc<str>, NativeValue)>,
        fn(&'a (Arc<str>, NativeValue)) -> (&'a Arc<str>, &'a NativeValue),
    >;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(|(key, value)| (key, value))
    }
}

/// Hashes a `u64` handle to itself: the keys are already distinct small integers.
#[derive(Default)]
pub struct HandleHasher(u64);

impl std::hash::Hasher for HandleHasher {
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(*byte);
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = value.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type HandleMap<V> = HashMap<u64, V, std::hash::BuildHasherDefault<HandleHasher>>;

#[repr(u64)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NativeTag {
    Int,
    Bool,
    Float,
    Null,
    Heap,
    Unit,
}

#[derive(Clone, Debug)]
pub enum HeapValue {
    String(String),
    Bytes(Vec<u8>),
    Html(HtmlNode),
    List(NativeList),
    Map(NativeMap),
    Iterator(NativeIterator),
    Struct {
        name: Arc<str>,
        fields: NativeFields,
    },
    Enum {
        name: String,
        variant: String,
        payload: Vec<NativeValue>,
    },
    Query(crate::db::Query),
    ResultOk(NativeValue),
    ResultErr(NativeValue),
    Boxed(NativeValue),
    Task(TaskValue),
}

/// An immutable list: a view of the first `len` items of a shared buffer. Appending to
/// the longest view extends the buffer in place, so `xs = xs + [e]` is amortized O(1);
/// shorter views keep their own length and never observe the new items.
///
/// `set` works like `NativeMap::set`: the buffer moves to the new version and the old one
/// becomes a one-entry diff against it, so `xs[i] = v` on the newest version is O(1) and
/// older versions still read their own items.
#[derive(Clone, Debug)]
pub struct NativeList {
    node: Rc<RefCell<ListNode>>,
    /// `(type key, n)`: the first `n` items passed runtime validation against that type.
    /// It is shared by the views of one buffer (items are only appended there); `set`
    /// starts a new one for the new version.
    validated: Rc<RefCell<Vec<(String, usize)>>>,
    len: usize,
}

#[derive(Debug)]
enum ListNode {
    Root(Vec<NativeValue>),
    /// This version is `next` with `items[index]` equal to `value`.
    Diff {
        index: usize,
        value: NativeValue,
        next: Rc<RefCell<ListNode>>,
    },
}

impl NativeList {
    pub fn new(items: Vec<NativeValue>) -> Self {
        let len = items.len();
        Self {
            node: Rc::new(RefCell::new(ListNode::Root(items))),
            validated: Rc::new(RefCell::new(Vec::new())),
            len,
        }
    }

    /// How many leading items of this view are known to satisfy the type named `key`.
    pub fn validated_len(&self, key: &str) -> usize {
        self.validated
            .borrow()
            .iter()
            .find(|(k, _)| k == key)
            .map_or(0, |(_, n)| (*n).min(self.len))
    }

    /// Records that the first `n` items satisfy the type named `key`.
    pub fn mark_validated(&self, key: &str, n: usize) {
        let mut memo = self.validated.borrow_mut();
        match memo.iter_mut().find(|(k, _)| k == key) {
            Some((_, known)) => *known = (*known).max(n),
            None => {
                if memo.len() >= 4 {
                    memo.remove(0);
                }
                memo.push((key.to_string(), n));
            }
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn get(&self, index: usize) -> Option<NativeValue> {
        if index >= self.len {
            return None;
        }
        let mut node = Rc::clone(&self.node);
        loop {
            let next = match &*node.borrow() {
                ListNode::Root(items) => return items.get(index).copied(),
                ListNode::Diff {
                    index: i,
                    value,
                    next,
                } => {
                    if *i == index {
                        return Some(*value);
                    }
                    Rc::clone(next)
                }
            };
            node = next;
        }
    }

    pub fn to_vec(&self) -> Vec<NativeValue> {
        let mut diffs: Vec<(usize, NativeValue)> = Vec::new();
        let mut node = Rc::clone(&self.node);
        let mut out = loop {
            let next = match &*node.borrow() {
                ListNode::Root(items) => break items[..self.len].to_vec(),
                ListNode::Diff { index, value, next } => {
                    diffs.push((*index, *value));
                    Rc::clone(next)
                }
            };
            node = next;
        };
        // Diffs nearest this version apply last.
        for (index, value) in diffs.into_iter().rev() {
            if index < out.len() {
                out[index] = value;
            }
        }
        out
    }

    /// `self` with `items[index]` set to `value` (`index < len`). O(1) when `self` is the
    /// newest version of its buffer.
    pub fn set(&self, index: usize, value: NativeValue) -> Self {
        debug_assert!(index < self.len);
        let mut node = self.node.borrow_mut();
        if let ListNode::Root(items) = &mut *node {
            let old = std::mem::replace(&mut items[index], value);
            let table = std::mem::take(items);
            let fresh = Rc::new(RefCell::new(ListNode::Root(table)));
            *node = ListNode::Diff {
                index,
                value: old,
                next: Rc::clone(&fresh),
            };
            // Items before `index` are unchanged, so what was validated there stays valid.
            let validated = self
                .validated
                .borrow()
                .iter()
                .map(|(key, n)| (key.clone(), (*n).min(index)))
                .collect();
            return Self {
                node: fresh,
                validated: Rc::new(RefCell::new(validated)),
                len: self.len,
            };
        }
        drop(node);
        let mut items = self.to_vec();
        items[index] = value;
        Self::new(items)
    }

    /// `self + other` without copying `other` first.
    pub fn appended_list(&self, other: &NativeList) -> Self {
        if Rc::ptr_eq(&self.node, &other.node) {
            return self.appended(&other.to_vec());
        }
        if let ListNode::Root(tail) = &*other.node.borrow() {
            return self.appended(&tail[..other.len]);
        }
        self.appended(&other.to_vec())
    }

    pub fn appended(&self, tail: &[NativeValue]) -> Self {
        let len = self.len + tail.len();
        {
            let mut node = self.node.borrow_mut();
            if let ListNode::Root(items) = &mut *node {
                if items.len() == self.len {
                    items.extend_from_slice(tail);
                    return Self {
                        node: Rc::clone(&self.node),
                        validated: Rc::clone(&self.validated),
                        len,
                    };
                }
            }
        }
        let mut items = Vec::with_capacity(len);
        items.extend_from_slice(&self.to_vec());
        items.extend_from_slice(tail);
        let list = Self::new(items);
        // The copied prefix is the same items, so what was validated stays validated.
        *list.validated.borrow_mut() = self
            .validated
            .borrow()
            .iter()
            .map(|(key, n)| (key.clone(), (*n).min(self.len)))
            .collect();
        list
    }
}

/// An immutable map. A version is either the root (it owns the table) or a diff against a
/// newer version. `set` moves the table to the new version and turns the old one into a
/// diff, so `m[k] = v` on the latest version is O(1) and older versions stay readable.
#[derive(Clone, Debug)]
pub struct NativeMap {
    node: Rc<RefCell<MapNode>>,
}

#[derive(Debug)]
enum MapNode {
    Root(std::collections::HashMap<String, NativeValue>),
    /// This version is `next` with `key` set to `value` (removed when `None`).
    Diff {
        key: String,
        value: Option<NativeValue>,
        next: Rc<RefCell<MapNode>>,
    },
}

impl NativeMap {
    pub fn new(items: std::collections::HashMap<String, NativeValue>) -> Self {
        Self {
            node: Rc::new(RefCell::new(MapNode::Root(items))),
        }
    }

    pub fn get(&self, key: &str) -> Option<NativeValue> {
        let mut node = Rc::clone(&self.node);
        loop {
            let next = match &*node.borrow() {
                MapNode::Root(items) => return items.get(key).copied(),
                MapNode::Diff {
                    key: k,
                    value,
                    next,
                } => {
                    if k == key {
                        return *value;
                    }
                    Rc::clone(next)
                }
            };
            node = next;
        }
    }

    /// The entries of this version (O(size)).
    pub fn to_hash_map(&self) -> std::collections::HashMap<String, NativeValue> {
        let mut diffs: Vec<(String, Option<NativeValue>)> = Vec::new();
        let mut node = Rc::clone(&self.node);
        let mut out = loop {
            let next = match &*node.borrow() {
                MapNode::Root(items) => break items.clone(),
                MapNode::Diff { key, value, next } => {
                    diffs.push((key.clone(), *value));
                    Rc::clone(next)
                }
            };
            node = next;
        };
        // Diffs nearest this version apply last.
        for (key, value) in diffs.into_iter().rev() {
            match value {
                Some(value) => out.insert(key, value),
                None => out.remove(&key),
            };
        }
        out
    }

    pub fn values(&self) -> Vec<NativeValue> {
        if let MapNode::Root(items) = &*self.node.borrow() {
            return items.values().copied().collect();
        }
        self.to_hash_map().into_values().collect()
    }

    /// `self` with `key` set to `value`. O(1) when `self` is the newest version.
    pub fn set(&self, key: String, value: NativeValue) -> Self {
        let mut node = self.node.borrow_mut();
        if let MapNode::Root(items) = &mut *node {
            let old = items.insert(key.clone(), value);
            let table = std::mem::take(items);
            let fresh = Rc::new(RefCell::new(MapNode::Root(table)));
            *node = MapNode::Diff {
                key,
                value: old,
                next: Rc::clone(&fresh),
            };
            return Self { node: fresh };
        }
        drop(node);
        let mut items = self.to_hash_map();
        items.insert(key, value);
        Self::new(items)
    }
}

#[derive(Clone, Debug)]
pub struct TaskValue {
    pub id: u64,
    pub done: bool,
    pub cancelled: bool,
    pub result: TaskResultValue,
    /// Non-None when the task was spawned asynchronously via the JIT
    /// `fuse_native_spawn_async` hostcall and has not yet completed.
    /// `fuse_native_task_await` will block on this to retrieve the result.
    pub pending: Option<Task>,
}

#[derive(Clone, Debug)]
pub enum TaskResultValue {
    Ok(NativeValue),
    Error(NativeValue),
    Runtime(String),
}

#[derive(Clone, Debug)]
pub struct NativeIterator {
    pub values: Vec<NativeValue>,
    pub index: usize,
}

impl NativeIterator {
    pub fn new(values: Vec<NativeValue>) -> Self {
        Self { values, index: 0 }
    }
}

#[repr(C)]
#[derive(Default)]
pub struct NativeHeap {
    values: Vec<Option<HeapValue>>,
    free_list: Vec<usize>,
    pinned: std::collections::HashSet<u64>,
    interned: std::collections::HashMap<String, u64>,
    /// `Arc<str>` copies of pinned (interned) strings by handle: struct names and field names,
    /// shared by every struct built from them instead of cloned per struct.
    shared_strs: HandleMap<Arc<str>>,
    db: Option<Db>,
    configs: std::collections::HashMap<String, std::collections::HashMap<String, Value>>,
    types: HashMap<String, TypeInfo>,
    /// Number of heap slots allocated since the last `collect_garbage` call.
    /// When this is zero, `collect_garbage` skips the mark-and-sweep entirely
    /// because nothing new has been allocated that could become garbage.
    alloc_count: u32,
    /// `alloc_count` at which JIT code asks for a collection (see `gc_safepoint`). Read by JIT
    /// code at a fixed offset, next to `alloc_count`.
    gc_threshold: u32,
    /// Address near the base of the stack the outermost native call runs on; 0 when no call
    /// is running or the platform cannot scan the stack. Only a nonzero value enables
    /// collection inside running code.
    stack_base: usize,
    /// Arguments of the outermost native call; they live in Rust-owned memory, not on the stack.
    arg_roots: Vec<NativeValue>,
    /// Nesting depth of native function calls. Collection only runs at the
    /// outermost call: nested calls (e.g. refinement predicates invoked from
    /// JIT code) run while the caller's locals are unrooted.
    call_depth: u32,
}

/// Allocations between collections inside running code, at the least.
const GC_MIN_THRESHOLD: u32 = 1 << 16;

/// Offsets JIT code uses to poll for a collection.
pub(super) const ALLOC_COUNT_OFFSET: i32 = std::mem::offset_of!(NativeHeap, alloc_count) as i32;
pub(super) const GC_THRESHOLD_OFFSET: i32 = std::mem::offset_of!(NativeHeap, gc_threshold) as i32;

impl NativeHeap {
    pub fn new() -> Self {
        Self {
            gc_threshold: GC_MIN_THRESHOLD,
            ..Self::default()
        }
    }

    /// Marks the start of the outermost native call: the stack above `base` belongs to it and
    /// `args` are its arguments.
    pub fn begin_scanned_call(&mut self, base: usize, args: &[NativeValue]) {
        if self.call_depth == 1 {
            self.stack_base = base;
            self.arg_roots.clear();
            self.arg_roots.extend_from_slice(args);
        }
    }

    pub fn end_scanned_call(&mut self) {
        if self.call_depth == 1 {
            self.stack_base = 0;
            self.arg_roots.clear();
        }
    }

    /// Collection requested by JIT code in the middle of a running call. Native frames are
    /// not described precisely, so every word on the stack (and in callee-saved registers) that
    /// is the handle of a live slot keeps that slot: values are never moved, and a word that
    /// only looks like a handle just keeps some garbage alive until the next collection.
    pub fn gc_safepoint(&mut self) {
        if self.call_depth != 1 || self.stack_base == 0 || !CAN_SCAN_REGISTERS {
            return;
        }
        let live = scan_stack_and_collect(self);
        self.gc_threshold = live.max(GC_MIN_THRESHOLD);
    }

    pub fn insert(&mut self, value: HeapValue) -> u64 {
        self.alloc_count = self.alloc_count.saturating_add(1);
        if let Some(idx) = self.free_list.pop() {
            self.values[idx] = Some(value);
            return idx as u64;
        }
        let idx = self.values.len();
        self.values.push(Some(value));
        idx as u64
    }

    pub fn get(&self, handle: u64) -> Option<&HeapValue> {
        self.values.get(handle as usize)?.as_ref()
    }

    pub fn get_mut(&mut self, handle: u64) -> Option<&mut HeapValue> {
        self.values.get_mut(handle as usize)?.as_mut()
    }

    pub fn intern_string(&mut self, value: String) -> u64 {
        if let Some(handle) = self.interned.get(&value) {
            return *handle;
        }
        let handle = self.insert(HeapValue::String(value.clone()));
        self.pinned.insert(handle);
        self.interned.insert(value, handle);
        handle
    }

    /// The text of the string at `handle` as a shared `Arc<str>`. Only pinned (interned) strings
    /// are remembered: their handles never change meaning.
    pub fn shared_str(&mut self, handle: u64) -> Option<Arc<str>> {
        if let Some(shared) = self.shared_strs.get(&handle) {
            return Some(Arc::clone(shared));
        }
        let HeapValue::String(text) = self.values.get(handle as usize)?.as_ref()? else {
            return None;
        };
        let shared: Arc<str> = Arc::from(text.as_str());
        if self.pinned.contains(&handle) {
            self.shared_strs.insert(handle, Arc::clone(&shared));
        }
        Some(shared)
    }

    pub fn interned_strings_in_order(&self) -> Vec<String> {
        let mut entries: Vec<(u64, &String)> = self
            .interned
            .iter()
            .map(|(value, handle)| (*handle, value))
            .collect();
        entries.sort_by_key(|(handle, _)| *handle);
        entries
            .into_iter()
            .map(|(_, value)| value.clone())
            .collect()
    }

    pub fn db_mut(&mut self, url: String, pool_size: usize) -> Result<&mut Db, String> {
        if self.db.is_none() {
            let db = Db::open_with_pool(&url, pool_size)?;
            self.db = Some(db);
        }
        Ok(self.db.as_mut().expect("db initialized"))
    }

    pub fn begin_db_transaction(&mut self, url: String, pool_size: usize) -> Result<(), String> {
        let db = self.db_mut(url, pool_size)?;
        db.begin_transaction()
    }

    pub fn commit_db_transaction(&mut self) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Err("db transaction not active".to_string());
        };
        db.commit_transaction()
    }

    pub fn db_transaction_active(&self) -> bool {
        self.db.as_ref().is_some_and(Db::in_transaction)
    }

    pub fn rollback_db_transaction(&mut self) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        db.rollback_transaction()
    }

    pub fn set_configs(
        &mut self,
        configs: std::collections::HashMap<String, std::collections::HashMap<String, Value>>,
    ) {
        self.configs = configs;
    }

    pub fn set_types(&mut self, types: HashMap<String, TypeInfo>) {
        self.types = types;
    }

    pub fn has_types(&self) -> bool {
        !self.types.is_empty()
    }

    pub fn type_info(&self, name: &str) -> Option<&TypeInfo> {
        self.types.get(name)
    }

    pub fn ensure_config(&mut self, name: &str) {
        self.configs
            .entry(name.to_string())
            .or_insert_with(std::collections::HashMap::new);
    }

    pub fn set_config_field(&mut self, config: &str, field: &str, value: Value) {
        self.ensure_config(config);
        if let Some(map) = self.configs.get_mut(config) {
            map.insert(field.to_string(), value);
        }
    }

    pub fn config_field(&self, config: &str, field: &str) -> Option<Value> {
        self.configs
            .get(config)
            .and_then(|fields| fields.get(field))
            .cloned()
    }

    pub fn has_config(&self, config: &str) -> bool {
        self.configs.contains_key(config)
    }

    pub fn clone_configs(
        &self,
    ) -> std::collections::HashMap<String, std::collections::HashMap<String, Value>> {
        self.configs.clone()
    }

    pub fn enter_call(&mut self) {
        self.call_depth += 1;
    }

    pub fn leave_call(&mut self) {
        self.call_depth = self.call_depth.saturating_sub(1);
    }

    pub fn collect_garbage(&mut self) {
        if self.call_depth > 1 {
            return;
        }
        // Skip the mark-and-sweep entirely when nothing has been allocated
        // since the last collection.  Pure functions (integer arithmetic,
        // boolean logic) and many builtin calls produce no heap values, so
        // this guard eliminates most GC cycles on non-allocating call sites.
        if self.alloc_count == 0 || self.values.is_empty() {
            return;
        }
        self.mark_and_sweep(Vec::new());
    }

    /// Frees every slot not reachable from the pinned handles or `extra_roots`. Returns how many
    /// slots survive.
    fn mark_and_sweep(&mut self, extra_roots: Vec<u64>) -> u32 {
        self.alloc_count = 0;
        let mut marks = vec![false; self.values.len()];
        let mut stack: Vec<u64> = self.pinned.iter().copied().collect();
        stack.extend(extra_roots);
        while let Some(handle) = stack.pop() {
            self.mark_handle(handle, &mut marks, &mut stack);
        }
        let mut live = 0u32;
        for (idx, slot) in self.values.iter_mut().enumerate() {
            if slot.is_none() {
                continue;
            }
            if marks[idx] {
                live = live.saturating_add(1);
            } else {
                *slot = None;
                self.free_list.push(idx);
            }
        }
        live
    }

    fn mark_handle(&self, handle: u64, marks: &mut [bool], stack: &mut Vec<u64>) {
        let idx = handle as usize;
        if idx >= self.values.len() || marks[idx] {
            return;
        }
        let Some(value) = self.values[idx].as_ref() else {
            return;
        };
        marks[idx] = true;
        self.mark_children(value, marks, stack);
    }

    fn mark_children(&self, value: &HeapValue, marks: &mut [bool], stack: &mut Vec<u64>) {
        match value {
            HeapValue::String(_) | HeapValue::Bytes(_) | HeapValue::Html(_) => {}
            HeapValue::List(list) => {
                for item in list.to_vec().iter() {
                    self.mark_native_value(item, marks, stack);
                }
            }
            HeapValue::Map(items) => {
                for value in items.values().iter() {
                    self.mark_native_value(value, marks, stack);
                }
            }
            HeapValue::Iterator(iter) => {
                for value in &iter.values {
                    self.mark_native_value(value, marks, stack);
                }
            }
            HeapValue::Struct { fields, .. } => {
                for value in fields.values() {
                    self.mark_native_value(value, marks, stack);
                }
            }
            HeapValue::Enum { payload, .. } => {
                for value in payload {
                    self.mark_native_value(value, marks, stack);
                }
            }
            HeapValue::Query(_) => {}
            HeapValue::ResultOk(value) | HeapValue::ResultErr(value) => {
                self.mark_native_value(value, marks, stack);
            }
            HeapValue::Boxed(value) => {
                self.mark_native_value(value, marks, stack);
            }
            HeapValue::Task(task) => match &task.result {
                TaskResultValue::Ok(value) | TaskResultValue::Error(value) => {
                    self.mark_native_value(value, marks, stack);
                }
                TaskResultValue::Runtime(_) => {}
            },
        }
    }

    fn mark_native_value(&self, value: &NativeValue, marks: &mut [bool], stack: &mut Vec<u64>) {
        if value.tag == NativeTag::Heap {
            let handle = value.payload;
            let idx = handle as usize;
            if idx < marks.len() && !marks[idx] {
                stack.push(handle);
            }
        }
    }
}

/// Whether `scan_stack_and_collect` can read the callee-saved registers on this platform.
const CAN_SCAN_REGISTERS: bool = cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));

/// Collects `heap`, treating every word between this function's stack pointer and
/// `heap.stack_base`, and every callee-saved register, as a possible handle. Returns the number
/// of surviving slots.
#[inline(never)]
fn scan_stack_and_collect(heap: &mut NativeHeap) -> u32 {
    let mut regs = [0usize; 12];
    let sp: usize;
    #[cfg(target_arch = "x86_64")]
    // SAFETY: stores into `regs`, which is large enough, and reads rsp.
    unsafe {
        std::arch::asm!(
            "mov [{0}], rbx",
            "mov [{0} + 8], rbp",
            "mov [{0} + 16], r12",
            "mov [{0} + 24], r13",
            "mov [{0} + 32], r14",
            "mov [{0} + 40], r15",
            "mov {1}, rsp",
            in(reg) regs.as_mut_ptr(),
            out(reg) sp,
            options(nostack)
        );
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: stores into `regs`, which is large enough, and reads sp.
    unsafe {
        std::arch::asm!(
            "stp x19, x20, [{0}]",
            "stp x21, x22, [{0}, #16]",
            "stp x23, x24, [{0}, #32]",
            "stp x25, x26, [{0}, #48]",
            "stp x27, x28, [{0}, #64]",
            "str x29, [{0}, #80]",
            "mov {1}, sp",
            in(reg) regs.as_mut_ptr(),
            out(reg) sp,
            options(nostack)
        );
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        sp = 0;
    }
    let regs = std::hint::black_box(regs);
    let mut roots: Vec<u64> = regs.iter().map(|word| *word as u64).collect();
    let start = sp & !7;
    if start != 0 && start < heap.stack_base {
        let mut addr = start;
        while addr + 8 <= heap.stack_base {
            // SAFETY: `addr` lies between this frame and the base of the stack of the running
            // call, so it is mapped. The word may be uninitialized padding; its value is only
            // used as a candidate handle.
            roots.push(unsafe { std::ptr::read_volatile(addr as *const usize) } as u64);
            addr += 8;
        }
    }
    for arg in &heap.arg_roots {
        if arg.tag == NativeTag::Heap {
            roots.push(arg.payload);
        }
    }
    let len = heap.values.len() as u64;
    roots.retain(|word| *word < len);
    heap.mark_and_sweep(roots)
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct NativeValue {
    pub tag: NativeTag,
    pub payload: u64,
}

impl NativeValue {
    pub fn null() -> Self {
        Self {
            tag: NativeTag::Null,
            payload: 0,
        }
    }

    pub fn unit() -> Self {
        Self {
            tag: NativeTag::Unit,
            payload: 0,
        }
    }

    pub fn int(value: i64) -> Self {
        Self {
            tag: NativeTag::Int,
            payload: value as u64,
        }
    }

    pub fn bool(value: bool) -> Self {
        Self {
            tag: NativeTag::Bool,
            payload: if value { 1 } else { 0 },
        }
    }

    pub fn float(value: f64) -> Self {
        Self {
            tag: NativeTag::Float,
            payload: value.to_bits(),
        }
    }

    pub fn string(value: String, heap: &mut NativeHeap) -> Self {
        let handle = heap.insert(HeapValue::String(value));
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn bytes(value: Vec<u8>, heap: &mut NativeHeap) -> Self {
        let handle = heap.insert(HeapValue::Bytes(value));
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn intern_string(value: String, heap: &mut NativeHeap) -> Self {
        let handle = heap.intern_string(value);
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn list(values: Vec<NativeValue>, heap: &mut NativeHeap) -> Self {
        let handle = heap.insert(HeapValue::List(NativeList::new(values)));
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn map(
        values: std::collections::HashMap<String, NativeValue>,
        heap: &mut NativeHeap,
    ) -> Self {
        let handle = heap.insert(HeapValue::Map(NativeMap::new(values)));
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn struct_value(
        name: String,
        fields: std::collections::HashMap<String, NativeValue>,
        heap: &mut NativeHeap,
    ) -> Self {
        Self::struct_value_shared(Arc::from(name), NativeFields::from_map(fields), heap)
    }

    pub fn struct_value_shared(
        name: Arc<str>,
        fields: NativeFields,
        heap: &mut NativeHeap,
    ) -> Self {
        let handle = heap.insert(HeapValue::Struct { name, fields });
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn enum_value(
        name: String,
        variant: String,
        payload: Vec<NativeValue>,
        heap: &mut NativeHeap,
    ) -> Self {
        let handle = heap.insert(HeapValue::Enum {
            name,
            variant,
            payload,
        });
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn boxed(value: NativeValue, heap: &mut NativeHeap) -> Self {
        let handle = heap.insert(HeapValue::Boxed(value));
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn result_ok(value: NativeValue, heap: &mut NativeHeap) -> Self {
        let handle = heap.insert(HeapValue::ResultOk(value));
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn result_err(value: NativeValue, heap: &mut NativeHeap) -> Self {
        let handle = heap.insert(HeapValue::ResultErr(value));
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn task(task: TaskValue, heap: &mut NativeHeap) -> Self {
        let handle = heap.insert(HeapValue::Task(task));
        Self {
            tag: NativeTag::Heap,
            payload: handle,
        }
    }

    pub fn from_value(value: &Value, heap: &mut NativeHeap) -> Option<Self> {
        match value {
            Value::Unit => Some(Self::unit()),
            Value::Int(v) => Some(Self::int(*v)),
            Value::Bool(v) => Some(Self::bool(*v)),
            Value::Float(v) => Some(Self::float(*v)),
            Value::Null => Some(Self::null()),
            Value::String(v) => Some(Self::string(v.clone(), heap)),
            Value::Bytes(v) => Some(Self::bytes(v.clone(), heap)),
            Value::Html(node) => {
                let handle = heap.insert(HeapValue::Html(node.clone()));
                Some(Self {
                    tag: NativeTag::Heap,
                    payload: handle,
                })
            }
            Value::List(values) => {
                let mut out = Vec::with_capacity(values.len());
                for value in values.iter() {
                    out.push(Self::from_value(value, heap)?);
                }
                Some(Self::list(out, heap))
            }
            Value::Map(values) => {
                let mut out = std::collections::HashMap::new();
                for (key, value) in values.iter() {
                    out.insert(key.clone(), Self::from_value(value, heap)?);
                }
                Some(Self::map(out, heap))
            }
            Value::Struct { name, fields } => {
                let mut out = std::collections::HashMap::new();
                for (key, value) in fields {
                    out.insert(key.clone(), Self::from_value(value, heap)?);
                }
                Some(Self::struct_value(name.clone(), out, heap))
            }
            Value::Enum {
                name,
                variant,
                payload,
            } => {
                let mut out = Vec::with_capacity(payload.len());
                for value in payload {
                    out.push(Self::from_value(value, heap)?);
                }
                Some(Self::enum_value(name.clone(), variant.clone(), out, heap))
            }
            Value::ResultOk(value) => {
                let inner = Self::from_value(value, heap)?;
                Some(Self::result_ok(inner, heap))
            }
            Value::ResultErr(value) => {
                let inner = Self::from_value(value, heap)?;
                Some(Self::result_err(inner, heap))
            }
            Value::Boxed(value) => {
                let inner = value.lock().expect("box lock");
                let boxed = Self::from_value(&inner, heap)?;
                Some(Self::boxed(boxed, heap))
            }
            Value::Task(task) => {
                let result = match task.result_raw() {
                    TaskResult::Ok(value) => TaskResultValue::Ok(Self::from_value(&value, heap)?),
                    TaskResult::Error(value) => {
                        TaskResultValue::Error(Self::from_value(&value, heap)?)
                    }
                    TaskResult::Runtime(message) => TaskResultValue::Runtime(message),
                };
                let task = TaskValue {
                    id: task.id(),
                    done: task.is_done(),
                    cancelled: false,
                    result,
                    pending: None,
                };
                Some(Self::task(task, heap))
            }
            Value::Iterator(iter) => {
                let mut out = Vec::with_capacity(iter.values.len());
                for value in &iter.values {
                    out.push(Self::from_value(value, heap)?);
                }
                let handle = heap.insert(HeapValue::Iterator(NativeIterator {
                    values: out,
                    index: iter.index,
                }));
                Some(Self {
                    tag: NativeTag::Heap,
                    payload: handle,
                })
            }
            Value::Query(query) => {
                let handle = heap.insert(HeapValue::Query(query.clone()));
                Some(Self {
                    tag: NativeTag::Heap,
                    payload: handle,
                })
            }
            _ => None,
        }
    }

    pub fn to_value(self, heap: &NativeHeap) -> Option<Value> {
        match self.tag {
            NativeTag::Unit => Some(Value::Unit),
            NativeTag::Int => Some(Value::Int(self.payload as i64)),
            NativeTag::Bool => Some(Value::Bool(self.payload != 0)),
            NativeTag::Float => Some(Value::Float(f64::from_bits(self.payload))),
            NativeTag::Null => Some(Value::Null),
            NativeTag::Heap => match heap.get(self.payload)? {
                HeapValue::String(value) => Some(Value::String(value.clone())),
                HeapValue::Bytes(value) => Some(Value::Bytes(value.clone())),
                HeapValue::Html(node) => Some(Value::Html(node.clone())),
                HeapValue::List(list) => {
                    let mut out = Vec::with_capacity(list.len);
                    for value in list.to_vec().iter() {
                        out.push(value.to_value(heap)?);
                    }
                    Some(Value::list(out))
                }
                HeapValue::Map(values) => {
                    let mut out = std::collections::HashMap::new();
                    for (key, value) in values.to_hash_map() {
                        out.insert(key, value.to_value(heap)?);
                    }
                    Some(Value::map(out))
                }
                HeapValue::Iterator(iter) => {
                    let mut out = Vec::with_capacity(iter.values.len());
                    for value in &iter.values {
                        out.push(value.to_value(heap)?);
                    }
                    Some(Value::Iterator(IteratorValue {
                        values: out,
                        index: iter.index,
                    }))
                }
                HeapValue::Struct { name, fields } => {
                    let mut out = std::collections::HashMap::new();
                    for (key, value) in fields {
                        out.insert(key.to_string(), value.to_value(heap)?);
                    }
                    Some(Value::Struct {
                        name: name.to_string(),
                        fields: out,
                    })
                }
                HeapValue::Enum {
                    name,
                    variant,
                    payload,
                } => {
                    let mut out = Vec::with_capacity(payload.len());
                    for value in payload {
                        out.push(value.to_value(heap)?);
                    }
                    Some(Value::Enum {
                        name: name.clone(),
                        variant: variant.clone(),
                        payload: out,
                    })
                }
                HeapValue::Query(query) => Some(Value::Query(query.clone())),
                HeapValue::ResultOk(value) => {
                    let inner = value.to_value(heap)?;
                    Some(Value::ResultOk(Box::new(inner)))
                }
                HeapValue::ResultErr(value) => {
                    let inner = value.to_value(heap)?;
                    Some(Value::ResultErr(Box::new(inner)))
                }
                HeapValue::Boxed(value) => {
                    let inner = value.to_value(heap)?;
                    Some(Value::Boxed(Arc::new(Mutex::new(inner))))
                }
                HeapValue::Task(task) => {
                    let result = match &task.result {
                        TaskResultValue::Ok(value) => TaskResult::Ok(value.to_value(heap)?),
                        TaskResultValue::Error(value) => TaskResult::Error(value.to_value(heap)?),
                        TaskResultValue::Runtime(message) => TaskResult::Runtime(message.clone()),
                    };
                    Some(Value::Task(Task::from_task_result(result)))
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_value_roundtrip_task() {
        let mut heap = NativeHeap::new();
        let task = Task::from_task_result(TaskResult::Ok(Value::Int(42)));
        let value = Value::Task(task);
        let native = NativeValue::from_value(&value, &mut heap).expect("encode failed");
        let round = native.to_value(&heap).expect("decode failed");
        match round {
            Value::Task(task) => match task.result_raw() {
                TaskResult::Ok(Value::Int(value)) => assert_eq!(value, 42),
                other => panic!("unexpected task result: {other:?}"),
            },
            other => panic!("unexpected value: {other:?}"),
        }
    }

    #[test]
    fn native_heap_gc_collects_unpinned() {
        let mut heap = NativeHeap::new();
        let keep_handle = heap.intern_string("keep".to_string());
        let drop_handle = NativeValue::string("drop".to_string(), &mut heap).payload;

        heap.collect_garbage();

        match heap.get(keep_handle) {
            Some(HeapValue::String(value)) => assert_eq!(value, "keep"),
            other => panic!("expected interned string, got {other:?}"),
        }
        assert!(
            heap.get(drop_handle).is_none(),
            "expected drop_handle to be collected"
        );
    }
}
