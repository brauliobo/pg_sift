use super::SiftTermInfo;
use crate::consts::SIFT_GRP_MAXTIDS;
use crate::runs::RunSpool;
use core::mem::ManuallyDrop;
use sift_bm25::posting::pos_driver::{KeySpoolHost, KeySpoolReader, keyspool_add_all, keyspool_encode_list};
use sift_bm25::posting::postw_driver::EmittedTermMeta;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
#[inline]
pub(crate) fn meta_to_c(m: &EmittedTermMeta, inline_pos: Option<&[u8]>) -> SiftTermInfo {
    SiftTermInfo {
        df: m.df,
        ldf: 0,
        post_off: m.post_off,
        post_len: m.post_len,
        codec_len: m.codec_len,
        nnib: m.nnib,
        pos_len: m.pos_len,
        inline_pos: inline_pos.map_or(core::ptr::null(), |p| p.as_ptr()),
        inline_keys: m.inline_keys,
        inline_tf: m.inline_tf,
        flags: m.flags,
        max_bound: m.max_bound,
        slot: 0,
    }
}

#[derive(Debug)]
pub(crate) struct KeySpool {
    sp: ManuallyDrop<RunSpool>,
    last: u64,
    maxoff: u32,
    n: u32,
    reader: Option<Box<KeySpoolReader>>,
}

struct KsCtx<'a> {
    sp: &'a RunSpool,
    sw: Option<&'a mut CStreamWriter>,
    tf_restarts: Option<&'a RunSpool>,
    out_restarts: Option<&'a RunSpool>,
}

impl<'a> KsCtx<'a> {
    #[inline]
    fn spool_only(sp: &'a RunSpool) -> Self {
        Self { sp, sw: None, tf_restarts: None, out_restarts: None }
    }
}

fn restarts(spool: Option<&RunSpool>) -> Result<&RunSpool, SiftError> {
    spool.ok_or_else(|| SiftError::invariant("sift: no restart spool"))
}

impl KeySpoolHost for KsCtx<'_> {
    fn spool_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.sp.write(data)
    }

    fn spool_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        self.sp.read(dst)
    }

    fn spool_rewind(&mut self) -> Result<(), SiftError> {
        self.sp.rewind()
    }

    fn spool_len(&self) -> u64 {
        self.sp.len()
    }

    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let sw = self.sw.as_deref_mut().ok_or_else(|| SiftError::invariant("sift: no posting stream"))?;
        crate::dispatch::io::seg_sw_write(sw, data)
    }

    fn tf_restarts_rewind(&mut self) -> Result<(), SiftError> {
        restarts(self.tf_restarts)?.rewind()
    }

    fn tf_restarts_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        restarts(self.tf_restarts)?.read(dst)
    }

    fn out_restarts_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        restarts(self.out_restarts)?.write(data)
    }
}

impl KeySpool {
    // The active context must remain live through close.
    pub(crate) unsafe fn open(budget: usize) -> Result<Self, SiftError> {
        let sp = ManuallyDrop::new(unsafe { RunSpool::local(budget)? });
        Ok(Self { sp, maxoff: 1, last: 0, n: 0, reader: None })
    }

    pub(crate) fn add(&mut self, keys: &[u64]) -> Result<(), SiftError> {
        keyspool_add_all(&mut KsCtx::spool_only(&self.sp), keys, &mut self.last, &mut self.maxoff)?;
        self.n = self.n.wrapping_add(keys.len() as u32);
        Ok(())
    }

    pub(crate) fn spilled(&self) -> bool {
        self.sp.spilled()
    }

    pub(crate) fn read_begin(&mut self) -> Result<(), SiftError> {
        self.reader = Some(Box::new(KeySpoolReader::open(&mut KsCtx::spool_only(&self.sp), self.n)?));
        Ok(())
    }

    pub(crate) fn read_group(&mut self, keys: &mut [u64]) -> Result<usize, SiftError> {
        let Some(reader) = &mut self.reader else { return Ok(0) };
        let cap = SIFT_GRP_MAXTIDS.min(keys.len());
        let n = reader.next_group(&mut KsCtx::spool_only(&self.sp), &mut keys[..cap])?;
        if n == 0 {
            self.reader = None;
        }
        Ok(n)
    }

    pub(crate) fn encode_list(
        &self,
        sw: Option<&mut CStreamWriter>,
        tf_restarts: Option<&RunSpool>,
        out_restarts: Option<&RunSpool>,
    ) -> Result<u64, SiftError> {
        let (write, has_tf, has_out) = (sw.is_some(), tf_restarts.is_some(), out_restarts.is_some());
        let mut ctx = KsCtx { sp: &self.sp, sw, tf_restarts, out_restarts };
        keyspool_encode_list(&mut ctx, self.n, self.maxoff, write, has_tf, has_out)
    }

    pub(crate) fn close(self) {
        drop(ManuallyDrop::into_inner(self.sp));
    }
}
