//! Pure-Rust port of `src/host_pg/f2_derived_pg_bind.c`:
//! derived kind, base binding/covering/selection, identity/spec hash,
//! `pg_depend` links, reloptions DDL, and partitioned index sync.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use super::derived_am::{
    call_ops_base_error, call_ops_covers, derived_base_name_ptr, derived_ops_rs,
    derived_refresh_mode_rs, derived_request_rs,
};
use super::lookup_ddl::list_lookup_option_ptr;
use super::preagg_core::preagg_index_granularity_rs;
use super::preagg_spec::preagg_index_uses_part_partials_rs;
use super::*;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedLinkHeader;
use crate::f2c_preagg_derived_ffi::derived_check_ffi::sift_derived_refresh_label;
use crate::f2c_preagg_derived_ffi::derived_demand_ffi::sift_derived_order_prefix;
use crate::f2c_preagg_derived_ffi::derived_demand_ffi::{
    sift_derived_plan_base_get, sift_derived_plan_base_put,
};
use crate::f2c_preagg_derived_ffi::derived_maint_api::maint_step::sift_derived_needs_refresh;
use crate::f2c_preagg_derived_ffi::preagg_api::abi::CDerivedBase;

mod part1;
#[allow(unused_imports)]
pub use self::part1::*;
mod part2;
#[allow(unused_imports)]
pub use self::part2::*;

pub(crate) fn derived_kind_rs(am: u32) -> c_int {
    if am == 0 {
        return 0;
    }
    if am == qa(1, ptr::null(), ptr::null(), 0) as u32 {
        return PDL_AM_PROJ;
    }
    if am == qa(1, ptr::null(), ptr::null(), 1) as u32 {
        return PDL_AM_PREAGG;
    }
    if am == qa(1, ptr::null(), ptr::null(), 2) as u32 {
        return PDL_AM_SCOPE;
    }
    0
}

pub(super) fn map_leaves(heap: *const c_void, base: &mut CDerivedBase) -> bool {
    let natts = rel_natts(heap);
    // SAFETY: `base.leaf` has `natts + 1` elements allocated by caller.
    unsafe {
        ptr::write_bytes(base.leaf, 0xFF, (natts + 1) as usize);
    }
    let store = base.store.cast::<c_void>();
    let snatts = qa(2, store, ptr::null(), 18) as i32;
    let att_first = qa(2, store, ptr::null(), 19) as *const i32;
    let indkey = if base.rel == heap.cast_mut() {
        ptr::null()
    } else {
        qa(0, base.rel, ptr::null(), 16) as *const i16
    };
    for a in 1..=snatts {
        let att = if base.rel == heap.cast_mut() {
            a
        } else {
            // SAFETY: `a - 1 < snatts <= indnatts`.
            i32::from(unsafe { *indkey.add((a - 1) as usize) })
        };
        if att > 0 {
            // SAFETY: `att <= natts` and `a <= snatts`.
            unsafe {
                *base.leaf.add(att as usize) = (*att_first.add(a as usize)) as i16;
            }
        }
    }
    let mut bit = -1;
    loop {
        bit = bms_next(base.required, bit);
        if bit < 0 {
            break;
        }
        let att = bit + PDL_FIRST_LOW_ATTNO;
        if att <= 0 || unsafe { *base.leaf.add(att as usize) } < 0 {
            return false;
        }
    }
    true
}

#[derive(Default)]
pub(super) struct BaseReject {
    code: u64,
    msg: Option<String>,
    detail: Option<String>,
    hint: Option<String>,
}

