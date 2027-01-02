use core::{marker::PhantomData, mem::ManuallyDrop, ptr};

use sift_host::SiftError;
use sift_pg_sys::pg::StringInfoData;

use super::{McxtRef, scratch::allocate};
use crate::{c::sift_host_free, guard::opt_slice};

/// A growable byte string that C code can read and append to as a `StringInfo`.
///
/// It owns one palloc chunk, which grows as PostgreSQL grows it and stays in its context. A zeroed value has no
/// chunk: it is empty and cannot grow. Use [`PgVec`](super::PgVec) for bytes that C never sees.
#[derive(Debug)]
#[repr(transparent)]
pub struct PgBytes<'a>(StringInfoData, PhantomData<McxtRef<'a>>);

// SAFETY: a null chunk of length 0 is the empty value.
unsafe impl crate::zero::FromZeros for PgBytes<'_> {}

impl<'a> PgBytes<'a> {
    /// An empty string in a chunk of `cap` bytes, one of which is for the final NUL.
    pub fn with_capacity_in(context: McxtRef<'a>, cap: usize) -> Result<Self, SiftError> {
        let maxlen = i32::try_from(cap).ok().filter(|&cap| cap > 0);
        let maxlen = maxlen.ok_or_else(|| SiftError::invariant("a byte string of no valid capacity"))?;
        let data = allocate::<u8>(context, cap, false)?.as_ptr();
        // SAFETY: the chunk holds at least one byte.
        unsafe { data.write(0) };
        Ok(Self(StringInfoData { data: data.cast(), len: 0, maxlen, cursor: 0 }, PhantomData))
    }

    /// Takes over a string that C made.
    ///
    /// # Safety
    /// `info` was set up by PostgreSQL, has no other owner, and its chunk belongs to a context that is not reset
    /// for `'a`.
    pub const unsafe fn from_raw(info: StringInfoData) -> Self {
        Self(info, PhantomData)
    }

    /// The string that a record of C keeps in place.
    ///
    /// # Safety
    /// As for [`Self::from_raw`], but the record stays the owner, and nobody else uses the string for `'b`.
    pub const unsafe fn from_mut<'b>(info: *mut StringInfoData) -> &'b mut Self {
        // SAFETY: the type is transparent over the record, and the caller lends it.
        unsafe { &mut *info.cast() }
    }

    /// Hands the chunk over. Its context frees it, or the new owner.
    pub fn into_raw(self) -> StringInfoData {
        ManuallyDrop::new(self).0
    }

    /// The string for a C function that appends to it.
    pub const fn as_mut_ptr(&mut self) -> *mut StringInfoData {
        &raw mut self.0
    }

    pub const fn len(&self) -> usize {
        self.0.len as usize
    }

    pub const fn is_empty(&self) -> bool {
        self.0.len == 0
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: the chunk holds `len` initialized bytes.
        unsafe { opt_slice(self.0.data.cast(), self.len()) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        let len = self.len();
        // SAFETY: as above, and the borrow is exclusive.
        if len == 0 { &mut [] } else { unsafe { &mut *ptr::slice_from_raw_parts_mut(self.0.data.cast(), len) } }
    }

    /// Empties the string and keeps the chunk.
    pub fn clear(&mut self) {
        self.truncate(0);
    }

    /// Keeps the first `len` bytes.
    pub fn truncate(&mut self, len: usize) {
        if !self.0.data.is_null() && len <= self.len() {
            self.0.len = len as i32;
            // SAFETY: `len` is below `maxlen`.
            let buf = unsafe { crate::guard::opt_slice_mut(self.0.data.cast::<u8>(), self.0.maxlen as usize) };
            buf[len] = 0;
        }
    }

    #[inline]
    pub fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if bytes.len() >= (self.0.maxlen - self.0.len) as usize {
            self.grow(bytes.len())?;
        }
        let used = self.len();
        // SAFETY: the chunk has room for the bytes and the NUL, and nothing else borrows it.
        let buf = unsafe { crate::guard::opt_slice_mut(self.0.data.cast::<u8>(), self.0.maxlen as usize) };
        buf[used..used + bytes.len()].copy_from_slice(bytes);
        buf[used + bytes.len()] = 0;
        self.0.len += bytes.len() as i32;
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, extra: usize) -> Result<(), SiftError> {
        if self.0.data.is_null() {
            return Err(SiftError::invariant("a byte string without memory"));
        }
        let extra = i32::try_from(extra).map_err(|_| SiftError::limit("byte string too long", "Reduce its input."))?;
        let info = self.as_mut_ptr();
        // SAFETY: the string is valid, and an error leaves it as it was.
        Ok(pg_guard!(enlargeStringInfo(info, extra))?)
    }
}

impl Drop for PgBytes<'_> {
    fn drop(&mut self) {
        if !self.0.data.is_null() {
            // SAFETY: the value owns the live chunk.
            unsafe { sift_host_free(self.0.data.cast::<u8>()) };
        }
    }
}
