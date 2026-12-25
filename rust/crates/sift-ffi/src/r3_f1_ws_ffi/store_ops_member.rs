//! Live C-ABI cutover for `src/col/f1/store_ops_member.c`.

use crate::guard::host_try;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TEXTOID;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::r3_f1_ws_ffi::abi::{
    SAGG_JX_INEXACT, SAGG_JX_RAISES, SAGG_JX_VALUE, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SCV_F64,
    SIFT_SRC_DICT_ENTRY, SiftAggJsonValueC, SiftSrcVecC, SiftStrViewC, r3_a_agg_json_exc_raise_try,
    r3_a_agg_json_exc_read_try, r3_a_agg_json_float_int, r3_a_const_val, r3_a_f8_exact_int,
    r3_a_list_last_str, r3_a_list_length, r3_a_list_path_prefix_eq_try, r3_a_member_payload_try,
    sift_r3_mcxt_switch, sift_shred_held_int,
};
use crate::r3_f1_ws_ffi::pg_alloc;
use crate::r3_f1_ws_ffi::store_ops_elem::f1_strview_impl;

/// Opaque Rust-owned C-ABI struct for `SiftF1Member`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftF1MemberC {
    leaf: [c_int; 3],
    slot: [c_int; 3],
    path: *const c_void,
    key: *const c_char,
    typid: u32,
    numeric_match: *const c_void,
    vec: [*const SiftSrcVecC; 3],
    dict_id: *const c_void,
    text: bool,
    jsonb_cast: bool,
    coded: bool,
    code: u32,
    poison: [u64; SIFT_VEC_WORDS],
}

#[inline]
unsafe fn bit_at(bits: *const u64, i: u32) -> bool {
    if bits.is_null() {
        return false;
    }
    // SAFETY: `bits` is valid for index `i`.
    unsafe { (((*bits.add((i >> 6) as usize)) >> (i & 63)) & 1) != 0 }
}

unsafe fn child_of(lay: &SiftSrcLayoutC, group: c_int, name: &[u8]) -> c_int {
    for i in 0..(lay.nleaves as usize) {
        // SAFETY: `lay.leaf[i]` is valid.
        let l = unsafe { &*lay.leaf.add(i) };
        if l.parent == group {
            // SAFETY: `l.name` is NUL-terminated.
            let nm = unsafe { CStr::from_ptr(l.name.as_ptr()).to_bytes() };
            if nm == name {
                return i as c_int;
            }
        }
    }
    -1
}

#[inline]
fn is_value_leaf(l: &SiftSrcLeafC) -> bool {
    if l.vtype == SCV_F64 {
        l.typid == FLOAT8OID && !l.astext
    } else {
        l.vtype == SCV_CODE && l.typid == TEXTOID
    }
}

#[inline]
fn make_vstr(ptr: *const c_char, len: u32) -> SiftStrViewC {
    let mut sv = SiftStrViewC {
        len,
        prefix: [0; 4],
        u: [0; 8],
    };
    let l = len as usize;
    let p = ptr as *const u8;
    // SAFETY: `ptr` is valid for `l` bytes.
    unsafe {
        let pfx = l.min(4);
        if pfx > 0 {
            ptr::copy_nonoverlapping(p, sv.prefix.as_mut_ptr(), pfx);
        }
        if l > 12 {
            sv.u = (ptr as usize).to_ne_bytes();
        } else if l > 4 {
            ptr::copy_nonoverlapping(p.add(4), sv.u.as_mut_ptr(), l - 4);
        }
    }
    sv
}

/// Direct infallible C-ABI export of `sift_f1_member_text`.
///
/// # Safety
/// `m` must be a valid `SiftF1Member*`.
pub unsafe extern "C" fn sift_f1_member_text(m: *const SiftF1MemberC) -> bool {
    // SAFETY: `m` is valid.
    unsafe { (*m).text }
}

/// Direct infallible C-ABI export of `sift_f1_member_leaf`.
///
/// # Safety
/// `m` must be a valid `SiftF1Member*` and `part` in `0..3`.
pub unsafe extern "C" fn sift_f1_member_leaf(m: *const SiftF1MemberC, part: c_int) -> c_int {
    // SAFETY: `m` is valid.
    unsafe { (*m).leaf[part as usize] }
}

