//! Direct C-ABI entrypoints for `SiftPostingWriter` (replaces `src/bm25/bridge/postw.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;

use crate::bm25_engine::posblk_api::posblk_stream_status;
use crate::flip1_bm25::pos_api::{
    CSiftKeyRead, CSiftKeySpool, keyspool_add_status, keyspool_encode_list_status,
    keyspool_group_status, keyspool_read_status,
};
use crate::r3_bm25_ffi::host::{
    host_alloc_zero_checked, r3_host_alloc, r3_host_alloc_aligned, r3_host_check_interrupts,
    r3_host_mcxt_switch, r3_host_pfree, r3_host_spool_budget, r3_host_spool_close,
    r3_host_spool_write, r3_raise_err, rs_register_drop,
};
use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_blob_max, r3_host_spool_spilled, r3_seg_spool_pool, r3_seg_sw_tell, r3_seg_sw_write,
    r3_seg_sw_write_spool,
};
use crate::r3_bm25_ffi::host_ops::{call_op, call_op_ok};
use crate::r3_bm25_ffi::seg_abi::CSiftSpoolPool;

use super::SiftTermInfo;
use super::postw_driver_ffi::{
    RsPostw, SiftPostwHostOps, sift_rs_pw_add, sift_rs_pw_add_source, sift_rs_pw_drop,
    sift_rs_pw_end_term, sift_rs_pw_end_term_mem, sift_rs_pw_new, sift_rs_pw_set_field,
    sift_rs_pw_set_opt,
};

/// C-ABI mirror of `SiftScoreRef` in `src/bm25/posting/posting.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScoreRef {
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub avgdl_ref: [f32; SIFT_MAX_FIELDS],
}

/// C-ABI mirror of `struct SiftPostingWriter` in `src/bm25/bridge/postw_int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPostingWriter {
    pub sw: *mut c_void,
    pub mcxt: *mut c_void,
    pub rs: *mut RsPostw,
    pub sp: *mut c_void,
    pub rawfile: *mut c_void,
    pub hdr_cb: Option<unsafe extern "C" fn(*mut c_void, *mut SiftTermInfo)>,
    pub hdr_arg: *mut c_void,
    pub pos_cb: Option<unsafe extern "C" fn(*mut c_void, *mut u8, usize) -> usize>,
    pub pos_arg: *mut c_void,
}

unsafe extern "C" {
    static sift_grouped_min_df: c_int;
}

const POSTW_NSLOTS: usize = 15;

#[repr(C)]
struct TermSpoolHost {
    pool: CSiftSpoolPool,
    keys: CSiftKeySpool,
    kread: CSiftKeyRead,
    slot: [*mut c_void; POSTW_NSLOTS],
}

unsafe extern "C" fn pw_blob_max(fmt64: bool) -> u64 {
    unsafe { r3_host_blob_max(fmt64) }
}

unsafe extern "C" fn pw_sw_tell(c: *mut c_void) -> u64 {
    unsafe { r3_seg_sw_tell((*c.cast::<CSiftPostingWriter>()).sw) }
}

unsafe extern "C" fn pw_ks_spilled(c: *mut c_void) -> bool {
    unsafe {
        let sp = (*c.cast::<CSiftPostingWriter>()).sp.cast::<TermSpoolHost>();
        r3_host_spool_spilled((*sp).keys.sp)
    }
}

unsafe extern "C" fn pw_sw_write(
    c: *mut c_void,
    d: *const u8,
    n: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { r3_seg_sw_write((*c.cast::<CSiftPostingWriter>()).sw, d.cast(), n, e) }
}

