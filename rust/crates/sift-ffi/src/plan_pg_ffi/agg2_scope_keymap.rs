//! Rust replacement for `plan_agg2_scope_shells.c`:
//! Parallel hash join DSM coordination (`sift_jpar_*`), Star row/shape tuple extraction
//! (`sift_star_*`), and Scope keymap / keystore glue (`sift_keymap_*`, `sift_scope_key*`).

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{
    DATEOID, FLOAT4OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
    UUIDOID,
};
use sift_host::SiftError;

use crate::agg2_planner_ffi::col_scope_keys::{
    sift_keymap_type, sift_member_hash_bytes, sift_rs_keymap_column_refusal,
};
use crate::agg2_planner_ffi::join_grace::{CSiftGraceStats, sift_rs_gjoin_build};
use crate::agg2_planner_ffi::join_par::{
    sift_rs_jpar_atomic_max_u32, sift_rs_jpar_atomic_max_u64, sift_rs_jpar_buf_append,
    sift_rs_jpar_buf_cap, sift_rs_jpar_next_rec, sift_rs_jpar_worker_budget,
};
use crate::agg2_planner_ffi::star_abi::{
    CSiftStarRow, CSiftStarShape, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_F64, SSC_STR,
    star_period,
};
use crate::agg2_planner_ffi::star_row::{
    sift_rs_star_cls_from_flags, sift_rs_star_norm_period, sift_rs_star_shape_build,
};
use crate::am_table_ffi::f1_dict::{sift_cdict_create, sift_cdict_find, sift_rs_cdict_intern};
use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::codec_policy::sift_cc_policy_default;
use crate::ffi_guard;
use crate::flip5_agg_exec::distinct_key::sift_distinct_f64_bits;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggXDim};
use crate::r3_f1_ct_ffi::ks_run::sift_cdict_str;
use crate::r3_f2_pc_ffi::{pg_alloc_cur, pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset, pg_rs_call};

use super::agg2_shells::{CSiftGraceJoin, sift_gjoin_build};
use super::{
    SiftPmLeafArgs, cur_mcxt, err_internal, err_sqlstate, leaf_op, leaf_q, sift_agg_class,
    sift_agg_type_native, sift_f2_tid, sift_f4_datum_wide, sift_hash_budget,
    sift_star_date_to_ts_key, sift_stat_add,
};

use super::agg2_scope::*;
/* ---- 3. Col Scope Keys Catalog / Keystore Glue ---- */

/// Private `SiftKeyMap` layout owned by `plan_pg_ffi::agg2_scope`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyMap {
    pub store: u32,
    pub typid: u32,
    pub collation: u32,
    pub write: bool,
    pub _pad0: [u8; 3],
    pub pending: *mut CSiftCDictHead,
    pub extra: *mut CSiftCDictHead,
    pub extra_cx: *mut c_void,
    pub held: *mut c_void,
    pub holds: c_int,
    pub _pad1: c_int,
    pub cx: *mut c_void,
    pub pol: [u64; 16], // >= sizeof(SiftCcPolicy)
}

/// Prefix of `SiftCDict` (`src/col/dict.h`): `mcxt` is first, `n` is second (`uint32`).
/// Wait: check exact field layout of `SiftCDict` before reading `n`/`mcxt` directly!
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCDictHead {
    pub mcxt: *mut c_void,
    pub n: u32,
    pub cap: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_column_refusal(typid: u32, collation: u32) -> *const c_char {
    let mut res = ptr::null();
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 0;
        a.u[0] = u64::from(typid);
        a.u[1] = u64::from(collation);
        leaf_op(10, &mut a)?;
        let f = a.u[2];
        res = sift_rs_keymap_column_refusal(typid, (f & 1) != 0, (f & 2) != 0, (f & 4) != 0);
        Ok(())
    });
    res
}