/// Direct infallible C-ABI export of `sift_f1_member_bind`.
///
/// # Safety
/// `m` must be a valid `SiftF1Member*` and `part` in `0..3`.
pub unsafe extern "C" fn sift_f1_member_bind(m: *mut SiftF1MemberC, part: c_int, slot: c_int) {
    // SAFETY: `m` is valid.
    unsafe { (*m).slot[part as usize] = slot };
}

/// Direct infallible C-ABI export of `sift_f1_member_batch`.
///
/// # Safety
/// `m` must be a valid `SiftF1Member*`.
pub unsafe extern "C" fn sift_f1_member_batch(m: *mut SiftF1MemberC) {
    // SAFETY: `m` is valid.
    unsafe { (*m).poison = [0; SIFT_VEC_WORDS] };
}

/// Direct infallible C-ABI export of `sift_f1_member_poison`.
///
/// # Safety
/// `m` must be a valid `SiftF1Member*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_member_poison(m: *const SiftF1MemberC) -> *const u64 {
    // SAFETY: `m` is valid.
    unsafe { (*m).poison.as_ptr() }
}

/// Direct infallible C-ABI export of `sift_f1_datum_int`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_datum_int(typid: u32, d: usize) -> i64 {
    if typid == BOOLOID {
        i64::from((d & 0xFF) != 0)
    } else if typid == INT2OID {
        i64::from(d as i16)
    } else if typid == INT4OID {
        i64::from(d as i32)
    } else {
        d as i64
    }
}

/// Direct infallible C-ABI export of `sift_f1_num_match`.
///
/// # Safety
/// `match_out` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_num_match(f: f64, wanted: i64, match_out: *mut i64) -> bool {
    let eq = f == (wanted as f64);
    // SAFETY: `match_out` is valid.
    unsafe { *match_out = i64::from(eq) };
    // SAFETY: `r3_a_f8_exact_int` is infallible.
    !eq || unsafe { r3_a_f8_exact_int(f) }
}

/// Direct infallible C-ABI export of `sift_f1_put_f8_int`.
///
/// # Safety
/// `data`, `valid`, `unheld`, `has_unheld`, `raises`, `has_raises` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f1_put_f8_int(
    typid: u32,
    f: f64,
    n: u32,
    data: *mut i64,
    valid: *mut u64,
    unheld: *mut u64,
    has_unheld: *mut bool,
    raises: *mut u64,
    has_raises: *mut bool,
) {
    let mut d: usize = 0;
    // SAFETY: `r3_a_agg_json_float_int` is infallible pure conversion.
    let kind = unsafe { r3_a_agg_json_float_int(typid, f, &mut d) };
    let w = (n >> 6) as usize;
    let bit = 1u64 << (n & 63);
    match kind {
        SAGG_JX_VALUE => {
            // SAFETY: `data[n]` and `valid[w]` are valid.
            unsafe {
                *data.add(n as usize) = sift_f1_datum_int(typid, d);
                *valid.add(w) |= bit;
            }
        }
        SAGG_JX_INEXACT => {
            // SAFETY: `unheld[w]` and `has_unheld` are valid.
            unsafe {
                *unheld.add(w) |= bit;
                *has_unheld = true;
            }
        }
        _ => {
            // SAFETY: `raises[w]` and `has_raises` are valid.
            unsafe {
                *raises.add(w) |= bit;
                *has_raises = true;
            }
        }
    }
}