unsafe extern "C" fn pw_sw_write_spool(
    c: *mut c_void,
    slot: c_int,
    as32: bool,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = c.cast::<CSiftPostingWriter>();
        let sp = (*w).sp.cast::<TermSpoolHost>();
        let s = (*sp).slot[slot as usize];
        let st = if as32 {
            call_op(
                22,
                0,
                |x| {
                    x.p[0] = (*w).sw;
                    x.p[1] = s;
                },
                e,
            )
            .0
        } else {
            r3_seg_sw_write_spool((*w).sw, s, e)
        };
        if st == SiftStatus::Ok {
            (*sp).slot[slot as usize] = ptr::null_mut();
        }
        st
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn pw_spool_init(
    c: *mut c_void,
    pool_budget: usize,
    keys_budget: usize,
    fmt11: bool,
    fmt64: bool,
    haspos: bool,
    pos_share: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = c.cast::<CSiftPostingWriter>();
        let old = r3_host_mcxt_switch((*w).mcxt);
        let mut raw: *mut c_void = ptr::null_mut();
        let st = r3_host_alloc(
            (*w).mcxt,
            size_of::<TermSpoolHost>(),
            true,
            false,
            &mut raw,
            e,
        );
        if st != SiftStatus::Ok {
            r3_host_mcxt_switch(old);
            return st;
        }
        let sp = raw.cast::<TermSpoolHost>();
        (*sp).pool.budget = pool_budget;
        (*sp).keys.maxoff = 1;
        let mut st = r3_host_spool_budget(keys_budget, &raw mut (*sp).keys.sp, e);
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
            st = r3_seg_spool_pool(&raw mut (*sp).pool, &raw mut (*sp).slot[idx], e);
        }
        if st == SiftStatus::Ok && haspos {
            st = r3_host_spool_budget(pos_share, &raw mut (*sp).slot[4], e);
        }
        r3_host_mcxt_switch(old);
        if st == SiftStatus::Ok {
            (*w).sp = raw;
        }
        st
    }
}

unsafe extern "C" fn pw_spool_open(c: *mut c_void, slot: c_int, e: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let sp = (*c.cast::<CSiftPostingWriter>()).sp.cast::<TermSpoolHost>();
        r3_seg_spool_pool(&raw mut (*sp).pool, &raw mut (*sp).slot[slot as usize], e)
    }
}

unsafe extern "C" fn pw_spool_write(
    c: *mut c_void,
    slot: c_int,
    d: *const u8,
    n: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sp = (*c.cast::<CSiftPostingWriter>()).sp.cast::<TermSpoolHost>();
        r3_host_spool_write((*sp).slot[slot as usize], d.cast(), n, e)
    }
}

unsafe extern "C" fn pw_spool_close(c: *mut c_void, slot: c_int) {
    unsafe {
        let sp = (*c.cast::<CSiftPostingWriter>()).sp.cast::<TermSpoolHost>();
        if !sp.is_null() && !(*sp).slot[slot as usize].is_null() {
            r3_host_spool_close((*sp).slot[slot as usize]);
            (*sp).slot[slot as usize] = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn pw_spool_cleanup(c: *mut c_void) {
    unsafe {
        let w = c.cast::<CSiftPostingWriter>();
        if !(*w).sp.is_null() {
            r3_host_pfree((*w).sp);
            (*w).sp = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn pw_ks_add(
    c: *mut c_void,
    k: *const u64,
    n: u32,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sp = (*c.cast::<CSiftPostingWriter>()).sp.cast::<TermSpoolHost>();
        keyspool_add_status(&raw mut (*sp).keys, k, n, e)
    }
}

unsafe extern "C" fn pw_ks_gate(_c: *mut c_void, e: *mut SiftErrBuf) -> SiftStatus {
    unsafe { call_op(22, 1, |_| {}, e).0 }
}

unsafe extern "C" fn pw_ks_read_begin(c: *mut c_void, e: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let sp = (*c.cast::<CSiftPostingWriter>()).sp.cast::<TermSpoolHost>();
        keyspool_read_status(&raw mut (*sp).keys, &raw mut (*sp).kread, e)
    }
}

unsafe extern "C" fn pw_ks_read_group(
    c: *mut c_void,
    out: *mut u64,
    k: *mut u32,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sp = (*c.cast::<CSiftPostingWriter>()).sp.cast::<TermSpoolHost>();
        keyspool_group_status(&raw mut (*sp).kread, out, k, e)
    }
}

unsafe extern "C" fn pw_ks_encode_list(
    c: *mut c_void,
    write_sw: bool,
    has_tf: bool,
    has_out: bool,
    len: *mut u64,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = c.cast::<CSiftPostingWriter>();
        let sp = (*w).sp.cast::<TermSpoolHost>();
        let sw = if write_sw { (*w).sw } else { ptr::null_mut() };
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
        keyspool_encode_list_status(&raw mut (*sp).keys, sw, tf, out_sp, len, e)
    }
}

unsafe extern "C" fn pw_ks_close(c: *mut c_void) {
    unsafe {
        let sp = (*c.cast::<CSiftPostingWriter>()).sp.cast::<TermSpoolHost>();
        if !sp.is_null() && !(*sp).keys.sp.is_null() {
            r3_host_spool_close((*sp).keys.sp);
            (*sp).keys.sp = ptr::null_mut();
        }
    }
}

unsafe fn pw_raw_io(
    w: *mut CSiftPostingWriter,
    sub: i64,
    d: *const u8,
    n: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            22,
            sub,
            |x| {
                x.p[0] = (*w).rawfile;
                x.p[1] = d.cast_mut().cast();
                x.u[0] = n as u64;
            },
            e,
        )
        .0
    }
}

