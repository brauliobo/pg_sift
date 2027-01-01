use super::SiftTermInfo;
use crate::consts::SIFT_GRP_MAXTIDS;
use crate::host::{spool_read, spool_rewind, spool_write};
use core::ffi::c_void;
use core::ptr;
use sift_bm25::posting::pos_driver::{KeySpoolHost, KeySpoolReader, keyspool_add_all, keyspool_encode_list};
use sift_bm25::posting::postw_driver::EmittedTermMeta;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
#[inline]
pub(crate) fn meta_to_c(m: &EmittedTermMeta, inline_pos: *const u8) -> SiftTermInfo {
    SiftTermInfo {
        df: m.df,
        ldf: 0,
        post_off: m.post_off,
        post_len: m.post_len,
        codec_len: m.codec_len,
        nnib: m.nnib,
        pos_len: m.pos_len,
        inline_pos,
        inline_keys: m.inline_keys,
        inline_tf: m.inline_tf,
        flags: m.flags,
        max_bound: m.max_bound,
        slot: 0,
    }
}

#[derive(Debug)]
pub(crate) struct KeySpool {
    sp: *mut c_void,
    last: u64,
    maxoff: u32,
    n: u32,
    reader: Option<Box<KeySpoolReader>>,
}

struct KsCtx {
    sp: *mut c_void,
    sw: *mut CStreamWriter,
    tf_restarts: *mut c_void,
    out_restarts: *mut c_void,
}

impl KsCtx {
    #[inline]
    fn spool_only(sp: *mut c_void) -> Self {
        Self { sp, sw: ptr::null_mut(), tf_restarts: ptr::null_mut(), out_restarts: ptr::null_mut() }
    }
}

impl KeySpoolHost for KsCtx {
    fn spool_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        unsafe { spool_write(self.sp, data.as_ptr(), data.len()) }
    }

    fn spool_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        unsafe { spool_read(self.sp, dst.as_mut_ptr(), dst.len()) }
    }

    fn spool_rewind(&mut self) -> Result<(), SiftError> {
        unsafe { spool_rewind(self.sp) }
    }

    fn spool_len(&self) -> u64 {
        // SAFETY: `self.sp` is an open spool.
        unsafe { sift_pg_core::sys::runtime::spool::sift_spool_len(self.sp.cast()) }
    }

    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        unsafe { crate::dispatch::io::seg_sw_write(self.sw, data.as_ptr().cast(), data.len()) }
    }

    fn tf_restarts_rewind(&mut self) -> Result<(), SiftError> {
        unsafe { spool_rewind(self.tf_restarts) }
    }

    fn tf_restarts_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        unsafe { spool_read(self.tf_restarts, dst.as_mut_ptr(), dst.len()) }
    }

    fn out_restarts_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        unsafe { spool_write(self.out_restarts, data.as_ptr(), data.len()) }
    }
}

impl KeySpool {
    // The active context must remain live through close.
    pub(crate) unsafe fn open(budget: usize) -> Result<Self, SiftError> {
        let sp = unsafe { crate::host::spool_budget(budget)? };
        Ok(Self { sp, maxoff: 1, last: 0, n: 0, reader: None })
    }

    pub(crate) fn add(&mut self, keys: &[u64]) -> Result<(), SiftError> {
        keyspool_add_all(&mut KsCtx::spool_only(self.sp), keys, &mut self.last, &mut self.maxoff)?;
        self.n = self.n.wrapping_add(keys.len() as u32);
        Ok(())
    }

    pub(crate) fn spilled(&self) -> bool {
        unsafe { sift_pg_core::sys::runtime::spool::sift_spool_spilled(&*self.sp.cast()) }
    }

    pub(crate) fn read_begin(&mut self) -> Result<(), SiftError> {
        self.reader = Some(Box::new(KeySpoolReader::open(&mut KsCtx::spool_only(self.sp), self.n)?));
        Ok(())
    }

    pub(crate) fn read_group(&mut self, keys: &mut [u64]) -> Result<usize, SiftError> {
        let Some(reader) = &mut self.reader else { return Ok(0) };
        let cap = SIFT_GRP_MAXTIDS.min(keys.len());
        let n = reader.next_group(&mut KsCtx::spool_only(self.sp), &mut keys[..cap])?;
        if n == 0 {
            self.reader = None;
        }
        Ok(n)
    }

    pub(crate) unsafe fn encode_list(
        &self,
        sw: *mut CStreamWriter,
        tf_restarts: *mut c_void,
        out_restarts: *mut c_void,
    ) -> Result<u64, SiftError> {
        let mut ctx = KsCtx { sp: self.sp, sw, tf_restarts, out_restarts };
        keyspool_encode_list(
            &mut ctx,
            self.n,
            self.maxoff,
            !sw.is_null(),
            !tf_restarts.is_null(),
            !out_restarts.is_null(),
        )
    }

    pub(crate) fn close(self) {
        unsafe { crate::host::pg_spool_close(self.sp) };
    }
}