/// Direct infallible C-ABI export of `sift_f1_num_match_payload`.
///
/// # Safety
/// `wanted` and `pay` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_num_match_payload(
    wanted: *const c_void,
    pay: *const c_char,
    len: u32,
) -> i64 {
    let mut num: i64 = 0;
    // SAFETY: `pay` has `len` bytes; `wanted` is a valid PG `Const*`.
    let ok = unsafe {
        sift_shred_held_int(pay, len, &mut num) && num == (r3_a_const_val(wanted) as i64)
    };
    i64::from(ok)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_member_value_leaf(
    lay: *const SiftSrcLayoutC,
    att: c_int,
    path: *const c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `lay` and `path` are valid.
        let lay_ref = unsafe { &*lay };
        // SAFETY: `path` is a valid PG `List*`.
        let plen = unsafe { r3_a_list_length(path) };
        for g in 0..lay_ref.nleaves {
            // SAFETY: `lay_ref.leaf[g]` is valid.
            let l = unsafe { &*lay_ref.leaf.add(g as usize) };
            // SAFETY: `lay_ref` is valid.
            let key = unsafe { child_of(lay_ref, g, b"key") };
            // SAFETY: `lay_ref` is valid.
            let value = unsafe { child_of(lay_ref, g, b"value") };
            if l.kind != SCL_OBJECT
                || l.attno != att
                || l.parent >= 0
                // SAFETY: `l.path` is a PG List or NIL.
                || unsafe { r3_a_list_length(l.path) } != plen - 1
            {
                continue;
            }
            let mut eq = false;
            crate::guard::host_try(|eb| {
                // SAFETY: `path` and `l.path` are PG Lists.
                unsafe { r3_a_list_path_prefix_eq_try(path, l.path, &mut eq, eb) }
            })?;
            if !eq {
                continue;
            }
            if key >= 0 && value >= 0 {
                // SAFETY: `key` and `value` index `lay_ref.leaf`.
                let kl = unsafe { &*lay_ref.leaf.add(key as usize) };
                // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
                let vl = unsafe { &*lay_ref.leaf.add(value as usize) };
                if kl.vtype == SCV_CODE && vl.kind == SCL_SCALAR && !vl.wide && is_value_leaf(vl) {
                    // SAFETY: `out` is valid.
                    unsafe { *out = value };
                    return Ok(());
                }
            }
        }
        // SAFETY: `out` is valid.
        unsafe { *out = -1 };
        Ok(())
    })
}

pub(crate) unsafe fn f1_member_new_impl(
    cx: *mut HostMemCtx,
    lay: &SiftSrcLayoutC,
    value_leaf: c_int,
    path: *const c_void,
    typid: u32,
    numeric_match: *const c_void,
    jsonb_cast: bool,
) -> Result<*mut SiftF1MemberC, SiftError> {
    // SAFETY: `cx` is a valid PG MemoryContext.
    let m = unsafe { pg_alloc(cx, size_of::<SiftF1MemberC>(), 8, true)? } as *mut SiftF1MemberC;
    // SAFETY: `value_leaf` indexes `lay.leaf`.
    let vl = unsafe { &*lay.leaf.add(value_leaf as usize) };
    let group = vl.parent;
    let is_text = vl.vtype == SCV_CODE;
    // SAFETY: `m` was just allocated; `lay` and `path` are valid.
    unsafe {
        let mr = &mut *m;
        mr.leaf[0] = group;
        mr.leaf[1] = child_of(lay, group, b"key");
        mr.leaf[2] = value_leaf;
        mr.path = path;
        mr.key = r3_a_list_last_str(path);
        mr.text = is_text;
        mr.typid = if is_text {
            TEXTOID
        } else if typid == INT2OID || typid == INT4OID || typid == INT8OID {
            typid
        } else {
            FLOAT8OID
        };
        mr.numeric_match = numeric_match;
        mr.jsonb_cast = jsonb_cast;
    }
    Ok(m)
}

pub(crate) unsafe fn f1_member_unit_impl(
    m: &mut SiftF1MemberC,
    read: *const SiftSrcVecC,
) -> Result<(), SiftError> {
    for p in 0..3 {
        // SAFETY: `m.slot[p]` indexes `read`.
        m.vec[p] = unsafe { read.add(m.slot[p] as usize) };
    }
    // SAFETY: `m.vec[1]` and its `dict` are valid.
    let dict = unsafe { &*(*m.vec[1]).dict };
    if dict.id == m.dict_id && !m.dict_id.is_null() {
        return Ok(());
    }
    m.dict_id = dict.id;
    m.coded = false;
    // SAFETY: `m.key` is NUL-terminated.
    let key_bytes = unsafe { CStr::from_ptr(m.key).to_bytes() };
    let mut buf: [c_char; SIFT_SRC_DICT_ENTRY] = [0; SIFT_SRC_DICT_ENTRY];
    for c in 0..dict.n {
        // SAFETY: `dict` and `c` are valid.
        let (sptr, slen) = unsafe { super::store_ops_batch::srcdict_lookup(dict, c, &mut buf)? };
        if slen as usize == key_bytes.len() {
            // SAFETY: `sptr` is valid for `slen` bytes.
            let s = unsafe { core::slice::from_raw_parts(sptr as *const u8, slen as usize) };
            if s == key_bytes {
                m.coded = true;
                m.code = c;
                break;
            }
        }
    }
    Ok(())
}

