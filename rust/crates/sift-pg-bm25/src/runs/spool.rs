use sift_abi::handles::SiftSpoolArena;
use sift_pg_base::abi::engine::CSiftSpoolPool;
use sift_pg_base::sys::pg::FileSet;

#[derive(Clone, Copy, Debug, Default)]
pub struct RunFiles {
    pub(crate) arena: Option<NonNull<SiftSpoolArena>>,
    pub(crate) fileset: Option<NonNull<FileSet>>,
}

impl RunFiles {
    pub(crate) unsafe fn delete(self, name: &CStr, storage: CSiftSpoolRef) -> Result<(), SiftError> {
        unsafe {
            host_try(|| {
                sift_spool_delete(
                    self.arena.map_or(core::ptr::null_mut(), NonNull::as_ptr),
                    self.fileset.map_or(core::ptr::null_mut(), NonNull::as_ptr),
                    name.as_ptr(),
                    storage,
                )
            })
        }
    }
}
use crate::dispatch::host_try;
use core::ffi::CStr;
use core::ptr::NonNull;
use sift_abi::handles::SiftSpool;
use sift_host::SiftError;
use sift_pg_core::sys::runtime::spool::{
    CSiftSpoolRef, sift_spool_budget, sift_spool_close, sift_spool_delete, sift_spool_export, sift_spool_len,
    sift_spool_limit_resident, sift_spool_open, sift_spool_pool, sift_spool_read, sift_spool_rewind, sift_spool_seek,
    sift_spool_shared, sift_spool_spilled, sift_spool_write,
};

/// A run owns its spool until export or close. Readers can share a spool of sample windows.
#[derive(Debug)]
#[repr(transparent)]
pub struct RunSpool(NonNull<SiftSpool>);

impl RunSpool {
    fn new(spool: Option<NonNull<SiftSpool>>) -> Result<Self, SiftError> {
        spool.map(Self).ok_or_else(|| SiftError::invariant("sift: no build spool"))
    }

    pub(crate) unsafe fn local(bytes: usize) -> Result<Self, SiftError> {
        Self::new(NonNull::new(unsafe { host_try(|| sift_spool_budget(bytes)) }?))
    }

    /// # Safety
    /// `pool` stays where it is until the spool closes.
    pub(crate) unsafe fn pooled(pool: &mut CSiftSpoolPool) -> Result<Self, SiftError> {
        Self::new(NonNull::new(unsafe { host_try(|| sift_spool_pool(pool)) }?))
    }

    /// An unnamed spool in the shared memory of `arena`.
    pub(crate) unsafe fn in_arena(arena: NonNull<SiftSpoolArena>) -> Result<Self, SiftError> {
        let (none, unnamed) = (core::ptr::null_mut(), core::ptr::null());
        Self::new(NonNull::new(unsafe { host_try(|| sift_spool_shared(arena.as_ptr(), none, unnamed)) }?))
    }

    /// Gives the spool to a consumer that closes it.
    pub(crate) fn into_raw(self) -> *mut SiftSpool {
        core::mem::ManuallyDrop::new(self).0.as_ptr()
    }

    pub(crate) fn as_ptr(&self) -> *mut SiftSpool {
        self.0.as_ptr()
    }

    pub(crate) unsafe fn shared(files: RunFiles, name: &CStr) -> Result<Self, SiftError> {
        Self::new(NonNull::new(unsafe {
            host_try(|| {
                sift_spool_shared(
                    files.arena.map_or(core::ptr::null_mut(), NonNull::as_ptr),
                    files.fileset.map_or(core::ptr::null_mut(), NonNull::as_ptr),
                    name.as_ptr(),
                )
            })
        }?))
    }

    pub(crate) unsafe fn open(files: RunFiles, name: &CStr, storage: CSiftSpoolRef) -> Result<Self, SiftError> {
        Self::new(NonNull::new(unsafe {
            host_try(|| {
                sift_spool_open(
                    files.arena.map_or(core::ptr::null_mut(), NonNull::as_ptr),
                    files.fileset.map_or(core::ptr::null_mut(), NonNull::as_ptr),
                    name.as_ptr(),
                    storage,
                )
            })
        }?))
    }

    pub(crate) fn limit(&mut self, bytes: usize) -> Result<(), SiftError> {
        unsafe { host_try(|| sift_spool_limit_resident(&mut *self.0.as_ptr().cast(), bytes)) }
    }

    pub(crate) fn write(&self, data: &[u8]) -> Result<(), SiftError> {
        unsafe { host_try(|| sift_spool_write(self.0.as_ptr(), data.as_ptr(), data.len())) }
    }

    pub(crate) fn read(&self, out: &mut [u8]) -> Result<(), SiftError> {
        unsafe { host_try(|| sift_spool_read(self.0.as_ptr(), out.as_mut_ptr(), out.len())) }
    }

    #[cfg(feature = "host-pg")]
    pub(crate) fn skip(&self, bytes: usize) -> Result<(), SiftError> {
        unsafe { host_try(|| sift_spool_read(self.0.as_ptr(), core::ptr::null_mut(), bytes)) }
    }

    #[cfg(feature = "host-pg")]
    pub(crate) unsafe fn begin_stream(&mut self) -> Result<&mut sift_pg_base::abi::engine::CStreamWriter, SiftError> {
        let stream = unsafe { host_try(|| crate::bm25::sift_sw_begin_spool(self.0.as_ptr().cast()))? };
        Ok(unsafe { &mut *stream })
    }

    pub(crate) unsafe fn drain_into(
        self,
        stream: &mut sift_pg_base::abi::engine::CStreamWriter,
    ) -> Result<(), SiftError> {
        // The write closes the spool; after an error its context reclaims it.
        let spool = core::mem::ManuallyDrop::new(self);
        unsafe { host_try(|| crate::bm25::sift_sw_write_spool(stream, spool.0.as_ptr())) }
    }

    pub(crate) fn seek(&self, offset: u64) -> Result<(), SiftError> {
        unsafe { host_try(|| sift_spool_seek(self.0.as_ptr().cast(), offset)) }
    }

    pub(crate) fn rewind(&self) -> Result<(), SiftError> {
        unsafe { host_try(|| sift_spool_rewind(self.0.as_ptr())) }
    }

    pub(crate) fn len(&self) -> u64 {
        unsafe { sift_spool_len(self.0.as_ptr()) }
    }

    pub(crate) fn spilled(&self) -> bool {
        unsafe { sift_spool_spilled(&*self.0.as_ptr().cast()) }
    }

    pub(crate) fn export(self) -> Result<CSiftSpoolRef, SiftError> {
        let spool = core::mem::ManuallyDrop::new(self);
        // SAFETY: export consumes and closes the spool.
        unsafe { host_try(|| sift_spool_export(spool.0.as_ptr().cast())) }
    }
}

impl Drop for RunSpool {
    fn drop(&mut self) {
        // SAFETY: this is the last owner, and exported spools never reach Drop.
        let _ = unsafe { host_try(|| sift_spool_close(self.0.as_ptr())) };
    }
}
