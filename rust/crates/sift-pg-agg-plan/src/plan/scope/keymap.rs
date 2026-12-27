//! Rust replacement for `plan_agg2_scope_shells.c`:
//! Parallel hash join DSM coordination (`sift_jpar_*`), Star row/shape tuple extraction
//! (`sift_star_*`), and Scope keymap / keystore glue (`sift_keymap_*`, `sift_scope_key*`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID};
use sift_host::SiftError;

use crate::c::sift_host_free;
use crate::hooks::sift_cc_policy_default;
use crate::hooks::{pg_alloc_cur, pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset};
use crate::hooks::{sift_cdict_create, sift_cdict_find, sift_rs_cdict_intern};
use crate::plan::scope::col_keys::{
    sift_keymap_type, sift_member_hash_bytes, sift_rs_keymap_column_refusal,
};
use sift_pg_table::col::dict_order::sift_cdict_str;

use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::support::cur_mcxt;
use crate::plan::bridge::support::err_internal;
use crate::plan::bridge::support::err_sqlstate;
use crate::plan::bridge::support::leaf_q;
use crate::plan::bridge::support::sift_agg_class;
use crate::plan::node::datum::sift_agg_type_native;

use crate::plan::scope::scan_shell::*;
/* ---- 3. Col Scope Keys Catalog / Keystore Glue ---- */

pub use sift_pg_base::abi::engine::{CSiftCDictHead, CSiftKeyMap};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_column_refusal(typid: u32, collation: u32) -> *const c_char {
    let mut res = ptr::null();
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::ConnIntegerType::default();

        a.value0 = u64::from(typid);
        a.value1 = u64::from(collation);
        a.execute()?;
        let f = a.value2;
        res = sift_rs_keymap_column_refusal(typid, (f & 1) != 0, (f & 2) != 0, (f & 4) != 0);
        Ok(())
    });
    res
}

fn km_value_bytes(typid: u32, d: usize) -> Result<(*const c_char, u32, *mut c_void), SiftError> {
    if typid == UUIDOID {
        let mut a = planner::DatumGetUuidp::default();

        a.value0 = d as u64;
        a.execute()?;
        return Ok((a.arg1.cast(), UUID_LEN, ptr::null_mut()));
    }
    let mut a = planner::PgDetoastDatumPacked::default();

    a.value0 = d as u64;
    a.execute()?;
    Ok((a.arg1.cast(), a.value1 as u32, a.arg2))
}

pub unsafe extern "C" fn sift_member_hash(typid: u32, d: usize) -> u64 {
    let mut h = 0u64;
    crate::plan::bridge::support::pg_call(|| {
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
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::ScanKeyEntryInitialize::default();

        a.number1 = i64::from(attno);
        a.arg0 = sk;
        a.value0 = u64::from(collation);
        a.value1 = u64::from(proc);
        a.value2 = value as u64;
        a.execute()
    });
}

fn km_store_open(m: &CSiftKeyMap) -> Result<*mut c_void, SiftError> {
    if !m.held.is_null() {
        return Ok(m.held);
    }
    let mut a = planner::KeystoreOpen::default();

    a.value0 = u64::from(m.store);
    a.number1 = if m.write {
        ROW_EXCLUSIVE_LOCK
    } else {
        ACCESS_SHARE_LOCK
    };
    a.execute()?;
    Ok(a.value0 as usize as *mut c_void)
}

fn km_store_close(m: &CSiftKeyMap, vs: *mut c_void) -> Result<(), SiftError> {
    if vs != m.held {
        let mut a = planner::KeystoreClose::default();

        a.arg0 = vs;
        a.execute()?;
    }
    Ok(())
}

fn km_intern_batch(
    m: &mut CSiftKeyMap,
    batch: *mut c_void,
    codes: *mut u32,
) -> Result<(), SiftError> {
    let vs = km_store_open(m)?;
    let mut a = planner::KeystoreIntern::default();

    a.arg0 = vs;
    a.arg1 = batch;
    a.arg2 = m.pol.as_mut_ptr().cast();
    a.arg3 = codes.cast();
    let r = a.execute();
    km_store_close(m, vs)?;
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_hold(m: *mut CSiftKeyMap) {
    crate::plan::bridge::support::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &mut *m };
        if km.store == 0 {
            return Ok(());
        }
        let prev = km.holds;
        km.holds += 1;
        if prev == 0 {
            let mut sa = planner::MemoryContextSwitchTo::default();

            sa.arg0 = km.cx;
            sa.execute()?;
            let old = sa.value0 as usize as *mut c_void;
            let vs = km_store_open(km);
            let mut ra = planner::MemoryContextSwitchTo::default();

            ra.arg0 = old;
            let _ = ra.execute();
            km.held = vs?;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_release(m: *mut CSiftKeyMap) {
    crate::plan::bridge::support::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &mut *m };
        if km.store != 0 {
            km.holds -= 1;
            if km.holds == 0 {
                let mut a = planner::KeystoreClose::default();

                a.arg0 = km.held;
                km.held = ptr::null_mut();
                a.execute()?;
            }
        }
        Ok(())
    });
}

