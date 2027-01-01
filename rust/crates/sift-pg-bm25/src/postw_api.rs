use super::SiftTermInfo;
use super::postw_driver::meta_to_c;
use crate::consts::{SIFT_KERN_PAD, SIFT_SIMD_ALIGN};
use crate::dispatch::io::{pg_blob_max, seg_sw_tell, seg_sw_write};
use crate::host::{alloc_aligned, alloc_typed, check_interrupts_err, pg_pfree, rs_register_drop};
use crate::posblk_api::posblk_stream;
use crate::postw_driver::KeySpool;
use crate::runs::RunSpool;
/// C-ABI mirror of `SiftScoreRef` in `src/bm25/posting/posting.h`.
pub use crate::seg_abi::CSiftScoreRef;
use crate::seg_abi::{CSiftSpoolPool, SIFT_TERM_INLINE, SIFT_TERM_POS, SegFormat};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_bm25::bitmap::ContainerType;
use sift_bm25::posting::postw_driver::{EmittedTermMeta, PostwDriver, PostwHost, SpoolSlot};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg_leaf;

#[derive(Debug)]
pub struct CSiftPostingWriter {
    driver: PostwDriver,
    output: PostingWriterOutput,
}

#[derive(Debug, Default)]
struct PostingWriterOutput {
    sw: *mut CStreamWriter,
    mcxt: *mut HostMemCtx,
    rawfile: *mut CStreamWriter,
    spool: TermSpool,
}

type Header<'a> = dyn FnMut(&mut SiftTermInfo) -> Result<(), SiftError> + 'a;
type Source<'a> = dyn FnMut(&mut [u8]) -> Result<usize, SiftError> + 'a;
struct PostingHost<'a> {
    output: &'a mut PostingWriterOutput,
    header: Option<&'a mut Header<'a>>,
    source: Option<&'a mut Source<'a>>,
}

impl PostingWriterOutput {
    fn host(&mut self) -> PostingHost<'_> {
        PostingHost { output: self, header: None, source: None }
    }
}

unsafe extern "C" {
    static sift_grouped_min_df: c_int;
}

#[inline]
pub(crate) fn grouped_min_df() -> u32 {
    unsafe { sift_grouped_min_df as u32 }
}

const POSTW_NSLOTS: usize = SpoolSlot::OutRestarts as usize + 1;

#[derive(Debug, Default)]
struct TermSpool {
    pool: *mut CSiftSpoolPool,
    keys: Option<KeySpool>,
    slot: [Option<RunSpool>; POSTW_NSLOTS],
}
/// A context reset drops the posting writer; its spools go with their context, without a close.
impl Drop for TermSpool {
    fn drop(&mut self) {
        self.slot.iter_mut().filter_map(Option::take).for_each(core::mem::forget);
    }
}

fn keys_closed() -> SiftError {
    SiftError::invariant("sift: posting key spool is not open")
}
fn slot_closed() -> SiftError {
    SiftError::invariant("sift: posting spool is not open")
}
impl TermSpool {
    fn keys(&mut self) -> Result<&mut KeySpool, SiftError> {
        self.keys.as_mut().ok_or_else(keys_closed)
    }
    fn opened(&self, slot: SpoolSlot) -> Result<&RunSpool, SiftError> {
        self.slot[slot as usize].as_ref().ok_or_else(slot_closed)
    }
    fn taken(&mut self, slot: SpoolSlot) -> Result<RunSpool, SiftError> {
        self.slot[slot as usize].take().ok_or_else(slot_closed)
    }
}

impl PostingHost<'_> {
    #[inline]
    unsafe fn raw_io(&mut self, sub: i64, data: &[u8]) -> Result<(), SiftError> {
        crate::host::call_host(|eb| unsafe {
            pg_leaf!(
                crate::dispatch::Bm25Spool;
                i0: sub,
                p0: self.output.rawfile,
                p1: data.as_ptr().cast_mut(),
                u0: data.len() as u64
            )
            .with_status(eb)
            .0
        })
    }
}