unsafe extern "C" fn pw_raw_reset_write(
    c: *mut c_void,
    d: *const u8,
    n: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = c.cast::<CSiftPostingWriter>();
        if (*w).rawfile.is_null() {
            let (st, res) = call_op(22, 2, |x| x.p[0] = (*w).mcxt, e);
            if st != SiftStatus::Ok {
                return st;
            }
            (*w).rawfile = res.p[1];
        }
        pw_raw_io(w, 3, d, n, e)
    }
}

unsafe extern "C" fn pw_raw_write(
    c: *mut c_void,
    d: *const u8,
    n: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pw_raw_io(c.cast::<CSiftPostingWriter>(), 4, d, n, e) }
}

unsafe extern "C" fn pw_raw_stream_pos(
    c: *mut c_void,
    rlen: usize,
    n: u32,
    out: *mut usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = c.cast::<CSiftPostingWriter>();
        let sp = (*w).sp.cast::<TermSpoolHost>();
        posblk_stream_status((*w).rawfile, (*sp).slot[4], rlen, n, out, e)
    }
}

unsafe extern "C" fn pw_raw_close(c: *mut c_void) {
    unsafe {
        let w = c.cast::<CSiftPostingWriter>();
        if !(*w).rawfile.is_null() {
            let _ = call_op_ok(22, 5, |x| x.p[0] = (*w).rawfile);
            (*w).rawfile = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn pw_on_header(
    c: *mut c_void,
    info: *mut SiftTermInfo,
    handled: *mut bool,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = c.cast::<CSiftPostingWriter>();
        let Some(cb) = (*w).hdr_cb else {
            *handled = false;
            return SiftStatus::Ok;
        };
        *handled = true;
        call_op(
            22,
            6,
            |x| {
                x.p[0] = cb as *mut c_void;
                x.p[1] = (*w).hdr_arg;
                x.p[2] = info.cast();
            },
            e,
        )
        .0
    }
}

unsafe extern "C" fn pw_read_pos_src(
    c: *mut c_void,
    dst: *mut u8,
    cap: usize,
    got: *mut usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = c.cast::<CSiftPostingWriter>();
        let Some(cb) = (*w).pos_cb else {
            *got = 0;
            return SiftStatus::Ok;
        };
        let (st, res) = call_op(
            22,
            7,
            |x| {
                x.p[0] = cb as *mut c_void;
                x.p[1] = (*w).pos_arg;
                x.p[2] = dst.cast();
                x.u[0] = cap as u64;
            },
            e,
        );
        if st == SiftStatus::Ok {
            *got = res.u[1] as usize;
        }
        st
    }
}

static POSTW_HOST_OPS: SiftPostwHostOps = SiftPostwHostOps {
    blob_max: Some(pw_blob_max),
    check_interrupts: Some(r3_host_check_interrupts),
    sw_tell: Some(pw_sw_tell),
    sw_write: Some(pw_sw_write),
    sw_write_spool: Some(pw_sw_write_spool),
    spool_init: Some(pw_spool_init),
    spool_open_slot: Some(pw_spool_open),
    spool_write: Some(pw_spool_write),
    spool_close: Some(pw_spool_close),
    spool_cleanup: Some(pw_spool_cleanup),
    ks_add: Some(pw_ks_add),
    ks_spilled: Some(pw_ks_spilled),
    ks_gate: Some(pw_ks_gate),
    ks_read_begin: Some(pw_ks_read_begin),
    ks_read_group: Some(pw_ks_read_group),
    ks_encode_list: Some(pw_ks_encode_list),
    ks_close: Some(pw_ks_close),
    rawfile_reset_write: Some(pw_raw_reset_write),
    rawfile_write: Some(pw_raw_write),
    rawfile_stream_pos: Some(pw_raw_stream_pos),
    rawfile_close: Some(pw_raw_close),
    on_header: Some(pw_on_header),
    read_pos_source: Some(pw_read_pos_src),
};

const SIFT_KERN_PAD: usize = 64;
const SIFT_SIMD_ALIGN: usize = 64;

unsafe extern "C" fn postw_mem_alloc_cb(arg: *mut c_void, len: usize) -> *mut u8 {
    let mut raw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates SIMD-aligned padded blob in `arg` (`MemoryContext`).
    let st = unsafe {
        r3_host_alloc_aligned(
            arg,
            len + SIFT_KERN_PAD,
            SIFT_SIMD_ALIGN,
            false,
            &mut raw,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { pw_check(st, &eb) };
    let blob = raw.cast::<u8>();
    // SAFETY: zeroes trailing `SIFT_KERN_PAD` bytes.
    unsafe { ptr::write_bytes(blob.add(len), 0, SIFT_KERN_PAD) };
    blob
}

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
    // SAFETY: delegates to Rust posting writer.
    unsafe {
        sift_rs_pw_add(
            (*w).rs,
            w.cast::<c_void>(),
            &raw const POSTW_HOST_OPS,
            keys,
            tf,
            dl,
            n,
            pos,
            poslen,
            eb,
        )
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
    arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust posting writer.
    unsafe {
        (*w).pos_cb = read;
        (*w).pos_arg = arg;
        let st = sift_rs_pw_add_source(
            (*w).rs,
            w.cast::<c_void>(),
            &raw const POSTW_HOST_OPS,
            key,
            tf,
            dl,
            prefix,
            len,
            eb,
        );
        (*w).pos_cb = None;
        (*w).pos_arg = ptr::null_mut();
        st
    }
}

pub(crate) unsafe fn postw_end_term_status(
    w: *mut CSiftPostingWriter,
    info: *mut SiftTermInfo,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust posting writer.
    unsafe {
        (*w).hdr_cb = None;
        (*w).hdr_arg = ptr::null_mut();
        sift_rs_pw_end_term(
            (*w).rs,
            w.cast::<c_void>(),
            &raw const POSTW_HOST_OPS,
            info,
            eb,
        )
    }
}

pub(crate) unsafe fn postw_emit_term_status(
    w: *mut CSiftPostingWriter,
    header: Option<unsafe extern "C" fn(*mut c_void, *mut SiftTermInfo)>,
    arg: *mut c_void,
    eb: *mut SiftErrBuf,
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
    // SAFETY: delegates to Rust posting writer.
    unsafe {
        (*w).hdr_cb = header;
        (*w).hdr_arg = arg;
        let st = sift_rs_pw_end_term(
            (*w).rs,
            w.cast::<c_void>(),
            &raw const POSTW_HOST_OPS,
            &mut info,
            eb,
        );
        (*w).hdr_cb = None;
        (*w).hdr_arg = ptr::null_mut();
        st
    }
}

pub(crate) unsafe fn postw_end_term_mem_status(
    w: *mut CSiftPostingWriter,
    info: *mut SiftTermInfo,
    mcxt: *mut c_void,
    out_blob: *mut *const u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust posting writer.
    unsafe {
        sift_rs_pw_end_term_mem(
            (*w).rs,
            w.cast::<c_void>(),
            &raw const POSTW_HOST_OPS,
            info,
            Some(postw_mem_alloc_cb),
            mcxt,
            out_blob,
            eb,
        )
    }
}

unsafe extern "C" fn pw_drop_void(p: *mut c_void) {
    // SAFETY: `p` was created by `sift_rs_pw_new` and registered on `mcxt`.
    unsafe { sift_rs_pw_drop(p.cast::<RsPostw>()) };
}

#[inline]
unsafe fn pw_check(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: no Rust `Drop` values are live on this stack frame; `r3_raise_err` diverges.
        unsafe { r3_raise_err(st, eb) };
    }
}

/// Begins a new `SiftPostingWriter` in `mcxt` (`sift_postw_begin`).
///
/// # Safety
/// `ref_p` and `mcxt` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_begin(
    sw: *mut c_void,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut c_void,
) -> *mut CSiftPostingWriter {
    // SAFETY: allocates zeroed `CSiftPostingWriter` in `mcxt`.
    let w = unsafe { host_alloc_zero_checked::<CSiftPostingWriter>(mcxt) };
    // SAFETY: `w` is freshly allocated and `ref_p` is valid per caller contract.
    unsafe {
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
        rs_register_drop(mcxt, rs.cast::<c_void>(), pw_drop_void);
    }
    w
}

/// Sets the active field index on `w` (`sift_postw_field`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_field(w: *mut CSiftPostingWriter, field: c_int) {
    // SAFETY: `w` and `(*w).rs` are valid.
    unsafe { sift_rs_pw_set_field((*w).rs, field) };
}

