use core::{any::TypeId, cell::Cell, ffi::c_void, ptr};
use sift_host::SiftError;

use crate::abi::pg_types::PgMemoryContextCallback;

use super::{McxtOps, McxtRef, externs::MemoryContextRegisterResetCallback};

crate::pg_backend_local! {
    static RESETTING: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn in_reset_callback() -> bool {
    RESETTING.get()
}

/// Lets guards work again after a destructor that jumped out of a reset. Call when a transaction ends.
pub fn forget_reset() {
    RESETTING.set(false);
}

#[repr(C)]
#[derive(Debug)]
struct OwnedHeader {
    callback: PgMemoryContextCallback,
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
        let owned = cx.boxed(OwnedState {
            header: OwnedHeader {
                callback: PgMemoryContextCallback {
                    func: Some(drop_value::<T>),
                    arg: ptr::null_mut(),
                    next: ptr::null_mut(),
                },
                type_id: TypeId::of::<T>(),
            },
            value: Some(value),
        })?;
        let owned = owned.into_raw();
        // SAFETY: the chunk belongs to this context, which runs the callback before it frees it.
        unsafe {
            (*owned).header.callback.arg = owned.cast();
            MemoryContextRegisterResetCallback(cx.as_ptr(), owned.cast());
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

unsafe extern "C" fn drop_value<T>(arg: *mut c_void) {
    let outer = RESETTING.replace(true);
    // SAFETY: PostgreSQL calls this once, before it frees the chunk, and all borrows have ended.
    crate::ffi_catch_or!((), drop(unsafe { (*arg.cast::<OwnedState<T>>()).value.take() }));
    RESETTING.set(outer);
}
