use super::SiftTermInfo;
use super::postw_driver::{
    RsPostw, meta_to_c, sift_rs_pw_add, sift_rs_pw_add_source, sift_rs_pw_drop,
    sift_rs_pw_end_term, sift_rs_pw_end_term_mem, sift_rs_pw_new, sift_rs_pw_set_field,
    sift_rs_pw_set_opt,
};
use crate::consts::{SIFT_KERN_PAD, SIFT_SIMD_ALIGN};
use crate::dispatch::io::{
    pg_blob_max, seg_spool_pool, seg_sw_tell, seg_sw_write, seg_sw_write_spool,
};
use crate::host::{
    check_interrupts_err, host_alloc_zero_checked, pg_alloc, pg_alloc_aligned, pg_mcxt_switch,
    pg_pfree, pg_raise_err, pg_spool_budget, pg_spool_close, pg_spool_write, rs_register_drop,
    status_to_err as err_from_status,
};
use crate::pos_api::{
    CSiftKeyRead, CSiftKeySpool, keyspool_add_status, keyspool_encode_list_status,
    keyspool_group_status, keyspool_read_status,
};
use crate::posblk_api::posblk_stream_status;
/// C-ABI mirror of `SiftScoreRef` in `src/bm25/posting/posting.h`.
pub use crate::seg_abi::CSiftScoreRef;
use crate::seg_abi::CSiftSpoolPool;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::posting::postw_driver::{EmittedTermMeta, PostwHost, SpoolSlot};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg_leaf;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPostingWriter {
    pub sw: *mut CStreamWriter,
    pub mcxt: *mut HostMemCtx,
    pub rs: *mut RsPostw,
    pub sp: *mut TermSpoolHost,
    pub rawfile: *mut CStreamWriter,
    pub hdr_cb: Option<unsafe extern "C" fn(*mut c_void, *mut SiftTermInfo)>,
    pub hdr_arg: *mut CStreamWriter,
    pub pos_cb: Option<unsafe extern "C" fn(*mut c_void, *mut u8, usize) -> usize>,
    pub pos_arg: *mut CStreamWriter,
}

unsafe extern "C" {
    static sift_grouped_min_df: c_int;
}

const POSTW_NSLOTS: usize = 15;

#[repr(C)]
#[derive(Debug)]
pub struct TermSpoolHost {
    pool: CSiftSpoolPool,
    keys: CSiftKeySpool,
    kread: CSiftKeyRead,
    slot: [*mut c_void; POSTW_NSLOTS],
}