pub unsafe extern "C" fn sift_keymap_open(
    rel: *mut c_void,
    att: i16,
    write: bool,
) -> *mut CSiftKeyMap {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut out = ptr::null_mut();
        crate::plan::bridge::support::pg_call(|| {
            let mut a = planner::KeystoreFind::default();

            a.number1 = i64::from(att);
            a.arg0 = rel;
            a.value3 = 1;
            a.execute()?;
            let (store, typid, coll) = (a.value0 as u32, a.value1 as u32, a.value2 as u32);
            if !sift_keymap_type(typid) {
                return Ok(());
            }
            if store == 0 {
                let an = CStr::from_ptr(a.arg1.cast()).to_string_lossy();
                let rn = CStr::from_ptr(a.arg2.cast()).to_string_lossy();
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
            let km = &mut *m;
            km.cx = cur_mcxt().cast();
            km.store = store;
            km.typid = typid;
            km.collation = coll;
            km.write = write;
            sift_cc_policy_default(km.pol.as_mut_ptr().cast());
            let vs = km_store_open(km)?;
            let mut ra = planner::KeystoreRefresh::default();

            ra.arg0 = vs;
            let r = ra.execute();
            km_store_close(km, vs)?;
            r?;
            out = m;
            Ok(())
        });
        out
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_transient(rel: *mut c_void, att: i16) -> *mut CSiftKeyMap {
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::KeystoreFind::default();

        a.number1 = i64::from(att);
        a.arg0 = rel;
        a.value3 = 0;
        a.execute()?;
        let (typid, coll) = (a.value1 as u32, a.value2 as u32);
        if !sift_keymap_type(typid) {
            return Ok(());
        }
        let m = pg_alloc_cur(size_of::<CSiftKeyMap>(), true)?.cast::<CSiftKeyMap>();
        // SAFETY: `m` is freshly allocated.
        let km = unsafe { &mut *m };
        km.cx = cur_mcxt().cast();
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

pub unsafe fn sift_keymap_transient_n(m: *const CSiftKeyMap) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ex = (*m).extra;
        if ex.is_null() { 0 } else { (*ex).n }
    }
}

pub unsafe extern "C" fn sift_keymap_collation(m: *const CSiftKeyMap) -> u32 {
    // SAFETY: `m` is valid.
    unsafe { (*m).collation }
}

pub unsafe extern "C" fn sift_keymap_typid(m: *const CSiftKeyMap) -> u32 {
    // SAFETY: `m` is valid.
    unsafe { (*m).typid }
}

pub unsafe extern "C" fn sift_keymap_collect_begin(m: *mut CSiftKeyMap) {
    crate::plan::bridge::support::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &mut *m };
        if km.store == 0 {
            return Ok(());
        }
        let mut ca = planner::MemAllocsetCreate::default();

        ca.arg0 = km.cx;
        ca.arg2 = c"sift scope pair codes".as_ptr().cast_mut().cast();
        ca.execute()?;
        let cx = ca.value0 as usize as *mut c_void;
        // SAFETY: `cx` is a valid PG MemoryContext.
        km.pending = unsafe { sift_cdict_create(cx.cast()) }.cast();
        Ok(())
    });
}

pub unsafe extern "C" fn sift_keymap_collect_end(
    m: *mut CSiftKeyMap,
    keep_codes: bool,
) -> *mut u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut out = ptr::null_mut();
        crate::plan::bridge::support::pg_call(|| {
            let km = &mut *m;
            if km.store == 0 {
                return Ok(());
            }
            let batch = km.pending;
            let (bn, bmcxt) = ((*batch).n, (*batch).mcxt);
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
            pg_mcxt_delete(bmcxt);
            if keep_codes {
                out = codes;
            }
            Ok(())
        });
        out
    }
}