/// Enables Format 4 bit-packed position blocks (`sift_postw_posblk`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_posblk(w: *mut CSiftPostingWriter) {
    // SAFETY: `w` and `(*w).rs` are valid.
    unsafe { sift_rs_pw_set_opt((*w).rs, 0, 1) };
}

/// Enables Format 2.1 64-bit offsets (`sift_postw_f21`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_f21(w: *mut CSiftPostingWriter) {
    // SAFETY: `w` and `(*w).rs` are valid.
    unsafe { sift_rs_pw_set_opt((*w).rs, 1, 1) };
}

/// Enables Format 11 sidecar checkpoints (`sift_postw_fmt11`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_fmt11(w: *mut CSiftPostingWriter) {
    // SAFETY: `w` and `(*w).rs` are valid.
    unsafe { sift_rs_pw_set_opt((*w).rs, 2, 1) };
}

/// Enables packed container selection (`sift_postw_pack`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_pack(w: *mut CSiftPostingWriter) {
    // SAFETY: `w` and `(*w).rs` are valid.
    unsafe { sift_rs_pw_set_opt((*w).rs, 3, 1) };
}

/// Hints expected document frequency for the next term (`sift_postw_expect`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_expect(w: *mut CSiftPostingWriter, df: u64) {
    // SAFETY: `w` and `(*w).rs` are valid.
    unsafe { sift_rs_pw_set_opt((*w).rs, 4, df) };
}

