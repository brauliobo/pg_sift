//! Helper functions for `r3_tbl2_ffi::col_am_preds` (numeric, LIKE, narrowing, xtime).

pub(crate) use crate::r3_f1_ws_ffi::scan::point_scope::sift_col_wbuf_lookup_ok;
pub(crate) use crate::shred::sift_like_parse;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(crate) use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLD_NET, SIFT_COLD_NOIMAGE, SIFT_COLD_SHAPE, SIFT_COLOP_CONTAINS,
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_ISNULL,
    SIFT_COLOP_JSON_TYPE, SIFT_COLOP_KEY_EXISTS, SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NE,
    SIFT_COLOP_NOTCONTAINS, SIFT_COLOP_NOTNULL, SIFT_COLOP_PREFIX, SIFT_COLOP_SHAPE, SIFT_COLS_INT,
    SIFT_COLS_STR, SIFT_COLT_BYTEA, SIFT_COLT_NUMERIC, SIFT_COLT_TEXT, SIFT_COLT_UUID,
};
pub(crate) use sift_abi::pg::{
    BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID,
    NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::preds::{
    BT_EQ_STRATEGY, BT_GE_STRATEGY, BT_GT_STRATEGY, BT_LE_STRATEGY, BT_LT_STRATEGY, COL_STRAT_NE,
    DATEVAL_NOBEGIN, DATEVAL_NOEND, SIFT_LIKE_INFIX_MIN, USECS_PER_DAY, is_xtime_pair,
};

use sift_col_api::ColType;

use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftColValUnion, SiftColValue};
use crate::guard::host_try;
use crate::r3_tbl2_ffi::SK_SEARCHARRAY;
use crate::r3_tbl2_ffi::pg_alloc_in;

pub(crate) const SIFT_LIKE_CONTAINS: u32 = 1;
pub(crate) const SIFT_LIKE_EQUAL: u32 = 4;
pub(crate) const SIFT_COL_ROUND_DOWN: c_int = 1;
pub(crate) const SIFT_COL_ROUND_UP: c_int = 2;

/// C-ABI mirror of `ColKeys` (`src/col/am/preds.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColKeys {
    pub defs: *const SiftColDef,
    pub ndefs: c_int,
    pub first: *const c_int,
    pub idesc: *mut c_void,
    pub bare_bytea: bool,
    pub whole_jsonb: bool,
    pub infix: bool,
    pub key_leaf: Option<unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int>,
    pub key_leaf_arg: *const c_void,
    pub recheck: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScanKeyView {
    pub sk_flags: c_int,
    pub sk_attno: i16,
    pub sk_strategy: u16,
    pub sk_subtype: u32,
    pub sk_collation: u32,
    pub sk_argument: usize,
    pub coltype: u32,
    pub argtype: u32,
    pub typmod: i32,
    pub att_typmod: i32,
    pub is_range_type: bool,
}