fn km_code_bytes(m: &mut CSiftKeyMap, s: *const c_char, len: u32) -> Result<i64, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut c = -1i64;
        if m.store != 0 {
            let vs = km_store_open(m)?;
            let mut fa = planner::KeystoreFindCode::default();

            fa.arg0 = vs;
            fa.arg1 = s.cast_mut().cast();
            fa.value0 = u64::from(len);
            fa.execute()?;
            c = fa.value0 as i64;
            if c < 0 && m.pending.is_null() {
                let mut ra = planner::KeystoreRefresh::default();

                ra.arg0 = vs;
                let _ = ra.execute()?;
                fa.value0 = u64::from(len);
                fa.execute()?;
                c = fa.value0 as i64;
            }
            km_store_close(m, vs)?;
            if c < 0 && !m.pending.is_null() {
                let mut eb = sift_abi::SiftErrBuf::zeroed();
                let id = sift_rs_cdict_intern(m.pending.cast(), s, len, &mut eb);
                if id == u32::MAX && eb.status != sift_abi::SiftStatus::Ok as u32 {
                    return Err(crate::guard::err_from_buf(
                        sift_abi::SiftStatus::from_u32(eb.status),
                        &eb,
                    ));
                }
                c = -1 - i64::from(id);
            } else if c < 0 && m.write {
                let one = sift_cdict_create(cur_mcxt());
                let mut eb = sift_abi::SiftErrBuf::zeroed();
                let id = sift_rs_cdict_intern(one, s, len, &mut eb);
                if id == u32::MAX && eb.status != sift_abi::SiftStatus::Ok as u32 {
                    return Err(crate::guard::err_from_buf(
                        sift_abi::SiftStatus::from_u32(eb.status),
                        &eb,
                    ));
                }
                let mut nc = 0u32;
                km_intern_batch(m, one, &mut nc)?;
                c = i64::from(nc);
            }
        }
        if c < 0 && m.pending.is_null() {
            if m.extra_cx.is_null() {
                let mut ca = planner::MemAllocsetCreate::default();

                ca.arg0 = m.cx;
                ca.arg2 = c"sift keymap transient codes".as_ptr().cast_mut().cast();
                ca.execute()?;
                m.extra_cx = ca.value0 as usize as *mut sift_abi::HostMemCtx;
            }
            if m.extra.is_null() {
                m.extra = sift_cdict_create(m.extra_cx).cast();
            }
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let id = sift_rs_cdict_intern(m.extra.cast(), s, len, &mut eb);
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
}

pub unsafe extern "C" fn sift_keymap_code(m: *mut CSiftKeyMap, d: usize, code: *mut i64) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        crate::plan::bridge::support::pg_call(|| {
            let km = &mut *m;
            let (s, len, owned) = km_value_bytes(km.typid, d)?;
            let res = km_code_bytes(km, s, len);
            sift_pg_base::guard::free_opt(owned);
            *code = res?;
            Ok(())
        });
        true
    }
}

