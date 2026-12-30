//! Page stream access of an open segment.
use crate::dispatch::io::{seg_sr_read, seg_sr_unlock};
use crate::dispatch::stats::pg_dict_stat;
use crate::host::check_interrupts_err;
use crate::seg_abi::CSiftStreamReader;
use core::ptr::NonNull;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_bm25::dict::driver::DictReadHost;
use sift_host::SiftError;

#[derive(Debug)]
pub(crate) struct StreamRef(NonNull<CSiftStreamReader>);

impl StreamRef {
    /// # Safety
    /// `sr` must be an open reader that outlives the result, and no reference to it may be live during a method call.
    pub(crate) unsafe fn new(sr: *mut CSiftStreamReader) -> Result<Self, SiftError> {
        NonNull::new(sr).map(Self).ok_or_else(|| SiftError::invariant("sift: null segment stream"))
    }

    pub(crate) fn len(&self) -> u64 {
        // SAFETY: `new` guarantees an open reader without live references.
        u64::from(unsafe { (*self.0.as_ptr()).npages }) * (SIFT_PAGE_PAYLOAD as u64)
    }

    pub(crate) fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        // SAFETY: `new` guarantees an open reader; `dst` is writable for its length.
        unsafe { seg_sr_read(self.0.as_ptr(), off, dst.len(), dst.as_mut_ptr().cast()) }
    }

    pub(crate) fn unlock(&mut self) {
        // SAFETY: `new` guarantees an open reader.
        unsafe { seg_sr_unlock(self.0.as_ptr()) };
    }
}

impl DictReadHost for StreamRef {
    fn read_stream(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.read(off, dst)
    }

    fn unlock_stream(&mut self) {
        self.unlock();
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }

    fn on_probe(&mut self) {
        pg_dict_stat(0, 1);
    }

    fn on_scan_block(&mut self) {
        pg_dict_stat(1, 1);
    }

    fn on_fst_bytes(&mut self, n: u64) {
        pg_dict_stat(2, n);
    }
}