unsafe extern "C" {
    pub(crate) fn sift_r3_pred_date_midnight_try(
        totype: u32,
        day: i32,
        out_ts: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_pred_tz_to_date_try(
        d: usize,
        out_day: *mut i32,
        out_valid_neighbors: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_pred_ts_to_tz_try(
        d: usize,
        out_tz: *mut i64,
        out_overflow: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_pred_db_encoding_allows_like() -> bool;
    pub(crate) fn sift_r3_pred_hash_bytes(data: *const u8, len: c_int) -> u32;
    pub(crate) fn sift_r3_pred_coll_deterministic_try(
        collid: u32,
        out_det: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_pred_deconstruct_array_try(
        arr_datum: usize,
        out_elemtype: *mut u32,
        out_elems: *mut *mut usize,
        out_nulls: *mut *mut bool,
        out_n: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_pred_numeric_fits_try(
        scale: c_int,
        val: usize,
        out_fits: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_pred_numeric_key_try(
        scale: c_int,
        val: usize,
        round: c_int,
        out_key: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
pub(crate) const fn oid_to_col_type(oid: u32) -> ColType {
    match oid {
        INT2OID => ColType::Int2,
        INT4OID => ColType::Int4,
        INT8OID => ColType::Int8,
        DATEOID => ColType::Date,
        TIMESTAMPOID => ColType::Timestamp,
        TIMESTAMPTZOID => ColType::Timestamptz,
        _ => ColType::Other,
    }
}

#[inline]
pub(crate) const fn empty_col_value() -> SiftColValue {
    SiftColValue {
        v: SiftColValUnion { i: 0 },
        len: 0,
        lo: 0,
        isnull: false,
        overflow: false,
        xp: ptr::null(),
        xplen: 0,
        tag: 0,
    }
}

#[inline]
pub(crate) const fn def_shape(def: &SiftColDef) -> c_int {
    if def.lane != 0 || def.col_type != 19 || (def.flags & SIFT_COLD_SHAPE) == 0 {
        return 0;
    }
    if (def.flags & SIFT_COLD_NET) != 0 {
        2
    } else if def.lanes == 3 {
        1
    } else {
        0
    }
}

#[inline]
pub(crate) const fn strategy_op(s: u16) -> u32 {
    match s {
        BT_LT_STRATEGY => SIFT_COLOP_LT,
        BT_LE_STRATEGY => SIFT_COLOP_LE,
        BT_EQ_STRATEGY => SIFT_COLOP_EQ,
        BT_GE_STRATEGY => SIFT_COLOP_GE,
        BT_GT_STRATEGY => SIFT_COLOP_GT,
        COL_STRAT_NE => SIFT_COLOP_NE,
        _ => 0,
    }
}

#[inline]
pub(crate) fn key_any(p: &mut SiftColPred, k: &mut CColKeys) {
    p.op = SIFT_COLOP_NOTNULL;
    p.nvals = 0;
    p.vals = ptr::null();
    k.recheck = true;
}

#[inline]
pub(crate) const fn key_is_float(t: u32) -> bool {
    t == FLOAT4OID || t == FLOAT8OID
}

#[inline]
fn int_bound(floor: i64, exact: bool, strat: &mut c_int, v: &mut i64) -> c_int {
    if !exact && *strat == c_int::from(BT_EQ_STRATEGY) {
        return 3;
    }
    let bump =
        !exact && (*strat == c_int::from(BT_LT_STRATEGY) || *strat == c_int::from(BT_GE_STRATEGY));
    *v = floor.wrapping_add(i64::from(bump));
    1
}

pub(crate) fn xtime_bound_impl(
    coltype: u32,
    argtype: u32,
    d: usize,
    strat: &mut c_int,
    v: &mut i64,
) -> Result<c_int, sift_host::SiftError> {
    if !is_xtime_pair(oid_to_col_type(coltype), oid_to_col_type(argtype)) {
        return Ok(0);
    }
    if coltype == DATEOID {
        let t = d as i64;
        if t == i64::MIN || t == i64::MAX {
            let bound = if t == i64::MIN {
                i64::from(DATEVAL_NOBEGIN)
            } else {
                i64::from(DATEVAL_NOEND)
            };
            return Ok(int_bound(bound, true, strat, v));
        }
        let day: i64 = if argtype == TIMESTAMPOID {
            t / USECS_PER_DAY - i64::from(t % USECS_PER_DAY < 0)
        } else {
            let mut d_out = 0i32;
            let mut valid_neighbors = false;
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_pred_tz_to_date_try(d, &mut d_out, &mut valid_neighbors, eb) }
            })?;
            if !valid_neighbors {
                return Ok(2);
            }
            let mut mid = 0i64;
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            host_try(|eb| unsafe {
                sift_r3_pred_date_midnight_try(TIMESTAMPTZOID, d_out, &mut mid, eb)
            })?;
            i64::from(d_out) - i64::from(mid > t)
        };
        let mut mid = 0i64;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pred_date_midnight_try(argtype, day as i32, &mut mid, eb) }
        })?;
        return Ok(int_bound(day, mid == t, strat, v));
    }
    if argtype != DATEOID {
        if coltype == TIMESTAMPOID {
            return Ok(2);
        }
        let mut tz = 0i64;
        let mut ovf = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pred_ts_to_tz_try(d, &mut tz, &mut ovf, eb) }
        })?;
        *v = tz;
        return Ok(if ovf == 0 { 1 } else { 2 });
    }
    let x = d as i32;
    let mut t = 0i64;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_pred_date_midnight_try(coltype, x, &mut t, eb) }
    })?;
    if x == DATEVAL_NOBEGIN || x == DATEVAL_NOEND || (t != i64::MIN && t != i64::MAX) {
        return Ok(int_bound(t, true, strat, v));
    }
    let floor = if t == i64::MAX {
        i64::MAX - 1
    } else {
        i64::MIN
    };
    Ok(int_bound(floor, false, strat, v))
}

