//! Live C-ABI cutover for `src/col/am/preds.c`, backed by `sift-col-am::preds`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::preds::{
    BT_EQ_STRATEGY, BT_GT_STRATEGY, BT_LE_STRATEGY, BT_LT_STRATEGY, COL_STRAT_LIKE, COL_STRAT_NE,
    COL_STRAT_NET_FIRST, COL_STRAT_NET_LAST, COL_STRAT_NOT_LIKE, COL_STRAT_RANGE_FIRST,
    COL_STRAT_RANGE_LAST, COL_STRAT_STARTS_WITH, SIFT_LIKE_INFIX_MIN, is_int_pair, is_xtime_pair,
    like_escape,
};

const SK_ISNULL: u32 = 0x0001;
const SK_SEARCHNULL: u32 = 0x0040;
const SK_SEARCHNOTNULL: u32 = 0x0080;

use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftColValue};
use crate::ffi_guard;
use crate::r3_tbl2_ffi::SK_SEARCHARRAY;
use crate::r3_tbl2_ffi::col_am_preds_core::{
    BYTEAOID, CColKeys, CScanKeyView, JSONBOID, SIFT_COLD_NOIMAGE, SIFT_COLOP_EQ, SIFT_COLOP_IN,
    SIFT_COLOP_ISNULL, SIFT_COLOP_JSON_TYPE, SIFT_COLOP_KEY_EXISTS, SIFT_COLOP_NOTNULL,
    SIFT_COLOP_SHAPE, SIFT_COLS_STR, SIFT_COLT_NUMERIC, SIFT_LIKE_CONTAINS, def_is_present,
    def_shape, empty_col_value, key_any, key_is_float, leaf_decides, like_pred_impl,
    like_prefix_bytes, like_prefix_exact, narrow_lists, not_like_pred_impl, numeric_preds_impl,
    oid_to_col_type, sift_like_parse, sift_r3_pred_coll_deterministic_try, strategy_op,
    xtime_bound_impl,
};
use crate::r3_tbl2_ffi::{pg_alloc_in, pg_strdup_in};

const COL_STRAT_JSONB_EXISTS: u16 = 30;
const COL_STRAT_JSONB_TYPE: u16 = 32;
const COL_STRAT_JSONB_LENGTH: u16 = 33;

const SIFT_COLW_R_EQ: c_int = 30;
const SIFT_COLW_R_CONTAINS: c_int = 16;
const SIFT_COLW_N_EQ: c_int = 31;
const SIFT_COLW_N_SUB: c_int = 25;

