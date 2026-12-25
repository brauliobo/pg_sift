//! Thin C-ABI shim for `SiftPostingWriter` (`src/bm25/bridge/{postw.c,postw_spool.c}`)
//! backed by `#![forbid(unsafe_code)]` `sift_bm25::posting::postw_driver`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::bitmap::ContainerType;
use sift_bm25::posting::postw_driver::{EmittedTermMeta, PostwDriver, PostwHost, SpoolSlot};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::{SiftTermInfo, cb_call_bytes, cb_call_unit, cb_missing, cb_status_ok};

/// Opaque Rust handle owning `PostwDriver`.
#[derive(Debug)]
pub struct RsPostw(PostwDriver);

/// Host callbacks supplied by `src/bm25/bridge/{postw.c,postw_spool.c}`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPostwHostOps {
    pub blob_max: Option<unsafe extern "C" fn(bool) -> u64>,
    pub check_interrupts: Option<unsafe extern "C" fn(*mut SiftErrBuf) -> SiftStatus>,
    pub sw_tell: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    pub sw_write:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub sw_write_spool:
        Option<unsafe extern "C" fn(*mut c_void, c_int, bool, *mut SiftErrBuf) -> SiftStatus>,
    pub spool_init: Option<
        unsafe extern "C" fn(
            *mut c_void,
            usize,
            usize,
            bool,
            bool,
            bool,
            usize,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub spool_open_slot:
        Option<unsafe extern "C" fn(*mut c_void, c_int, *mut SiftErrBuf) -> SiftStatus>,
    pub spool_write: Option<
        unsafe extern "C" fn(*mut c_void, c_int, *const u8, usize, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub spool_close: Option<unsafe extern "C" fn(*mut c_void, c_int)>,
    pub spool_cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    pub ks_add:
        Option<unsafe extern "C" fn(*mut c_void, *const u64, u32, *mut SiftErrBuf) -> SiftStatus>,
    pub ks_spilled: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub ks_gate: Option<unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus>,
    pub ks_read_begin: Option<unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus>,
    pub ks_read_group: Option<
        unsafe extern "C" fn(*mut c_void, *mut u64, *mut u32, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub ks_encode_list: Option<
        unsafe extern "C" fn(
            *mut c_void,
            bool,
            bool,
            bool,
            *mut u64,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub ks_close: Option<unsafe extern "C" fn(*mut c_void)>,
    pub rawfile_reset_write:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub rawfile_write:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub rawfile_stream_pos: Option<
        unsafe extern "C" fn(*mut c_void, usize, u32, *mut usize, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub rawfile_close: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_header: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut SiftTermInfo,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub read_pos_source: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut u8,
            usize,
            *mut usize,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
}

fn meta_to_c(m: &EmittedTermMeta, inline_pos: *const u8) -> SiftTermInfo {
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

struct PwHost {
    ctx: *mut c_void,
    ops: SiftPostwHostOps,
}

impl PostwHost for PwHost {
    fn blob_max(&self, fmt64: bool) -> u64 {
        // SAFETY: pure host limit getter.
        self.ops
            .blob_max
            .map_or(u64::MAX, |cb| unsafe { cb(fmt64) })
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        if let Some(cb) = self.ops.check_interrupts {
            let mut eb = SiftErrBuf::default();
            // SAFETY: wraps `CHECK_FOR_INTERRUPTS` in `R3_TRY`.
            let st = unsafe { cb(&mut eb) };
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
        }
        Ok(())
    }

    fn sw_tell(&self) -> u64 {
        // SAFETY: non-throwing tell query.
        self.ops.sw_tell.map_or(0, |cb| unsafe { cb(self.ctx) })
    }

    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let cb = self.ops.sw_write.ok_or_else(|| SiftError::Invariant {
            msg: "missing sw_write".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `sift_sw_write` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, data.as_ptr(), data.len(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn sw_write_spool(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let cb = self
            .ops
            .sw_write_spool
            .ok_or_else(|| SiftError::Invariant {
                msg: "missing sw_write_spool".to_owned(),
            })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `sift_sw_write_spool` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, slot as c_int, false, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn sw_write_spool32(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let cb = self
            .ops
            .sw_write_spool
            .ok_or_else(|| SiftError::Invariant {
                msg: "missing sw_write_spool".to_owned(),
            })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `sift_sw_write_spool32` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, slot as c_int, true, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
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
        let cb = self
            .ops
            .spool_init
            .ok_or_else(|| cb_missing("spool_init"))?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `TermSpool` creation in `R3_TRY`.
        cb_status_ok(
            unsafe {
                cb(
                    self.ctx,
                    pool_budget,
                    keys_budget,
                    fmt11,
                    fmt64,
                    haspos,
                    pos_share,
                    &mut eb,
                )
            },
            &eb,
        )
    }

    fn spool_open_slot(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let cb = self
            .ops
            .spool_open_slot
            .ok_or_else(|| SiftError::Invariant {
                msg: "missing spool_open_slot".to_owned(),
            })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `sift_spool_pool` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, slot as c_int, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn spool_write(&mut self, slot: SpoolSlot, data: &[u8]) -> Result<(), SiftError> {
        let cb = self.ops.spool_write.ok_or_else(|| SiftError::Invariant {
            msg: "missing spool_write".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `sift_spool_write` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, slot as c_int, data.as_ptr(), data.len(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn spool_close(&mut self, slot: SpoolSlot) {
        if let Some(cb) = self.ops.spool_close {
            // SAFETY: closes spool slot if open.
            unsafe { cb(self.ctx, slot as c_int) };
        }
    }

    fn spool_finish_cleanup(&mut self) {
        if let Some(cb) = self.ops.spool_cleanup {
            // SAFETY: frees `TermSpool`.
            unsafe { cb(self.ctx) };
        }
    }

    fn ks_add(&mut self, keys: &[u64]) -> Result<(), SiftError> {
        let cb = self.ops.ks_add.ok_or_else(|| SiftError::Invariant {
            msg: "missing ks_add".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `sift_keyspool_add` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, keys.as_ptr(), keys.len() as u32, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn ks_spilled(&self) -> bool {
        // SAFETY: non-throwing spilled check.
        self.ops
            .ks_spilled
            .is_some_and(|cb| unsafe { cb(self.ctx) })
    }

    fn ks_spool_gate(&mut self) -> Result<(), SiftError> {
        if let Some(cb) = self.ops.ks_gate {
            let mut eb = SiftErrBuf::default();
            // SAFETY: wraps `SIFT_BM25_SPOOL_GATE` in `R3_TRY`.
            let st = unsafe { cb(self.ctx, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
        }
        Ok(())
    }

    fn ks_read_begin(&mut self) -> Result<(), SiftError> {
        cb_call_unit(self.ops.ks_read_begin, self.ctx, "ks_read_begin")
    }

    fn ks_read_group(&mut self, out: &mut [u64]) -> Result<usize, SiftError> {
        let cb = self.ops.ks_read_group.ok_or_else(|| SiftError::Invariant {
            msg: "missing ks_read_group".to_owned(),
        })?;
        let mut k = 0u32;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `sift_keyspool_group` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, out.as_mut_ptr(), &mut k, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(k as usize)
    }

    fn ks_encode_list(
        &mut self,
        write_sw: bool,
        has_tf: bool,
        has_out: bool,
    ) -> Result<u64, SiftError> {
        let cb = self
            .ops
            .ks_encode_list
            .ok_or_else(|| SiftError::Invariant {
                msg: "missing ks_encode_list".to_owned(),
            })?;
        let mut len = 0u64;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `sift_keyspool_list(_restarts)` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, write_sw, has_tf, has_out, &mut len, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(len)
    }

    fn ks_close(&mut self) {
        if let Some(cb) = self.ops.ks_close {
            // SAFETY: closes keyspool.
            unsafe { cb(self.ctx) };
        }
    }

    fn rawfile_reset_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        cb_call_bytes(
            self.ops.rawfile_reset_write,
            self.ctx,
            data,
            "rawfile_reset_write",
        )
    }

    fn rawfile_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        cb_call_bytes(self.ops.rawfile_write, self.ctx, data, "rawfile_write")
    }

    fn rawfile_stream_to_pos(&mut self, rawlen: usize, n: u32) -> Result<usize, SiftError> {
        let cb = self
            .ops
            .rawfile_stream_pos
            .ok_or_else(|| cb_missing("rawfile_stream_pos"))?;
        let mut added = 0usize;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `sift_posblk_stream` in `R3_TRY`.
        cb_status_ok(unsafe { cb(self.ctx, rawlen, n, &mut added, &mut eb) }, &eb)?;
        Ok(added)
    }

    fn rawfile_close(&mut self) {
        if let Some(cb) = self.ops.rawfile_close {
            // SAFETY: closes temporary raw BufFile if open.
            unsafe { cb(self.ctx) };
        }
    }

    fn on_header(
        &mut self,
        info: &mut EmittedTermMeta,
        inline_pos: Option<&[u8]>,
    ) -> Result<bool, SiftError> {
        let Some(cb) = self.ops.on_header else {
            return Ok(false);
        };
        let mut cinfo = meta_to_c(info, inline_pos.map_or(ptr::null(), |s| s.as_ptr()));
        let mut handled = false;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps header callback in `R3_TRY`.
        let st = unsafe { cb(self.ctx, &mut cinfo, &mut handled, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        info.post_off = cinfo.post_off;
        Ok(handled)
    }

    fn read_pos_source(&mut self, dst: &mut [u8]) -> Result<usize, SiftError> {
        let cb = self
            .ops
            .read_pos_source
            .ok_or_else(|| SiftError::Invariant {
                msg: "missing read_pos_source".to_owned(),
            })?;
        let mut got = 0usize;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `SiftPositionRead` callback in `R3_TRY`.
        let st = unsafe { cb(self.ctx, dst.as_mut_ptr(), dst.len(), &mut got, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(got)
    }
}

/// Allocates a `RsPostw`.
///
/// # Safety
/// `avgdl_ref[..SIFT_MAX_FIELDS]` must be readable.
pub unsafe extern "C" fn sift_rs_pw_new(
    has_sw: bool,
    k1: f32,
    b: f32,
    avgdl: f32,
    avgdl_ref: *const f32,
    grouped_min: u32,
) -> *mut RsPostw {
    let mut refs = [0.0f32; SIFT_MAX_FIELDS];
    // SAFETY: `avgdl_ref` has `SIFT_MAX_FIELDS` entries.
    refs.copy_from_slice(unsafe { opt_slice(avgdl_ref, SIFT_MAX_FIELDS) });
    Box::into_raw(Box::new(RsPostw(PostwDriver::new(
        has_sw,
        k1,
        b,
        avgdl,
        refs,
        grouped_min,
    ))))
}

/// Drops a `RsPostw`.
///
/// # Safety
/// `w` must be null or returned by `sift_rs_pw_new`.
pub unsafe extern "C" fn sift_rs_pw_drop(w: *mut RsPostw) {
    if !w.is_null() {
        // SAFETY: `w` was allocated via `Box::into_raw`.
        drop(unsafe { Box::from_raw(w) });
    }
}

/// Configures options on `RsPostw`.
///
/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_pw_set_field(w: *mut RsPostw, field: c_int) {
    // SAFETY: `w` is valid.
    unsafe { (*w).0.set_field(field) };
}

/// Sets a boolean/integer flag on `RsPostw` (`which`: 0=posblk, 1=f21, 2=fmt11, 3=pack, 4=expect, 5=spool).
///
/// # Safety
/// `w` must be valid.
pub unsafe fn sift_rs_pw_set_opt(w: *mut RsPostw, which: c_int, val: u64) {
    // SAFETY: `w` is valid.
    let d = unsafe { &mut (*w).0 };
    match which {
        0 => d.posblk = true,
        1 => d.fmt64 = true,
        2 => d.fmt11 = true,
        3 => d.ctype = ContainerType::Packed,
        4 => d.expected = val,
        5 => d.enable_spool(val as usize),
        _ => {}
    }
}

/// Appends postings to `RsPostw` (`sift_postw_add`).
///
/// # Safety
/// All slices, `ops`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_pw_add(
    w: *mut RsPostw,
    ctx: *mut c_void,
    ops: *const SiftPostwHostOps,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    n: c_int,
    pos: *const u8,
    poslen: *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        // SAFETY: caller provides valid slices.
        let (d, ops_v, ks, tfs, dls) = unsafe {
            (
                &mut (*w).0,
                *ops,
                opt_slice(keys, nu),
                opt_slice(tf, nu),
                opt_slice(dl, nu),
            )
        };
        let (pos_opt, pl_opt) = if !pos.is_null() && !poslen.is_null() {
            // SAFETY: `poslen[..n]` is readable.
            let pls = unsafe { opt_slice(poslen, nu) };
            let total: usize = pls.iter().map(|&x| x as usize).sum();
            // SAFETY: `pos` holds at least `sum(poslen)` bytes.
            let ps = unsafe { opt_slice(pos, total) };
            (Some(ps), Some(pls))
        } else {
            (None, None)
        };
        let mut host = PwHost { ctx, ops: ops_v };
        d.add(&mut host, ks, tfs, dls, pos_opt, pl_opt)
    })
}

/// Appends a streaming-position posting to `RsPostw` (`sift_postw_add_source`).
///
/// # Safety
/// `w`, `ops`, `prefix[..len]`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_pw_add_source(
    w: *mut RsPostw,
    ctx: *mut c_void,
    ops: *const SiftPostwHostOps,
    key: u64,
    tf: u8,
    dl: u16,
    prefix: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let (d, ops_v, pfx) = unsafe { (&mut (*w).0, *ops, opt_slice(prefix, len)) };
        let mut host = PwHost { ctx, ops: ops_v };
        d.add_source(&mut host, key, tf, dl, pfx)
    })
}

/// Emits the current term to stream/header (`sift_postw_end_term` / `sift_postw_emit_term`).
///
/// # Safety
/// `w`, `ops`, `info_out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_pw_end_term(
    w: *mut RsPostw,
    ctx: *mut c_void,
    ops: *const SiftPostwHostOps,
    info_out: *mut SiftTermInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w` and `ops` are valid.
        let (d, ops_v) = unsafe { (&mut (*w).0, *ops) };
        let mut host = PwHost { ctx, ops: ops_v };
        let meta = d.end_term(&mut host)?;
        let inl_pos = if (meta.flags & 0x08) != 0 && (meta.flags & 0x02) != 0 {
            d.inline_pos_buf.as_ptr()
        } else {
            ptr::null()
        };
        if !info_out.is_null() {
            // SAFETY: `info_out` is non-null and writable.
            unsafe { *info_out = meta_to_c(&meta, inl_pos) };
        }
        Ok(())
    })
}

/// Encodes the current term in memory and copies the blob via `alloc_cb` (`sift_postw_end_term_mem`).
///
/// # Safety
/// `w`, `ops`, `info_out`, `alloc_cb`, `blob_out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_pw_end_term_mem(
    w: *mut RsPostw,
    ctx: *mut c_void,
    ops: *const SiftPostwHostOps,
    info_out: *mut SiftTermInfo,
    alloc_cb: Option<unsafe extern "C" fn(*mut c_void, usize) -> *mut u8>,
    alloc_arg: *mut c_void,
    blob_out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w` and `ops` are valid.
        let (d, ops_v) = unsafe { (&mut (*w).0, *ops) };
        let mut host = PwHost { ctx, ops: ops_v };
        let (meta, has_blob) = d.end_term_mem_prep(&mut host)?;
        let mut blob_ptr: *const u8 = ptr::null();
        if has_blob {
            let cb = alloc_cb.ok_or_else(|| SiftError::Invariant {
                msg: "missing alloc_cb".to_owned(),
            })?;
            let len = meta.post_len as usize;
            // SAFETY: `cb` allocates `len + SIFT_KERN_PAD` zero-padded bytes in caller `mcxt`.
            let dst = unsafe { cb(alloc_arg, len) };
            // SAFETY: `dst` has at least `len` writable bytes.
            let dst_slice = unsafe { opt_slice_mut(dst, len) };
            dst_slice.copy_from_slice(&d.out[..len]);
            blob_ptr = dst;
        }
        let inl_pos = if !has_blob && (meta.flags & 0x08) != 0 {
            d.inline_pos_buf.as_ptr()
        } else {
            ptr::null()
        };
        // SAFETY: output pointers are writable.
        unsafe {
            *info_out = meta_to_c(&meta, inl_pos);
            *blob_out = blob_ptr;
        }
        d.term_done(&mut host);
        Ok(())
    })
}