pub(crate) fn like_prefix_bytes(pat: &[u8], buf: &mut [u8], rest: &mut usize) -> isize {
    // SAFETY: reads PG database encoding (non-throwing).
    if !unsafe { sift_r3_pred_db_encoding_allows_like() } {
        return -1;
    }
    let mut n = 0usize;
    let mut i = 0usize;
    while i < pat.len() && pat[i] != b'%' && pat[i] != b'_' {
        if pat[i] == b'\\' {
            if i + 1 >= pat.len() {
                return -1;
            }
            i += 1;
        }
        buf[n] = pat[i];
        n += 1;
        i += 1;
    }
    *rest = i;
    n as isize
}

#[inline]
pub(crate) const fn like_prefix_exact(pat: &[u8], rest: usize) -> bool {
    rest == pat.len() || (rest + 1 == pat.len() && pat[rest] == b'%')
}

pub(crate) fn like_pred_impl(
    k: &mut CColKeys,
    p: &mut SiftColPred,
    v: *mut SiftColValue,
    starts_with: bool,
    infix: bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `v` points to valid `SiftColValue` with string slice `(v.s, len)`.
    let (pat_ptr, len) = unsafe { ((*v).v.s, (*v).len as usize) };
    let pat = if pat_ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: `pat_ptr` has `len` bytes.
        unsafe { core::slice::from_raw_parts(pat_ptr.cast::<u8>(), len) }
    };
    let buf = pg_alloc_in(ptr::null_mut(), len + 1, false)?.cast::<u8>();
    // SAFETY: `buf` has capacity `len + 1`.
    let buf_slice = unsafe { core::slice::from_raw_parts_mut(buf, len + 1) };
    let mut rest = len;
    let n = if starts_with {
        if len > 0 {
            buf_slice[..len].copy_from_slice(pat);
        }
        len as isize
    } else {
        like_prefix_bytes(pat, buf_slice, &mut rest)
    };
    if n < 0 {
        key_any(p, k);
        return Ok(());
    }
    if n == 0 && infix {
        let mut run = 0u32;
        // SAFETY: `buf` has capacity `len + 1`.
        let shape = unsafe { sift_like_parse(pat.as_ptr(), len as u32, buf, &mut run) };
        if (run as usize) >= SIFT_LIKE_INFIX_MIN {
            // SAFETY: `v` is writable `SiftColValue`.
            unsafe {
                (*v).v.s = buf.cast::<c_char>();
                (*v).len = run;
            }
            p.op = SIFT_COLOP_CONTAINS;
            p.nvals = 1;
            p.vals = v.cast_const();
            k.recheck |= (shape as u32) != SIFT_LIKE_CONTAINS;
            return Ok(());
        }
    }
    if n == 0 {
        key_any(p, k);
        return Ok(());
    }
    // SAFETY: `v` is writable `SiftColValue`.
    unsafe {
        (*v).v.s = buf.cast::<c_char>();
        (*v).len = n as u32;
    }
    p.op = if !starts_with && rest == len {
        SIFT_COLOP_EQ
    } else {
        SIFT_COLOP_PREFIX
    };
    p.nvals = 1;
    p.vals = v.cast_const();
    if !like_prefix_exact(pat, rest) {
        k.recheck = true;
    }
    Ok(())
}

