use crate::guard::call_host;
use crate::hooks::{pg_alloc_cur, pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset, sift_cc_policy_default};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::{column_is_keymap_type, cur_mcxt, err_internal, err_sqlstate};
use crate::plan::scope::col_keys::{hash_member, sift_keymap_type};
use crate::plan::scope::scan_shell::*;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::SiftKeyStore;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID};
use sift_abi::{HostRel, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as pg_sys;
use sift_pg_table::col::dict::{SiftCDictC, cdict_slice, sift_cdict_create, sift_cdict_find, sift_rs_cdict_intern};
use sift_pg_table::col::dict_order::sift_cdict_str;
/* ---- 3. Col Scope Keys Catalog / Keystore Glue ---- */
pub use sift_pg_base::abi::engine::CSiftKeyMap;
pub unsafe extern "C" fn sift_keymap_column_refusal(typid: u32, collation: u32) -> *const c_char {
    let mut res = ptr::null();
    crate::plan::bridge::support::pg_call(|| {
        let mut f = 0u64;
        call_host(|e| unsafe {
            planner::sift_pg_plan_conn_integer_type(u64::from(typid), u64::from(collation), &mut f, e)
        })?;
        res = sift_scope_plan::agg2_keys::keymap_column_refusal(typid, (f & 1) != 0, (f & 2) != 0, (f & 4) != 0)
            .map_or(ptr::null(), core::ffi::CStr::as_ptr);
        Ok(())
    });
    res
}
fn with_value_bytes<T>(
    typid: u32,
    datum: usize,
    read: impl FnOnce(&[u8]) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let (data, owned, len) = if typid == UUIDOID {
        let mut data = ptr::null_mut();
        call_host(|err| unsafe { planner::sift_pg_plan_datum_get_uuidp(&mut data, datum as u64, err) })?;
        (data, ptr::null_mut(), UUID_LEN)
    } else {
        let packed = crate::plan::host::pg::packed_bytes(datum as u64)?;
        let owned = if packed.packed == datum as *mut PgNode { ptr::null_mut() } else { packed.packed };
        (packed.data, owned, packed.len as u32)
    };
    let result = read(unsafe { crate::guard::opt_slice(data.cast(), len as usize) });
    unsafe { sift_pg_base::guard::free_opt(owned) };
    result
}
pub unsafe extern "C" fn sift_member_hash(typid: u32, d: usize) -> u64 {
    crate::plan::scope::pg_leaf::scope_pg_call(0, || with_value_bytes(typid, d, |bytes| Ok(hash_member(bytes))))
}
pub unsafe extern "C" fn sift_scope_key_code(typid: u32, km: *mut CSiftKeyMap, d: usize) -> i64 {
    if !km.is_null() {
        let mut code = 0i64;
        let _ = sift_keymap_code(unsafe { PgRef::from_raw(km) }, d, Some(&mut code));
        return code;
    }
    match typid {
        INT2OID => i64::from(d as i16),
        INT4OID | DATEOID => i64::from(d as i32),
        _ => d as i64,
    }
}
pub unsafe extern "C" fn sift_scope_key_datum(typid: u32, km: *mut CSiftKeyMap, code: i64) -> usize {
    if !km.is_null() {
        return sift_keymap_datum(unsafe { PgRef::from_raw(km) }, code);
    }
    match typid {
        INT2OID => (code as i16) as isize as usize,
        INT4OID | DATEOID => (code as i32) as isize as usize,
        _ => code as usize,
    }
}
pub extern "C" fn sift_scope_key_eq_init(
    sk: crate::pg::NodeOpt<'_>,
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
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_scan_key_entry_initialize(
                sk.as_ptr().cast(),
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
    let r = planner::pg_try(|| {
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
                let an = an_p.to_string_lossy();
                let rn = rn_p.to_string_lossy();
                return Err(err_sqlstate(
                    b"42704",
                    format!("column \"{an}\" of \"{rn}\" has no scope key store for the codes of a scope key"),
                    "",
                    "REINDEX the scope index that declares it.",
                ));
            }
            let m = pg_alloc_cur(size_of::<CSiftKeyMap>(), true)?.cast::<CSiftKeyMap>();
            let km = &mut *m;
            km.cx = cur_mcxt().as_ptr().cast();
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
pub extern "C" fn sift_keymap_transient(
    rel: Option<PgRef<'_, HostRel>>,
    att: i16,
) -> Option<PgRef<'static, CSiftKeyMap>> {
    let Some(rel) = rel else { return None };
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        let (_, _, _, typid, coll) = planner::keystore_find(unsafe { &*rel.as_ptr() }, att, false)?;
        if !sift_keymap_type(typid) {
            return Ok(());
        }
        let m = pg_alloc_cur(size_of::<CSiftKeyMap>(), true)?.cast::<CSiftKeyMap>();
        let km = unsafe { &mut *m };
        km.cx = cur_mcxt().as_ptr().cast();
        km.typid = typid;
        km.collation = coll;
        out = m;
        Ok(())
    });
    unsafe { PgRef::from_raw(out) }
}
pub extern "C" fn sift_keymap_forget(m: Option<PgRef<'_, CSiftKeyMap>>) {
    if let Some(m) = m {
        unsafe {
            let km = &mut *m.as_ptr();
            if !km.extra_cx.is_null() {
                pg_mcxt_reset(km.extra_cx);
            }
            km.extra = ptr::null_mut();
        }
    }
}
pub fn sift_keymap_transient_n(m: &CSiftKeyMap) -> u32 {
    unsafe { m.extra.as_ref() }.map_or(0, |dict| dict.n)
}
pub extern "C" fn sift_keymap_collation(m: Option<PgRef<'_, CSiftKeyMap>>) -> u32 {
    m.map_or(0, |m| unsafe { (*m.as_ptr()).collation })
}
pub extern "C" fn sift_keymap_typid(m: Option<PgRef<'_, CSiftKeyMap>>) -> u32 {
    m.map_or(0, |m| unsafe { (*m.as_ptr()).typid })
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
            let dict = sift_cdict_create(cx.as_ptr())
                .as_mut()
                .ok_or_else(|| err_internal("cannot allocate scope key dictionary"))?;
            km.pending = ptr::from_mut(dict).cast();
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
                pg_alloc_in(
                    if keep_codes { cur_mcxt().as_ptr() } else { bmcxt },
                    (bn as usize) * size_of::<u32>(),
                    true,
                )?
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
fn intern_bytes(dict: &mut SiftCDictC, bytes: &[u8]) -> Result<u32, SiftError> {
    sift_pg_base::guard::host_out(0, |id, err| {
        *id = unsafe { sift_rs_cdict_intern(dict, bytes.as_ptr().cast(), bytes.len() as u32, err) };
        if *id == u32::MAX { sift_abi::SiftStatus::from_u32(err.status) } else { sift_abi::SiftStatus::Ok }
    })
}
fn with_store<T>(
    m: &CSiftKeyMap,
    read: impl FnOnce(PgRef<'_, SiftKeyStore>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let store = km_store_open(m)?;
    let result = read(store);
    km_store_close(m, store)?;
    result
}
fn km_code_bytes(m: &mut CSiftKeyMap, bytes: &[u8]) -> Result<i64, SiftError> {
    if m.store != 0 {
        let code = with_store(m, |store| {
            let code = planner::keystore_find_code(store, bytes)?;
            if code >= 0 || !m.pending.is_null() {
                return Ok(code);
            }
            planner::keystore_refresh(store)?;
            planner::keystore_find_code(store, bytes)
        })?;
        if code >= 0 {
            return Ok(code);
        }
        if let Some(pending) = unsafe { m.pending.cast::<SiftCDictC>().as_mut() } {
            return Ok(-1 - i64::from(intern_bytes(pending, bytes)?));
        }
        if m.write {
            let one = unsafe { sift_cdict_create(cur_mcxt().as_ptr()).as_mut() }
                .ok_or_else(|| err_internal("cannot allocate scope key dictionary"))?;
            intern_bytes(one, bytes)?;
            let mut code = 0u32;
            km_intern_batch(m, unsafe { &*ptr::from_ref(one).cast() }, core::slice::from_mut(&mut code))?;
            return Ok(i64::from(code));
        }
    }
    if m.extra_cx.is_null() {
        m.extra_cx = planner::mem_allocset_create(
            unsafe { sift_pg_base::pg::McxtRef::from_raw(m.cx) },
            c"sift keymap transient codes",
        )?
        .as_ptr();
    }
    if m.extra.is_null() {
        m.extra = unsafe { sift_cdict_create(m.extra_cx) }.cast();
    }
    let extra = unsafe { m.extra.cast::<SiftCDictC>().as_mut() }
        .ok_or_else(|| err_internal("cannot allocate transient key dictionary"))?;
    Ok(-1 - i64::from(intern_bytes(extra, bytes)?))
}
pub extern "C" fn sift_keymap_code(m: Option<PgRef<'_, CSiftKeyMap>>, d: usize, code: Option<&mut i64>) -> bool {
    let (Some(m), Some(code)) = (m, code) else { return false };
    unsafe {
        crate::plan::bridge::support::pg_call(|| {
            let km = &mut *m.as_ptr();
            *code = with_value_bytes(km.typid, d, |bytes| km_code_bytes(km, bytes))?;
            Ok(())
        });
        true
    }
}
fn with_code_bytes<T>(
    map: &CSiftKeyMap,
    code: i64,
    read: impl FnOnce(&[u8]) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    if code < 0 {
        return read(unsafe { cdict_slice(&*map.extra.cast(), (-1 - code) as u32) });
    }
    with_store(map, |store| planner::with_keystore_bytes(store, code as u32, read))
}
pub extern "C" fn sift_keymap_datum(m: Option<PgRef<'_, CSiftKeyMap>>, code: i64) -> usize {
    let Some(m) = m else { return 0 };
    unsafe {
        let map = &*m.as_ptr();
        crate::plan::scope::pg_leaf::scope_pg_call(0, || {
            with_code_bytes(map, code, |bytes| {
                let mut datum = 0;
                call_host(|err| {
                    let p = bytes.as_ptr().cast_mut().cast();
                    planner::sift_pg_plan_sift_damage_other_data(
                        p,
                        code,
                        u64::from(map.typid),
                        bytes.len() as u64,
                        &mut datum,
                        err,
                    )
                })?;
                Ok(datum as usize)
            })
        })
    }
}
pub unsafe extern "C" fn sift_keymap_bytes(m: *mut CSiftKeyMap, code: i64, len: *mut u32) -> *const c_char {
    unsafe { sift_cdict_str((*m).extra.cast(), (-1 - code) as u32, len) }
}
pub fn sift_keymap_member_hash(m: &CSiftKeyMap, code: i64) -> u64 {
    crate::plan::scope::pg_leaf::scope_pg_call(0, || with_code_bytes(m, code, |bytes| Ok(hash_member(bytes))))
}
fn find_bytes(map: &CSiftKeyMap, bytes: &[u8]) -> Option<i64> {
    let index = unsafe { sift_cdict_find(map.extra.cast(), bytes.as_ptr().cast(), bytes.len() as u32) };
    (index >= 0).then_some(-1 - index)
}
pub extern "C" fn sift_keymap_find_bytes(
    m: Option<PgRef<'_, CSiftKeyMap>>,
    s: Option<PgRef<'_, c_char>>,
    len: u32,
    code: Option<&mut i64>,
) -> bool {
    let (Some(m), Some(code)) = (m, code) else { return false };
    unsafe {
        let found = find_bytes(&*m.as_ptr(), crate::guard::opt_slice(s.as_ptr().cast(), len as usize));
        *code = found.unwrap_or(0);
        found.is_some()
    }
}
pub fn sift_keymap_batch_codes(
    m: &mut CSiftKeyMap,
    dict: &SiftCDictC,
    codes: &[i64],
    nulls: Option<&[u64]>,
    output: &mut [i64],
) -> Result<(), SiftError> {
    if codes.len() < output.len() {
        return Err(SiftError::invariant("keymap batch codes shorter than output"));
    }
    let none = i64::MIN + 1;
    let dict_n = dict.n as usize;
    let mut memo = vec![none; dict_n.max(1)];
    for (r, result) in output.iter_mut().enumerate() {
        if nulls.is_some_and(|words| sift_abi::bits::bit_test(words, r)) {
            *result = i64::MIN;
            continue;
        }
        let k = usize::try_from(codes[r])
            .ok()
            .filter(|&k| k < dict_n)
            .ok_or_else(|| SiftError::invariant("keymap batch code out of range"))?;
        if memo[k] == none {
            // SAFETY: `k < dict.n`, so the batch dictionary contains this entry.
            let bytes = unsafe { cdict_slice(dict, k as u32) };
            memo[k] = km_code_bytes(m, bytes)?;
        }
        *result = memo[k];
    }
    Ok(())
}
pub extern "C" fn sift_scope_keystore_needs(
    keys: crate::pg::NodeOpt<'_>,
    rel: Option<PgRef<'_, HostRel>>,
    member: i16,
    key: i16,
) -> crate::pg::NodeOpt<'static> {
    let mut keys = keys.as_ptr().cast::<c_void>();
    if let Some(rel) = rel {
        crate::plan::bridge::support::pg_call(|| {
            let rel_ref = unsafe { &*rel.as_ptr() };
            for att in [member, key] {
                if column_is_keymap_type(rel_ref, att) {
                    keys = planner::keystore_need(
                        unsafe { PgListRef::<pg_sys::Node>::from_raw(keys.cast()) },
                        rel_ref,
                        att,
                    )?
                    .as_ptr()
                    .cast();
                }
            }
            Ok(())
        });
    }
    unsafe { PgRef::from_raw(keys.cast()) }
}
pub extern "C" fn sift_scope_keystores(
    heap: Option<PgRef<'_, sift_abi::HostRel>>,
    index: Option<PgRef<'_, sift_abi::HostRel>>,
) {
    let (Some(heap), Some(index)) = (heap, index) else { return };
    let (heap, index) = (heap.as_ptr(), index.as_ptr());
    crate::plan::bridge::support::pg_call(|| {
        let specs = crate::plan::pb::core::scope_specs_rs(unsafe { &*index })?
            .map_or(ptr::null_mut(), |v| v.as_ptr().cast::<c_int>());
        let n = if specs.is_null() { 0 } else { unsafe { *specs } };
        let mut keys: *mut sift_abi::PgList = ptr::null_mut();
        let mut opened: Vec<*mut PgNode> = Vec::with_capacity(n.max(0) as usize);
        for i in 0..n {
            let (mut rel, mut member, mut key) = (ptr::null_mut(), 0i64, 0i64);
            call_host(|e| unsafe {
                let (h, ix, sp) = (heap.cast(), index.cast(), specs.cast());
                planner::sift_pg_plan_scope_relation(h, ix, sp, &mut rel, i64::from(i), &mut member, &mut key, e)
            })?;
            let (member, key) = (member as i16, key as i16);
            let rel_ref = unsafe { &*rel.cast::<HostRel>() };
            for att in [member, key] {
                if column_is_keymap_type(rel_ref, att) {
                    keys = planner::keystore_need(
                        unsafe { PgListRef::<pg_sys::Node>::from_raw(keys.cast()) },
                        rel_ref,
                        att,
                    )?
                    .as_ptr()
                    .cast();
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
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_3_keymap: sift_pg_base::FnTable<8> = sift_pg_base::FnTable([
    (sift_member_hash as *const PgNode).cast(),
    (sift_keymap_open as *const PgNode).cast(),
    (sift_keymap_collation as *const PgNode).cast(),
    (sift_keymap_typid as *const PgNode).cast(),
    (sift_keymap_collect_begin as *const PgNode).cast(),
    (sift_keymap_collect_end as *const PgNode).cast(),
    (sift_keymap_code as *const PgNode).cast(),
    (sift_keymap_datum as *const PgNode).cast(),
]);
