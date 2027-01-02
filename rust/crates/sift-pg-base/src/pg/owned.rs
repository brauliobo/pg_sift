use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use core::{any::TypeId, ptr};
use sift_abi::handles::SiftRsOwned;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_sys::pg;

use super::frame::CSiftFfiFrame;
use super::guard::sift_guard;
use super::{McxtOps, McxtRef};

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_fail_on_reset: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);

unsafe extern "C-unwind" {
    fn sift_pg_backend_context() -> *mut HostMemCtx;
    #[link_name = "sift_ffi_top"]
    safe static FFI_TOP: AtomicPtr<CSiftFfiFrame>;
    #[link_name = "sift_in_destructor"]
    /// A `bool` of C that only the backend thread changes.
    safe static IN_DESTRUCTOR: AtomicBool;
}

#[repr(C)]
struct ResetCall {
    cb: pg::MemoryContextCallback,
    release: Option<crate::callback::HostCallback>,
    arg: *mut u8,
}

#[repr(C)]
struct RsOwnedSlot {
    ptr: *mut u8,
    drop_fn: crate::callback::HostCallback,
}

pub(super) fn in_destructor() -> bool {
    IN_DESTRUCTOR.load(Ordering::Relaxed)
}

unsafe extern "C-unwind" fn run_reset_cb(arg: *mut u8) {
    // SAFETY: `arg` points to a live `ResetCall` owned by the resetting context.
    unsafe {
        let call = &*arg.cast::<ResetCall>();
        match call.release {
            Some(release) => release(call.arg.cast()),
            None => sift_rs_owned_drop(call.arg.cast()),
        }
    }
}

unsafe extern "C-unwind" fn release_on_reset(arg: *mut c_void) {
    // SAFETY: PostgreSQL invokes this on the backend thread while resetting the owning context.
    unsafe {
        let mut frame = CSiftFfiFrame {
            prev: FFI_TOP.load(Ordering::Relaxed),
            caller_cx: sift_pg_backend_context(),
            rel: ptr::null_mut(),
        };
        let mut err = SiftErrBuf::default();
        pg::InterruptHoldoffCount += 1;
        FFI_TOP.store(&raw mut frame, Ordering::Relaxed);
        let st = sift_guard(run_reset_cb, arg.cast(), &raw mut err);
        FFI_TOP.store(frame.prev, Ordering::Relaxed);
        if st != SiftStatus::Ok {
            let report_ptr =
                ptr::from_ref(&err).byte_add(SiftErrBuf::REPORT_OFFSET).cast::<*const pg::ErrorData>().read();
            let edata = report_ptr.as_ref();
            let code = edata.map_or(pg::ERRCODE_WARNING, |e| e.sqlerrcode);
            let detail: *const c_char = edata.map_or(err.message_buffer().as_ptr().cast(), |e| e.message);
            if pg::errstart(pg::WARNING, ptr::null()) {
                let _ = pg::errcode(code);
                let _ = pg::errmsg_internal(c"sift: the cleanup of a memory context failed".as_ptr());
                let _ = pg::errdetail(c"%s".as_ptr(), detail);
                pg::errfinish(ptr::null(), 0, ptr::null());
            }
            let error = crate::guard::err_from_buf(st, &err);
            if pg::IsTransactionState() {
                crate::kept::keep(error);
            }
        }
        pg::InterruptHoldoffCount -= 1;
    }
}

unsafe fn register_reset(cx: *mut HostMemCtx, release: Option<crate::callback::HostCallback>, arg: *mut u8) {
    // SAFETY: allocates the callback node in `cx` and registers it on `cx`.
    unsafe {
        #[cfg(feature = "testing")]
        {
            let prev = sift_test_fail_on_reset.load(Ordering::Relaxed);
            if prev > 0 {
                let next = prev - 1;
                sift_test_fail_on_reset.store(next, Ordering::Relaxed);
                if next == 0 && pg::errstart(pg::ERROR, ptr::null()) {
                    let _ = pg::errcode(pg::ERRCODE_OUT_OF_MEMORY);
                    let _ = pg::errmsg_internal(c"out of memory".as_ptr());
                    pg::errfinish(ptr::null(), 0, ptr::null());
                }
            }
        }
        let call = pg::MemoryContextAlloc(cx.cast(), size_of::<ResetCall>()).cast::<ResetCall>();
        call.write(ResetCall {
            cb: pg::MemoryContextCallback { func: Some(release_on_reset), arg: call.cast(), next: ptr::null_mut() },
            release,
            arg,
        });
        pg::MemoryContextRegisterResetCallback(cx.cast(), &raw mut (*call).cb);
    }
}

/// # Safety
/// `cx` must be a live PostgreSQL `MemoryContext`; `release(arg)` must be valid when `cx` resets.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_on_reset(cx: &HostMemCtx, release: crate::callback::HostCallback, arg: *mut u8) {
    // SAFETY: caller ensures `cx` and `release(arg)` are valid.
    unsafe { register_reset(ptr::from_ref(cx).cast_mut(), Some(release), arg) };
}

