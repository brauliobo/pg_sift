//! Arena-scoped worker codec entrypoints (`sift_cc_*_a`) and portable shredder
//! spec parser bridge (`sift_shred_spec_parse*`), split from `codec_bridge_ffi.rs`.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::core_runtime::arena_ffi::{
    SIFT_ARENA_ALIGN, arena_bump, arena_bump_zero, copy_cbytes, fill_arena_full, sift_util_raise,
};
use crate::core_runtime::codec_bridge_ffi::{CSiftCc, cc_call_a, fill_worker_err};
use crate::core_runtime::shm_par::{CShmArena, CShmErr};
use crate::flip3_f2_storage::codec_blob_ffi::{
    sift_rs_cc_decode_bits, sift_rs_cc_decode_strs_into, sift_rs_cc_strs_bytes,
};
use crate::flip3_f2_storage::codec_ffi::{
    sift_rs_cc_decode, sift_rs_cc_decode_f8, sift_rs_cc_decode_head, sift_rs_cc_decode_off32,
    sift_rs_cc_decode_sel, sift_rs_cc_decode_u32, sift_rs_cc_drop, sift_rs_cc_filter_live,
    sift_rs_cc_filter_member_live, sift_rs_cc_get, sift_rs_cc_open, sift_rs_cc_sum,
};
use crate::flip3_f2_storage::shred_spec_ffi::{CSiftShredSpec, sift_rs_shred_spec_parse};

const SHRED_TYPE_HINT: &str = "Name the type of every path, 'doc.id int4, doc.items[]{sku text}'; 'auto' lets the build choose the paths from the documents.";
const SHRED_LIMIT_HINT: &str = "Reduce the number or length of shredded paths in the paths option.";

// ---- Arena-scoped worker entrypoints (zero setjmp/longjmp, pure Rust) ----

/// # Safety
/// `a`, `err`, `blob`, and `cc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_open_rows_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    blob: *const u8,
    len: usize,
    verify: bool,
    nrows: u32,
    cc: *mut *mut c_void,
) -> bool {
    // SAFETY: clears `err` and allocates lazy `CSiftCc` in `a`.
    unsafe {
        ptr::write_bytes(err, 0, 1);
        let raw = arena_bump_zero(a, core::mem::size_of::<CSiftCc>(), SIFT_ARENA_ALIGN);
        if raw.is_null() {
            fill_arena_full(err, a, core::mem::size_of::<CSiftCc>());
            return false;
        }
        let c = raw.cast::<CSiftCc>();
        (*c).arena_owned = true;
        (*c).is_lazy = true;
        (*c).lazy_blob = blob;
        (*c).lazy_len = len;
        (*c).lazy_nrows = nrows;
        let mut rs = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_rs_cc_open(blob, len, verify, true, nrows, &mut rs, &mut eb);
        if !st.is_ok() {
            fill_worker_err(err, st, &eb);
            return false;
        }
        sift_rs_cc_drop(rs);
        *cc = c.cast();
    }
    true
}

/// # Safety
/// Caller upholds `sift_cc_decode_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    dst: *mut i64,
) -> bool {
    // SAFETY: forwarded through `cc_call_a`.
    unsafe { cc_call_a(a, err, c, |rs, eb| sift_rs_cc_decode(rs, dst, eb)) }
}

/// # Safety
/// Caller upholds `sift_cc_decode_head_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_head_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    w: u32,
    dst: *mut i64,
) -> bool {
    // SAFETY: forwarded through `cc_call_a`.
    unsafe { cc_call_a(a, err, c, |rs, eb| sift_rs_cc_decode_head(rs, w, dst, eb)) }
}

/// # Safety
/// Caller upholds `sift_cc_decode_u32_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_u32_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    dst: *mut u32,
) -> bool {
    // SAFETY: forwarded through `cc_call_a`.
    unsafe { cc_call_a(a, err, c, |rs, eb| sift_rs_cc_decode_u32(rs, dst, eb)) }
}

/// # Safety
/// Caller upholds `sift_cc_decode_f8_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_f8_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    dst: *mut f64,
) -> bool {
    // SAFETY: forwarded through `cc_call_a`.
    unsafe { cc_call_a(a, err, c, |rs, eb| sift_rs_cc_decode_f8(rs, dst, eb)) }
}

/// # Safety
/// Caller upholds `sift_cc_decode_sel_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_sel_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    idx: *const u32,
    m: u32,
    dst: *mut i64,
) -> bool {
    // SAFETY: forwarded through `cc_call_a`.
    unsafe {
        cc_call_a(a, err, c, |rs, eb| {
            sift_rs_cc_decode_sel(rs, idx, m, dst, eb)
        })
    }
}

/// # Safety
/// Caller upholds `sift_cc_get_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_get_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    row: u32,
    key: *mut i64,
) -> bool {
    // SAFETY: forwarded through `cc_call_a`.
    unsafe { cc_call_a(a, err, c, |rs, eb| sift_rs_cc_get(rs, row, key, eb)) }
}

/// # Safety
/// Caller upholds `sift_cc_decode_off32_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_off32_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    dst: *mut u32,
    fits: *mut bool,
) -> bool {
    // SAFETY: forwarded through `cc_call_a`.
    unsafe {
        cc_call_a(a, err, c, |rs, eb| {
            sift_rs_cc_decode_off32(rs, dst, fits, eb)
        })
    }
}

/// # Safety
/// Caller upholds `sift_cc_filter_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_filter_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    lo: i64,
    hi: i64,
    bits: *mut u64,
) -> bool {
    // SAFETY: forwarded through `cc_call_a`.
    unsafe {
        cc_call_a(a, err, c, |rs, eb| {
            sift_rs_cc_filter_live(rs, lo, hi, ptr::null(), bits, eb)
        })
    }
}