unsafe extern "C" {
    fn sift_r3_pred_key_value_try(
        argtype: u32,
        typmod: i32,
        d: usize,
        out_v: *mut SiftColValue,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_pred_shape_test_try(
        def: *const SiftColDef,
        coltype: u32,
        op: c_int,
        arg: usize,
        out_test: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_pred_text_datum_bytes_try(
        d: usize,
        out_ptr: *mut *const c_char,
        out_len: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_pred_extract_scankey_try(
        keys: *const c_void,
        idx: c_int,
        idesc: *mut c_void,
        out: *mut CScanKeyView,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_pred_handed_sel_try(
        root: *mut c_void,
        path: *const c_void,
        infix: bool,
        out_sel: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_pred_or_consts_try(
        q: *const c_void,
        opno: *mut u32,
        vals: *mut *mut usize,
        nvals: *mut c_int,
        out_var: *mut *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_pred_eq_info_try(
        eq: *const c_void,
        out_collid: *mut u32,
        out_basetype: *mut u32,
        out_typmod: *mut i32,
        out_val: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_pred_key_leaf_try(
        func: unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int,
        arg: *const c_void,
        attno: c_int,
        key: *const c_char,
        len: c_int,
        out_leaf: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Pure-Rust `xtime_pair`.
#[unsafe(no_mangle)]
pub extern "C" fn xtime_pair(coltype: u32, argtype: u32) -> bool {
    is_xtime_pair(oid_to_col_type(coltype), oid_to_col_type(argtype))
}

/// Pure-Rust `sift_col_shape_op`.
///
/// # Safety
/// `def` must be a valid `SiftColDef` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shape_op(def: *const SiftColDef, s: u16) -> c_int {
    if def.is_null() {
        return 0;
    }
    // SAFETY: `def` is checked non-null.
    let d = unsafe { &*def };
    if s == BT_EQ_STRATEGY {
        return if def_shape(d) == 1 {
            SIFT_COLW_R_EQ
        } else {
            SIFT_COLW_N_EQ
        };
    }
    if (COL_STRAT_RANGE_FIRST..=COL_STRAT_RANGE_LAST).contains(&s) {
        return SIFT_COLW_R_CONTAINS + c_int::from(s - COL_STRAT_RANGE_FIRST);
    }
    if (COL_STRAT_NET_FIRST..=COL_STRAT_NET_LAST).contains(&s) {
        return SIFT_COLW_N_SUB + c_int::from(s - COL_STRAT_NET_FIRST);
    }
    0
}

/// Pure-Rust `sift_like_longest_run`.
///
/// # Safety
/// `pat` and `best` must be valid buffers of length `len` (and `len + 1` for `best`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_longest_run(
    pat: *const c_char,
    len: c_int,
    best: *mut c_char,
) -> c_int {
    let mut n = 0u32;
    // SAFETY: delegates to pure `sift_like_parse` with caller buffers.
    unsafe {
        sift_like_parse(
            pat.cast::<u8>(),
            len.max(0) as u32,
            best.cast::<u8>(),
            &mut n,
        );
    }
    n as c_int
}

/// Pure-Rust `sift_col_preds_keep`.
///
/// # Safety
/// `preds` must point to at least `n` elements when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_preds_keep(preds: *mut SiftColPred, n: c_int) -> c_int {
    if preds.is_null() || n <= 0 {
        return 0;
    }
    // SAFETY: `preds` has `n` valid elements.
    let slice = unsafe { core::slice::from_raw_parts_mut(preds, n as usize) };
    let mut kept = 0usize;
    for i in 0..slice.len() {
        if slice[i].col >= 0 {
            slice[kept] = slice[i];
            kept += 1;
        }
    }
    kept as c_int
}

/// Entrypoint for `xtime_bound`.
///
/// # Safety
/// `strat`, `v`, `out_rc`, and `err` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_xtime_bound(
    coltype: u32,
    argtype: u32,
    d: usize,
    strat: *mut c_int,
    v: *mut i64,
    out_rc: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `strat` and `v` are valid non-null pointers.
        let mut s = unsafe { *strat };
        // SAFETY: `v` is valid non-null pointer.
        let mut val = unsafe { *v };
        let rc = xtime_bound_impl(coltype, argtype, d, &mut s, &mut val)?;
        // SAFETY: caller provides writable `strat`, `v`, and `out_rc`.
        unsafe {
            *strat = s;
            *v = val;
            *out_rc = rc;
        }
        Ok(())
    })
}

/// Entrypoint for `key_value`.
///
/// # Safety
/// `v` and `err` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_key_value(
    argtype: u32,
    typmod: i32,
    d: usize,
    v: *mut SiftColValue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_pred_key_value_try(argtype, typmod, d, v, eb)
        })
    }
}

/// Entrypoint for `sift_col_or_consts`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_or_consts(
    q: *const c_void,
    opno: *mut u32,
    vals: *mut *mut usize,
    nvals: *mut c_int,
    out_var: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_pred_or_consts_try(q, opno, vals, nvals, out_var, eb)
        })
    }
}

/// Entrypoint for `sift_col_handed_sel`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_handed_sel(
    root: *mut c_void,
    path: *const c_void,
    infix: bool,
    out_sel: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_pred_handed_sel_try(root, path, infix, out_sel, eb)
        })
    }
}