pub(crate) fn not_like_pred_impl(
    p: &mut SiftColPred,
    v: *mut SiftColValue,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `v` points to valid `SiftColValue` with string slice `(v.s, len)`.
    let (pat_ptr, len) = unsafe { ((*v).v.s, (*v).len as usize) };
    let lit = pg_alloc_in(ptr::null_mut(), len + 1, false)?.cast::<u8>();
    let mut litlen = 0u32;
    // SAFETY: `pat_ptr` has `len` bytes and `lit` has `len + 1`.
    let shape = unsafe { sift_like_parse(pat_ptr.cast::<u8>(), len as u32, lit, &mut litlen) };
    debug_assert!((shape as u32) == SIFT_LIKE_CONTAINS || (shape as u32) == SIFT_LIKE_EQUAL);
    // SAFETY: `v` is writable `SiftColValue`.
    unsafe {
        (*v).v.s = lit.cast::<c_char>();
        (*v).len = litlen;
    }
    p.op = if (shape as u32) == SIFT_LIKE_CONTAINS {
        SIFT_COLOP_NOTCONTAINS
    } else {
        SIFT_COLOP_NE
    };
    p.nvals = 1;
    p.vals = v.cast_const();
    Ok(())
}

pub(crate) fn numeric_preds_impl(
    def: &SiftColDef,
    key: &CScanKeyView,
    p: &mut SiftColPred,
    k: &mut CColKeys,
) -> Result<bool, sift_host::SiftError> {
    let st_num = key.sk_strategy;
    let typmod_held = key.att_typmod >= 0;

    if (key.sk_flags as u32 & SK_SEARCHARRAY) != 0 {
        if st_num != BT_EQ_STRATEGY {
            key_any(p, k);
            return Ok(true);
        }
        let (_elemtype, elems, nulls, count) = deconstruct_array_arg(key.sk_argument)?;
        let vals = pg_alloc_in(
            ptr::null_mut(),
            count.max(1) * size_of::<SiftColValue>(),
            false,
        )?
        .cast::<SiftColValue>();
        let mut m = 0usize;
        for j in 0..count {
            // SAFETY: `nulls` and `elems` have `count` elements from `deconstruct_array`.
            if unsafe { *nulls.add(j) } {
                continue;
            }
            // SAFETY: `elems` has `count` elements.
            let el = unsafe { *elems.add(j) };
            let Some((lo, up)) = numeric_round_bounds(c_int::from(def.scale), el)? else {
                key_any(p, k);
                return Ok(true);
            };
            if lo != up {
                if typmod_held {
                    continue;
                }
                key_any(p, k);
                return Ok(true);
            }
            let mut cv = empty_col_value();
            cv.v.i = lo;
            // SAFETY: `m < count <= capacity(vals)`.
            unsafe { *vals.add(m) = cv };
            m += 1;
        }
        if m == 0 {
            return Ok(false);
        }
        p.op = SIFT_COLOP_IN;
        p.nvals = m as c_int;
        p.vals = vals.cast_const();
        return Ok(true);
    }

    let Some((down, up)) = numeric_round_bounds(c_int::from(def.scale), key.sk_argument)? else {
        key_any(p, k);
        return Ok(true);
    };
    if st_num == BT_EQ_STRATEGY && down != up {
        if typmod_held {
            return Ok(false);
        }
        key_any(p, k);
        return Ok(true);
    }
    let v = pg_alloc_in(ptr::null_mut(), size_of::<SiftColValue>(), false)?.cast::<SiftColValue>();
    let mut cv = empty_col_value();
    cv.v.i = if st_num == BT_GT_STRATEGY || st_num == BT_LE_STRATEGY || st_num == BT_EQ_STRATEGY {
        down
    } else {
        up
    };
    // SAFETY: `v` is freshly allocated.
    unsafe { *v = cv };
    p.op = strategy_op(st_num);
    p.nvals = 1;
    p.vals = v.cast_const();
    Ok(true)
}

pub(crate) fn leaf_decides(
    def: &SiftColDef,
    base: u32,
    collid: u32,
) -> Result<bool, sift_host::SiftError> {
    if base == NUMERICOID {
        return Ok(def.lanes <= 1 && def.store == SIFT_COLS_INT);
    }
    if base == BPCHAROID && (def.flags & SIFT_COLD_LOSSY) != 0 {
        return Ok(false);
    }
    if base == TEXTOID || base == VARCHAROID || base == BPCHAROID {
        if collid == 0 {
            return Ok(true);
        }
        let mut det = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pred_coll_deterministic_try(collid, &mut det, eb) }
        })?;
        return Ok(det);
    }
    Ok(true)
}

#[inline]
const fn is_bytes_type(def: &SiftColDef) -> bool {
    def.col_type == SIFT_COLT_TEXT
        || def.col_type == SIFT_COLT_UUID
        || def.col_type == SIFT_COLT_BYTEA
}