/// # Safety
/// Caller upholds `sift_cc_filter_member_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_filter_member_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    member: *const u64,
    nmember: u32,
    bits: *mut u64,
) -> bool {
    // SAFETY: forwarded through `cc_call_a`.
    unsafe {
        cc_call_a(a, err, c, |rs, eb| {
            sift_rs_cc_filter_member_live(rs, member, nmember, ptr::null(), bits, eb)
        })
    }
}

/// # Safety
/// Caller upholds `sift_cc_sum_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_sum_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const c_void,
    bits: *const u64,
    sum: *mut i64,
    count: *mut u64,
) -> bool {
    let mut s = 0i64;
    let mut cnt = 0u64;
    // SAFETY: forwarded through `cc_call_a`.
    let ok = unsafe {
        cc_call_a(a, err, c, |rs, eb| {
            sift_rs_cc_sum(rs, bits, &mut s, &mut cnt, eb)
        })
    };
    if ok {
        // SAFETY: writes caller outputs when non-null.
        unsafe {
            if !sum.is_null() {
                *sum = s;
            }
            if !count.is_null() {
                *count = cnt;
            }
        }
    }
    ok
}

/// # Safety
/// Caller upholds `sift_cc_decode_strs_dict_a` contracts.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_strs_dict_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    blob: *const u8,
    len: usize,
    n: u32,
    min_n: u32,
    min_bytes: usize,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    ddict: *const c_void,
) -> bool {
    // SAFETY: validates header, allocates arrays in `a`, and decodes without longjmp.
    unsafe {
        ptr::write_bytes(err, 0, 1);
        let mut eb = SiftErrBuf::zeroed();
        let mut total = 0u32;
        let st = sift_rs_cc_strs_bytes(blob, len, n, &mut total, &mut eb);
        if !st.is_ok() {
            fill_worker_err(err, st, &eb);
            return false;
        }
        let ocnt = (n.max(min_n) as usize) + 1;
        let bcap = ((total as usize) + 1).max(min_bytes);
        let obytes = core::mem::size_of::<u32>() * ocnt;
        let op = arena_bump(a, obytes, SIFT_ARENA_ALIGN);
        if op.is_null() {
            fill_arena_full(err, a, obytes);
            return false;
        }
        let bp = arena_bump(a, bcap, SIFT_ARENA_ALIGN);
        if bp.is_null() {
            fill_arena_full(err, a, bcap);
            return false;
        }
        let o = op.cast::<u32>();
        let b = bp.cast::<c_char>();
        let st2 = sift_rs_cc_decode_strs_into(blob, len, n, ddict, o, b, bcap, &mut eb);
        if !st2.is_ok() {
            fill_worker_err(err, st2, &eb);
            return false;
        }
        *off = o;
        *bytes = b;
    }
    true
}

/// # Safety
/// Caller upholds `sift_cc_decode_bits_a` contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_decode_bits_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    blob: *const u8,
    len: usize,
    nbits: u32,
    words: *mut u64,
) -> bool {
    // SAFETY: decodes bit vector without longjmp and rewinds `a` on success.
    unsafe {
        ptr::write_bytes(err, 0, 1);
        let mark = (*a).used;
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_rs_cc_decode_bits(blob, len, nbits, words, &mut eb);
        if !st.is_ok() {
            fill_worker_err(err, st, &eb);
            return false;
        }
        (*a).used = mark;
    }
    true
}

// ---- Portable shredder spec parser bridge (formerly `col/shred/spec.c`) ----

unsafe fn shred_spec_parse_common(text: *const c_char, one_level: bool) -> *mut CSiftShredSpec {
    let mut spec: *mut CSiftShredSpec = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_shred_spec_parse` never longjmps.
    let st = unsafe { sift_rs_shred_spec_parse(text, one_level, &mut spec, &mut eb) };
    if !st.is_ok() {
        if eb.msg[0] == 0 {
            eb.msg_len = copy_cbytes(&mut eb.msg, b"invalid sift shred paths\0");
        }
        let mapped = match st {
            SiftStatus::ErrSyntax => {
                if eb.hint[0] == 0 {
                    let msg_str = CStr::from_bytes_until_nul(&eb.msg)
                        .ok()
                        .and_then(|c| c.to_str().ok())
                        .unwrap_or("");
                    if msg_str.contains("expected a type after the path") {
                        eb.hint_len = copy_cbytes(&mut eb.hint, SHRED_TYPE_HINT.as_bytes());
                    }
                }
                SiftStatus::ErrSyntax
            }
            SiftStatus::ErrLimit => {
                if eb.hint[0] == 0 {
                    eb.hint_len = copy_cbytes(&mut eb.hint, SHRED_LIMIT_HINT.as_bytes());
                }
                SiftStatus::ErrLimit
            }
            _ => {
                eb.detail[0] = 0;
                eb.detail_len = 0;
                eb.hint[0] = 0;
                eb.hint_len = 0;
                SiftStatus::ErrInvalidParam
            }
        };
        eb.status = mapped as u32;
        // SAFETY: zero live `Drop` locals; `sift_util_raise` diverges.
        unsafe { sift_util_raise(ptr::null_mut(), mapped, &eb) };
    }
    spec
}

/// # Safety
/// `text` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_spec_parse(text: *const c_char) -> *mut CSiftShredSpec {
    // SAFETY: forwarded to `shred_spec_parse_common`.
    unsafe { shred_spec_parse_common(text, false) }
}

/// # Safety
/// `text` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_spec_parse_one_level(
    text: *const c_char,
) -> *mut CSiftShredSpec {
    // SAFETY: forwarded to `shred_spec_parse_common`.
    unsafe { shred_spec_parse_common(text, true) }
}