pub unsafe extern "C" fn sift_keymap_datum(m: *mut CSiftKeyMap, code: i64) -> usize {
    let mut out = 0usize;
    crate::plan::bridge::support::pg_call(|| {
        // SAFETY: `m` is valid.
        let km = unsafe { &mut *m };
        let vs = if code < 0 {
            ptr::null_mut()
        } else {
            km_store_open(km)?
        };
        let (s, len) = if !vs.is_null() {
            let mut sa = planner::KeystoreString::default();

            sa.arg0 = vs;
            sa.value0 = code as u32 as u64;
            sa.execute()?;
            (sa.arg1.cast_const().cast::<c_char>(), sa.value1 as u32)
        } else {
            let mut len = 0u32;
            // SAFETY: `km.extra` is valid for transient code.
            let sp = unsafe { sift_cdict_str(km.extra.cast(), (-1 - code) as u32, &mut len) };
            (sp as *const c_char, len)
        };
        let mut da = planner::SiftDamageOtherData::default();

        da.arg0 = s.cast_mut().cast();
        da.value0 = u64::from(km.typid);
        da.value1 = u64::from(len);
        da.number1 = code;
        let res = da.execute();
        if !vs.is_null() {
            km_store_close(km, vs)?;
        }
        res?;
        out = da.value2 as usize;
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

pub unsafe extern "C" fn sift_keymap_member_hash(m: *mut CSiftKeyMap, code: i64) -> u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if code < 0 {
            let mut len = 0u32;
            let s = sift_keymap_bytes(m, code, &mut len);
            return sift_member_hash_bytes(s, len);
        }
        let mut h = 0u64;
        crate::plan::bridge::support::pg_call(|| {
            let km = &*m;
            let vs = km_store_open(km)?;
            let mut sa = planner::KeystoreString::default();

            sa.arg0 = vs;
            sa.value0 = code as u32 as u64;
            let res = sa.execute();
            if res.is_ok() {
                h = sift_member_hash_bytes(sa.arg1.cast(), sa.value1 as u32);
            }
            km_store_close(km, vs)?;
            res
        });
        h
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keymap_find_bytes(
    m: *mut CSiftKeyMap,
    s: *const c_char,
    len: u32,
    code: *mut i64,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ex = (*m).extra;
        let i = if ex.is_null() {
            -1i64
        } else {
            i64::from(sift_cdict_find(ex.cast(), s, len))
        };
        *code = -1 - i;
        i >= 0
    }
}

pub unsafe extern "C" fn sift_keymap_batch_codes(
    m: *mut CSiftKeyMap,
    dict: *const CSiftCDictHead,
    key: *const i64,
    nulls: *const u64,
    nrows: u32,
    intern: bool,
    out: *mut i64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        crate::plan::bridge::support::pg_call(|| {
            let (km, dn) = (&mut *m, (*dict).n as usize);
            let none = i64::MIN + 1;
            let mut memo = vec![none; dn.max(1)];
            for r in 0..(nrows as usize) {
                *out.add(r) = i64::MIN;
                if !nulls.is_null() {
                    let w = *nulls.add(r >> 6);
                    if ((w >> (r & 63)) & 1) != 0 {
                        continue;
                    }
                }
                let k = (*key.add(r)) as usize;
                if memo[k] == none {
                    let mut len = 0u32;
                    let s = sift_cdict_str(dict.cast(), k as u32, &mut len);
                    if intern {
                        memo[k] = km_code_bytes(km, s, len)?;
                    } else {
                        let mut c = 0i64;
                        if sift_keymap_find_bytes(km, s, len, &mut c) {
                            memo[k] = c;
                        } else {
                            memo[k] = i64::MIN;
                        }
                    }
                }
                *out.add(r) = memo[k];
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_keystore_needs(
    mut keys: *mut c_void,
    rel: *mut c_void,
    member: i16,
    key: i16,
) -> *mut c_void {
    crate::plan::bridge::support::pg_call(|| {
        for att in [member, key] {
            if leaf_q(1, rel, att as usize as *const c_void, 13) != 0 {
                let mut a = planner::KeystoreNeed::default();

                a.number1 = i64::from(att);
                a.arg0 = keys;
                a.arg1 = rel;
                a.execute()?;
                keys = a.value0 as usize as *mut c_void;
            }
        }
        Ok(())
    });
    keys
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_keystores(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) {
    crate::plan::bridge::support::pg_call(|| {
        let mut sa = planner::ScopeSpecs::default();

        sa.arg0 = index.cast();
        sa.execute()?;
        let specs = sa.value0 as usize as *const c_int;
        let n = if specs.is_null() {
            0
        } else {
            // SAFETY: `SiftScopeSpecs.n` is the first `int` field.
            unsafe { *specs }
        };
        let mut keys: *mut c_void = ptr::null_mut();
        let mut opened: Vec<*mut c_void> = Vec::with_capacity(n.max(0) as usize);
        for i in 0..n {
            let mut ra = planner::ScopeRelation::default();

            ra.number1 = i64::from(i);
            ra.arg0 = heap.cast();
            ra.arg1 = index.cast();
            ra.arg2 = specs.cast_mut().cast();
            ra.execute()?;
            let rel = ra.arg3;
            let (member, key) = (ra.number2 as i16, ra.number3 as i16);
            for att in [member, key] {
                if leaf_q(1, rel, att as usize as *const c_void, 13) != 0 {
                    let mut na = planner::KeystoreNeed::default();

                    na.number1 = i64::from(att);
                    na.arg0 = keys;
                    na.arg1 = rel;
                    na.execute()?;
                    keys = na.value0 as usize as *mut c_void;
                }
            }
            opened.push(rel);
        }
        let mut ea = planner::KeystoreEnsureAll::default();

        ea.arg0 = keys;
        ea.arg1 = index.cast();
        let ensure_res = ea.execute();
        for r in opened {
            let mut ca = planner::TableClose::default();

            ca.arg0 = r;
            let _ = ca.execute();
        }
        let mut fa = planner::ListFreeDeep::default();

        fa.arg0 = keys;
        let _ = fa.execute();
        ensure_res
    });
    let _ = err_internal;
    let _ = sift_agg_class;
    let _ = sift_agg_type_native;
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl3C([*const core::ffi::c_void; 9]);
unsafe impl Sync for SiftFnTbl3C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_3_keymap: SiftFnTbl3C = SiftFnTbl3C([
    sift_member_hash as *const core::ffi::c_void,
    sift_keymap_open as *const core::ffi::c_void,
    sift_keymap_collation as *const core::ffi::c_void,
    sift_keymap_typid as *const core::ffi::c_void,
    sift_keymap_collect_begin as *const core::ffi::c_void,
    sift_keymap_collect_end as *const core::ffi::c_void,
    sift_keymap_code as *const core::ffi::c_void,
    sift_keymap_datum as *const core::ffi::c_void,
    sift_keymap_batch_codes as *const core::ffi::c_void,
]);