impl PostwHost for PostingHost<'_> {
    fn blob_max(&self, fmt64: bool) -> u64 {
        pg_blob_max(fmt64)
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }

    fn sw_tell(&self) -> u64 {
        // SAFETY: `self.output.sw` is a valid stream writer when `sw_tell` is called.
        unsafe { seg_sw_tell(&*self.output.sw) }
    }

    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        // SAFETY: `self.output.sw` and `data` are valid for the duration of the write.
        unsafe { seg_sw_write(&mut *self.output.sw, crate::guard::opt_slice(data.as_ptr().cast(), data.len())) }
    }

    fn sw_write_spool(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let spool = self.output.spool.taken(slot)?;
        // SAFETY: the stream is open while its posting writer is.
        unsafe { spool.drain_into(&mut *self.output.sw) }
    }

    fn sw_write_spool32(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let spool = self.output.spool.opened(slot)?.as_ptr();
        crate::host::call_host(|eb| unsafe {
            pg_leaf!(crate::dispatch::Bm25Spool; i0: 0, p0: self.output.sw, p1: spool).with_status(eb).0
        })?;
        core::mem::forget(self.output.spool.taken(slot)?);
        Ok(())
    }

    fn spool_init(
        &mut self,
        pool_budget: usize,
        keys_budget: usize,
        fmt11: bool,
        fmt64: bool,
        haspos: bool,
        pos_share: usize,
    ) -> Result<(), SiftError> {
        // Pool addresses escape to PostgreSQL spools and stay stable until all slots close.
        unsafe {
            let _context = crate::dispatch::PgMcxtGuard::switch(self.output.mcxt);
            let pool = alloc_typed::<CSiftSpoolPool>(self.output.mcxt.as_ref(), 1, true, false)?;
            (*pool).budget = pool_budget;
            let mut sp = TermSpool::default();
            (sp.pool, sp.keys) = (pool, Some(KeySpool::open(keys_budget)?));
            let last = if fmt11 { SpoolSlot::ListTfRestarts } else { SpoolSlot::Rows };
            for slot in &mut sp.slot[SpoolSlot::Gs as usize..=last as usize] {
                *slot = Some(RunSpool::pooled(&mut *pool)?);
            }
            if fmt64 {
                sp.slot[SpoolSlot::Bmw as usize] = Some(RunSpool::pooled(&mut *pool)?);
            }
            if haspos {
                sp.slot[SpoolSlot::Ckpt as usize] = Some(RunSpool::pooled(&mut *pool)?);
                sp.slot[SpoolSlot::Pos as usize] = Some(RunSpool::local(pos_share)?);
            }
            self.output.spool = sp;
        }
        Ok(())
    }

    fn spool_open_slot(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let sp = &mut self.output.spool;
        sp.slot[slot as usize] = Some(unsafe { RunSpool::pooled(&mut *sp.pool)? });
        Ok(())
    }

    fn spool_write(&mut self, slot: SpoolSlot, data: &[u8]) -> Result<(), SiftError> {
        self.output.spool.opened(slot)?.write(data)
    }

    fn spool_close(&mut self, slot: SpoolSlot) {
        self.output.spool.slot[slot as usize] = None;
    }

    fn spool_finish_cleanup(&mut self) {
        let sp = core::mem::take(&mut self.output.spool);
        if !sp.pool.is_null() {
            unsafe { pg_pfree(sp.pool) };
        }
    }

    fn ks_add(&mut self, keys: &[u64]) -> Result<(), SiftError> {
        self.output.spool.keys()?.add(keys)
    }

    fn ks_spilled(&self) -> bool {
        self.output.spool.keys.as_ref().is_some_and(KeySpool::spilled)
    }

    fn ks_spool_gate(&mut self) -> Result<(), SiftError> {
        // SAFETY: invokes host spool gate check.
        crate::host::call_host(|eb| unsafe { pg_leaf!(crate::dispatch::Bm25Spool; i0: 1).call(eb) })
    }

    fn ks_read_begin(&mut self) -> Result<(), SiftError> {
        self.output.spool.keys()?.read_begin()
    }

    fn ks_read_group(&mut self, out: &mut [u64]) -> Result<usize, SiftError> {
        self.output.spool.keys()?.read_group(out)
    }

    fn ks_encode_list(&mut self, write_sw: bool, has_tf: bool, has_out: bool) -> Result<u64, SiftError> {
        // SAFETY: the stream is open while its posting writer is.
        let sw = if write_sw { unsafe { self.output.sw.as_mut() } } else { None };
        let sp = &self.output.spool;
        let tf = (has_out && has_tf).then(|| sp.opened(SpoolSlot::ListTfRestarts)).transpose()?;
        let out = has_out.then(|| sp.opened(SpoolSlot::OutRestarts)).transpose()?;
        sp.keys.as_ref().ok_or_else(keys_closed)?.encode_list(sw, tf, out)
    }

    fn ks_close(&mut self) {
        if let Some(keys) = self.output.spool.keys.take() {
            keys.close();
        }
    }

    fn rawfile_reset_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        if self.output.rawfile.is_null() {
            // SAFETY: allocates rawfile stream in `self.output.mcxt`.
            self.output.rawfile = crate::host::host_out(ptr::null_mut(), |out, eb| unsafe {
                let (st, res) = pg_leaf!(crate::dispatch::Bm25Spool; i0: 2, p0: self.output.mcxt).with_status(eb);
                *out = res.p1;
                st
            })?;
        }
        // SAFETY: `self.output.rawfile` is now open.
        unsafe { self.raw_io(3, data) }
    }

    fn rawfile_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        // SAFETY: `self.output.rawfile` is open.
        unsafe { self.raw_io(4, data) }
    }

    fn rawfile_stream_to_pos(&mut self, rawlen: usize, n: u32) -> Result<usize, SiftError> {
        // SAFETY: the raw file and position spool are open.
        let pos = self.output.spool.opened(SpoolSlot::Pos)?;
        // SAFETY: the raw file is open.
        unsafe { posblk_stream(self.output.rawfile, pos, rawlen, n) }
    }

    fn rawfile_close(&mut self) {
        if !self.output.rawfile.is_null() {
            // SAFETY: closes open `self.output.rawfile`.
            unsafe {
                crate::host::unwrap_or_raise(
                    pg_leaf!(crate::dispatch::Bm25Spool; i0: 5, p0: self.output.rawfile).try_run(),
                );
            }
            self.output.rawfile = ptr::null_mut();
        }
    }

    fn on_header(&mut self, info: &mut EmittedTermMeta, inline_pos: Option<&[u8]>) -> Result<bool, SiftError> {
        let Some(cb) = &mut self.header else {
            return Ok(false);
        };
        let inl_ptr = inline_pos.map_or(ptr::null(), |s| s.as_ptr());
        let mut cinfo = meta_to_c(info, inl_ptr);
        cb(&mut cinfo)?;
        info.df = cinfo.df;
        info.post_off = cinfo.post_off;
        info.post_len = cinfo.post_len;
        info.codec_len = cinfo.codec_len;
        info.nnib = cinfo.nnib;
        info.pos_len = cinfo.pos_len;
        info.inline_keys = cinfo.inline_keys;
        info.inline_tf = cinfo.inline_tf;
        info.flags = cinfo.flags;
        info.max_bound = cinfo.max_bound;
        Ok(true)
    }

    fn read_pos_source(&mut self, dst: &mut [u8]) -> Result<usize, SiftError> {
        match &mut self.source {
            Some(read) => read(dst),
            None => Ok(0),
        }
    }
}

