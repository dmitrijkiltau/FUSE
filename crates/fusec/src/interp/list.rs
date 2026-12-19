//! The AST backend's list: an immutable view `(buffer, len)` over a shared append-only buffer.
//!
//! `xs + tail` writes `tail` into the spare capacity behind `xs` when `xs` is the newest view of
//! its buffer, and returns a longer view of the same buffer. Older views keep reading their own
//! prefix, so the append is O(tail) however many references exist (a list held by a record, a
//! caller, a loop variable). When the buffer is full, or another view already extended it, the
//! append copies into a fresh buffer with doubled capacity. This is the same scheme as
//! `NativeList` on the native backend (F10, RFC 0017 section 8).
//!
//! Safety argument: a slot is written exactly once, before any view that covers it exists, and
//! never moved or overwritten while the buffer is shared (the buffer never reallocates; growth
//! allocates a new one). `filled` counts initialized slots and is claimed with a compare-exchange
//! before the slots are written, so two appenders cannot claim the same slots.

use std::cell::UnsafeCell;
use std::fmt;
use std::mem::MaybeUninit;
use std::ops::Deref;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::Value;

struct ListBuf {
    slots: Box<[UnsafeCell<MaybeUninit<Value>>]>,
    /// Slots `0..filled` are initialized.
    filled: AtomicUsize,
    /// `(type key, n)`: slots `0..n` passed runtime validation against that type. Slots never
    /// change while the buffer is shared, so the answer holds for every view of it.
    validated: Mutex<Vec<(String, usize)>>,
}

// SAFETY: slots are written once before they become visible through any view and are only read
// (or mutated through `&mut` when the buffer is uniquely owned) afterwards.
unsafe impl Send for ListBuf where Value: Send {}
unsafe impl Sync for ListBuf where Value: Sync {}

impl ListBuf {
    fn with_capacity(cap: usize) -> Self {
        let slots = (0..cap)
            .map(|_| UnsafeCell::new(MaybeUninit::uninit()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            slots,
            filled: AtomicUsize::new(0),
            validated: Mutex::new(Vec::new()),
        }
    }

    fn from_vec(items: Vec<Value>, cap: usize) -> Self {
        let buf = Self::with_capacity(cap.max(items.len()));
        let len = items.len();
        for (slot, item) in buf.slots.iter().zip(items) {
            // SAFETY: the buffer is not shared yet.
            unsafe { (*slot.get()).write(item) };
        }
        buf.filled.store(len, Ordering::Release);
        buf
    }
}

impl Drop for ListBuf {
    fn drop(&mut self) {
        let filled = *self.filled.get_mut();
        for slot in &mut self.slots[..filled] {
            // SAFETY: slots `0..filled` are initialized and this is the last owner.
            unsafe { slot.get_mut().assume_init_drop() };
        }
    }
}

#[derive(Clone)]
pub struct ListValue {
    buf: Arc<ListBuf>,
    len: usize,
}

impl ListValue {
    pub fn new(items: Vec<Value>) -> Self {
        let len = items.len();
        Self {
            buf: Arc::new(ListBuf::from_vec(items, len)),
            len,
        }
    }

    pub fn to_vec(&self) -> Vec<Value> {
        self.deref().to_vec()
    }

    /// `self` followed by `tail`. O(tail) when `self` is the newest view of its buffer and has
    /// spare capacity, otherwise one copy into a buffer with room to grow.
    pub fn appended(&self, tail: &[Value]) -> Self {
        if tail.is_empty() {
            return self.clone();
        }
        // Clone before claiming any slot, so a panic cannot leave claimed-but-empty slots.
        self.appended_vec(tail.to_vec())
    }

    pub fn appended_vec(&self, tail: Vec<Value>) -> Self {
        if tail.is_empty() {
            return self.clone();
        }
        let new_len = self.len + tail.len();
        if new_len <= self.buf.slots.len()
            && self
                .buf
                .filled
                .compare_exchange(self.len, new_len, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            for (slot, item) in self.buf.slots[self.len..new_len].iter().zip(tail) {
                // SAFETY: the compare-exchange claimed these slots; no view covers them yet.
                unsafe { (*slot.get()).write(item) };
            }
            return Self {
                buf: Arc::clone(&self.buf),
                len: new_len,
            };
        }
        let mut items = Vec::with_capacity(new_len);
        items.extend_from_slice(self);
        items.extend(tail);
        let mut buf = ListBuf::from_vec(items, new_len.saturating_mul(2).max(4));
        // The copied prefix is the same elements, so what was validated stays validated.
        let carried = self.buf.validated.lock().expect("list memo lock").clone();
        *buf.validated.get_mut().expect("list memo lock") = carried
            .into_iter()
            .map(|(key, n)| (key, n.min(self.len)))
            .collect();
        Self {
            buf: Arc::new(buf),
            len: new_len,
        }
    }

    /// How many leading elements of this view are known to satisfy the type named `key`.
    pub fn validated_len(&self, key: &str) -> usize {
        let memo = self.buf.validated.lock().expect("list memo lock");
        memo.iter()
            .find(|(k, _)| k == key)
            .map_or(0, |(_, n)| (*n).min(self.len))
    }