/// Computes LIKE-handed pattern string for `like_handed` in `sift_col_handed_sel`.
/// Returns: 0 = exact (NULL), 1 = escaped pattern in `out_pat`, 2 = IS NOT NULL.
///
/// # Safety
/// `pat`, `out_pat`, `out_kind`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_like_handed_pattern(
    pat: *const c_char,
    len: c_int,
    infix: bool,
    out_pat: *mut *mut c_char,
    out_kind: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pat_bytes = if pat.is_null() || len <= 0 {
            &[]
        } else {
            // SAFETY: `pat` has `len` bytes.
            unsafe { core::slice::from_raw_parts(pat.cast::<u8>(), len as usize) }
        };
        let mut buf = vec![0u8; pat_bytes.len() + 1];
        let mut rest = pat_bytes.len();
        let n = like_prefix_bytes(pat_bytes, &mut buf, &mut rest);
        if n > 0 && like_prefix_exact(pat_bytes, rest) {
            // SAFETY: caller provides writable `out_kind` and `out_pat`.
            unsafe {
                *out_kind = 0;
                *out_pat = ptr::null_mut();
            }
            return Ok(());
        }
        if n > 0 {
            let escaped = like_escape(&buf[..n as usize], "", "%");
            let c_str = pg_strdup_in(ptr::null_mut(), escaped.as_bytes())?;
            // SAFETY: caller provides writable `out_kind` and `out_pat`.
            unsafe {
                *out_kind = 1;
                *out_pat = c_str;
            }
            return Ok(());
        }
        if n == 0 && infix {
            let mut run = 0u32;
            // SAFETY: `buf` has capacity `pat_bytes.len() + 1`.
            let shape = unsafe {
                sift_like_parse(
                    pat_bytes.as_ptr(),
                    pat_bytes.len() as u32,
                    buf.as_mut_ptr(),
                    &mut run,
                )
            };
            if (run as usize) >= SIFT_LIKE_INFIX_MIN {
                if (shape as u32) == SIFT_LIKE_CONTAINS {
                    // SAFETY: caller provides writable `out_kind` and `out_pat`.
                    unsafe {
                        *out_kind = 0;
                        *out_pat = ptr::null_mut();
                    }
                    return Ok(());
                }
                let escaped = like_escape(&buf[..run as usize], "%", "%");
                let c_str = pg_strdup_in(ptr::null_mut(), escaped.as_bytes())?;
                // SAFETY: caller provides writable `out_kind` and `out_pat`.
                unsafe {
                    *out_kind = 1;
                    *out_pat = c_str;
                }
                return Ok(());
            }
        }
        // SAFETY: caller provides writable `out_kind` and `out_pat`.
        unsafe {
            *out_kind = 2;
            *out_pat = ptr::null_mut();
        }
        Ok(())
    })
}

/// Entrypoint for `sift_col_eq_pred`.
///
/// # Safety
/// `eq`, `p`, `v`, `out_ok`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_eq_pred(
    leaf: c_int,
    eq: *const c_void,
    p: *mut SiftColPred,
    v: *mut SiftColValue,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut collid = 0u32;
        let mut basetype = 0u32;
        let mut typmod = 0i32;
        let mut val = 0usize;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_pred_eq_info_try(eq, &mut collid, &mut basetype, &mut typmod, &mut val, eb)
            }
        })?;
        if collid != 0 {
            let mut det = false;
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_pred_coll_deterministic_try(collid, &mut det, eb) }
            })?;
            if !det {
                // SAFETY: caller provides writable `out_ok`.
                unsafe { *out_ok = false };
                return Ok(());
            }
        }
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pred_key_value_try(basetype, typmod, val, v, eb) }
        })?;
        // SAFETY: caller provides writable `p` and `out_ok`.
        unsafe {
            *p = SiftColPred {
                col: leaf,
                op: SIFT_COLOP_EQ,
                nvals: 1,
                vals: v.cast_const(),
                collid,
                exc_pass: false,
            };
            *out_ok = true;
        }
        Ok(())
    })
}