impl CSiftPostingWriter {
    pub(crate) fn configure(&mut self, spool_bytes: usize, format: SegFormat) {
        let d = &mut self.driver;
        if spool_bytes != 0 {
            d.enable_spool(spool_bytes);
        }
        if format.has_packed() {
            d.ctype = ContainerType::Packed;
        }
        d.posblk = format.has_posblk();
        d.fmt64 = format.has_f21();
        d.fmt11 = format.has_fmt11();
    }

    pub(crate) fn field(&mut self, field: c_int) {
        self.driver.set_field(field);
    }

    pub(crate) fn expect_df(&mut self, df: u64) {
        self.driver.expected = df;
    }

    pub(crate) fn add(
        &mut self,
        keys: &[u64],
        tf: &[u8],
        dl: &[u16],
        positions: Option<(&[u8], &[u32])>,
    ) -> Result<(), SiftError> {
        let (pos, lengths) = positions.unzip();
        self.driver.add(&mut self.output.host(), keys, tf, dl, pos, lengths)
    }

    pub(crate) fn add_source(
        &mut self,
        key: u64,
        tf: u8,
        dl: u16,
        prefix: &[u8],
        mut read: impl FnMut(&mut [u8]) -> Result<usize, SiftError>,
    ) -> Result<(), SiftError> {
        let mut host = self.output.host();
        host.source = Some(&mut read);
        self.driver.add_source(&mut host, key, tf, dl, prefix)
    }

