use core::ffi::{c_char, c_uint, c_ulong};
use std::ffi::CString;
use std::panic::{AssertUnwindSafe, catch_unwind};

use sift_host::SiftError;

use super::abi::{INT_RESULT, MYSQL_ERRMSG_SIZE, STRING_RESULT, UdfArgs, UdfInit, my_printf_error};

const ER_UNKNOWN_ERROR: c_uint = 1105;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Kind {
    Text,
    Integer,
}

/// What the server is told about a function before its first call.
#[derive(Copy, Clone, Debug)]
pub struct Signature {
    pub usage: &'static str,
    pub kinds: &'static [Kind],
    /// How many of `kinds` a call must give.
    pub required: usize,
    pub nullable: bool,
    pub max_length: Option<c_ulong>,
}

/// The arguments of one call.
#[derive(Copy, Clone, Debug)]
pub struct Args<'a>(&'a UdfArgs);

impl<'a> Args<'a> {
    fn value(self, i: usize, kind: Kind) -> Option<(*const c_char, usize)> {
        if i >= self.0.arg_count as usize {
            return None;
        }
        // SAFETY: the three arrays have `arg_count` entries.
        let (at, len, given) =
            unsafe { (*self.0.args.add(i), *self.0.lengths.add(i) as usize, *self.0.arg_type.add(i)) };
        (!at.is_null() && given == code(kind)).then_some((at.cast_const(), len))
    }

    /// The bytes of a text argument; `None` when it is NULL or not given.
    pub fn text(self, i: usize) -> Option<&'a [u8]> {
        // SAFETY: a text argument that is not NULL has that many bytes, which live as long as the call.
        self.value(i, Kind::Text).map(|(at, len)| unsafe { core::slice::from_raw_parts(at.cast(), len) })
    }

    pub fn integer(self, i: usize) -> Option<i64> {
        // SAFETY: the server gives an integer argument as a pointer to a `long long`.
        self.value(i, Kind::Integer).map(|(at, _)| unsafe { at.cast::<i64>().read_unaligned() })
    }
}

const fn code(kind: Kind) -> c_uint {
    match kind {
        Kind::Text => STRING_RESULT,
        Kind::Integer => INT_RESULT,
    }
}

/// A function of SQL. `None` is NULL.
pub trait Function {
    const SIGNATURE: Signature;
    type Value: Value;

    fn call(args: Args<'_>) -> Result<Option<Self::Value>, SiftError>;
}

/// An aggregate function of SQL: one value lives for a group of rows.
pub trait Aggregate: Default {
    const SIGNATURE: Signature;
    type Value: Value;