pub(super) fn required_columns(
    heap: *const c_void,
    required: *const c_void,
    leaf: *const i16,
) -> Result<String, SiftError> {
    let mut out = String::new();
    let mut bit = -1;
    loop {
        bit = bms_next(required, bit);
        if bit < 0 {
            break;
        }
        let att = bit + PDL_FIRST_LOW_ATTNO;
        if !leaf.is_null() && att > 0 && unsafe { *leaf.add(att as usize) } >= 0 {
            continue;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        if att > 0 {
            let attname = qa(0, heap, (att - 1) as usize as *const c_void, 22) as *mut c_void;
            let qa_a = call_a(4, &[attname], &[], &[16])?;
            out.push_str(unsafe { cstr_to_str(qa_a.u[0] as *const c_char) });
        } else {
            out.push_str("whole row or system column");
        }
    }
    Ok(out)
}

pub(super) fn index_ident_str(rel: *mut c_void) -> Result<String, SiftError> {
    let a = call_a(4, &[rel], &[], &[17])?;
    Ok(unsafe { cstr_to_str(a.u[0] as *const c_char) }.to_owned())
}

pub(super) fn covering(
    heap: *mut c_void,
    index: *mut c_void,
    base: &mut CDerivedBase,
    predicate: *mut c_void,
    mut reject: Option<&mut BaseReject>,
) -> Result<bool, SiftError> {
    let ops = derived_ops_rs(index)?;
    let bname = rel_name(base.rel);
    if base.rel != heap && (rel_indflags(base.rel) & 3) != 3 {
        if let Some(r) = reject.as_deref_mut() {
            r.code = PDL_ERR_OBJ_NOT_IN_STATE;
            r.msg = Some(format!("base index \"{bname}\" is not valid"));
            r.hint = Some(format!(
                "REINDEX INDEX {} rebuilds it before binding a derived index.",
                index_ident_str(base.rel)?
            ));
        }
        return Ok(false);
    }
    let mut peek = CPdlMetaPeek::default();
    let pk = call_a(5, &[base.rel, (&raw mut peek).cast()], &[], &[15])?;
    let out_check = call_a(
        5,
        &[base.rel],
        &[0, u64::from(peek.flags), 0, 0, u64::from(base.rel != heap)],
        &[16],
    )?;
    if (peek.flags & PDL_META_QUARANTINED) != 0 || (base.rel != heap && out_check.u[1] != 0) {
        if let Some(r) = reject.as_deref_mut() {
            let reason = if base.rel != heap {
                let ra = call_a(5, &[base.rel], &[0, 0, 0, 1], &[16])?;
                if ra.p[1].is_null() {
                    None
                } else {
                    Some(format!("Quarantine reason: {}", unsafe {
                        cstr_to_str(ra.p[1].cast())
                    }))
                }
            } else {
                None
            };
            r.code = PDL_ERR_OBJ_NOT_IN_STATE;
            r.msg = Some(format!("base index \"{bname}\" is quarantined"));
            r.detail = reason;
            r.hint = Some(format!(
                "REINDEX INDEX {} puts it back in service.",
                index_ident_str(base.rel)?
            ));
        }
        return Ok(false);
    }
    let mut set_rej = |r: &mut Option<&mut BaseReject>,
                       code: u64,
                       msg: String,
                       detail: Option<String>,
                       hint: Option<String>| {
        if let Some(rej) = r.as_deref_mut() {
            rej.code = code;
            rej.msg = Some(msg);
            rej.detail = detail;
            rej.hint = hint;
        }
    };
    if peek.status == PDL_FMT_KNOWN && peek.major != PDL_FMT2_MAJOR {
        let hint = format!(
            "REINDEX INDEX CONCURRENTLY {} upgrades it to Format 2.",
            index_ident_str(base.rel)?
        );
        set_rej(
            &mut reject,
            PDL_ERR_OBJ_NOT_IN_STATE,
            format!(
                "base index \"{bname}\" is Format {}.{}, not Format 2",
                peek.major, peek.minor
            ),
            None,
            Some(hint),
        );
        return Ok(false);
    }
    if peek.status != PDL_FMT_KNOWN {
        let hint = format!(
            "REINDEX INDEX {} rebuilds it in Format 2.",
            index_ident_str(base.rel)?
        );
        set_rej(
            &mut reject,
            PDL_ERR_OBJ_NOT_IN_STATE,
            format!("base index \"{bname}\" is not a readable Format 2 index"),
            None,
            Some(hint),
        );
        return Ok(false);
    }
    if base.rel != heap {
        let wp = call_a(5, &[base.rel], &[], &[8])?;
        let where_pred = wp.u[0] as *mut c_void;
        let st_a = call_a(5, &[base.rel], &[0, 0, 1], &[16])?;
        if st_a.u[0] != 0 {
            if let Some(r) = reject.as_deref_mut() {
                r.code = PDL_ERR_OBJ_NOT_IN_STATE;
                r.msg = Some(format!("base index \"{bname}\" is stale"));
                r.hint = Some(format!(
                    "REINDEX INDEX {} rebuilds it for the current table schema.",
                    index_ident_str(base.rel)?
                ));
            }
            return Ok(false);
        }
        if !where_pred.is_null() {
            let imp = call_a(5, &[where_pred, predicate], &[], &[10])?;
            if imp.u[0] == 0 {
                if let Some(r) = reject.as_deref_mut() {
                    r.code = PDL_ERR_INVALID_OBJ_DEF;
                    r.msg = Some(format!(
                        "base index \"{bname}\" does not cover the derived index predicate"
                    ));
                    r.detail = Some(
                        "The base index predicate must imply every row that satisfies the derived index predicate."
                            .to_owned(),
                    );
                }
                return Ok(false);
            }
        }
    }
    let so = call_a(5, &[base.rel], &[], &[14])?;
    base.store = (so.u[0] as *mut c_void).cast();
    if !map_leaves(heap, base) {
        if let Some(r) = reject.as_deref_mut() {
            r.code = PDL_ERR_INVALID_OBJ_DEF;
            r.msg = Some(format!(
                "base index \"{bname}\" does not store column {}",
                required_columns(heap, base.required, base.leaf)?
            ));
            r.detail = Some(format!(
                "The derived index requires {}.",
                required_columns(heap, base.required, ptr::null())?
            ));
        }
        return Ok(false);
    }
    if !(unsafe { (*ops).covers }).is_null() && !call_ops_covers(ops, index, base)? {
        if let Some(r) = reject.as_deref_mut() {
            r.code = PDL_ERR_INVALID_OBJ_DEF;
            r.msg = Some(format!(
                "base index \"{bname}\" does not cover derived index \"{}\"",
                rel_name(index)
            ));
            r.detail = Some(format!(
                "The base must store {} and cover every row that satisfies the derived index predicate.",
                required_columns(heap, base.required, ptr::null())?
            ));
        }
        return Ok(false);
    }
    Ok(true)
}

pub(super) fn order_prefix(index: *const c_void, base: &CDerivedBase) -> i32 {
    let store = base.store.cast::<c_void>();
    let nkey = qa(2, store, ptr::null(), 21) as i32;
    let ikeys = qa(0, index, ptr::null(), 15) as i32;
    let n = nkey.min(ikeys);
    let indkey = qa(0, index, ptr::null(), 16) as *const i16;
    let indopt = qa(0, index, ptr::null(), 17) as *const i16;
    let sflags = qa(2, store, ptr::null(), 22) as *const u8;
    let kcols = qa(2, store, ptr::null(), 23) as *const u16;
    unsafe { sift_derived_order_prefix(n, indkey, indopt, sflags, kcols, base.leaf) }
}

pub(crate) fn derived_base_oid_rs(heap: *mut c_void, indexoid: u32) -> Result<u32, SiftError> {
    if rel_am(heap) == qa(1, ptr::null(), ptr::null(), 4) as u32 {
        return Ok(rel_oid(heap));
    }
    let a = call_a(5, &[heap], &[u64::from(indexoid)], &[0])?;
    Ok(a.u[0] as u32)
}

pub(super) fn required_attrs(index: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut req = ptr::null_mut();
    let pr = call_a(5, &[index], &[], &[8])?;
    let pv = call_a(5, &[pr.u[0] as *mut c_void, req], &[], &[11])?;
    req = pv.p[1];
    let ex = call_a(5, &[index], &[], &[9])?;
    let ev = call_a(5, &[ex.u[0] as *mut c_void, req], &[], &[11])?;
    req = ev.p[1];
    let natts = qa(0, index, ptr::null(), 14) as i32;
    let indkey = qa(0, index, ptr::null(), 16) as *const i16;
    for i in 0..natts {
        let k = i32::from(unsafe { *indkey.add(i as usize) });
        if k != 0 {
            req = bms_add_pg(req, k - PDL_FIRST_LOW_ATTNO)?;
        }
    }
    Ok(req)
}

pub(crate) fn derived_base_of_rs(
    heap: *mut c_void,
    index: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
) -> Result<CDerivedBase, SiftError> {
    let natts = rel_natts(heap);
    let mut base = CDerivedBase {
        rel,
        store: store.cast(),
        required: required_attrs(index)?,
        leaf: palloc_pg(((natts + 1) as usize) * size_of::<i16>(), false)?.cast(),
    };
    let _ = map_leaves(heap, &mut base);
    Ok(base)
}

pub(crate) fn derived_bound_rs(
    heap: *mut c_void,
    index: *mut c_void,
    rel: *mut c_void,
) -> Result<CDerivedBase, SiftError> {
    let mut base = CDerivedBase {
        rel,
        store: ptr::null_mut(),
        leaf: ptr::null_mut(),
        required: ptr::null_mut(),
    };
    if !rel.is_null() {
        let natts = rel_natts(heap);
        base.required = required_attrs(index)?;
        base.leaf = palloc_pg(((natts + 1) as usize) * size_of::<i16>(), false)?.cast();
        let pr = call_a(5, &[index], &[], &[8])?;
        if !covering(heap, index, &mut base, pr.u[0] as *mut c_void, None)? {
            base.rel = ptr::null_mut();
        }
    }
    Ok(base)
}

pub(crate) fn derived_bind_rs(
    heap: *mut c_void,
    index: *mut c_void,
) -> Result<CDerivedBase, SiftError> {
    let oid = derived_base_oid_rs(heap, rel_oid(index))?;
    let rel = if oid == rel_oid(heap) {
        heap
    } else if oid != 0 {
        rel_open_op(6, oid, PDL_ACCESS_SHARE_LOCK, false)?
    } else {
        ptr::null_mut()
    };
    let base = derived_bound_rs(heap, index, rel)?;
    if base.rel.is_null() && !rel.is_null() && rel != heap {
        rel_close_op(5, rel, PDL_ACCESS_SHARE_LOCK)?;
    }
    Ok(base)
}

pub(crate) fn derived_depend_rs(
    index: *mut c_void,
    old: u32,
    base: *mut c_void,
) -> Result<(), SiftError> {
    let target = rel_oid(base);
    let kind = rel_kind(base);
    if old == target || (kind != PDL_RELKIND_INDEX && kind != PDL_RELKIND_PART_INDEX) {
        return Ok(());
    }
    let lk = call_a(3, &[base], &[PDL_ACCESS_SHARE_LOCK], &[13])?;
    let mut dep = SiftPdlArgs::default();
    dep.i[0] = 1;
    dep.u[0] = u64::from(rel_oid(index));
    dep.u[1] = u64::from(old);
    dep.u[2] = u64::from(target);
    leaf_a(5, &mut dep)
}

pub(crate) fn derived_base_names_rs(name: *const c_char) -> Result<*mut c_void, SiftError> {
    if name.is_null() {
        return Ok(ptr::null_mut());
    }
    let a = call_a(4, &[name.cast_mut().cast()], &[u64::from(b'.')], &[19])?;
    let names = a.p[1];
    if a.u[0] == 0 || names.is_null() || list_len(names) > 2 {
        ereport_err(
            PDL_ERR_INVALID_PARAM,
            &format!("invalid base index name: \"{}\"", unsafe {
                cstr_to_str(name)
            }),
            None,
            None,
        )?;
    }
    Ok(names)
}

pub(crate) fn derived_named_base_rs(
    heap: *mut c_void,
    name: *const c_char,
) -> Result<u32, SiftError> {
    let names = derived_base_names_rs(name)?;
    let nlen = list_len(names);
    let schema = if nlen == 2 {
        let ns = call_a(4, &[list_nth_ptr(names, 0)], &[0, 1], &[13])?;
        if ns.u[0] == 0 {
            return Ok(0);
        }
        ns.u[0] as u32
    } else {
        0
    };
    let mk = call_c(7, &[], &[u64::from(rel_oid(heap))], &[6, 0])?;
    let mut heaps = mk.u[0] as *mut c_void;
    if qa(0, heap, ptr::null(), 4) != 0 {
        let anc = call_a(4, &[], &[u64::from(rel_oid(heap))], &[9])?;
        let cc = call_c(7, &[heaps, anc.u[0] as *mut c_void], &[], &[6, 4])?;
        heaps = cc.u[0] as *mut c_void;
    }
    let last_name = list_nth_ptr(names, nlen - 1);
    let col_am = qa(1, ptr::null(), ptr::null(), 3) as u32;
    let mut base = 0u32;
    for i in 0..list_len(heaps) {
        let oid = list_nth_oid(heaps, i);
        let ns_oid = if schema != 0 {
            schema
        } else {
            let n = call_a(4, &[], &[u64::from(oid)], &[4])?;
            n.u[0] as u32
        };
        let rl = call_a(4, &[last_name], &[0, u64::from(ns_oid)], &[14])?;
        let idx = rl.u[0] as u32;
        if idx != 0 {
            let am_a = call_a(4, &[], &[u64::from(idx)], &[2])?;
            let hr = call_a(4, &[], &[u64::from(idx), 1], &[1])?;
            if am_a.u[0] as u32 == col_am && hr.u[0] as u32 == oid {
                base = idx;
                break;
            }
        }
    }
    list_free_pg(heaps)?;
    Ok(base)
}

pub(crate) fn derived_partition_base_rs(base: u32, heap: *mut c_void) -> Result<u32, SiftError> {
    if base == 0 {
        return Ok(0);
    }
    let hr = call_a(4, &[], &[u64::from(base)], &[1])?;
    if hr.u[0] as u32 == rel_oid(heap) {
        return Ok(base);
    }
    let il = call_a(4, &[heap], &[], &[0])?;
    let indexes = il.u[0] as *mut c_void;
    let col_am = qa(1, ptr::null(), ptr::null(), 3) as u32;
    let mut result = 0u32;
    for i in 0..list_len(indexes) {
        let idx = list_nth_oid(indexes, i);
        let ip = call_a(4, &[], &[u64::from(idx)], &[8])?;
        let am_a = call_a(4, &[], &[u64::from(idx)], &[2])?;
        if ip.u[0] != 0 && am_a.u[0] as u32 == col_am {
            let pa = call_a(4, &[], &[u64::from(idx)], &[9])?;
            let parents = pa.u[0] as *mut c_void;
            let mem = call_c(7, &[parents], &[u64::from(base)], &[6, 6])?;
            if mem.u[0] != 0 {
                result = idx;
            }
            list_free_pg(parents)?;
            if result != 0 {
                break;
            }
        }
    }
    list_free_pg(indexes)?;
    Ok(result)
}

pub(crate) fn derived_base_close_rs(
    base: &mut CDerivedBase,
    heap: *mut c_void,
) -> Result<(), SiftError> {
    if !base.rel.is_null() && base.rel != heap {
        rel_close_op(5, base.rel, PDL_ACCESS_SHARE_LOCK)?;
    }
    base.rel = ptr::null_mut();
    Ok(())
}
