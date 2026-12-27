use crate::c::{sift_host_alloc, sift_host_free, sift_host_stringinfo_append};
use crate::codec_policy::SiftCcPolicy;
use crate::runtime::arena::{
    SIFT_ARENA_ALIGN, SIFT_ERR_CORRUPT, SIFT_ERR_INVALID_PARAM, SIFT_ERR_LIMIT, SIFT_ERR_RANGE,
    SIFT_ERR_UNSUPPORTED, arena_bump, arena_bump_zero, copy_cbytes, fill_arena_full, sift_alloc,
    sift_util_current_mcxt, sift_util_mcxt_register_cb, sift_util_raise, sift_util_scope_get,
    sift_util_scope_longjmp,
};
use crate::runtime::shm_par::{CShmArena, CShmErr};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CStringInfoData;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::codec::blob::{
    CSiftCcScan, sift_rs_cc_decode_bits, sift_rs_cc_decode_strs_into, sift_rs_cc_encode_bits,
    sift_rs_cc_encode_strs, sift_rs_cc_strs_bytes,
};
use sift_pg_f2_storage::storage::codec::core::{
    CSiftCcInfo, sift_rs_cc_buf_free, sift_rs_cc_decode, sift_rs_cc_decode_f8,
    sift_rs_cc_decode_head, sift_rs_cc_decode_off32, sift_rs_cc_decode_range,
    sift_rs_cc_decode_sel, sift_rs_cc_decode_u32, sift_rs_cc_drop, sift_rs_cc_encode,
    sift_rs_cc_filter_live, sift_rs_cc_get, sift_rs_cc_kind, sift_rs_cc_max, sift_rs_cc_min,
    sift_rs_cc_nrows, sift_rs_cc_open, sift_rs_cc_order, sift_rs_cc_sum, sift_rs_cc_tag,
};
const CC_UPGRADE_HINT: &CStr = c"Install, on every node that reads the index, the pg_sift release that wrote it (built with lz4 and zstd when a compression algorithm is missing).";
/// Opaque column-chunk handle (`struct SiftCc` in `col/codec/codec.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftCc {
    pub(crate) rs: *mut c_void,
    pub(crate) lazy_blob: *const u8,
    pub(crate) lazy_len: usize,
    pub(crate) lazy_nrows: u32,
    registered: bool,
    pub(crate) arena_owned: bool,
    pub(crate) is_lazy: bool,
}
#[inline]
fn errbuf_msg_bytes(eb: &SiftErrBuf) -> &[u8] {
    if eb.msg[0] != 0 {
        &eb.msg
    } else {
        b"column chunk codec error\0"
    }
}
#[inline]
fn errbuf_hint_cstr(eb: &SiftErrBuf) -> &CStr {
    if eb.hint[0] != 0 {
        CStr::from_bytes_until_nul(&eb.hint).unwrap_or(CC_UPGRADE_HINT)
    } else {
        CC_UPGRADE_HINT
    }
}
#[inline]
pub(crate) unsafe fn fill_worker_err(dst: *mut CShmErr, st: SiftStatus, eb: &SiftErrBuf) {
    unsafe {
        ptr::write_bytes(dst, 0, 1);
        let (code, use_hint) = match st {
            SiftStatus::ErrUnsupported => (SIFT_ERR_UNSUPPORTED, true),
            SiftStatus::ErrLimit => (SIFT_ERR_LIMIT, true),
            SiftStatus::ErrInvalidParam => (SIFT_ERR_INVALID_PARAM, false),
            SiftStatus::ErrRange => (SIFT_ERR_RANGE, false),
            _ => (SIFT_ERR_CORRUPT, false),
        };
        (*dst).code = code;
        (*dst).hint = if use_hint {
            CC_UPGRADE_HINT.as_ptr()
        } else {
            ptr::null()
        };
        copy_cbytes(&mut (*dst).msg, errbuf_msg_bytes(eb));
    }
}
#[cold]
#[inline(never)]
unsafe fn cc_raise(st: SiftStatus, eb: &SiftErrBuf) -> ! {
    unsafe {
        let sc = sift_util_scope_get();
        if !sc.is_null() {
            fill_worker_err((*sc).err, st, eb);
            sift_util_scope_longjmp(sc);
        }
        let mut out = SiftErrBuf::zeroed();
        let mapped = match st {
            SiftStatus::ErrUnsupported => {
                out.hint_len = copy_cbytes(&mut out.hint, errbuf_hint_cstr(eb).to_bytes());
                SiftStatus::ErrUnsupported
            }
            SiftStatus::ErrLimit => {
                out.hint_len = copy_cbytes(&mut out.hint, errbuf_hint_cstr(eb).to_bytes());
                SiftStatus::ErrLimit
            }
            SiftStatus::ErrInvalidParam => SiftStatus::ErrInvalidParam,
            SiftStatus::ErrRange => SiftStatus::ErrRange,
            _ => SiftStatus::ErrCorruptData,
        };
        out.status = mapped as u32;
        out.msg_len = copy_cbytes(&mut out.msg, errbuf_msg_bytes(eb));
        sift_util_raise(ptr::null_mut(), mapped, &out);
    }
}
#[inline]
unsafe fn alloc_in_cx_or_raise(cx: *mut c_void, bytes: usize, zero: bool) -> *mut c_void {
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let p = sift_host_alloc(cx.cast(), ptr::null_mut(), bytes, 0, zero, &mut eb);
        if p.is_null() {
            let st = SiftStatus::from_u32(eb.status);
            sift_util_raise(
                ptr::null_mut(),
                if st.is_ok() { SiftStatus::ErrOom } else { st },
                &eb,
            );
        }
        p
    }
}
unsafe extern "C" fn cc_mcxt_reset_cb(arg: *mut c_void) {
    let c = arg.cast::<CSiftCc>();
    unsafe {
        if !c.is_null() && !(*c).rs.is_null() {
            sift_rs_cc_drop((*c).rs);
            (*c).rs = ptr::null_mut();
        }
    }
}
unsafe fn sb_append_try(
    out: *mut c_void,
    src: *const u8,
    len: usize,
    eb: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if len == 0 {
            return Ok(());
        }
        let sc = sift_util_scope_get();
        if sc.is_null() {
            let st = sift_host_stringinfo_append(out, src, len, eb);
            return if st.is_ok() { Ok(()) } else { Err(st) };
        }
        {
            let s = &mut *out.cast::<CStringInfoData>();
            let (cur_len, max_len) = (s.len as usize, s.maxlen as usize);
            if cur_len + len >= max_len {
                let cap = (2 * max_len).max(cur_len + len + 1);
                let grown = arena_bump((*sc).arena, cap, SIFT_ARENA_ALIGN);
                if grown.is_null() {
                    fill_arena_full((*sc).err, (*sc).arena, cap);
                    sift_util_scope_longjmp(sc);
                }
                ptr::copy_nonoverlapping(s.data.cast::<u8>(), grown, cur_len + 1);
                s.data = grown.cast::<c_char>();
                s.maxlen = cap as i32;
            }
            ptr::copy_nonoverlapping(src, s.data.cast::<u8>().add(cur_len), len);
            s.len = (cur_len + len) as i32;
            *s.data.add(cur_len + len) = 0;
        }
        Ok(())
    }
}
#[inline]
unsafe fn encode_and_append(
    out: *mut c_void,
    append_when: bool,
    encode_fn: impl FnOnce(*mut *mut u8, *mut usize, *mut usize, *mut SiftErrBuf) -> (SiftStatus, bool),
) -> bool {
    unsafe {
        let (mut ptr_out, mut len, mut cap) = (ptr::null_mut(), 0usize, 0usize);
        let mut eb = SiftErrBuf::zeroed();
        let (st, flag) = encode_fn(&mut ptr_out, &mut len, &mut cap, &mut eb);
        if !st.is_ok() {
            cc_raise(st, &eb);
        }
        let app_res = if append_when && flag && len > 0 {
            sb_append_try(out, ptr_out, len, &mut eb)
        } else {
            Ok(())
        };
        sift_rs_cc_buf_free(ptr_out, len, cap);
        if let Err(app_st) = app_res {
            sift_util_raise(ptr::null_mut(), app_st, &eb);
        }
        flag
    }
}
#[inline]
unsafe fn cc_acquire_try(
    c: *const c_void,
    eb: &mut SiftErrBuf,
) -> Result<(*mut c_void, bool), SiftStatus> {
    unsafe {
        if c.is_null() {
            return Ok((ptr::null_mut(), false));
        }
        let cr = &*c.cast::<CSiftCc>();
        if !cr.rs.is_null() {
            return Ok((cr.rs, false));
        }
        if !cr.is_lazy {
            return Ok((ptr::null_mut(), false));
        }
        let mut rs = ptr::null_mut();
        let st = sift_rs_cc_open(
            cr.lazy_blob,
            cr.lazy_len,
            false,
            true,
            cr.lazy_nrows,
            &mut rs,
            eb,
        );
        if !st.is_ok() {
            return Err(st);
        }
        Ok((rs, true))
    }
}
#[inline]
unsafe fn cc_call_rs(c: *const c_void, f: impl FnOnce(*mut c_void, *mut SiftErrBuf) -> SiftStatus) {
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let (rs, eph) = match cc_acquire_try(c, &mut eb) {
            Ok(pair) => pair,
            Err(st) => {
                cc_raise(st, &eb);
            }
        };
        let st = f(rs, &mut eb);
        if eph {
            sift_rs_cc_drop(rs);
        }
        if !st.is_ok() {
            cc_raise(st, &eb);
        }
    }
}
#[inline]
unsafe fn cc_query_rs<T>(c: *const c_void, f: impl FnOnce(*const c_void) -> T) -> T {
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let (rs, eph) = match cc_acquire_try(c, &mut eb) {
            Ok(pair) => pair,
            Err(st) => {
                cc_raise(st, &eb);
            }
        };
        let val = f(rs.cast_const());
        if eph {
            sift_rs_cc_drop(rs);
        }
        val
    }
}
#[inline]
pub(crate) unsafe fn cc_call_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    f: impl FnOnce(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
) -> bool {
    unsafe {
        let mark = {
            ptr::write_bytes(err, 0, 1);
            (*a).used
        };
        let mut eb = SiftErrBuf::zeroed();
        let (rs, eph) = match cc_acquire_try(c, &mut eb) {
            Ok(pair) => pair,
            Err(st) => {
                fill_worker_err(err, st, &eb);
                return false;
            }
        };
        let st = f(rs, &mut eb);
        if eph {
            sift_rs_cc_drop(rs);
        }
        if !st.is_ok() {
            fill_worker_err(err, st, &eb);
            return false;
        }
        (*a).used = mark;
        true
    }
}
unsafe fn cc_open_common(
    mcxt: *mut sift_abi::HostMemCtx,
    blob: *const u8,
    len: usize,
    verify: bool,
    check_nrows: bool,
    nrows: u32,
) -> *mut c_void {
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let sc = sift_util_scope_get();
        let (c, register_cx) = if sc.is_null() {
            let cx = if !mcxt.is_null() {
                mcxt
            } else {
                sift_util_current_mcxt()
            };
            let raw = alloc_in_cx_or_raise(cx.cast(), core::mem::size_of::<CSiftCc>(), true);
            (raw.cast::<CSiftCc>(), cx)
        } else if !mcxt.is_null() {
            let raw = alloc_in_cx_or_raise(mcxt.cast(), core::mem::size_of::<CSiftCc>(), true);
            (raw.cast::<CSiftCc>(), ptr::null_mut())
        } else {
            let raw = arena_bump_zero(
                (*sc).arena,
                core::mem::size_of::<CSiftCc>(),
                SIFT_ARENA_ALIGN,
            );
            if raw.is_null() {
                fill_arena_full((*sc).err, (*sc).arena, core::mem::size_of::<CSiftCc>());
                sift_util_scope_longjmp(sc);
            }
            let cc = raw.cast::<CSiftCc>();
            (*cc).arena_owned = true;
            (cc, ptr::null_mut())
        };
        if !register_cx.is_null() {
            let st = sift_util_mcxt_register_cb(register_cx, cc_mcxt_reset_cb, c.cast(), &mut eb);
            if !st.is_ok() {
                sift_util_raise(ptr::null_mut(), st, &eb);
            }
            (*c).registered = true;
        }
        let mut rs = ptr::null_mut();
        let st = sift_rs_cc_open(blob, len, verify, check_nrows, nrows, &mut rs, &mut eb);
        if !st.is_ok() {
            cc_raise(st, &eb);
        }
        (*c).rs = rs;
        c.cast()
    }
}
pub unsafe fn sift_cc_rs_handle(c: *const c_void) -> *mut c_void {
    if c.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*c.cast::<CSiftCc>()).rs }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_open(
    mcxt: *mut sift_abi::HostMemCtx,
    blob: *const u8,
    len: usize,
    verify: bool,
) -> *mut c_void {
    unsafe { cc_open_common(mcxt, blob, len, verify, false, 0) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_open_rows(
    mcxt: *mut sift_abi::HostMemCtx,
    blob: *const u8,
    len: usize,
    verify: bool,
    nrows: u32,
) -> *mut c_void {
    unsafe { cc_open_common(mcxt, blob, len, verify, true, nrows) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_close(c: *mut c_void) {
    if c.is_null() {
        return;
    }
    let cc = c.cast::<CSiftCc>();
    unsafe {
        if !(*cc).rs.is_null() {
            sift_rs_cc_drop((*cc).rs);
            (*cc).rs = ptr::null_mut();
        }
        if (*cc).arena_owned || (*cc).registered {
            return;
        }
        sift_host_free(c);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_kind(c: *const c_void) -> i32 {
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_kind(rs)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_nrows(c: *const c_void) -> u32 {
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_nrows(rs)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_min(c: *const c_void) -> i64 {
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_min(rs)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_max(c: *const c_void) -> i64 {
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_max(rs)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_tag(c: *const c_void) -> u8 {
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_tag(rs)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_order(c: *const c_void) -> c_int {
    unsafe { cc_query_rs(c, |rs| sift_rs_cc_order(rs)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_encode(
    out: *mut c_void,
    kind: i32,
    keys: *const i64,
    n: u32,
    nulls: *const u64,
    pol: *const SiftCcPolicy,
    info: *mut CSiftCcInfo,
) {
    unsafe {
        encode_and_append(out, true, |p, l, c, eb| {
            (
                crate::guard::run_ffi(eb, || {
                    sift_rs_cc_encode(kind, keys, n, nulls, pol, info, p, l, c)
                }),
                true,
            )
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode(c: *const c_void, dst: *mut i64) {
    unsafe {
        cc_call_rs(c, |rs, eb| {
            crate::guard::run_ffi(eb, || sift_rs_cc_decode(rs, dst))
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_head(c: *const c_void, w: u32, dst: *mut i64) {
    unsafe {
        cc_call_rs(c, |rs, eb| {
            crate::guard::run_ffi(eb, || sift_rs_cc_decode_head(rs, w, dst))
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_u32(c: *const c_void, dst: *mut u32) {
    unsafe {
        cc_call_rs(c, |rs, eb| {
            crate::guard::run_ffi(eb, || sift_rs_cc_decode_u32(rs, dst))
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_f8(c: *const c_void, dst: *mut f64) {
    unsafe {
        cc_call_rs(c, |rs, eb| {
            crate::guard::run_ffi(eb, || sift_rs_cc_decode_f8(rs, dst))
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_range(c: *const c_void, start: u32, n: u32, dst: *mut i64) {
    unsafe {
        cc_call_rs(c, |rs, eb| {
            crate::guard::run_ffi(eb, || sift_rs_cc_decode_range(rs, start, n, dst))
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_sel(
    c: *const c_void,
    idx: *const u32,
    m: u32,
    dst: *mut i64,
) {
    unsafe {
        cc_call_rs(c, |rs, eb| {
            crate::guard::run_ffi(eb, || sift_rs_cc_decode_sel(rs, idx, m, dst))
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_get(c: *const c_void, row: u32) -> i64 {
    let mut key = 0i64;
    unsafe { cc_call_rs(c, |rs, eb| sift_rs_cc_get(rs, row, &mut key, eb)) };
    key
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_off32(c: *const c_void, dst: *mut u32) -> bool {
    let mut fits = false;
    unsafe {
        cc_call_rs(c, |rs, eb| {
            crate::guard::run_ffi(eb, || sift_rs_cc_decode_off32(rs, dst, &mut fits))
        })
    };
    fits
}
pub unsafe fn sift_cc_filter_live(
    c: *const c_void,
    lo: i64,
    hi: i64,
    live: *const u64,
    bits: *mut u64,
) {
    unsafe {
        cc_call_rs(c, |rs, eb| {
            crate::guard::run_ffi(eb, || sift_rs_cc_filter_live(rs, lo, hi, live, bits))
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_filter(c: *const c_void, lo: i64, hi: i64, bits: *mut u64) {
    unsafe { sift_cc_filter_live(c, lo, hi, ptr::null(), bits) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_sum(c: *const c_void, bits: *const u64, sum: *mut i64) -> u64 {
    unsafe {
        let (mut cnt, mut s) = (0u64, 0i64);
        cc_call_rs(c, |rs, eb| {
            crate::guard::run_ffi(eb, || sift_rs_cc_sum(rs, bits, &mut s, &mut cnt))
        });
        if !sum.is_null() {
            *sum = s;
        }
        cnt
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_encode_strs(
    out: *mut c_void,
    off: *const u32,
    bytes: *const c_char,
    n: u32,
    pol: *const SiftCcPolicy,
    scan: *mut CSiftCcScan,
) {
    unsafe {
        encode_and_append(out, true, |p, l, c, eb| {
            let st = crate::guard::run_ffi(eb, || {
                sift_rs_cc_encode_strs(
                    off,
                    bytes,
                    n,
                    pol,
                    scan,
                    ptr::null(),
                    ptr::null_mut(),
                    p,
                    l,
                    c,
                )
            });
            (st, true)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_encode_strs_dict(
    out: *mut c_void,
    off: *const u32,
    bytes: *const c_char,
    n: u32,
    pol: *const SiftCcPolicy,
    cdict: *const c_void,
) -> bool {
    unsafe {
        encode_and_append(out, true, |p, l, c, eb| {
            let mut used = false;
            let st = crate::guard::run_ffi(eb, || {
                sift_rs_cc_encode_strs(
                    off,
                    bytes,
                    n,
                    pol,
                    ptr::null_mut(),
                    cdict,
                    &mut used,
                    p,
                    l,
                    c,
                )
            });
            (st, used)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_strs_bytes(blob: *const u8, len: usize, n: u32) -> u32 {
    unsafe {
        let mut total = 0u32;
        let mut eb = SiftErrBuf::zeroed();
        let st = crate::guard::run_ffi(&mut eb, || sift_rs_cc_strs_bytes(blob, len, n, &mut total));
        if !st.is_ok() {
            cc_raise(st, &eb);
        }
        total
    }
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_strs_dict(
    mcxt: *mut sift_abi::HostMemCtx,
    blob: *const u8,
    len: usize,
    n: u32,
    min_n: u32,
    min_bytes: usize,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    ddict: *const c_void,
) {
    unsafe {
        let total = sift_cc_strs_bytes(blob, len, n);
        let ocnt = (n.max(min_n) as usize) + 1;
        let bcap = ((total as usize) + 1).max(min_bytes);
        let obytes = core::mem::size_of::<u32>() * ocnt;
        let (o, b) = if !mcxt.is_null() {
            (
                alloc_in_cx_or_raise(mcxt.cast(), obytes, false).cast::<u32>(),
                alloc_in_cx_or_raise(mcxt.cast(), bcap, false).cast::<c_char>(),
            )
        } else {
            (
                sift_alloc(obytes).cast::<u32>(),
                sift_alloc(bcap).cast::<c_char>(),
            )
        };
        let mut eb = SiftErrBuf::zeroed();
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_cc_decode_strs_into(blob, len, n, ddict, o, b, bcap)
        });
        if !st.is_ok() {
            cc_raise(st, &eb);
        }
        *off = o;
        *bytes = b;
    }
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_strs(
    mcxt: *mut sift_abi::HostMemCtx,
    blob: *const u8,
    len: usize,
    n: u32,
    min_n: u32,
    min_bytes: usize,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
) {
    unsafe {
        sift_cc_decode_strs_dict(
            mcxt,
            blob,
            len,
            n,
            min_n,
            min_bytes,
            off,
            bytes,
            ptr::null(),
        )
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_strs_into(
    blob: *const u8,
    len: usize,
    n: u32,
    off: *mut u32,
    bytes: *mut c_char,
    capacity: usize,
) {
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_cc_decode_strs_into(blob, len, n, ptr::null(), off, bytes, capacity)
        });
        if !st.is_ok() {
            cc_raise(st, &eb);
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_encode_bits(
    out: *mut c_void,
    words: *const u64,
    nbits: u32,
    pol: *const SiftCcPolicy,
) {
    unsafe {
        encode_and_append(out, true, |p, l, c, eb| {
            (
                crate::guard::run_ffi(eb, || sift_rs_cc_encode_bits(words, nbits, pol, p, l, c)),
                true,
            )
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_bits(
    blob: *const u8,
    len: usize,
    nbits: u32,
    words: *mut u64,
) {
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_rs_cc_decode_bits(blob, len, nbits, words, &mut eb);
        if !st.is_ok() {
            cc_raise(st, &eb);
        }
    }
}