    pub(crate) fn end_term<'a>(&'a mut self, header: Option<&'a mut Header<'a>>) -> Result<SiftTermInfo, SiftError> {
        let mut host = self.output.host();
        host.header = header;
        let meta = self.driver.end_term(&mut host)?;
        let inline = if meta.flags & (SIFT_TERM_POS | SIFT_TERM_INLINE) == (SIFT_TERM_POS | SIFT_TERM_INLINE) {
            self.driver.inline_pos_buf.as_ptr()
        } else {
            ptr::null()
        };
        Ok(meta_to_c(&meta, inline))
    }

    pub(crate) unsafe fn end_term_mem(
        &mut self,
        info: &mut SiftTermInfo,
        mcxt: Option<&HostMemCtx>,
    ) -> Result<*const u8, SiftError> {
        let mut host = self.output.host();
        let (meta, has_blob) = self.driver.end_term_mem_prep(&mut host)?;
        let mut blob = ptr::null();
        if has_blob {
            let len = meta.post_len as usize;
            unsafe {
                let size = len + SIFT_KERN_PAD;
                let dst = alloc_aligned::<u8>(mcxt, size, SIFT_SIMD_ALIGN, false)?;
                let (data, pad) = opt_slice_mut(dst, size).split_at_mut(len);
                data.copy_from_slice(&self.driver.out[..len]);
                pad.fill(0);
                blob = dst;
            }
        }
        let inline = if !has_blob && meta.flags & SIFT_TERM_POS != 0 {
            self.driver.inline_pos_buf.as_ptr()
        } else {
            ptr::null()
        };
        *info = meta_to_c(&meta, inline);
        self.driver.term_done(&mut host);
        Ok(blob)
    }
}

unsafe extern "C" fn pw_drop_void(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<CSiftPostingWriter>()) };
}

pub unsafe fn sift_postw_begin(
    sw: *mut CStreamWriter,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingWriter {
    // The stream and its context outlive all operations. Reset drops only Rust-owned state.
    unsafe {
        let r = &*ref_p;
        let driver = PostwDriver::new(!sw.is_null(), r.k1, r.b, r.avgdl, r.avgdl_ref, grouped_min_df());
        let output = PostingWriterOutput { sw, mcxt, ..PostingWriterOutput::default() };
        let writer = Box::into_raw(Box::new(CSiftPostingWriter { driver, output }));
        rs_register_drop(mcxt, writer.cast(), pw_drop_void);
        writer
    }
}

/// Seed encoder for `test/fuzz/c/bm25.c` (testing builds only).
#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Debug)]
pub struct FuzzPostwReq {
    pub ref_p: *const CSiftScoreRef,
    pub mcxt: *mut HostMemCtx,
    pub keys: *const u64,
    pub tf: *const u8,
    pub dl: *const u16,
    pub n: usize,
    pub pos_bytes: usize,
    pub pos: *const u8,
    pub poslen: *const u32,
    pub info: *mut SiftTermInfo,
}

/// Encodes one posting list into memory for the BM25 fuzz seed generator.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fuzz_postw_encode(req: *const FuzzPostwReq) -> *const u8 {
    // SAFETY: `req` and its buffers are valid for the duration of the call in `test/fuzz/c/bm25.c`.
    unsafe {
        use crate::host::unwrap_or_raise;
        use sift_pg_base::guard::opt_slice;
        let r = &*req;
        let w = &mut *sift_postw_begin(ptr::null_mut(), r.ref_p, r.mcxt);
        let positions = (!r.pos.is_null()).then(|| (opt_slice(r.pos, r.pos_bytes), opt_slice(r.poslen, r.n)));
        unwrap_or_raise(w.add(opt_slice(r.keys, r.n), opt_slice(r.tf, r.n), opt_slice(r.dl, r.n), positions));
        unwrap_or_raise(w.end_term_mem(&mut *r.info, r.mcxt.as_ref()))
    }
}