impl CSiftPostingWriter {
    #[inline]
    unsafe fn raw_io(&mut self, sub: i64, data: &[u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.rawfile` is an open CStreamWriter and `data` is valid for its len.
        let st = unsafe {
            pg_leaf!(
                crate::dispatch::Bm25Spool;
                i0: sub,
                p0: self.rawfile,
                p1: data.as_ptr().cast_mut(),
                u0: data.len() as u64
            )
            .with_status(&mut eb)
            .0
        };
        err_from_status(st, &eb)
    }
}

impl PostwHost for CSiftPostingWriter {
    fn blob_max(&self, fmt64: bool) -> u64 {
        pg_blob_max(fmt64)
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }

    fn sw_tell(&self) -> u64 {
        // SAFETY: `self.sw` is a valid stream writer when `sw_tell` is called.
        unsafe { seg_sw_tell(self.sw) }
    }

    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sw` and `data` are valid for the duration of the write.
        let st = unsafe { seg_sw_write(self.sw, data.as_ptr().cast(), data.len(), &mut eb) };
        err_from_status(st, &eb)
    }

    fn sw_write_spool(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sp` is initialized while spooling is active.
        let sp = unsafe { &mut *self.sp };
        let idx = slot as usize;
        let s = sp.slot[idx];
        // SAFETY: `self.sw` and spool `s` are valid.
        let st = unsafe { seg_sw_write_spool(self.sw, s.cast(), &mut eb) };
        if st == SiftStatus::Ok {
            sp.slot[idx] = ptr::null_mut();
        }
        err_from_status(st, &eb)
    }

    fn sw_write_spool32(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sp` is initialized while spooling is active.
        let sp = unsafe { &mut *self.sp };
        let idx = slot as usize;
        let s = sp.slot[idx];
        // SAFETY: `self.sw` and spool `s` are valid.
        let st = unsafe {
            pg_leaf!(crate::dispatch::Bm25Spool; i0: 0, p0: self.sw, p1: s)
                .with_status(&mut eb)
                .0
        };
        if st == SiftStatus::Ok {
            sp.slot[idx] = ptr::null_mut();
        }
        err_from_status(st, &eb)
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
        let mut eb = SiftErrBuf::default();
        // SAFETY: allocates `TermSpoolHost` in `self.mcxt` and restores previous memory context.
        unsafe {
            let old = pg_mcxt_switch(self.mcxt);
            let mut raw = ptr::null_mut();
            let st = pg_alloc(
                self.mcxt,
                size_of::<TermSpoolHost>(),
                true,
                false,
                &mut raw,
                &mut eb,
            );
            if st != SiftStatus::Ok {
                pg_mcxt_switch(old);
                return Err(SiftError::from_err_buf(st, &eb));
            }
            let sp = raw.cast::<TermSpoolHost>();
            (*sp).pool.budget = pool_budget;
            (*sp).keys.maxoff = 1;
            let mut st = pg_spool_budget(keys_budget, &raw mut (*sp).keys.sp, &mut eb);
            let mut pool_slots: Vec<usize> = vec![6, 7];
            if fmt11 {
                pool_slots.extend_from_slice(&[8, 9, 10]);
            }
            if fmt64 {
                pool_slots.push(5);
            }
            if haspos {
                pool_slots.push(3);
            }
            for idx in pool_slots {
                if st != SiftStatus::Ok {
                    break;
                }
                st = seg_spool_pool(&raw mut (*sp).pool, &raw mut (*sp).slot[idx], &mut eb);
            }
            if st == SiftStatus::Ok && haspos {
                st = pg_spool_budget(pos_share, &raw mut (*sp).slot[4], &mut eb);
            }
            pg_mcxt_switch(old);
            if st == SiftStatus::Ok {
                self.sp = sp;
            }
            err_from_status(st, &eb)
        }
    }

    fn spool_open_slot(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sp` is initialized while spooling is active.
        let st = unsafe {
            let sp = self.sp;
            seg_spool_pool(
                &raw mut (*sp).pool,
                &raw mut (*sp).slot[slot as usize],
                &mut eb,
            )
        };
        err_from_status(st, &eb)
    }

    fn spool_write(&mut self, slot: SpoolSlot, data: &[u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sp` and slot spool are valid.
        let st = unsafe {
            let sp = &*self.sp;
            pg_spool_write(
                sp.slot[slot as usize],
                data.as_ptr().cast(),
                data.len(),
                &mut eb,
            )
        };
        err_from_status(st, &eb)
    }

    fn spool_close(&mut self, slot: SpoolSlot) {
        // SAFETY: `self.sp` is null or valid; closes slot if open.
        unsafe {
            if !self.sp.is_null() {
                let s = &mut (*self.sp).slot[slot as usize];
                if !s.is_null() {
                    pg_spool_close(*s);
                    *s = ptr::null_mut();
                }
            }
        }
    }

    fn spool_finish_cleanup(&mut self) {
        // SAFETY: `self.sp` was allocated via `pg_alloc` in `self.mcxt`.
        unsafe {
            if !self.sp.is_null() {
                pg_pfree(self.sp);
                self.sp = ptr::null_mut();
            }
        }
    }

    fn ks_add(&mut self, keys: &[u64]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sp` is initialized while spooling is active.
        let st = unsafe {
            keyspool_add_status(
                &raw mut (*self.sp).keys,
                keys.as_ptr(),
                keys.len() as u32,
                &mut eb,
            )
        };
        err_from_status(st, &eb)
    }

    fn ks_spilled(&self) -> bool {
        // SAFETY: `self.sp` is initialized while spooling is active.
        unsafe { sift_pg_core::sys::runtime::spool::sift_spool_spilled((*self.sp).keys.sp.cast()) }
    }

    fn ks_spool_gate(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: invokes host spool gate check.
        let st = unsafe { pg_leaf!(crate::dispatch::Bm25Spool; i0: 1).call(&mut eb) };
        err_from_status(st, &eb)
    }

    fn ks_read_begin(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sp` is initialized while spooling is active.
        let st = unsafe {
            keyspool_read_status(&raw mut (*self.sp).keys, &raw mut (*self.sp).kread, &mut eb)
        };
        err_from_status(st, &eb)
    }

    fn ks_read_group(&mut self, out: &mut [u64]) -> Result<usize, SiftError> {
        let mut eb = SiftErrBuf::default();
        let mut k = 0u32;
        // SAFETY: `self.sp` is initialized and `out` has capacity for one group.
        let st = unsafe {
            keyspool_group_status(&raw mut (*self.sp).kread, out.as_mut_ptr(), &mut k, &mut eb)
        };
        err_from_status(st, &eb)?;
        Ok(k as usize)
    }

    fn ks_encode_list(
        &mut self,
        write_sw: bool,
        has_tf: bool,
        has_out: bool,
    ) -> Result<u64, SiftError> {
        let mut eb = SiftErrBuf::default();
        let mut len = 0u64;
        // SAFETY: `self.sp` is initialized while spooling is active.
        let st = unsafe {
            let sp = self.sp;
            let sw = if write_sw { self.sw } else { ptr::null_mut() };
            let tf = if has_out && has_tf {
                (*sp).slot[10]
            } else {
                ptr::null_mut()
            };
            let out_sp = if has_out {
                (*sp).slot[14]
            } else {
                ptr::null_mut()
            };
            keyspool_encode_list_status(&raw mut (*sp).keys, sw, tf, out_sp, &mut len, &mut eb)
        };
        err_from_status(st, &eb)?;
        Ok(len)
    }

    fn ks_close(&mut self) {
        // SAFETY: `self.sp` is null or valid.
        unsafe {
            if !self.sp.is_null() && !(*self.sp).keys.sp.is_null() {
                pg_spool_close((*self.sp).keys.sp);
                (*self.sp).keys.sp = ptr::null_mut();
            }
        }
    }

    fn rawfile_reset_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        if self.rawfile.is_null() {
            // SAFETY: allocates rawfile stream in `self.mcxt`.
            let (st, res) = unsafe {
                pg_leaf!(crate::dispatch::Bm25Spool; i0: 2, p0: self.mcxt).with_status(&mut eb)
            };
            err_from_status(st, &eb)?;
            self.rawfile = res.p1;
        }
        // SAFETY: `self.rawfile` is now open.
        unsafe { self.raw_io(3, data) }
    }