#[inline]
fn same_constant(def: &SiftColDef, a: &SiftColValue, b: &SiftColValue) -> bool {
    if is_bytes_type(def) {
        if a.len != b.len {
            return false;
        }
        if a.len == 0 {
            return true;
        }
        // SAFETY: string constants have `len` bytes.
        let aslice = unsafe { core::slice::from_raw_parts(a.v.s.cast::<u8>(), a.len as usize) };
        // SAFETY: string constants have `len` bytes.
        let bslice = unsafe { core::slice::from_raw_parts(b.v.s.cast::<u8>(), b.len as usize) };
        return aslice == bslice;
    }
    // SAFETY: non-bytes constants store integer payload in `v.i`.
    unsafe { a.v.i == b.v.i }
}

#[inline]
fn constant_hash(def: &SiftColDef, v: &SiftColValue) -> u32 {
    if is_bytes_type(def) {
        // SAFETY: string constant has `v.len` bytes; `hash_bytes` does not throw.
        return unsafe { sift_r3_pred_hash_bytes(v.v.s.cast::<u8>(), v.len as c_int) };
    }
    // SAFETY: non-bytes constant stores integer payload in `v.i`.
    let x = unsafe { v.v.i as u64 };
    ((x.wrapping_mul(11_400_714_819_323_198_485u64)) >> 32) as u32
}

fn common_constants(
    def: &SiftColDef,
    cut: &mut SiftColPred,
    by: &SiftColPred,
) -> Result<bool, sift_host::SiftError> {
    let ncut = cut.nvals.max(0) as usize;
    let nby = by.nvals.max(0) as usize;
    if ncut == 0 || nby == 0 {
        return Ok(false);
    }
    // SAFETY: `cut.vals` and `by.vals` have `ncut` / `nby` entries.
    let cslice = unsafe { core::slice::from_raw_parts(cut.vals, ncut) };
    // SAFETY: `by.vals` has `nby` entries.
    let bslice = unsafe { core::slice::from_raw_parts(by.vals, nby) };
    let kept = pg_alloc_in(ptr::null_mut(), ncut * size_of::<SiftColValue>(), false)?
        .cast::<SiftColValue>();
    let mut m = 0usize;

    if (ncut as i64) * (nby as i64) <= 256 {
        for cv in cslice {
            if bslice.iter().any(|bv| same_constant(def, cv, bv)) {
                // SAFETY: `m < ncut`.
                unsafe { *kept.add(m) = *cv };
                m += 1;
            }
        }
    } else {
        let cap = (ncut.saturating_mul(2).max(32)).next_power_of_two();
        let mask = cap - 1;
        let mut ht = vec![0usize; cap];
        let mut emitted = vec![false; ncut];
        for (a, cv) in cslice.iter().enumerate() {
            let mut at = (constant_hash(def, cv) as usize) & mask;
            while ht[at] != 0 {
                at = (at + 1) & mask;
            }
            ht[at] = a + 1;
        }
        for bv in bslice {
            let mut at = (constant_hash(def, bv) as usize) & mask;
            while ht[at] != 0 {
                let idx = ht[at] - 1;
                if same_constant(def, &cslice[idx], bv) {
                    emitted[idx] = true;
                }
                at = (at + 1) & mask;
            }
        }
        for (a, &keep) in emitted.iter().enumerate() {
            if keep {
                // SAFETY: `m < ncut`.
                unsafe { *kept.add(m) = cslice[a] };
                m += 1;
            }
        }
    }

    Ok(commit_narrowed_vals(cut, kept, m, ncut))
}

pub(super) fn deconstruct_array_arg(
    arg: usize,
) -> Result<(u32, *mut usize, *mut bool, usize), sift_host::SiftError> {
    let (mut elemtype, mut elems, mut nulls, mut n) = (0u32, ptr::null_mut(), ptr::null_mut(), 0);
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_pred_deconstruct_array_try(
                arg,
                &mut elemtype,
                &mut elems,
                &mut nulls,
                &mut n,
                eb,
            )
        }
    })?;
    Ok((elemtype, elems, nulls, n.max(0) as usize))
}

