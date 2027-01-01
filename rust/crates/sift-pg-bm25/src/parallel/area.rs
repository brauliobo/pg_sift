use core::mem::size_of_val;
use core::{cell::UnsafeCell, mem::MaybeUninit};
use sift_abi::PgDsaArea;
use sift_bm25::parallel::Stored;
use sift_host::SiftError;
use sift_pg_base::guard::{copy_opt, opt_slice};

/// The memory that holds what the participants hand each other.
#[derive(Clone, Copy, Debug)]
pub(super) struct Area<'a>(pub(super) Option<&'a PgDsaArea>);

impl<'a> Area<'a> {
    /// Copies the values to new room.
    pub(super) fn store<T: Copy>(self, values: &[T]) -> Result<Stored<T>, SiftError> {
        if values.is_empty() {
            return Ok(Stored::default());
        }
        // SAFETY: Only this participant knows the new room.
        unsafe {
            let room = Stored::new(host::allocate(self.0, size_of_val(values))?, values.len());
            self.overwrite(room, values)
        }
    }

    /// Replaces the first values of `room`.
    ///
    /// # Safety
    /// `store` made the room for at least as many values, and nobody reads it during the call.
    pub(super) unsafe fn overwrite<T: Copy>(self, room: Stored<T>, values: &[T]) -> Result<Stored<T>, SiftError> {
        // SAFETY: the caller's.
        unsafe {
            copy_opt(
                values.as_ptr(),
                host::address(self.0, room.at, size_of_val(values))?.as_ptr().cast_mut().cast(),
                values.len(),
            )
        };
        Ok(Stored::new(room.at, values.len()))
    }

    /// # Safety
    /// `store` or `overwrite` returned `at`, and its room is neither written nor freed while the values are in use.
    pub(super) unsafe fn read<T: Copy>(self, at: Stored<T>) -> Result<&'a [T], SiftError> {
        if at.len == 0 {
            return Ok(&[]);
        }
        // SAFETY: the caller's.
        Ok(unsafe { opt_slice(host::address(self.0, at.at, at.len * size_of::<T>())?.as_ptr().cast(), at.len) })
    }

    /// # Safety
    /// Nobody uses the room of `at` any more.
    pub(super) unsafe fn free<T>(self, at: Stored<T>) -> Result<(), SiftError> {
        // SAFETY: the caller's.
        if at.at == 0 { Ok(()) } else { unsafe { host::free(self.0, at.at) } }
    }
}

#[cfg(feature = "host-pg")]
mod host {
    use super::{MaybeUninit, PgDsaArea, SiftError, UnsafeCell};
    use sift_pg_base::pg::guard;
    use sift_pg_sys::pg;

    pub(super) unsafe fn allocate(area: Option<&PgDsaArea>, bytes: usize) -> Result<u64, SiftError> {
        let area = area.ok_or_else(|| SiftError::invariant("missing parallel search area"))?;
        // SAFETY: the caller's.
        Ok(guard(|| unsafe { pg::dsa_allocate_extended(area.as_ptr().cast(), bytes, pg::DSA_ALLOC_HUGE as _) })?)
    }

    pub(super) unsafe fn address(
        area: Option<&PgDsaArea>,
        at: u64,
        len: usize,
    ) -> Result<&[UnsafeCell<MaybeUninit<u8>>], SiftError> {
        let area = area.ok_or_else(|| SiftError::invariant("missing parallel search area"))?;
        // SAFETY: the caller's; the area reports an address it does not know.
        let ptr = guard(|| unsafe { pg::dsa_get_address(area.as_ptr().cast(), at) })?;
        Ok(unsafe { crate::guard::opt_slice(ptr.cast(), len) })
    }

    pub(super) unsafe fn free(area: Option<&PgDsaArea>, at: u64) -> Result<(), SiftError> {
        let area = area.ok_or_else(|| SiftError::invariant("missing parallel search area"))?;
        // SAFETY: the caller's.
        Ok(guard(|| unsafe { pg::dsa_free(area.as_ptr().cast(), at) })?)
    }
}

/// The participants are threads of one process.
#[cfg(not(feature = "host-pg"))]
mod host {
    use super::{MaybeUninit, PgDsaArea, SiftError, UnsafeCell};
    use core::ptr;
    use std::alloc::{Layout, alloc, dealloc};

    fn out_of_memory() -> SiftError {
        SiftError::oom("out of memory", "")
    }

    fn words_layout(words: usize) -> Result<Layout, SiftError> {
        Layout::array::<u64>(words).map_err(|_| out_of_memory())
    }

    pub(super) unsafe fn allocate(_: Option<&PgDsaArea>, bytes: usize) -> Result<u64, SiftError> {
        let words = 1 + bytes.div_ceil(size_of::<u64>());
        // SAFETY: the size is not zero, and the word before the room keeps how many there are.
        unsafe {
            let head = alloc(words_layout(words)?).cast::<u64>();
            if head.is_null() {
                return Err(out_of_memory());
            }
            head.write(words as u64);
            Ok(head.add(1).expose_provenance() as u64)
        }
    }

    pub(super) unsafe fn address(
        _: Option<&PgDsaArea>,
        at: u64,
        len: usize,
    ) -> Result<&[UnsafeCell<MaybeUninit<u8>>], SiftError> {
        Ok(unsafe { crate::guard::opt_slice(ptr::with_exposed_provenance(at as usize), len) })
    }

    pub(super) unsafe fn free(_: Option<&PgDsaArea>, at: u64) -> Result<(), SiftError> {
        // SAFETY: the caller's, and `allocate` wrote the word before the room.
        unsafe {
            let head = ptr::with_exposed_provenance_mut::<u64>(at as usize).sub(1);
            dealloc(head.cast(), words_layout(head.read() as usize)?);
        }
        Ok(())
    }
}