    /// Records that the first `n` elements satisfy the type named `key`.
    pub fn mark_validated(&self, key: &str, n: usize) {
        let mut memo = self.buf.validated.lock().expect("list memo lock");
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

    /// Mutable access to the elements for in-place updates (`xs[i] = v`). Copies first unless
    /// this is the only view of its buffer.
    pub fn make_mut(&mut self) -> &mut [Value] {
        if Arc::get_mut(&mut self.buf).is_none() {
            let cap = self.len;
            *self = Self {
                buf: Arc::new(ListBuf::from_vec(self.to_vec(), cap)),
                len: self.len,
            };
        }
        let len = self.len;
        let buf = Arc::get_mut(&mut self.buf).expect("list buffer is unique");
        // Drop elements a vanished view appended past this one.
        let filled = *buf.filled.get_mut();
        for slot in &mut buf.slots[len..filled] {
            // SAFETY: initialized, and no other view exists.
            unsafe { slot.get_mut().assume_init_drop() };
        }
        *buf.filled.get_mut() = len;
        // The caller may change elements.
        buf.validated.get_mut().expect("list memo lock").clear();
        // SAFETY: slots `0..len` are initialized and uniquely borrowed.
        unsafe { std::slice::from_raw_parts_mut(buf.slots.as_mut_ptr().cast::<Value>(), len) }
    }
}

impl Deref for ListValue {
    type Target = [Value];

    fn deref(&self) -> &[Value] {
        // SAFETY: slots `0..len` were initialized before this view was created and are never
        // overwritten or moved while the buffer is shared.
        unsafe { std::slice::from_raw_parts(self.buf.slots.as_ptr().cast::<Value>(), self.len) }
    }
}

impl Default for ListValue {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl From<Vec<Value>> for ListValue {
    fn from(items: Vec<Value>) -> Self {
        Self::new(items)
    }
}

impl fmt::Debug for ListValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ints(list: &ListValue) -> Vec<i64> {
        list.iter()
            .map(|v| match v {
                Value::Int(n) => *n,
                other => panic!("not an int: {other:?}"),
            })
            .collect()
    }

    fn list(items: &[i64]) -> ListValue {
        ListValue::new(items.iter().map(|n| Value::Int(*n)).collect())
    }

    #[test]
    fn older_views_keep_their_elements() {
        let a = list(&[1, 2]);
        let b = a.appended(&[Value::Int(3)]);
        let c = a.appended(&[Value::Int(4)]);
        let d = b.appended(&[Value::Int(5)]);
        assert_eq!(ints(&a), [1, 2]);
        assert_eq!(ints(&b), [1, 2, 3]);
        assert_eq!(ints(&c), [1, 2, 4]);
        assert_eq!(ints(&d), [1, 2, 3, 5]);
    }

    #[test]
    fn linear_appends_share_one_buffer_between_growths() {
        let mut xs = list(&[]);
        let mut buffers = 0;
        let mut last = Arc::as_ptr(&xs.buf);
        for i in 0..1000 {
            xs = xs.appended(&[Value::Int(i)]);
            if Arc::as_ptr(&xs.buf) != last {
                buffers += 1;
                last = Arc::as_ptr(&xs.buf);
            }
        }
        assert_eq!(xs.len(), 1000);
        assert!(buffers < 20, "{buffers} reallocations for 1000 appends");
    }

    #[test]
    fn make_mut_copies_a_shared_buffer() {
        let a = list(&[1, 2, 3]);
        let mut b = a.clone();
        b.make_mut()[0] = Value::Int(9);
        assert_eq!(ints(&a), [1, 2, 3]);
        assert_eq!(ints(&b), [9, 2, 3]);
    }

    #[test]
    fn make_mut_drops_elements_appended_by_a_dead_view() {
        let mut a = list(&[1, 2]);
        drop(a.appended(&[Value::Int(3)]));
        a.make_mut()[1] = Value::Int(7);
        assert_eq!(ints(&a), [1, 7]);
        let b = a.appended(&[Value::Int(8)]);
        assert_eq!(ints(&b), [1, 7, 8]);
    }

    #[test]
    fn appending_a_list_to_itself() {
        let a = list(&[1, 2]);
        let b = a.appended(&a);
        assert_eq!(ints(&b), [1, 2, 1, 2]);
    }

    #[test]
    fn validation_memo_follows_the_prefix_and_resets_on_mutation() {
        let a = list(&[1, 2, 3]);
        a.mark_validated("Int", 3);
        let b = a.appended(&[Value::Int(4)]);
        assert_eq!(b.validated_len("Int"), 3);
        assert_eq!(a.validated_len("Int"), 3);
        assert_eq!(a.validated_len("String"), 0);
        let mut c = list(&[1, 2, 3]);
        c.mark_validated("Int", 3);
        c.make_mut()[0] = Value::Int(0);
        assert_eq!(c.validated_len("Int"), 0);
    }

    #[test]
    fn concurrent_appends_to_one_view_do_not_lose_elements() {
        let base = list(&[0]);
        let handles: Vec<_> = (1..=8)
            .map(|n| {
                let base = base.clone();
                std::thread::spawn(move || ints(&base.appended(&[Value::Int(n)])))
            })
            .collect();
        for (n, handle) in (1..=8).zip(handles) {
            assert_eq!(handle.join().unwrap(), [0, n]);
        }
        assert_eq!(ints(&base), [0]);
    }
}