/// Entrypoint for `sift_col_key_preds`.
///
/// # Safety
/// `keys`, `k_ptr`, `preds_ptr`, `out_ok`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_key_preds(
    keys: *const c_void,
    nkeys: c_int,
    k_ptr: *mut CColKeys,
    preds_ptr: *mut SiftColPred,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nkeys <= 0 {
            // SAFETY: caller provides writable `out_ok`.
            unsafe { *out_ok = true };
            return Ok(());
        }
        // SAFETY: `k_ptr` and `preds_ptr` are valid non-null pointers.
        let k = unsafe { &mut *k_ptr };
        // SAFETY: `preds_ptr` has `nkeys` elements.
        let preds = unsafe { core::slice::from_raw_parts_mut(preds_ptr, nkeys as usize) };

        for (i, p) in preds.iter_mut().enumerate() {
            let mut kv = CScanKeyView::default();
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_pred_extract_scankey_try(keys, i as c_int, k.idesc, &mut kv, eb) }
            })?;
            let flags = kv.sk_flags as u32;
            // SAFETY: `k.first` is indexed by 1-based `sk_attno`.
            let leaf = unsafe { *k.first.add(kv.sk_attno as usize) };
            // SAFETY: `leaf` is a valid leaf index in `k.defs`.
            let def = unsafe { &*k.defs.add(leaf as usize) };
            *p = SiftColPred {
                col: leaf,
                op: 0,
                nvals: 0,
                vals: ptr::null(),
                collid: if def.store == SIFT_COLS_STR {
                    kv.sk_collation
                } else {
                    0
                },
                exc_pass: false,
            };

            if kv.sk_strategy == COL_STRAT_JSONB_EXISTS {
                if (flags & SK_ISNULL) != 0 {
                    // SAFETY: caller provides writable `out_ok`.
                    unsafe { *out_ok = false };
                    return Ok(());
                }
                let mut name_ptr: *const c_char = ptr::null();
                let mut name_len: c_int = 0;
                crate::guard::host_try(|eb| {
                    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_pred_text_datum_bytes_try(
                            kv.sk_argument,
                            &mut name_ptr,
                            &mut name_len,
                            eb,
                        )
                    }
                })?;
                let col_id = match k.key_leaf {
                    None => -1,
                    Some(func) => {
                        let mut out_leaf = -1;
                        crate::guard::host_try(|eb| {
                            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                            unsafe {
                                sift_r3_pred_key_leaf_try(
                                    func,
                                    k.key_leaf_arg,
                                    c_int::from(kv.sk_attno),
                                    name_ptr,
                                    name_len,
                                    &mut out_leaf,
                                    eb,
                                )
                            }
                        })?;
                        out_leaf
                    }
                };
                *p = SiftColPred {
                    col: col_id,
                    op: SIFT_COLOP_KEY_EXISTS,
                    nvals: 0,
                    vals: ptr::null(),
                    collid: 0,
                    exc_pass: false,
                };
                k.recheck |= p.col < 0;
                continue;
            }

            if kv.sk_strategy == COL_STRAT_JSONB_TYPE {
                let arg = kv.sk_argument as i64;
                let v = pg_alloc_in(ptr::null_mut(), size_of::<SiftColValue>(), true)?
                    .cast::<SiftColValue>();
                // SAFETY: `v` is freshly allocated.
                unsafe { (*v).v.i = arg & 0xFFFF };
                *p = SiftColPred {
                    col: (arg >> 16) as c_int,
                    op: SIFT_COLOP_JSON_TYPE,
                    nvals: 1,
                    vals: v.cast_const(),
                    collid: 0,
                    exc_pass: false,
                };
                continue;
            }

            if kv.sk_strategy == COL_STRAT_JSONB_LENGTH {
                let arg = kv.sk_argument as i64;
                let v = pg_alloc_in(ptr::null_mut(), size_of::<SiftColValue>(), true)?
                    .cast::<SiftColValue>();
                // SAFETY: `v` is freshly allocated.
                unsafe { (*v).v.i = i64::from(arg as u32 as i32) };
                *p = SiftColPred {
                    col: (arg >> 36) as c_int,
                    op: strategy_op(((arg >> 32) & 0xF) as u16),
                    nvals: 1,
                    vals: v.cast_const(),
                    collid: 0,
                    exc_pass: true,
                };
                continue;
            }

            // SAFETY: `def.path` is valid C string.
            let def_has_path = !def.path.is_null() && unsafe { *def.path } != 0;
            if kv.coltype == JSONBOID
                && !k.whole_jsonb
                && def_has_path
                && (flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) != 0
            {
                let mut found_leaf = -1;
                let mut idx = leaf;
                while idx < k.ndefs {
                    // SAFETY: `idx < k.ndefs`.
                    let d = unsafe { &*k.defs.add(idx as usize) };
                    if d.attno != kv.sk_attno {
                        break;
                    }
                    if def_is_present(d) {
                        found_leaf = idx;
                        break;
                    }
                    idx += 1;
                }
                *p = SiftColPred {
                    col: found_leaf,
                    op: if (flags & SK_SEARCHNULL) != 0 {
                        SIFT_COLOP_ISNULL
                    } else {
                        SIFT_COLOP_NOTNULL
                    },
                    nvals: 0,
                    vals: ptr::null(),
                    collid: 0,
                    exc_pass: false,
                };
                k.recheck |= found_leaf < 0;
                continue;
            }

            if (def.flags & SIFT_COLD_NOIMAGE) != 0 {
                p.col = leaf + 1;
                if (flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) == 0 {
                    key_any(p, k);
                    continue;
                }
            }

            if (flags & SK_SEARCHNULL) != 0 {
                p.op = SIFT_COLOP_ISNULL;
            } else if (flags & SK_SEARCHNOTNULL) != 0 {
                p.op = SIFT_COLOP_NOTNULL;
            } else if (flags & SK_ISNULL) != 0 {
                // SAFETY: caller provides writable `out_ok`.
                unsafe { *out_ok = false };
                return Ok(());
            } else if (kv.coltype == BYTEAOID && !k.bare_bytea)
                || !leaf_decides(def, kv.coltype, kv.sk_collation)?
                || (kv.sk_strategy == COL_STRAT_NE && def_shape(def) != 0)
            {
                key_any(p, k);
            } else if def_shape(def) != 0 {
                if (flags & SK_SEARCHARRAY) != 0 {
                    key_any(p, k);
                    continue;
                }
                // SAFETY: `def` is valid.
                let op = unsafe { sift_col_shape_op(def, kv.sk_strategy) };
                let mut test_ptr: *const c_char = ptr::null();
                crate::guard::host_try(|eb| {
                    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_pred_shape_test_try(
                            def,
                            kv.coltype,
                            op,
                            kv.sk_argument,
                            &mut test_ptr,
                            eb,
                        )
                    }
                })?;
                let v = pg_alloc_in(ptr::null_mut(), size_of::<SiftColValue>(), true)?
                    .cast::<SiftColValue>();
                // SAFETY: `v` is freshly allocated.
                unsafe { (*v).v.s = test_ptr };
                p.op = SIFT_COLOP_SHAPE;
                p.nvals = 1;
                p.vals = v.cast_const();
            } else if kv.sk_strategy >= COL_STRAT_RANGE_FIRST
                || (kv.sk_strategy == BT_EQ_STRATEGY && kv.is_range_type)
                || (kv.sk_strategy == COL_STRAT_NE
                    && ((kv.argtype != kv.coltype
                        && !is_int_pair(oid_to_col_type(kv.coltype), oid_to_col_type(kv.argtype)))
                        || def.col_type == SIFT_COLT_NUMERIC))
            {
                key_any(p, k);
            } else if def.col_type == SIFT_COLT_NUMERIC {
                if !numeric_preds_impl(def, &kv, p, k)? {
                    // SAFETY: caller provides writable `out_ok`.
                    unsafe { *out_ok = false };
                    return Ok(());
                }
            } else if (flags & SK_SEARCHARRAY) != 0 && kv.sk_strategy > BT_GT_STRATEGY {
                key_any(p, k);
            } else if (flags & SK_SEARCHARRAY) != 0 {
                let (elemtype, elems, nulls, count) =
                    super::col_am_preds_core::deconstruct_array_arg(kv.sk_argument)?;
                if is_xtime_pair(oid_to_col_type(kv.coltype), oid_to_col_type(elemtype)) {
                    key_any(p, k);
                    continue;
                }
                let vals = pg_alloc_in(
                    ptr::null_mut(),
                    count.max(1) * size_of::<SiftColValue>(),
                    false,
                )?
                .cast::<SiftColValue>();
                let mut m = 0usize;
                let mut has_nan = false;
                for j in 0..count {
                    // SAFETY: `nulls` and `elems` have `count` entries.
                    if unsafe { *nulls.add(j) } {
                        continue;
                    }
                    // SAFETY: `elems` has `count` entries.
                    let el = unsafe { *elems.add(j) };
                    crate::guard::host_try(|eb| {
                        // SAFETY: `vals.add(m)` is within allocation.
                        unsafe {
                            sift_r3_pred_key_value_try(elemtype, kv.typmod, el, vals.add(m), eb)
                        }
                    })?;
                    if key_is_float(elemtype) {
                        // SAFETY: float constant stored in `v.f`.
                        has_nan |= unsafe { (*vals.add(m)).v.f }.is_nan();
                    }
                    m += 1;
                }
                if m == 0 {
                    // SAFETY: caller provides writable `out_ok`.
                    unsafe { *out_ok = false };
                    return Ok(());
                }
                if has_nan {
                    key_any(p, k);
                    continue;
                }
                if kv.sk_strategy != BT_EQ_STRATEGY {
                    let up = kv.sk_strategy == BT_LT_STRATEGY || kv.sk_strategy == BT_LE_STRATEGY;
                    let mut best = 0usize;
                    for j in 1..m {
                        let (more, less) = if key_is_float(elemtype) {
                            // SAFETY: `j < m` within `vals`.
                            let vj = unsafe { (*vals.add(j)).v.f };
                            // SAFETY: `best < m` within `vals`.
                            let vb = unsafe { (*vals.add(best)).v.f };
                            (vj > vb, vj < vb)
                        } else {
                            // SAFETY: `j < m` within `vals`.
                            let vj = unsafe { (*vals.add(j)).v.i };
                            // SAFETY: `best < m` within `vals`.
                            let vb = unsafe { (*vals.add(best)).v.i };
                            (vj > vb, vj < vb)
                        };
                        if if up { more } else { less } {
                            best = j;
                        }
                    }
                    // SAFETY: `best < m` within `vals`.
                    unsafe { *vals = *vals.add(best) };
                    m = 1;
                    p.op = strategy_op(kv.sk_strategy);
                } else {
                    p.op = SIFT_COLOP_IN;
                }
                p.nvals = m as c_int;
                p.vals = vals.cast_const();
            } else {
                let v = pg_alloc_in(ptr::null_mut(), size_of::<SiftColValue>(), false)?
                    .cast::<SiftColValue>();
                let mut strat = c_int::from(kv.sk_strategy);
                let mut bound = 0i64;
                let x = xtime_bound_impl(
                    kv.coltype,
                    kv.argtype,
                    kv.sk_argument,
                    &mut strat,
                    &mut bound,
                )?;
                if x == 3 {
                    // SAFETY: caller provides writable `out_ok`.
                    unsafe { *out_ok = false };
                    return Ok(());
                }
                if x == 2 {
                    key_any(p, k);
                    continue;
                }
                if x == 1 {
                    let mut cv = empty_col_value();
                    cv.v.i = bound;
                    // SAFETY: `v` is freshly allocated.
                    unsafe { *v = cv };
                    p.op = strategy_op(strat as u16);
                    p.nvals = 1;
                    p.vals = v.cast_const();
                    continue;
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_pred_key_value_try(kv.argtype, kv.typmod, kv.sk_argument, v, eb)
                    }
                })?;
                if kv.sk_strategy == COL_STRAT_LIKE || kv.sk_strategy == COL_STRAT_STARTS_WITH {
                    like_pred_impl(k, p, v, kv.sk_strategy == COL_STRAT_STARTS_WITH, k.infix)?;
                    continue;
                }
                if kv.sk_strategy == COL_STRAT_NOT_LIKE {
                    not_like_pred_impl(p, v)?;
                    continue;
                }
                p.op = strategy_op(kv.sk_strategy);
                p.nvals = 1;
                p.vals = v.cast_const();
            }
        }

        let ok = narrow_lists(k, preds)?;
        // SAFETY: caller provides writable `out_ok`.
        unsafe { *out_ok = ok };
        Ok(())
    })
}