    fn rawfile_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        // SAFETY: `self.rawfile` is open.
        unsafe { self.raw_io(4, data) }
    }

    fn rawfile_stream_to_pos(&mut self, rawlen: usize, n: u32) -> Result<usize, SiftError> {
        let mut eb = SiftErrBuf::default();
        let mut out = 0usize;
        // SAFETY: `self.rawfile` and `self.sp` slot 4 are open.
        let st = unsafe {
            posblk_stream_status(
                self.rawfile,
                (*self.sp).slot[4].cast(),
                rawlen,
                n,
                &mut out,
                &mut eb,
            )
        };
        err_from_status(st, &eb)?;
        Ok(out)
    }

    fn rawfile_close(&mut self) {
        if !self.rawfile.is_null() {
            // SAFETY: closes open `self.rawfile`.
            unsafe {
                let _ = pg_leaf!(crate::dispatch::Bm25Spool; i0: 5, p0: self.rawfile).run();
            }
            self.rawfile = ptr::null_mut();
        }
    }

    fn on_header(
        &mut self,
        info: &mut EmittedTermMeta,
        inline_pos: Option<&[u8]>,
    ) -> Result<bool, SiftError> {
        let Some(cb) = self.hdr_cb else {
            return Ok(false);
        };
        let inl_ptr = inline_pos.map_or(ptr::null(), |s| s.as_ptr());
        let mut cinfo = meta_to_c(info, inl_ptr);
        let mut eb = SiftErrBuf::default();
        // SAFETY: invokes C header callback under PG_TRY via `Bm25Spool`.
        let st = unsafe {
            pg_leaf!(
                crate::dispatch::Bm25Spool;
                i0: 6,
                p0: cb as *mut CStreamWriter,
                p1: self.hdr_arg,
                p2: &raw mut cinfo
            )
            .with_status(&mut eb)
            .0
        };
        err_from_status(st, &eb)?;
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
        let Some(cb) = self.pos_cb else {
            return Ok(0);
        };
        let mut eb = SiftErrBuf::default();
        // SAFETY: invokes C position source callback under PG_TRY via `Bm25Spool`.
        let (st, res) = unsafe {
            pg_leaf!(
                crate::dispatch::Bm25Spool;
                i0: 7,
                p0: cb as *mut CStreamWriter,
                p1: self.pos_arg,
                p2: dst.as_mut_ptr(),
                u0: dst.len() as u64
            )
            .with_status(&mut eb)
        };
        err_from_status(st, &eb)?;
        Ok(res.u1 as usize)
    }
}