    fn add(&mut self, args: Args<'_>) -> Result<(), SiftError>;

    /// `args` are those of the last row: a group without rows has no other.
    fn finish(&mut self, args: Args<'_>) -> Result<Self::Value, SiftError>;
}

/// What a function may return: `Vec<u8>` (STRING) or `i64` (INTEGER).
pub trait Value: Sized {
    type Raw;
    const NULL: Self::Raw;

    /// The value as the server takes it. `kept` holds what the server reads after the call.
    fn give(self, kept: &mut Vec<u8>, length: Option<&mut c_ulong>) -> Self::Raw;
}

impl Value for i64 {
    type Raw = i64;
    const NULL: i64 = 0;

    fn give(self, _kept: &mut Vec<u8>, _length: Option<&mut c_ulong>) -> i64 {
        self
    }
}

impl Value for Vec<u8> {
    type Raw = *const c_char;
    const NULL: *const c_char = core::ptr::null();

    fn give(self, kept: &mut Vec<u8>, length: Option<&mut c_ulong>) -> *const c_char {
        *kept = self;
        if let Some(length) = length {
            *length = kept.len() as c_ulong;
        }
        kept.as_ptr().cast()
    }
}

/// What the server keeps for a function between its calls, in `UDF_INIT.ptr`.
#[derive(Debug, Default)]
pub struct State<S> {
    kept: Vec<u8>,
    value: S,
}

/// The pointers of a call that takes a row or returns a result.
#[derive(Copy, Clone, Debug)]
pub struct Call {
    pub init: *mut UdfInit,
    pub args: *mut UdfArgs,
    pub length: *mut c_ulong,
    pub is_null: *mut c_char,
    pub error: *mut c_char,
}

/// Runs a call of the server: an error or a panic becomes an SQL error and `None`.
fn guarded<T>(error: &mut c_char, body: impl FnOnce() -> Result<T, SiftError>) -> Option<T> {
    let failure = match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Ok(value)) => return Some(value),
        Ok(Err(failure)) => failure.to_string().replace('\0', " "),
        Err(_) => "sift: internal error, the statement was stopped".to_owned(),
    };
    let text = CString::new(failure).unwrap_or_default();
    // SAFETY: the format takes one NUL-terminated text.
    unsafe { my_printf_error(ER_UNKNOWN_ERROR, c"%s".as_ptr(), 0, text.as_ptr()) };
    *error = 1;
    None
}

impl Call {
    /// # Safety
    /// The pointers are those of one call of the server, after `init::<S>` of the same function succeeded.
    unsafe fn run<S, V: Value>(self, body: impl FnOnce(&mut S, Args<'_>) -> Result<Option<V>, SiftError>) -> V::Raw {
        // SAFETY: the server gives these for the time of the call and makes one call at a time for a function in a statement.
        let (state, args, error) =
            unsafe { (&mut *(*self.init).ptr.cast::<State<S>>(), Args(&*self.args), &mut *self.error) };
        let value = guarded(error, || body(&mut state.value, args)).flatten();
        let Some(value) = value else {
            // SAFETY: null for calls without a result, else a flag of this call.
            if let Some(is_null) = unsafe { self.is_null.as_mut() } {
                *is_null = 1;
            }
            return V::NULL;
        };
        // SAFETY: null for calls without a text, else a number of this call.
        value.give(&mut state.kept, unsafe { self.length.as_mut() })
    }

    /// # Safety
    /// As `run`, for a function set up by `init::<()>`.
    pub unsafe fn scalar<F: Function>(self) -> <F::Value as Value>::Raw {
        // SAFETY: the caller's promise.
        unsafe { self.run::<(), F::Value>(|(), args| F::call(args)) }
    }

    /// # Safety
    /// As `run`, for an aggregate set up by `init::<A>`.
    pub unsafe fn finish<A: Aggregate>(self) -> <A::Value as Value>::Raw {
        // SAFETY: the caller's promise.
        unsafe { self.run::<A, A::Value>(|group, args| group.finish(args).map(Some)) }
    }

    /// # Safety
    /// As `run`, for an aggregate set up by `init::<A>`.
    pub unsafe fn add<A: Aggregate>(self) {
        // SAFETY: the caller's promise.
        unsafe { self.run::<A, i64>(|group, args| group.add(args).map(|()| Some(0))) };
    }
}

/// The body of `<name>_init`: 1 with a message when the call does not fit the signature.
///
/// # Safety
/// The pointers are those the server gives to an init function: `message` has room for `MYSQL_ERRMSG_SIZE` bytes.
pub unsafe fn init<S: Default>(
    init: *mut UdfInit,
    args: *mut UdfArgs,
    message: *mut c_char,
    signature: &Signature,
) -> c_char {
    // SAFETY: the server gives both structures for the time of this call.
    let (init, args) = unsafe { (&mut *init, &mut *args) };
    let given = args.arg_count as usize;
    let refusal = super::process::wrong_series().or_else(|| {
        let fits = (signature.required..=signature.kinds.len()).contains(&given);
        (!fits).then(|| format!("usage: {}", signature.usage))
    });
    if let Some(text) = refusal {
        let shown = &text.as_bytes()[..text.len().min(MYSQL_ERRMSG_SIZE - 1)];
        // SAFETY: the server gives a buffer of this size for the time of the call.
        let message = unsafe { core::slice::from_raw_parts_mut(message.cast::<u8>(), MYSQL_ERRMSG_SIZE) };
        message[..shown.len()].copy_from_slice(shown);
        message[shown.len()] = 0;
        return 1;
    }
    for (i, &kind) in signature.kinds.iter().enumerate().take(given) {
        // SAFETY: `arg_type` has `arg_count` entries.
        unsafe { *args.arg_type.add(i) = code(kind) };
    }
    init.maybe_null = c_char::from(signature.nullable);
    if let Some(longest) = signature.max_length {
        init.max_length = longest;
    }
    init.ptr = Box::into_raw(Box::<State<S>>::default()).cast();
    0
}

/// The body of `<name>_deinit`.
///
/// # Safety
/// `init::<S>` succeeded for this structure, and no call of the function follows.
pub unsafe fn deinit<S>(init: *mut UdfInit) {
    // SAFETY: the box of `init`, given back once.
    drop(unsafe { Box::from_raw((*init).ptr.cast::<State<S>>()) });
}

/// The body of `<name>_clear`: a new group begins.
///
/// # Safety
/// As `Call::add`.
pub unsafe fn clear<A: Aggregate>(init: *mut UdfInit) {
    // SAFETY: the state of this aggregate, which no other call uses now.
    unsafe { (*(*init).ptr.cast::<State<A>>()).value = A::default() };
}
