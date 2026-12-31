use core::sync::atomic::{AtomicBool, Ordering};
use core::{any::TypeId, ffi::c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{McxtOps, McxtRef};

unsafe extern "C" {
    #[link_name = "sift_in_destructor"]
    /// A `bool` of C that only the backend thread changes.
    safe static IN_DESTRUCTOR: AtomicBool;
}

pub(super) fn in_destructor() -> bool {
    IN_DESTRUCTOR.load(Ordering::Relaxed)
}

/// Keeps the error in `err` of a callback that `sift_on_reset` ran, when its transaction goes on.
#[unsafe(no_mangle)]
extern "C" fn sift_rs_release_failed(status: SiftStatus, err: &SiftErrBuf, live: bool) {
    let error = crate::guard::err_from_buf(status, err);
    if live {
        crate::kept::keep(error);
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