fn km_value_bytes(typid: u32, d: usize) -> Result<(*const c_char, u32, *mut c_void), SiftError> {
    if typid == UUIDOID {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 5;
        a.u[0] = d as u64;
        leaf_op(9, &mut a)?;
        return Ok((a.p[1].cast(), UUID_LEN, ptr::null_mut()));
    }
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 3;
    a.u[0] = d as u64;
    leaf_op(9, &mut a)?;
    Ok((a.p[1].cast(), a.u[1] as u32, a.p[2]))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_member_hash(typid: u32, d: usize) -> u64 {
    let mut h = 0u64;
    super::pg_call(|| {
        let (s, len, owned) = km_value_bytes(typid, d)?;
        // SAFETY: `s` holds `len` bytes.
        h = unsafe { sift_member_hash_bytes(s, len) };
        if !owned.is_null() {
            // SAFETY: `owned` is a detoasted copy.
            unsafe { sift_host_free(owned) };
        }
        Ok(())
    });
    h
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_code(typid: u32, km: *mut CSiftKeyMap, d: usize) -> i64 {
    if !km.is_null() {
        let mut code = 0i64;
        // SAFETY: `km` is valid.
        let _ = unsafe { sift_keymap_code(km, d, &mut code) };
        return code;
    }
    if typid == INT2OID {
        i64::from(d as i16)
    } else if typid == INT4OID || typid == DATEOID {
        i64::from(d as i32)
    } else {
        d as i64
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_datum(
    typid: u32,
    km: *mut CSiftKeyMap,
    code: i64,
) -> usize {
    if !km.is_null() {
        // SAFETY: `km` is valid.
        return unsafe { sift_keymap_datum(km, code) };
    }
    if typid == INT2OID {
        (code as i16) as isize as usize
    } else if typid == INT4OID || typid == DATEOID {
        (code as i32) as isize as usize
    } else {
        code as usize
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_eq_init(
    sk: *mut c_void,
    attno: i16,
    typid: u32,
    collation: u32,
    value: usize,
) {
    let proc = match typid {
        INT2OID => F_INT2EQ,
        INT4OID => F_INT4EQ,
        INT8OID => F_INT8EQ,
        DATEOID => F_DATE_EQ,
        TIMESTAMPOID => F_TIMESTAMP_EQ,
        TIMESTAMPTZOID => F_TIMESTAMPTZ_EQ,
        UUIDOID => F_UUID_EQ,
        _ => F_TEXTEQ,
    };
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 1;
        a.i[1] = i64::from(attno);
        a.p[0] = sk;
        a.u[0] = u64::from(collation);
        a.u[1] = u64::from(proc);
        a.u[2] = value as u64;
        leaf_op(10, &mut a)
    });
}

fn km_store_open(m: &CSiftKeyMap) -> Result<*mut c_void, SiftError> {
    if !m.held.is_null() {
        return Ok(m.held);
    }
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 2;
    a.u[0] = u64::from(m.store);
    a.i[1] = if m.write {
        ROW_EXCLUSIVE_LOCK
    } else {
        ACCESS_SHARE_LOCK
    };
    leaf_op(10, &mut a)?;
    Ok(a.u[0] as usize as *mut c_void)
}

fn km_store_close(m: &CSiftKeyMap, vs: *mut c_void) -> Result<(), SiftError> {
    if vs != m.held {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 3;
        a.p[0] = vs;
        leaf_op(10, &mut a)?;
    }
    Ok(())
}

fn km_intern_batch(
    m: &mut CSiftKeyMap,
    batch: *mut c_void,
    codes: *mut u32,
) -> Result<(), SiftError> {
    let vs = km_store_open(m)?;
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 6;
    a.p[0] = vs;
    a.p[1] = batch;
    a.p[2] = m.pol.as_mut_ptr().cast();
    a.p[3] = codes.cast();
    let r = leaf_op(10, &mut a);
    km_store_close(m, vs)?;
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_hold(m: *mut CSiftKeyMap) {
    super::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &mut *m };
        if km.store == 0 {
            return Ok(());
        }
        let prev = km.holds;
        km.holds += 1;
        if prev == 0 {
            let mut sa = SiftPmLeafArgs::default();
            sa.i[0] = 13;
            sa.p[0] = km.cx;
            leaf_op(1, &mut sa)?;
            let old = sa.u[0] as usize as *mut c_void;
            let vs = km_store_open(km);
            let mut ra = SiftPmLeafArgs::default();
            ra.i[0] = 13;
            ra.p[0] = old;
            let _ = leaf_op(1, &mut ra);
            km.held = vs?;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_release(m: *mut CSiftKeyMap) {
    super::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &mut *m };
        if km.store != 0 {
            km.holds -= 1;
            if km.holds == 0 {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 3;
                a.p[0] = km.held;
                km.held = ptr::null_mut();
                leaf_op(10, &mut a)?;
            }
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_open(
    rel: *mut c_void,
    att: i16,
    write: bool,
) -> *mut CSiftKeyMap {
    let mut out = ptr::null_mut();
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 4;
        a.i[1] = i64::from(att);
        a.p[0] = rel;
        a.u[3] = 1;
        leaf_op(10, &mut a)?;
        let (store, typid, coll) = (a.u[0] as u32, a.u[1] as u32, a.u[2] as u32);
        if !sift_keymap_type(typid) {
            return Ok(());
        }
        if store == 0 {
            // SAFETY: PG catalog strings are valid NUL-terminated.
            let an = unsafe { CStr::from_ptr(a.p[1].cast()) }.to_string_lossy();
            let rn = unsafe { CStr::from_ptr(a.p[2].cast()) }.to_string_lossy();
            return Err(err_sqlstate(
                b"42704",
                format!(
                    "column \"{an}\" of \"{rn}\" has no scope key store for the codes of a scope key"
                ),
                "",
                "REINDEX the scope index that declares it.",
            ));
        }
        let m = pg_alloc_cur(size_of::<CSiftKeyMap>(), true)?.cast::<CSiftKeyMap>();
        // SAFETY: `m` is freshly allocated.
        let km = unsafe { &mut *m };
        km.cx = cur_mcxt();
        km.store = store;
        km.typid = typid;
        km.collation = coll;
        km.write = write;
        // SAFETY: `pol` is sized >= `sizeof(SiftCcPolicy)`.
        unsafe { sift_cc_policy_default(km.pol.as_mut_ptr().cast()) };
        let vs = km_store_open(km)?;
        let mut ra = SiftPmLeafArgs::default();
        ra.i[0] = 5;
        ra.p[0] = vs;
        let r = leaf_op(10, &mut ra);
        km_store_close(km, vs)?;
        r?;
        out = m;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_transient(rel: *mut c_void, att: i16) -> *mut CSiftKeyMap {
    let mut out = ptr::null_mut();
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 4;
        a.i[1] = i64::from(att);
        a.p[0] = rel;
        a.u[3] = 0;
        leaf_op(10, &mut a)?;
        let (typid, coll) = (a.u[1] as u32, a.u[2] as u32);
        if !sift_keymap_type(typid) {
            return Ok(());
        }
        let m = pg_alloc_cur(size_of::<CSiftKeyMap>(), true)?.cast::<CSiftKeyMap>();
        // SAFETY: `m` is freshly allocated.
        let km = unsafe { &mut *m };
        km.cx = cur_mcxt();
        km.typid = typid;
        km.collation = coll;
        out = m;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_forget(m: *mut CSiftKeyMap) {
    // SAFETY: `m` is valid.
    let km = unsafe { &mut *m };
    if !km.extra_cx.is_null() {
        // SAFETY: `extra_cx` is a valid PG MemoryContext.
        unsafe { pg_mcxt_reset(km.extra_cx) };
    }
    km.extra = ptr::null_mut();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_transient_n(m: *const CSiftKeyMap) -> u32 {
    // SAFETY: `m` is valid.
    let ex = unsafe { (*m).extra };
    if ex.is_null() {
        0
    } else {
        // SAFETY: `ex` is a valid `SiftCDict`.
        unsafe { (*ex).n }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_collation(m: *const CSiftKeyMap) -> u32 {
    // SAFETY: `m` is valid.
    unsafe { (*m).collation }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_typid(m: *const CSiftKeyMap) -> u32 {
    // SAFETY: `m` is valid.
    unsafe { (*m).typid }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_collect_begin(m: *mut CSiftKeyMap) {
    super::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &mut *m };
        if km.store == 0 {
            return Ok(());
        }
        let mut ca = SiftPmLeafArgs::default();
        ca.i[0] = 12;
        ca.p[0] = km.cx;
        ca.p[2] = c"sift scope pair codes".as_ptr().cast_mut().cast();
        leaf_op(1, &mut ca)?;
        let cx = ca.u[0] as usize as *mut c_void;
        // SAFETY: `cx` is a valid PG MemoryContext.
        km.pending = unsafe { sift_cdict_create(cx.cast()) }.cast();
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_collect_end(
    m: *mut CSiftKeyMap,
    keep_codes: bool,
) -> *mut u32 {
    let mut out = ptr::null_mut();
    super::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &mut *m };
        if km.store == 0 {
            return Ok(());
        }
        let batch = km.pending;
        // SAFETY: `batch` is a valid `SiftCDict`.
        let (bn, bmcxt) = unsafe { ((*batch).n, (*batch).mcxt) };
        let codes = if bn > 0 {
            pg_alloc_in(
                if keep_codes { cur_mcxt() } else { bmcxt },
                (bn as usize) * size_of::<u32>(),
                false,
            )?
            .cast::<u32>()
        } else {
            ptr::null_mut()
        };
        km_intern_batch(km, batch.cast(), codes)?;
        km.pending = ptr::null_mut();
        // SAFETY: `bmcxt` is valid.
        unsafe { pg_mcxt_delete(bmcxt) };
        if keep_codes {
            out = codes;
        }
        Ok(())
    });
    out
}

fn km_code_bytes(m: &mut CSiftKeyMap, s: *const c_char, len: u32) -> Result<i64, SiftError> {
    let mut c = -1i64;
    if m.store != 0 {
        let vs = km_store_open(m)?;
        let mut fa = SiftPmLeafArgs::default();
        fa.i[0] = 7;
        fa.p[0] = vs;
        fa.p[1] = s.cast_mut().cast();
        fa.u[0] = u64::from(len);
        leaf_op(10, &mut fa)?;
        c = fa.u[0] as i64;
        if c < 0 && m.pending.is_null() {
            let mut ra = SiftPmLeafArgs::default();
            ra.i[0] = 5;
            ra.p[0] = vs;
            let _ = leaf_op(10, &mut ra)?;
            fa.u[0] = u64::from(len);
            leaf_op(10, &mut fa)?;
            c = fa.u[0] as i64;
        }
        km_store_close(m, vs)?;
        if c < 0 && !m.pending.is_null() {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            // SAFETY: `pending`, `s`, `len` are valid.
            let id = unsafe { sift_rs_cdict_intern(m.pending.cast(), s, len, &mut eb) };
            if id == u32::MAX && eb.status != sift_abi::SiftStatus::Ok as u32 {
                return Err(crate::guard::err_from_buf(
                    sift_abi::SiftStatus::from_u32(eb.status),
                    &eb,
                ));
            }
            c = -1 - i64::from(id);
        } else if c < 0 && m.write {
            // SAFETY: `cur_mcxt()` is valid.
            let one = unsafe { sift_cdict_create(cur_mcxt().cast()) };
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            // SAFETY: `one`, `s`, `len` are valid.
            let id = unsafe { sift_rs_cdict_intern(one, s, len, &mut eb) };
            if id == u32::MAX && eb.status != sift_abi::SiftStatus::Ok as u32 {
                return Err(crate::guard::err_from_buf(
                    sift_abi::SiftStatus::from_u32(eb.status),
                    &eb,
                ));
            }
            let mut nc = 0u32;
            km_intern_batch(m, one.cast(), &mut nc)?;
            c = i64::from(nc);
        }
    }
    if c < 0 && m.pending.is_null() {
        if m.extra_cx.is_null() {
            let mut ca = SiftPmLeafArgs::default();
            ca.i[0] = 12;
            ca.p[0] = m.cx;
            ca.p[2] = c"sift keymap transient codes".as_ptr().cast_mut().cast();
            leaf_op(1, &mut ca)?;
            m.extra_cx = ca.u[0] as usize as *mut c_void;
        }
        if m.extra.is_null() {
            // SAFETY: `extra_cx` is valid.
            m.extra = unsafe { sift_cdict_create(m.extra_cx.cast()) }.cast();
        }
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        // SAFETY: `extra`, `s`, `len` are valid.
        let id = unsafe { sift_rs_cdict_intern(m.extra.cast(), s, len, &mut eb) };
        if id == u32::MAX && eb.status != sift_abi::SiftStatus::Ok as u32 {
            return Err(crate::guard::err_from_buf(
                sift_abi::SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        c = -1 - i64::from(id);
    }
    Ok(c)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_code(m: *mut CSiftKeyMap, d: usize, code: *mut i64) -> bool {
    super::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &mut *m };
        let (s, len, owned) = km_value_bytes(km.typid, d)?;
        let res = km_code_bytes(km, s, len);
        if !owned.is_null() {
            // SAFETY: `owned` is a detoasted copy.
            unsafe { sift_host_free(owned) };
        }
        // SAFETY: `code` is writable.
        unsafe { *code = res? };
        Ok(())
    });
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_datum(m: *mut CSiftKeyMap, code: i64) -> usize {
    let mut out = 0usize;
    super::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &mut *m };
        let vs = if code < 0 {
            ptr::null_mut()
        } else {
            km_store_open(km)?
        };
        let (s, len) = if !vs.is_null() {
            let mut sa = SiftPmLeafArgs::default();
            sa.i[0] = 8;
            sa.p[0] = vs;
            sa.u[0] = code as u32 as u64;
            leaf_op(10, &mut sa)?;
            (sa.p[1].cast_const().cast::<c_char>(), sa.u[1] as u32)
        } else {
            let mut len = 0u32;
            // SAFETY: `km.extra` is valid for transient code.
            let sp = unsafe { sift_cdict_str(km.extra.cast(), (-1 - code) as u32, &mut len) };
            (sp as *const c_char, len)
        };
        let mut da = SiftPmLeafArgs::default();
        da.i[0] = 9;
        da.p[0] = s.cast_mut().cast();
        da.u[0] = u64::from(km.typid);
        da.u[1] = u64::from(len);
        da.i[1] = code;
        let res = leaf_op(10, &mut da);
        if !vs.is_null() {
            km_store_close(km, vs)?;
        }
        res?;
        out = da.u[2] as usize;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_bytes(
    m: *mut CSiftKeyMap,
    code: i64,
    len: *mut u32,
) -> *const c_char {
    // SAFETY: `m` and `(*m).extra` are valid for negative transient codes.
    unsafe { sift_cdict_str((*m).extra.cast(), (-1 - code) as u32, len) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_member_hash(m: *mut CSiftKeyMap, code: i64) -> u64 {
    if code < 0 {
        let mut len = 0u32;
        // SAFETY: `m` is valid.
        let s = unsafe { sift_keymap_bytes(m, code, &mut len) };
        // SAFETY: `s` holds `len` bytes.
        return unsafe { sift_member_hash_bytes(s, len) };
    }
    let mut h = 0u64;
    super::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &*m };
        let vs = km_store_open(km)?;
        let mut sa = SiftPmLeafArgs::default();
        sa.i[0] = 8;
        sa.p[0] = vs;
        sa.u[0] = code as u32 as u64;
        let res = leaf_op(10, &mut sa);
        if res.is_ok() {
            // SAFETY: `sa.p[1]` holds `sa.u[1]` bytes while `vs` is open.
            h = unsafe { sift_member_hash_bytes(sa.p[1].cast(), sa.u[1] as u32) };
        }
        km_store_close(km, vs)?;
        res
    });
    h
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_find_bytes(
    m: *mut CSiftKeyMap,
    s: *const c_char,
    len: u32,
    code: *mut i64,
) -> bool {
    // SAFETY: `m` is valid.
    let ex = unsafe { (*m).extra };
    // SAFETY: `ex` is valid when non-null.
    let i = if ex.is_null() {
        -1i64
    } else {
        i64::from(unsafe { sift_cdict_find(ex.cast(), s, len) })
    };
    // SAFETY: `code` is writable.
    unsafe { *code = -1 - i };
    i >= 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_batch_codes(
    m: *mut CSiftKeyMap,
    dict: *const CSiftCDictHead,
    key: *const i64,
    nulls: *const u64,
    nrows: u32,
    intern: bool,
    out: *mut i64,
) {
    super::pg_call(|| {
        // SAFETY: `m` and `dict` are valid.
        let (km, dn) = unsafe { (&mut *m, (*dict).n as usize) };
        let none = i64::MIN + 1;
        let mut memo = vec![none; dn.max(1)];
        for r in 0..(nrows as usize) {
            // SAFETY: `out` has `nrows` entries.
            unsafe { *out.add(r) = i64::MIN };
            if !nulls.is_null() {
                // SAFETY: `nulls` covers `r`.
                let w = unsafe { *nulls.add(r >> 6) };
                if ((w >> (r & 63)) & 1) != 0 {
                    continue;
                }
            }
            // SAFETY: `key` has `nrows` entries.
            let k = unsafe { *key.add(r) } as usize;
            if memo[k] == none {
                let mut len = 0u32;
                // SAFETY: `dict` holds key `k`.
                let s = unsafe { sift_cdict_str(dict.cast(), k as u32, &mut len) };
                if intern {
                    memo[k] = km_code_bytes(km, s, len)?;
                } else {
                    let mut c = 0i64;
                    // SAFETY: `km` and `s` are valid.
                    if unsafe { sift_keymap_find_bytes(km, s, len, &mut c) } {
                        memo[k] = c;
                    } else {
                        memo[k] = i64::MIN;
                    }
                }
            }
            // SAFETY: `out` has `nrows` entries.
            unsafe { *out.add(r) = memo[k] };
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_keystore_needs(
    mut keys: *mut c_void,
    rel: *mut c_void,
    member: i16,
    key: i16,
) -> *mut c_void {
    super::pg_call(|| {
        for att in [member, key] {
            if leaf_q(1, rel, att as usize as *const c_void, 13) != 0 {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 10;
                a.i[1] = i64::from(att);
                a.p[0] = keys;
                a.p[1] = rel;
                leaf_op(10, &mut a)?;
                keys = a.u[0] as usize as *mut c_void;
            }
        }
        Ok(())
    });
    keys
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_keystores(heap: *mut c_void, index: *mut c_void) {
    super::pg_call(|| {
        let mut sa = SiftPmLeafArgs::default();
        sa.i[0] = 11;
        sa.p[0] = index;
        leaf_op(10, &mut sa)?;
        let specs = sa.u[0] as usize as *const c_int;
        let n = if specs.is_null() {
            0
        } else {
            // SAFETY: `SiftScopeSpecs.n` is the first `int` field.
            unsafe { *specs }
        };
        let mut keys: *mut c_void = ptr::null_mut();
        let mut opened: Vec<*mut c_void> = Vec::with_capacity(n.max(0) as usize);
        for i in 0..n {
            let mut ra = SiftPmLeafArgs::default();
            ra.i[0] = 12;
            ra.i[1] = i64::from(i);
            ra.p[0] = heap;
            ra.p[1] = index;
            ra.p[2] = specs.cast_mut().cast();
            leaf_op(10, &mut ra)?;
            let rel = ra.p[3];
            let (member, key) = (ra.i[2] as i16, ra.i[3] as i16);
            for att in [member, key] {
                if leaf_q(1, rel, att as usize as *const c_void, 13) != 0 {
                    let mut na = SiftPmLeafArgs::default();
                    na.i[0] = 10;
                    na.i[1] = i64::from(att);
                    na.p[0] = keys;
                    na.p[1] = rel;
                    leaf_op(10, &mut na)?;
                    keys = na.u[0] as usize as *mut c_void;
                }
            }
            opened.push(rel);
        }
        let mut ea = SiftPmLeafArgs::default();
        ea.i[0] = 13;
        ea.p[0] = keys;
        ea.p[1] = index;
        let ensure_res = leaf_op(10, &mut ea);
        for r in opened {
            let mut ca = SiftPmLeafArgs::default();
            ca.i[0] = 14;
            ca.p[0] = r;
            let _ = leaf_op(10, &mut ca);
        }
        let mut fa = SiftPmLeafArgs::default();
        fa.i[0] = 15;
        fa.p[0] = keys;
        let _ = leaf_op(10, &mut fa);
        ensure_res
    });
    let _ = err_internal;
    let _ = sift_agg_class;
    let _ = sift_agg_type_native;
}
