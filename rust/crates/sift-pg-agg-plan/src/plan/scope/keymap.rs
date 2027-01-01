use crate::c::sift_host_free;
use crate::guard::call_host;
use crate::hooks::sift_cc_policy_default;
use crate::hooks::{pg_alloc_cur, pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset};
use crate::hooks::{sift_cdict_create, sift_cdict_find, sift_rs_cdict_intern};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::{column_is_keymap_type, cur_mcxt, err_internal, err_sqlstate, sift_agg_class};
use crate::plan::node::datum::sift_agg_type_native;
use crate::plan::scope::col_keys::{sift_keymap_type, sift_member_hash_bytes, sift_rs_keymap_column_refusal};
use crate::plan::scope::scan_shell::*;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::SiftKeyStore;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID};
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as pg_sys;
use sift_pg_table::col::dict_order::sift_cdict_str;
/* ---- 3. Col Scope Keys Catalog / Keystore Glue ---- */
pub use sift_pg_base::abi::engine::{CSiftCDictHead, CSiftKeyMap};
pub unsafe extern "C" fn sift_keymap_column_refusal(typid: u32, collation: u32) -> *const c_char {
    let mut res = ptr::null();
    crate::plan::bridge::support::pg_call(|| {
        let mut f = 0u64;
        call_host(|e| unsafe {
            planner::sift_pg_plan_conn_integer_type(u64::from(typid), u64::from(collation), &raw mut f, e)
        })?;
        res = sift_rs_keymap_column_refusal(typid, (f & 1) != 0, (f & 2) != 0, (f & 4) != 0);
        Ok(())
    });
    res
}
fn km_value_bytes(typid: u32, d: usize) -> Result<(*const c_char, u32, *mut sift_abi::PgNode), SiftError> {
    if typid == UUIDOID {
        let mut p1 = ptr::null_mut();
        call_host(|e| unsafe { planner::sift_pg_plan_datum_get_uuidp(&raw mut p1, d as u64, e) })?;
        return Ok((p1.cast(), UUID_LEN, ptr::null_mut()));
    }
    let (p1, p2, len) = planner::detoast_packed(d as u64)?;
    Ok((p1.cast(), len, p2))
}
pub unsafe extern "C" fn sift_member_hash(typid: u32, d: usize) -> u64 {
    unsafe {
        let mut h = 0u64;
        crate::plan::bridge::support::pg_call(|| {
            let (s, len, owned) = km_value_bytes(typid, d)?;
            h = sift_member_hash_bytes(s, len);
            if !owned.is_null() {
                sift_host_free(owned);
            }
            Ok(())
        });
        h
    }
}
pub unsafe extern "C" fn sift_scope_key_code(typid: u32, km: *mut CSiftKeyMap, d: usize) -> i64 {
    if !km.is_null() {
        let mut code = 0i64;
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
pub unsafe extern "C" fn sift_scope_key_datum(typid: u32, km: *mut CSiftKeyMap, code: i64) -> usize {
    if !km.is_null() {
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
pub unsafe extern "C" fn sift_scope_key_eq_init(sk: *mut c_void, attno: i16, typid: u32, collation: u32, value: usize) {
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
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_scan_key_entry_initialize(
                sk.cast(),
                i64::from(attno),
                u64::from(collation),
                u64::from(proc),
                value as u64,
                e,
            )
        })
    });
}
fn km_store_open(m: &CSiftKeyMap) -> Result<PgRef<'_, SiftKeyStore>, SiftError> {
    if let Some(held) = unsafe { PgRef::from_raw(m.held.cast()) } {
        return Ok(held);
    }
    let raw = planner::pg_try(|| unsafe {
        let lock = if m.write { ROW_EXCLUSIVE_LOCK } else { ACCESS_SHARE_LOCK } as c_int;
        sift_pg_col::ks_catalog::sift_keystore_open(m.store, lock)
    })?;
    unsafe { PgRef::from_raw(raw) }.ok_or_else(|| err_internal("sift_keystore_open returned null"))
}
fn km_store_close(m: &CSiftKeyMap, vs: PgRef<'_, SiftKeyStore>) -> Result<(), SiftError> {
    if vs.as_ptr() != m.held.cast() {
        planner::keystore_close(vs)?;
    }
    Ok(())
}
fn km_intern_batch(m: &CSiftKeyMap, batch: &sift_abi::handles::SiftCDict, codes: &mut [u32]) -> Result<(), SiftError> {
    let pol = unsafe { &*m.pol.as_ptr().cast::<sift_abi::handles::SiftCcPolicy>() };
    let vs = km_store_open(m)?;
    let r = planner::pg_try(|| unsafe {
        let _ = sift_pg_col::ks_catalog::sift_keystore_intern(vs, batch, pol, codes);
    });
    km_store_close(m, vs)?;
    r
}
pub unsafe extern "C" fn sift_keymap_hold(m: *mut CSiftKeyMap) {
    crate::plan::bridge::support::pg_call(|| {
        let km = unsafe { &mut *m };
        if km.store == 0 {
            return Ok(());
        }
        let prev = km.holds;
        km.holds += 1;
        if prev == 0 {
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(km.cx.cast()) };
            km.held = km_store_open(km)?.as_ptr().cast();
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_keymap_release(m: *mut CSiftKeyMap) {
    crate::plan::bridge::support::pg_call(|| {
        let km = unsafe { &mut *m };
        if km.store != 0 {
            km.holds -= 1;
            if km.holds == 0 {
                let held = km.held;
                km.held = ptr::null_mut();
                if let Some(ks) = unsafe { PgRef::from_raw(held.cast()) } {
                    planner::keystore_close(ks)?;
                }
            }
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_keymap_open(rel: *mut c_void, att: i16, write: bool) -> *mut CSiftKeyMap {
    unsafe {
        let mut out = ptr::null_mut();
        crate::plan::bridge::support::pg_call(|| {
            let (an_p, rn_p, store, typid, coll) = planner::keystore_find(&*rel.cast::<HostRel>(), att, true)?;
            if !sift_keymap_type(typid) {
                return Ok(());
            }
            if store == 0 {
                let an = sift_pg_base::cstr::cstr_lossy(an_p.cast());
                let rn = sift_pg_base::cstr::cstr_lossy(rn_p.cast());
                return Err(err_sqlstate(
                    b"42704",
                    format!("column \"{an}\" of \"{rn}\" has no scope key store for the codes of a scope key"),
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
            let r = planner::keystore_refresh(vs);
            km_store_close(km, vs)?;
            r?;
            out = m;
            Ok(())
        });
        out
    }
}
pub unsafe extern "C" fn sift_keymap_transient(rel: *mut c_void, att: i16) -> *mut CSiftKeyMap {
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        let (_, _, _, typid, coll) = planner::keystore_find(unsafe { &*rel.cast::<HostRel>() }, att, false)?;
        if !sift_keymap_type(typid) {
            return Ok(());
        }
        let m = pg_alloc_cur(size_of::<CSiftKeyMap>(), true)?.cast::<CSiftKeyMap>();
        let km = unsafe { &mut *m };
        km.cx = cur_mcxt().cast();
        km.typid = typid;
        km.collation = coll;
        out = m;
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_keymap_forget(m: *mut CSiftKeyMap) {
    unsafe {
        let km = &mut *m;
        if !km.extra_cx.is_null() {
            pg_mcxt_reset(km.extra_cx);
        }
        km.extra = ptr::null_mut();
    }
}
pub unsafe fn sift_keymap_transient_n(m: *const CSiftKeyMap) -> u32 {
    unsafe {
        let ex = (*m).extra;
        if ex.is_null() { 0 } else { (*ex).n }
    }
}
pub unsafe extern "C" fn sift_keymap_collation(m: *const CSiftKeyMap) -> u32 {
    unsafe { (*m).collation }
}
pub unsafe extern "C" fn sift_keymap_typid(m: *const CSiftKeyMap) -> u32 {
    unsafe { (*m).typid }
}
pub unsafe extern "C" fn sift_keymap_collect_begin(m: *mut CSiftKeyMap) {
    unsafe {
        crate::plan::bridge::support::pg_call(|| {
            let km = &mut *m;
            if km.store == 0 {
                return Ok(());
            }
            let cx =
                planner::mem_allocset_create(sift_pg_base::pg::McxtRef::from_raw(km.cx), c"sift scope pair codes")?;
            km.pending =
                sift_cdict_create(<sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx.cast()))
                    .cast();
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_keymap_collect_end(m: *mut CSiftKeyMap, keep_codes: bool) -> *mut u32 {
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
                pg_alloc_in(if keep_codes { cur_mcxt() } else { bmcxt }, (bn as usize) * size_of::<u32>(), true)?
                    .cast::<u32>()
            } else {
                ptr::null_mut()
            };
            km_intern_batch(km, &*batch.cast(), sift_pg_base::guard::opt_slice_mut(codes, bn as usize))?;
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
fn intern_bytes(dict: *mut sift_abi::handles::SiftCDict, s: *const c_char, len: u32) -> Result<u32, SiftError> {
    sift_pg_base::guard::host_out(0, |id, err| {
        *id = unsafe { sift_rs_cdict_intern(dict, crate::guard::opt_slice(s.cast(), len as usize), &mut *err) };
        if *id == u32::MAX { sift_abi::SiftStatus::from_u32(err.status) } else { sift_abi::SiftStatus::Ok }
    })
}
fn km_code_bytes(m: &mut CSiftKeyMap, s: *const c_char, len: u32) -> Result<i64, SiftError> {
    unsafe {
        let mut c = -1i64;
        if m.store != 0 {
            let vs = km_store_open(m)?;
            let bytes = crate::guard::opt_slice(s.cast::<u8>(), len as usize);
            c = planner::keystore_find_code(vs, bytes)?;
            if c < 0 && m.pending.is_null() {
                planner::keystore_refresh(vs)?;
                c = planner::keystore_find_code(vs, bytes)?;
            }
            km_store_close(m, vs)?;
            if c < 0 && !m.pending.is_null() {
                let id = intern_bytes(m.pending.cast(), s, len)?;
                c = -1 - i64::from(id);
            } else if c < 0 && m.write {
                let one = sift_cdict_create(<sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(
                    cur_mcxt().cast(),
                ));
                intern_bytes(one, s, len)?;
                let mut nc = 0u32;
                km_intern_batch(m, &*one.cast(), core::slice::from_mut(&mut nc))?;
                c = i64::from(nc);
            }
        }
        if c < 0 && m.pending.is_null() {
            if m.extra_cx.is_null() {
                m.extra_cx = planner::mem_allocset_create(
                    sift_pg_base::pg::McxtRef::from_raw(m.cx),
                    c"sift keymap transient codes",
                )?;
            }
            if m.extra.is_null() {
                m.extra = sift_cdict_create(<sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(
                    m.extra_cx.cast(),
                ))
                .cast();
            }
            let id = intern_bytes(m.extra.cast(), s, len)?;
            c = -1 - i64::from(id);
        }
        Ok(c)
    }
}
pub unsafe extern "C" fn sift_keymap_code(m: *mut CSiftKeyMap, d: usize, code: *mut i64) -> bool {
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
    unsafe {
        let mut out = 0usize;
        crate::plan::bridge::support::pg_call(|| {
            let km = &mut *m;
            let vs = if code < 0 { None } else { Some(km_store_open(km)?) };
            let (s, len) = if let Some(vs) = vs {
                planner::keystore_string(vs, code as u32)?
            } else {
                let mut len = 0u32;
                let sp = sift_cdict_str(km.extra.cast(), (-1 - code) as u32, &mut len);
                (sp as *const c_char, len)
            };
            let mut out_u = 0;
            let res = planner::call_host(|e| {
                planner::sift_pg_plan_sift_damage_other_data(
                    s as *mut sift_abi::PgNode,
                    code,
                    u64::from(km.typid),
                    u64::from(len),
                    &raw mut out_u,
                    e,
                )
            });
            if let Some(vs) = vs {
                km_store_close(km, vs)?;
            }
            res?;
            out = out_u as usize;
            Ok(())
        });
        out
    }
}
pub unsafe extern "C" fn sift_keymap_bytes(m: *mut CSiftKeyMap, code: i64, len: *mut u32) -> *const c_char {
    unsafe { sift_cdict_str((*m).extra.cast(), (-1 - code) as u32, len) }
}
pub unsafe fn sift_keymap_member_hash(m: *mut CSiftKeyMap, code: i64) -> u64 {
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
            let res = planner::keystore_string(vs, code as u32);
            if let Ok((sp, slen)) = res {
                h = sift_member_hash_bytes(sp, slen);
            }
            km_store_close(km, vs)?;
            res.map(|_| ())
        });
        h
    }
}
pub unsafe extern "C" fn sift_keymap_find_bytes(
    m: *mut CSiftKeyMap,
    s: *const c_char,
    len: u32,
    code: *mut i64,
) -> bool {
    unsafe {
        let ex = (*m).extra;
        let i = if ex.is_null() {
            -1i64
        } else {
            i64::from(sift_cdict_find(ex.cast(), crate::guard::opt_slice(s.cast(), len as usize)))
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
    unsafe {
        crate::plan::bridge::support::pg_call(|| {
            let dn = (&*dict).n as usize;
            let rows = nrows as usize;
            let codes = crate::guard::opt_slice(key, rows);
            let output = crate::guard::opt_slice_mut(out, rows);
            let null_words = crate::guard::opt_slice(nulls, rows.div_ceil(64));
            let none = i64::MIN + 1;
            let mut memo = vec![none; dn.max(1)];
            for (r, result) in output.iter_mut().enumerate() {
                *result = i64::MIN;
                if !nulls.is_null() {
                    let w = null_words[r >> 6];
                    if ((w >> (r & 63)) & 1) != 0 {
                        continue;
                    }
                }
                let k = codes[r] as usize;
                if memo[k] == none {
                    let mut len = 0u32;
                    let s = sift_cdict_str(dict.cast(), k as u32, &mut len);
                    if intern {
                        memo[k] = km_code_bytes(&mut *m, s, len)?;
                    } else {
                        let mut c = 0i64;
                        if sift_keymap_find_bytes(m, s, len, &mut c) {
                            memo[k] = c;
                        } else {
                            memo[k] = i64::MIN;
                        }
                    }
                }
                *result = memo[k];
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_scope_keystore_needs(
    mut keys: *mut c_void,
    rel: *mut c_void,
    member: i16,
    key: i16,
) -> *mut c_void {
    crate::plan::bridge::support::pg_call(|| {
        let rel_ref = unsafe { &*rel.cast::<HostRel>() };
        for att in [member, key] {
            if column_is_keymap_type(rel_ref, att) {
                keys =
                    planner::keystore_need(unsafe { PgListRef::<pg_sys::Node>::from_raw(keys.cast()) }, rel_ref, att)?
                        .cast();
            }
        }
        Ok(())
    });
    keys
}
pub unsafe extern "C" fn sift_scope_keystores(heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel) {
    crate::plan::bridge::support::pg_call(|| {
        let specs = planner::scope_specs(unsafe { &*index })?.cast::<c_int>();
        let n = if specs.is_null() { 0 } else { unsafe { *specs } };
        let mut keys: *mut sift_abi::PgList = ptr::null_mut();
        let mut opened: Vec<*mut sift_abi::PgNode> = Vec::with_capacity(n.max(0) as usize);
        for i in 0..n {
            let (mut rel, mut member, mut key) = (ptr::null_mut(), 0i64, 0i64);
            call_host(|e| unsafe {
                planner::sift_pg_plan_scope_relation(
                    heap.cast(),
                    index.cast(),
                    specs.cast(),
                    &raw mut rel,
                    i64::from(i),
                    &raw mut member,
                    &raw mut key,
                    e,
                )
            })?;
            let (member, key) = (member as i16, key as i16);
            let rel_ref = unsafe { &*rel.cast::<HostRel>() };
            for att in [member, key] {
                if column_is_keymap_type(rel_ref, att) {
                    keys = planner::keystore_need(
                        unsafe { PgListRef::<pg_sys::Node>::from_raw(keys.cast()) },
                        rel_ref,
                        att,
                    )?;
                }
            }
            opened.push(rel);
        }
        let ensure_res =
            planner::pg_try(|| unsafe { sift_pg_col::ks_catalog::sift_keystore_ensure_all(keys.cast(), index.cast()) });
        for r in opened {
            unsafe { sift_pg_base::pg::externs::table_close(r.cast(), 0) };
        }
        unsafe { sift_pg_base::pg::externs::list_free_deep(keys.cast()) };
        ensure_res
    });
    let _ = err_internal;
    let _ = sift_agg_class;
    let _ = sift_agg_type_native;
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_3_keymap: sift_pg_base::FnTable<9> = sift_pg_base::FnTable([
    (sift_member_hash as *const sift_abi::PgNode).cast(),
    (sift_keymap_open as *const sift_abi::PgNode).cast(),
    (sift_keymap_collation as *const sift_abi::PgNode).cast(),
    (sift_keymap_typid as *const sift_abi::PgNode).cast(),
    (sift_keymap_collect_begin as *const sift_abi::PgNode).cast(),
    (sift_keymap_collect_end as *const sift_abi::PgNode).cast(),
    (sift_keymap_code as *const sift_abi::PgNode).cast(),
    (sift_keymap_datum as *const sift_abi::PgNode).cast(),
    (sift_keymap_batch_codes as *const sift_abi::PgNode).cast(),
]);