unsafe fn postw_mem_alloc(mcxt: *mut HostMemCtx, len: usize) -> *mut u8 {
    // SAFETY: allocates `len + SIFT_KERN_PAD` aligned bytes in `mcxt` and zeroes the pad.
    unsafe {
        let mut raw = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = pg_alloc_aligned(
            mcxt,
            len + SIFT_KERN_PAD,
            SIFT_SIMD_ALIGN,
            false,
            &mut raw,
            &mut eb,
        );
        pw_check(st, &eb);
        let blob = raw.cast::<u8>();
        ptr::write_bytes(blob.add(len), 0, SIFT_KERN_PAD);
        blob
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn postw_add_status(
    w: *mut CSiftPostingWriter,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    n: c_int,
    pos: *const u8,
    poslen: *const u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w` and `(*w).rs` are disjoint allocations; slices have length `n.max(0)`.
    unsafe {
        let rs = (*w).rs;
        crate::guard::run_ffi(eb, || {
            sift_rs_pw_add(
                &mut *rs,
                &mut *w,
                opt_slice(keys, n.max(0) as usize),
                opt_slice(tf, n.max(0) as usize),
                opt_slice(dl, n.max(0) as usize),
                n,
                pos,
                poslen,
            )
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn postw_add_source_status(
    w: *mut CSiftPostingWriter,
    key: u64,
    tf: u8,
    dl: u16,
    prefix: *const u8,
    len: usize,
    read: Option<unsafe extern "C" fn(*mut c_void, *mut u8, usize) -> usize>,
    arg: *mut CStreamWriter,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w` and `(*w).rs` are disjoint allocations; `prefix` has `len` bytes.
    unsafe {
        let rs = (*w).rs;
        (*w).pos_cb = read;
        (*w).pos_arg = arg;
        let st = crate::guard::run_ffi(eb, || {
            sift_rs_pw_add_source(&mut *rs, &mut *w, key, tf, dl, opt_slice(prefix, len))
        });
        (*w).pos_cb = None;
        (*w).pos_arg = ptr::null_mut();
        st
    }
}

pub(crate) unsafe fn postw_end_term_status(
    w: *mut CSiftPostingWriter,
    info: *mut SiftTermInfo,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w` and `(*w).rs` are disjoint allocations.
    unsafe {
        let rs = (*w).rs;
        (*w).hdr_cb = None;
        (*w).hdr_arg = ptr::null_mut();
        crate::guard::run_ffi(eb, || sift_rs_pw_end_term(&mut *rs, &mut *w, info))
    }
}

pub(crate) unsafe fn postw_emit_term_status(
    w: *mut CSiftPostingWriter,
    header: Option<unsafe extern "C" fn(*mut c_void, *mut SiftTermInfo)>,
    arg: *mut CStreamWriter,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut info = SiftTermInfo {
        df: 0,
        ldf: 0,
        post_off: 0,
        post_len: 0,
        codec_len: 0,
        nnib: 0,
        pos_len: 0,
        inline_pos: ptr::null(),
        inline_keys: [0; 2],
        inline_tf: [0; 2],
        flags: 0,
        max_bound: 0,
        slot: 0,
    };
    // SAFETY: `w` and `(*w).rs` are disjoint allocations.
    unsafe {
        let rs = (*w).rs;
        (*w).hdr_cb = header;
        (*w).hdr_arg = arg;
        let st = crate::guard::run_ffi(eb, || sift_rs_pw_end_term(&mut *rs, &mut *w, &mut info));
        (*w).hdr_cb = None;
        (*w).hdr_arg = ptr::null_mut();
        st
    }
}

pub(crate) unsafe fn postw_end_term_mem_status(
    w: *mut CSiftPostingWriter,
    info: *mut SiftTermInfo,
    mcxt: *mut HostMemCtx,
    out_blob: *mut *const u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w` and `(*w).rs` are disjoint allocations.
    unsafe {
        let rs = (*w).rs;
        crate::guard::run_ffi(eb, || {
            sift_rs_pw_end_term_mem(
                &mut *rs,
                &mut *w,
                info,
                |len| postw_mem_alloc(mcxt, len),
                out_blob,
            )
        })
    }
}

unsafe extern "C" fn pw_drop_void(p: *mut c_void) {
    // SAFETY: registered by `sift_postw_begin` via `rs_register_drop`.
    unsafe { sift_rs_pw_drop(p.cast::<RsPostw>()) };
}

#[inline]
fn pw_check(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: raises PG error from `st`/`eb`.
        unsafe { pg_raise_err(st, eb) };
    }
}

pub unsafe extern "C" fn sift_postw_begin(
    sw: *mut CStreamWriter,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingWriter {
    // SAFETY: allocates `CSiftPostingWriter` in `mcxt` and registers drop callback for `RsPostw`.
    unsafe {
        let w = host_alloc_zero_checked::<CSiftPostingWriter>(mcxt);
        (*w).sw = sw;
        (*w).mcxt = mcxt;
        let r = &*ref_p;
        let rs = sift_rs_pw_new(
            !sw.is_null(),
            r.k1,
            r.b,
            r.avgdl,
            r.avgdl_ref.as_ptr(),
            sift_grouped_min_df as u32,
        );
        (*w).rs = rs;
        rs_register_drop(mcxt, rs.cast(), pw_drop_void);
        w
    }
}

pub(crate) unsafe fn sift_postw_field(w: *mut CSiftPostingWriter, field: c_int) {
    // SAFETY: `w` and `(*w).rs` are valid.
    unsafe { sift_rs_pw_set_field(&mut *(*w).rs, field) };
}

pub(crate) unsafe fn sift_postw_posblk(w: &CSiftPostingWriter) {
    // SAFETY: `w.rs` is valid.
    unsafe { sift_rs_pw_set_opt(&mut *w.rs, 0, 1) };
}

pub(crate) unsafe fn sift_postw_f21(w: &CSiftPostingWriter) {
    // SAFETY: `w.rs` is valid.
    unsafe { sift_rs_pw_set_opt(&mut *w.rs, 1, 1) };
}

pub(crate) unsafe fn sift_postw_fmt11(w: &CSiftPostingWriter) {
    // SAFETY: `w.rs` is valid.
    unsafe { sift_rs_pw_set_opt(&mut *w.rs, 2, 1) };
}

pub(crate) unsafe fn sift_postw_pack(w: &CSiftPostingWriter) {
    // SAFETY: `w.rs` is valid.
    unsafe { sift_rs_pw_set_opt(&mut *w.rs, 3, 1) };
}

pub(crate) unsafe fn sift_postw_expect(w: *mut CSiftPostingWriter, df: u64) {
    // SAFETY: `w` and `(*w).rs` are valid.
    unsafe { sift_rs_pw_set_opt(&mut *(*w).rs, 4, df) };
}

pub(crate) unsafe fn sift_postw_spool(w: &CSiftPostingWriter, term_bytes: usize) {
    // SAFETY: `w.rs` is valid.
    unsafe { sift_rs_pw_set_opt(&mut *w.rs, 5, term_bytes as u64) };
}

pub unsafe extern "C" fn sift_postw_add(
    w: *mut CSiftPostingWriter,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    n: c_int,
    pos: *const u8,
    poslen: *const u32,
) {
    let mut eb = SiftErrBuf::default();
    // SAFETY: delegates to `postw_add_status`.
    let st = unsafe { postw_add_status(w, keys, tf, dl, n, pos, poslen, &mut eb) };
    pw_check(st, &eb);
}

pub unsafe extern "C" fn sift_postw_end_term_mem(
    w: *mut CSiftPostingWriter,
    info: *mut SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *const u8 {
    let mut blob = ptr::null();
    let mut eb = SiftErrBuf::default();
    // SAFETY: delegates to `postw_end_term_mem_status`.
    let st = unsafe { postw_end_term_mem_status(w, info, mcxt, &mut blob, &mut eb) };
    pw_check(st, &eb);
    blob
}