unsafe fn row_element(m: &SiftF1MemberC, o: u32) -> (bool, i64) {
    // SAFETY: `m.vec[0..3]` are valid pointers set by `f1_member_unit_impl`.
    unsafe {
        let group = &*m.vec[0];
        let key = &*m.vec[1];
        let val = &*m.vec[2];
        if bit_at(group.ovf, o) {
            return (false, -1);
        }
        if !group.isnull.is_null() && *group.isnull.add(o as usize) != 0 {
            return (true, -1);
        }
        if group.eoff.is_null() {
            return (false, -1);
        }
        let e0 = *group.eoff.add(o as usize);
        let e1 = *group.eoff.add(o as usize + 1);
        let key_codes = key.data as *const u32;
        for e in e0..e1 {
            if (!key.isnull.is_null() && *key.isnull.add(e as usize) != 0) || bit_at(key.ovf, e) {
                return (false, -1);
            }
            if !m.coded || *key_codes.add(e as usize) != m.code {
                continue;
            }
            if bit_at(val.ovf, e) {
                return (false, -1);
            }
            let el = if val.isnull.is_null() || *val.isnull.add(e as usize) == 0 {
                i64::from(e)
            } else {
                -2
            };
            return (true, el);
        }
        (true, -1)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1_member_put_impl(
    m: &mut SiftF1MemberC,
    cx: *mut HostMemCtx,
    o: u32,
    n: u32,
    data: *mut c_void,
    valid: *mut u64,
    raises: *mut u64,
    has_raises: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: `m.vec[2]` is valid.
    let val = unsafe { &*m.vec[2] };
    // SAFETY: `m` is valid.
    let (held, el) = unsafe { row_element(m, o) };
    let nw = (n >> 6) as usize;
    let bit = 1u64 << (n & 63);
    if !held {
        m.poison[nw] |= bit;
    }
    if !m.numeric_match.is_null() {
        let dst = data as *mut i64;
        if el >= 0 {
            // SAFETY: `val.data`, `m.numeric_match`, `dst[n]`, `valid[nw]` are valid.
            unsafe {
                let fv = *(val.data as *const f64).add(el as usize);
                let wanted = r3_a_const_val(m.numeric_match) as i64;
                if !sift_f1_num_match(fv, wanted, dst.add(n as usize)) {
                    m.poison[nw] |= bit;
                }
                *valid.add(nw) |= bit;
            }
        } else if el == -2 {
            // SAFETY: `dst[n]` and `valid[nw]` are valid.
            unsafe {
                *dst.add(n as usize) = 0;
                *valid.add(nw) |= bit;
            }
        }
        return Ok(());
    }
    if m.text && el >= 0 {
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        let code = unsafe { *(val.data as *const u32).add(el as usize) };
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        let sv = unsafe { &mut *(data as *mut SiftStrViewC).add(n as usize) };
        // SAFETY: `cx`, `sv`, `val.dict` are valid.
        unsafe { f1_strview_impl(cx, sv, &*val.dict, code)? };
    } else if m.text {
        // SAFETY: `data` holds `SiftStrViewC` entries.
        unsafe {
            *(data as *mut SiftStrViewC).add(n as usize) = SiftStrViewC {
                len: 0,
                prefix: [0; 4],
                u: [0; 8],
            };
        }
    } else if m.typid != FLOAT8OID {
        let mut poisoned = false;
        // SAFETY: `data` holds `i64` entries.
        unsafe { *(data as *mut i64).add(n as usize) = 0 };
        if el >= 0 {
            // SAFETY: `val.data` holds `f64` entries.
            let fv = unsafe { *(val.data as *const f64).add(el as usize) };
            // SAFETY: all pointers valid.
            unsafe {
                sift_f1_put_f8_int(
                    m.typid,
                    fv,
                    n,
                    data as *mut i64,
                    valid,
                    m.poison.as_mut_ptr(),
                    &mut poisoned,
                    raises,
                    has_raises,
                );
            }
        }
        return Ok(());
    } else {
        let out_f = if el >= 0 {
            // SAFETY: `val.data` holds `f64` entries.
            let fv = unsafe { *(val.data as *const f64).add(el as usize) };
            if fv != 0.0 { fv } else { 0.0 }
        } else {
            0.0
        };
        // SAFETY: `data` holds `f64` entries.
        unsafe { *(data as *mut f64).add(n as usize) = out_f };
    }
    if el >= 0 {
        // SAFETY: `valid[nw]` is valid.
        unsafe { *valid.add(nw) |= bit };
    }
    Ok(())
}

unsafe fn fetch_member_payload(
    doc: usize,
    path: *const c_void,
    cx: *mut HostMemCtx,
) -> Result<Option<(*const c_char, u32)>, SiftError> {
    let mut pay: *const c_char = ptr::null();
    let mut plen: u32 = 0;
    let mut found = false;
    // SAFETY: `doc`, `path`, `cx`, `eb` are valid.
    host_try(|eb| unsafe {
        r3_a_member_payload_try(doc, path, cx, &mut pay, &mut plen, &mut found, eb)
    })?;
    Ok(found.then_some((pay, plen)))
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_member_doc(
    m: *const SiftF1MemberC,
    doc: usize,
    cx: *mut HostMemCtx,
    data: *mut c_void,
    n: u32,
    raises: *mut u64,
    has_raises: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `m` is valid.
        let mr = unsafe { &*m };
        // SAFETY: `doc`, `mr.path`, `cx` are valid.
        let Some((pay, plen)) = (unsafe { fetch_member_payload(doc, mr.path, cx)? }) else {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        };
        if !mr.numeric_match.is_null() {
            // SAFETY: switches into `cx` and restores `old`.
            let old = unsafe { sift_r3_mcxt_switch(cx) };
            // SAFETY: `mr.numeric_match` and `pay` are valid.
            let matched = unsafe { sift_f1_num_match_payload(mr.numeric_match, pay, plen) };
            // SAFETY: restores caller context.
            unsafe {
                sift_r3_mcxt_switch(old);
                *(data as *mut i64).add(n as usize) = matched;
                *out = true;
            }
            return Ok(());
        }
        let mut v = SiftAggJsonValueC {
            text: ptr::null(),
            tlen: 0,
            value: 0,
        };
        let mut x: c_int = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: `pay`, `cx`, `v`, `x`, `eb` are valid.
            unsafe {
                r3_a_agg_json_exc_read_try(
                    mr.typid,
                    mr.jsonb_cast,
                    pay,
                    plen,
                    cx,
                    &mut v,
                    &mut x,
                    eb,
                )
            }
        })?;
        if x == SAGG_JX_RAISES {
            // SAFETY: `raises` and `has_raises` are valid.
            unsafe {
                *raises.add((n >> 6) as usize) |= 1u64 << (n & 63);
                *has_raises = true;
            }
        }
        if x != SAGG_JX_VALUE {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `data` has slot `n` of the appropriate vector type.
        unsafe {
            if mr.text {
                *(data as *mut SiftStrViewC).add(n as usize) = make_vstr(v.text, v.tlen);
            } else if mr.typid == FLOAT8OID {
                *(data as *mut f64).add(n as usize) = f64::from_bits(v.value as u64);
            } else {
                *(data as *mut i64).add(n as usize) = sift_f1_datum_int(mr.typid, v.value);
            }
            *out = true;
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_member_raise(
    m: *const SiftF1MemberC,
    doc: usize,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `m` is valid.
        let mr = unsafe { &*m };
        // SAFETY: `doc`, `mr.path`, `cx` are valid.
        if let Some((pay, plen)) = unsafe { fetch_member_payload(doc, mr.path, cx)? } {
            // SAFETY: raises via `SIFT_HOST_TRY`.
            host_try(|eb| unsafe {
                r3_a_agg_json_exc_raise_try(mr.typid, mr.jsonb_cast, pay, plen, cx, eb)
            })?;
        }
        Ok(())
    })
}