fn numeric_round_bounds(
    scale: c_int,
    datum: usize,
) -> Result<Option<(i64, i64)>, sift_host::SiftError> {
    let mut fits = false;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_pred_numeric_fits_try(scale, datum, &mut fits, eb) }
    })?;
    if !fits {
        return Ok(None);
    }
    let mut down = 0i64;
    let mut up = 0i64;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_pred_numeric_key_try(scale, datum, SIFT_COL_ROUND_DOWN, &mut down, eb) }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_pred_numeric_key_try(scale, datum, SIFT_COL_ROUND_UP, &mut up, eb) }
    })?;
    Ok(Some((down, up)))
}

fn commit_narrowed_vals(
    pred: &mut SiftColPred,
    kept: *mut SiftColValue,
    m: usize,
    orig_n: usize,
) -> bool {
    if m == 0 || m == orig_n {
        // SAFETY: frees temporary PG allocation.
        unsafe { sift_r3_pred_pfree(kept.cast()) };
        return m > 0;
    }
    pred.nvals = m as c_int;
    pred.vals = kept.cast_const();
    true
}

#[inline]
fn within_bound(bound: &SiftColPred, v: i64) -> bool {
    // SAFETY: `bound.vals` has at least 1 integer entry.
    let c = unsafe { (*bound.vals).v.i };
    match bound.op {
        SIFT_COLOP_LT => v < c,
        SIFT_COLOP_LE => v <= c,
        SIFT_COLOP_GT => v > c,
        _ => v >= c,
    }
}

fn bounded_constants(
    list: &mut SiftColPred,
    bound: &SiftColPred,
) -> Result<bool, sift_host::SiftError> {
    let n = list.nvals.max(0) as usize;
    if n == 0 {
        return Ok(false);
    }
    // SAFETY: `list.vals` has `n` entries.
    let lslice = unsafe { core::slice::from_raw_parts(list.vals, n) };
    let kept =
        pg_alloc_in(ptr::null_mut(), n * size_of::<SiftColValue>(), false)?.cast::<SiftColValue>();
    let mut m = 0usize;
    for item in lslice {
        // SAFETY: integer leaf constant stored in `v.i`.
        if within_bound(bound, unsafe { item.v.i }) {
            // SAFETY: `m < n`.
            unsafe { *kept.add(m) = *item };
            m += 1;
        }
    }
    Ok(commit_narrowed_vals(list, kept, m, n))
}

pub(crate) fn narrow_lists(
    k: &CColKeys,
    preds: &mut [SiftColPred],
) -> Result<bool, sift_host::SiftError> {
    let n = preds.len();
    for i in 0..n {
        let col = preds[i].col;
        if col < 0 {
            continue;
        }
        // SAFETY: `col < k.ndefs` and `k.defs` is valid.
        let def = unsafe { &*k.defs.add(col as usize) };
        // SAFETY: pure lookup predicate check.
        if !unsafe {
            sift_col_wbuf_lookup_ok(ptr::from_ref(def).cast(), (&raw const preds[i]).cast())
        } {
            continue;
        }
        for j in 0..n {
            if i == j || preds[j].col != col {
                continue;
            }
            let other = preds[j];
            // SAFETY: pure lookup predicate check.
            if unsafe {
                sift_col_wbuf_lookup_ok(ptr::from_ref(def).cast(), (&raw const other).cast())
            } && !common_constants(def, &mut preds[i], &other)?
            {
                return Ok(false);
            }
            let is_bound = matches!(
                other.op,
                SIFT_COLOP_LT | SIFT_COLOP_LE | SIFT_COLOP_GT | SIFT_COLOP_GE
            );
            if is_bound
                && other.nvals == 1
                && def.col_type != SIFT_COLT_TEXT
                && def.col_type != SIFT_COLT_UUID
                && !bounded_constants(&mut preds[i], &other)?
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) fn def_is_present(def: &SiftColDef) -> bool {
    if def.path.is_null() {
        return false;
    }
    // SAFETY: `def.path` is a valid C string.
    let bytes = unsafe { core::ffi::CStr::from_ptr(def.path) }.to_bytes();
    bytes.len() > 8 && bytes.ends_with(b"#present")
}

pub(crate) use crate::r3_col_ffi::pg_prim::sift_cpg_pfree as sift_r3_pred_pfree;