/// Configures term spool budget (`sift_postw_spool`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_spool(w: *mut CSiftPostingWriter, term_bytes: usize) {
    // SAFETY: `w` and `(*w).rs` are valid.
    unsafe { sift_rs_pw_set_opt((*w).rs, 5, term_bytes as u64) };
}

/// Appends a batch of postings (`sift_postw_add`).
///
/// # Safety
/// `w` and all input arrays must be valid for `n` items.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_add(
    w: *mut CSiftPostingWriter,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    n: c_int,
    pos: *const u8,
    poslen: *const u32,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { postw_add_status(w, keys, tf, dl, n, pos, poslen, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { pw_check(st, &eb) };
}

/// Appends one posting whose position record is streamed via `read` (`sift_postw_add_source`).
///
/// # Safety
/// `w` and `prefix[..len]` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_postw_add_source(
    w: *mut CSiftPostingWriter,
    key: u64,
    tf: u8,
    dl: u16,
    prefix: *const u8,
    len: usize,
    read: Option<unsafe extern "C" fn(*mut c_void, *mut u8, usize) -> usize>,
    arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { postw_add_source_status(w, key, tf, dl, prefix, len, read, arg, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { pw_check(st, &eb) };
}

/// Finalizes the current term to the stream writer (`sift_postw_end_term`).
///
/// # Safety
/// `w` and `info` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_end_term(w: *mut CSiftPostingWriter, info: *mut SiftTermInfo) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { postw_end_term_status(w, info, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { pw_check(st, &eb) };
}

/// Finalizes the current term using a header callback (`sift_postw_emit_term`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_emit_term(
    w: *mut CSiftPostingWriter,
    header: Option<unsafe extern "C" fn(*mut c_void, *mut SiftTermInfo)>,
    arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { postw_emit_term_status(w, header, arg, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { pw_check(st, &eb) };
}

/// Finalizes the current term into a memory buffer allocated in `mcxt` (`sift_postw_end_term_mem`).
///
/// # Safety
/// `w`, `info`, and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_postw_end_term_mem(
    w: *mut CSiftPostingWriter,
    info: *mut SiftTermInfo,
    mcxt: *mut c_void,
) -> *const u8 {
    let mut blob: *const u8 = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { postw_end_term_mem_status(w, info, mcxt, &mut blob, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { pw_check(st, &eb) };
    blob
}
