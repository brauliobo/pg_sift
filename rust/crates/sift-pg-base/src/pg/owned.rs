use core::{any::TypeId, cell::Cell, ffi::c_void, ptr};
use sift_host::SiftError;

use crate::abi::pg_types::PgMemoryContextCallback;

use super::{McxtRef, externs::MemoryContextRegisterResetCallback};

crate::pg_backend_local! {
    static RESETTING: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn in_reset_callback() -> bool {
    RESETTING.get()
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
#[repr(C)]
#[derive(Debug)]
pub struct PgOwned<T> {
    header: OwnedHeader,
    value: Option<T>,
}

impl<'a> McxtRef<'a> {
    /// Moves `value` into this context and drops it with the context.
    pub fn own<T: 'static>(self, value: T) -> Result<&'a mut PgOwned<T>, SiftError> {
        let owned = self.boxed(PgOwned {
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
            MemoryContextRegisterResetCallback(self.as_ptr(), owned.cast());
            Ok(&mut *owned)
        }
    }
}

impl<T: 'static> PgOwned<T> {
    /// The value, or `None` after [`take`](Self::take).
    #[inline]
    pub fn get(&mut self) -> Option<&mut T> {
        self.value.as_mut()
    }

    /// Moves the value out. The context then has nothing left to drop.
    #[inline]
    pub fn take(&mut self) -> Option<T> {
        self.value.take()
    }

    /// The pointer to store in a PostgreSQL struct.
    #[inline]
    pub fn as_opaque(&mut self) -> *mut c_void {
        self.header.callback.arg
    }

    /// Borrows the value behind a pointer from [`as_opaque`](Self::as_opaque). Fails when the pointer
    /// is null or the value has another type.
    ///
    /// # Safety
    /// A non-null `opaque` must come from `as_opaque`, its context must stay alive for `'s`, and no
    /// other borrow of the value may be live.
    #[inline]
    pub unsafe fn from_opaque<'s>(opaque: *mut c_void) -> Result<&'s mut Self, SiftError> {
        // SAFETY: every owned value starts with a header, and the type is checked before the cast.
        unsafe {
            if opaque.is_null() || (*opaque.cast::<OwnedHeader>()).type_id != TypeId::of::<T>() {
                return Err(SiftError::invariant("PostgreSQL holds a different scan state"));
            }
            Ok(&mut *opaque.cast::<Self>())
        }
    }
}

unsafe extern "C" fn drop_value<T>(arg: *mut c_void) {
    let outer = RESETTING.replace(true);
    // SAFETY: PostgreSQL calls this once, before it frees the chunk, and all borrows have ended.
    crate::ffi_catch_or!((), drop(unsafe { (*arg.cast::<PgOwned<T>>()).value.take() }));
    RESETTING.set(outer);
}