/// # Safety
/// `cx` must be a live PostgreSQL `MemoryContext`; `drop_fn(p)` must be valid to call once.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_rs_own(
    cx: *mut HostMemCtx,
    p: *mut c_void,
    drop_fn: crate::callback::HostCallback,
) -> *mut c_void {
    // SAFETY: allocates the slot in `cx` and registers its reset callback on `cx`.
    unsafe {
        let slot = pg::MemoryContextAlloc(cx.cast(), size_of::<RsOwnedSlot>()).cast::<RsOwnedSlot>();
        slot.write(RsOwnedSlot { ptr: p.cast(), drop_fn });
        register_reset(cx, None, slot.cast());
        slot.cast()
    }
}

/// # Safety
/// `slot` must be null or a pointer returned by [`sift_rs_own`] whose context is still live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_owned_drop(slot: *mut SiftRsOwned) {
    if !slot.is_null() {
        // SAFETY: `slot` is a live `RsOwnedSlot`; clearing `ptr` ensures at-most-once drop.
        unsafe {
            let slot = &mut *slot.cast::<RsOwnedSlot>();
            let p = slot.ptr;
            if !p.is_null() {
                slot.ptr = ptr::null_mut();
                (slot.drop_fn)(p.cast());
            }
        }
    }
}

#[repr(C)]
#[derive(Debug)]
struct OwnedHeader {
    type_id: TypeId,
}

/// A Rust value that lives in a memory context, such as the state behind `scan->opaque`.
///
/// It is dropped exactly once: by [`PgOwned::take`], or when the context is reset or deleted, also
/// after an error. The second case runs inside PostgreSQL cleanup, where [`guard`](super::guard())
/// refuses to call PostgreSQL. `T: 'static` keeps out palloc owners and child contexts, which
/// PostgreSQL has already freed by then.
///
/// PostgreSQL links the state by its address, so safe code cannot reach the struct behind the handle:
///
/// ```compile_fail,E0308
/// use sift_pg_base::pg::{McxtOps, McxtRef};
/// fn swap(a: McxtRef<'_>, b: McxtRef<'_>) -> Result<(), sift_host::SiftError> {
///     core::mem::swap(a.own(1u8)?, b.own(2u8)?);
///     Ok(())
/// }
/// ```
#[derive(Debug)]
pub struct PgOwned<'a, T> {
    value: &'a mut Option<T>,
    state: *mut OwnedState<T>,
}

#[repr(C)]
struct OwnedState<T> {
    header: OwnedHeader,
    value: Option<T>,
}

impl<'a, T: 'static> PgOwned<'a, T> {
    /// See [`McxtOps::own`].
    pub(super) fn new_in(cx: McxtRef<'a>, value: T) -> Result<Self, SiftError> {
        let header = OwnedHeader { type_id: TypeId::of::<T>() };
        let mut owned = cx.boxed(OwnedState { header, value: Some(value) })?;
        let state = (&raw mut *owned).cast();
        // SAFETY: the chunk belongs to this context, which runs the callback before it frees it.
        unsafe {
            cx.on_reset(drop_in_context::<T, false>, state)?;
            let owned = owned.into_raw();
            Ok(Self { value: &mut (*owned).value, state: owned })
        }
    }
}

impl<'a, T: 'static> PgOwned<'a, T> {
    /// The value for as long as the handle was made for.
    #[inline]
    pub const fn into_mut(self) -> Option<&'a mut T> {
        self.value.as_mut()
    }

    /// The value, or `None` after [`take`](Self::take).
    #[inline]
    pub fn get(&mut self) -> Option<&mut T> {
        self.value.as_mut()
    }

    /// Moves the value out. The context then has nothing left to drop.
    #[inline]
    pub fn take(self) -> Option<T> {
        self.value.take()
    }

    /// The pointer to store in a PostgreSQL struct.
    #[inline]
    pub const fn as_opaque(&self) -> *mut c_void {
        self.state.cast()
    }

    /// Borrows the value behind a pointer from [`as_opaque`](Self::as_opaque). Fails when the pointer
    /// is null or the value has another type.
    ///
    /// # Safety
    /// A non-null `opaque` must come from `as_opaque`, its context must stay alive for the lifetime of
    /// the handle, and no other borrow of the value may be live.
    #[inline]
    pub unsafe fn from_opaque(opaque: *mut c_void) -> Result<Self, SiftError> {
        // SAFETY: every owned value starts with a header, and the type is checked before the cast.
        unsafe {
            if opaque.is_null() || (*opaque.cast::<OwnedHeader>()).type_id != TypeId::of::<T>() {
                return Err(SiftError::invariant("PostgreSQL holds a different scan state"));
            }
            let state = opaque.cast::<OwnedState<T>>();
            Ok(Self { value: &mut (*state).value, state })
        }
    }
}

/// The callback of a context that drops an [`OwnedState<T>`], or a `Box<T>` when `BOXED`.
pub(super) unsafe extern "C" fn drop_in_context<T, const BOXED: bool>(arg: *mut c_void) {
    // SAFETY: PostgreSQL calls this once, all borrows have ended, and only this thread writes the flag.
    unsafe {
        if BOXED {
            return crate::ffi_catch_or!((), crate::guard::drop_raw_box(arg.cast::<T>()));
        }
        let outer = IN_DESTRUCTOR.swap(true, Ordering::Relaxed);
        crate::ffi_catch_keep!((), drop((*arg.cast::<OwnedState<T>>()).value.take()));
        IN_DESTRUCTOR.store(outer, Ordering::Relaxed);
    }
}
