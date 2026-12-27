use crate::f2::preagg::api::abi::CDerivedBase;
use crate::f2::preagg::derived::abi::SiftDerivedLinkHeader;
use crate::f2::preagg::derived::check::sift_derived_refresh_label;
use crate::f2::preagg::derived::demand::{
    sift_derived_order_prefix, sift_derived_plan_base_get, sift_derived_plan_base_put,
};
use crate::f2::preagg::derived_maint_api::maint_step::sift_derived_needs_refresh;
use crate::preagg::pdl::derived_am::{
    call_ops_base_error, call_ops_covers, derived_base_name_ptr, derived_ops_rs,
    derived_refresh_mode_rs, derived_request_rs,
};
use crate::preagg::pdl::lookup_ddl::list_lookup_option_ptr;
use crate::preagg::pdl::preagg::preagg_index_granularity_rs;
use crate::preagg::pdl::preagg_spec::preagg_index_uses_part_partials_rs;
use crate::preagg::pdl::*;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use std::ffi::CString;
mod choose;
mod sync;
pub use crate::preagg::pdl::derived_bind::choose::*;
pub use crate::preagg::pdl::derived_bind::sync::*;
pub(crate) fn derived_kind_rs(am: u32) -> c_int {
    if am == 0 {
        return 0;
    }
    if am == sift_pdl_proj_am() {
        return PDL_AM_PROJ;
    }
    if am == sift_pdl_preagg_am() {
        return PDL_AM_PREAGG;
    }
    if am == sift_pdl_scope_am() {
        return PDL_AM_SCOPE;
    }
    0
}
pub(super) fn map_leaves(heap: *const c_void, base: &mut CDerivedBase) -> bool {
    unsafe {
        let natts = rel_natts(heap);
        ptr::write_bytes(base.leaf, 0xFF, (natts + 1) as usize);
        let store = base.store.cast::<c_void>();
        let snatts = sift_pdl_store_natts(store);
        let att_first = sift_pdl_store_first(store);
        let indkey = if base.rel == heap.cast_mut().cast() {
            ptr::null()
        } else {
            sift_pdl_indkey(base.rel.cast())
        };
        for a in 1..=snatts {
            let att = if base.rel == heap.cast_mut().cast() {
                a
            } else {
                i32::from(*indkey.add((a - 1) as usize))
            };
            if att > 0 {
                *base.leaf.add(att as usize) = (*att_first.add(a as usize)) as i16;
            }
        }
        let mut bit = -1;
        loop {
            bit = bms_next(base.required.cast(), bit);
            if bit < 0 {
                break;
            }
            let att = bit + PDL_FIRST_LOW_ATTNO;
            if att <= 0 || *base.leaf.add(att as usize) < 0 {
                return false;
            }
        }
        true
    }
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
    required: *const sift_abi::PgBitmapset,
    leaf: *const i16,
) -> Result<String, SiftError> {
    unsafe {
        let (mut out, mut bit) = (String::new(), -1);
        loop {
            bit = bms_next(required, bit);
            if bit < 0 {
                break;
            }
            let att = bit + PDL_FIRST_LOW_ATTNO;
            if !leaf.is_null() && att > 0 && *leaf.add(att as usize) >= 0 {
                continue;
            }
            if !out.is_empty() {
                out.push_str(", ");
            }
            if att > 0 {
                let attname = sift_pdl_attname(heap, (att - 1) as usize) as *mut c_void;
                let qa_a = sift_pdl_pg_quote_identifier(attname)?;
                out.push_str(cstr_to_str(qa_a));
            } else {
                out.push_str("whole row or system column");
            }
        }
        Ok(out)
    }
}
pub(super) fn index_ident_str(rel: *mut sift_abi::HostRel) -> Result<String, SiftError> {
    let a = sift_pdl_pg_index_ident(rel.cast())?;
    Ok(unsafe { cstr_to_str(a) }.to_owned())
}
pub(super) fn covering(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: &mut CDerivedBase,
    predicate: *mut c_void,
    mut reject: Option<&mut BaseReject>,
) -> Result<bool, SiftError> {
    unsafe {
        let ops = derived_ops_rs(index.cast())?;
        let bname = rel_name(base.rel.cast());
        if base.rel != heap && (rel_indflags(base.rel.cast()) & 3) != 3 {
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
        sift_pdl_pg_meta_peek_format(base.rel.cast(), (&raw mut peek).cast())?;
        let out_check = sift_pdl_pg_col_rel(
            base.rel.cast(),
            u64::from(peek.flags),
            0,
            0,
            u64::from(base.rel != heap),
        )?;
        if (peek.flags & PDL_META_QUARANTINED) != 0 || (base.rel != heap && out_check.2 != 0) {
            if let Some(r) = reject.as_deref_mut() {
                let reason = if base.rel != heap {
                    let ra = sift_pdl_pg_col_rel(base.rel.cast(), 0, 0, 1, 0)?;
                    if ra.0.is_null() {
                        None
                    } else {
                        Some(format!("Quarantine reason: {}", cstr_to_str(ra.0.cast())))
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
        let set_rej = |r: &mut Option<&mut BaseReject>,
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
            let wp = sift_pdl_pg_relation_get_index_predicate(base.rel.cast())?;
            let where_pred = wp;
            let st_a = sift_pdl_pg_col_rel(base.rel.cast(), 0, 1, 0, 0)?;
            if st_a.1 != 0 {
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
                let imp = sift_pdl_pg_predicate_implied_by(where_pred, predicate)?;
                if imp == 0 {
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
        let so = sift_pdl_pg_f2_store_open(base.rel.cast())?;
        base.store = (so).cast();
        if !map_leaves(heap.cast(), base) {
            if let Some(r) = reject.as_deref_mut() {
                r.code = PDL_ERR_INVALID_OBJ_DEF;
                r.msg = Some(format!(
                    "base index \"{bname}\" does not store column {}",
                    required_columns(heap.cast(), base.required.cast(), base.leaf)?
                ));
                r.detail = Some(format!(
                    "The derived index requires {}.",
                    required_columns(heap.cast(), base.required.cast(), ptr::null())?
                ));
            }
            return Ok(false);
        }
        if !((*ops).covers).is_null() && !call_ops_covers(ops, index, base)? {
            if let Some(r) = reject.as_deref_mut() {
                r.code = PDL_ERR_INVALID_OBJ_DEF;
                r.msg = Some(format!(
                    "base index \"{bname}\" does not cover derived index \"{}\"",
                    rel_name(index.cast())
                ));
                r.detail = Some(format!(
                    "The base must store {} and cover every row that satisfies the derived index predicate.",
                    required_columns(heap.cast(), base.required.cast(), ptr::null())?
                ));
            }
            return Ok(false);
        }
        Ok(true)
    }
}
pub(super) fn order_prefix(index: *const c_void, base: &CDerivedBase) -> i32 {
    let store = base.store.cast::<c_void>();
    let nkey = sift_pdl_store_nkey(store);
    let ikeys = sift_pdl_index_nkeys(index) as i32;
    let n = nkey.min(ikeys);
    let indkey = sift_pdl_indkey(index);
    let indopt = sift_pdl_indoption(index);
    let sflags = sift_pdl_store_sort(store);
    let kcols = sift_pdl_store_keys(store);
    unsafe { sift_derived_order_prefix(n, indkey, indopt, sflags, kcols, base.leaf) }
}
pub(crate) fn derived_base_oid_rs(
    heap: *mut sift_abi::HostRel,
    indexoid: u32,
) -> Result<u32, SiftError> {
    if rel_am(heap.cast()) == sift_pdl_tbl_am() {
        return Ok(rel_oid(heap.cast()));
    }
    let a = sift_pdl_pg_find_base(heap.cast(), u64::from(indexoid))?;
    Ok(a as u32)
}
pub(super) fn required_attrs(
    index: *mut sift_abi::HostRel,
) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    let pr = sift_pdl_pg_relation_get_index_predicate(index.cast())?;
    let attrs = sift_pdl_pg_pull_varattnos(pr, ptr::null_mut())?;
    let ex = sift_pdl_pg_relation_get_index_expressions(index.cast())?;
    let mut req = sift_pdl_pg_pull_varattnos(ex, attrs)?;
    let natts = sift_pdl_index_natts(index.cast()) as i32;
    let indkey = sift_pdl_indkey(index.cast());
    for i in 0..natts {
        let k = i32::from(unsafe { *indkey.add(i as usize) });
        if k != 0 {
            req = bms_add_pg(req, k - PDL_FIRST_LOW_ATTNO)?;
        }
    }
    Ok(req)
}
pub(crate) fn derived_base_of_rs(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut c_void,
) -> Result<CDerivedBase, SiftError> {
    let natts = rel_natts(heap.cast());
    let mut base = CDerivedBase {
        rel,
        store: store.cast(),
        required: required_attrs(index)?.cast(),
        leaf: palloc_pg(((natts + 1) as usize) * size_of::<i16>(), false)?.cast(),
    };
    let _ = map_leaves(heap.cast(), &mut base);
    Ok(base)
}
pub(crate) fn derived_bound_rs(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
) -> Result<CDerivedBase, SiftError> {
    let mut base = CDerivedBase {
        rel,
        store: ptr::null_mut(),
        leaf: ptr::null_mut(),
        required: ptr::null_mut(),
    };
    if !rel.is_null() {
        let natts = rel_natts(heap.cast());
        base.required = required_attrs(index)?.cast();
        base.leaf = palloc_pg(((natts + 1) as usize) * size_of::<i16>(), false)?.cast();
        let pr = sift_pdl_pg_relation_get_index_predicate(index.cast())?;
        if !covering(heap, index, &mut base, pr, None)? {
            base.rel = ptr::null_mut();
        }
    }
    Ok(base)
}
pub(crate) fn derived_bind_rs(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> Result<CDerivedBase, SiftError> {
    let oid = derived_base_oid_rs(heap, rel_oid(index.cast()))?;
    let rel = if oid == rel_oid(heap.cast()) {
        heap
    } else if oid != 0 {
        sift_pdl_pg_try_relation_open(u64::from(oid), PDL_ACCESS_SHARE_LOCK)?.cast()
    } else {
        ptr::null_mut()
    };
    let base = derived_bound_rs(heap, index, rel)?;
    if base.rel.is_null() && !rel.is_null() && rel != heap {
        sift_pdl_pg_relation_close(rel.cast(), PDL_ACCESS_SHARE_LOCK)?;
    }
    Ok(base)
}
pub(crate) fn derived_depend_rs(
    index: *mut sift_abi::HostRel,
    old: u32,
    base: *mut c_void,
) -> Result<(), SiftError> {
    let target = rel_oid(base);
    let kind = rel_kind(base);
    if old == target || (kind != PDL_RELKIND_INDEX && kind != PDL_RELKIND_PART_INDEX) {
        return Ok(());
    }
    sift_pdl_pg_lock_relation(base, PDL_ACCESS_SHARE_LOCK)?;
    sift_pdl_pg_base_dependencies(
        u64::from(rel_oid(index.cast())),
        u64::from(old),
        u64::from(target),
    )
}
pub(crate) fn derived_base_names_rs(name: *const c_char) -> Result<*mut c_void, SiftError> {
    if name.is_null() {
        return Ok(ptr::null_mut());
    }
    let a = sift_pdl_pg_split_identifier_string(name.cast_mut().cast(), u64::from(b'.'))?;
    let names = a.0;
    if a.1 == 0 || names.is_null() || list_len(names.cast()) > 2 {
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
    heap: *mut sift_abi::HostRel,
    name: *const c_char,
) -> Result<u32, SiftError> {
    let names = derived_base_names_rs(name)?;
    let nlen = list_len(names.cast());
    let schema = if nlen == 2 {
        let ns = sift_pdl_pg_get_namespace_oid(list_nth_ptr(names.cast(), 0), 1)?;
        if ns == 0 {
            return Ok(0);
        }
        ns as u32
    } else {
        0
    };
    let mk = sift_pdl_pg_list_make1_oid(u64::from(rel_oid(heap.cast())))?;
    let mut heaps = mk;
    if sift_pdl_is_partition(heap.cast()) != 0 {
        let anc = sift_pdl_pg_get_partition_ancestors(u64::from(rel_oid(heap.cast())))?;
        let cc = sift_pdl_pg_list_concat(heaps, anc)?;
        heaps = cc;
    }
    let last_name = list_nth_ptr(names.cast(), nlen - 1);
    let col_am = sift_pdl_col_am();
    let mut base = 0u32;
    for i in 0..list_len(heaps.cast()) {
        let oid = list_nth_oid(heaps.cast(), i);
        let ns_oid = if schema != 0 {
            schema
        } else {
            let n = sift_pdl_pg_get_rel_namespace(u64::from(oid))?;
            n as u32
        };
        let rl = sift_pdl_pg_get_relname_relid(last_name, u64::from(ns_oid))?;
        let idx = rl as u32;
        if idx != 0 {
            let am_a = sift_pdl_pg_relid_relam(u64::from(idx))?;
            let hr = sift_pdl_pg_index_get_relation(u64::from(idx), 1)?;
            if am_a as u32 == col_am && hr as u32 == oid {
                base = idx;
                break;
            }
        }
    }
    list_free_pg(heaps.cast())?;
    Ok(base)
}
pub(crate) fn derived_partition_base_rs(
    base: u32,
    heap: *mut sift_abi::HostRel,
) -> Result<u32, SiftError> {
    if base == 0 {
        return Ok(0);
    }
    let hr = sift_pdl_pg_index_get_relation(u64::from(base), 0)?;
    if hr as u32 == rel_oid(heap.cast()) {
        return Ok(base);
    }
    let il = sift_pdl_pg_relation_get_index_list(heap.cast())?;
    let indexes = il;
    let col_am = sift_pdl_col_am();
    let mut result = 0u32;
    for i in 0..list_len(indexes.cast()) {
        let idx = list_nth_oid(indexes.cast(), i);
        let ip = sift_pdl_pg_get_rel_relispartition(u64::from(idx))?;
        let am_a = sift_pdl_pg_relid_relam(u64::from(idx))?;
        if ip != 0 && am_a as u32 == col_am {
            let pa = sift_pdl_pg_get_partition_ancestors(u64::from(idx))?;
            let parents = pa;
            let mem = sift_pdl_pg_list_member_oid(parents, u64::from(base));
            if mem != 0 {
                result = idx;
            }
            list_free_pg(parents.cast())?;
            if result != 0 {
                break;
            }
        }
    }
    list_free_pg(indexes.cast())?;
    Ok(result)
}
pub(crate) fn derived_base_close_rs(
    base: &mut CDerivedBase,
    heap: *mut sift_abi::HostRel,
) -> Result<(), SiftError> {
    if !base.rel.is_null() && base.rel != heap {
        sift_pdl_pg_relation_close(base.rel.cast(), PDL_ACCESS_SHARE_LOCK)?;
    }
    base.rel = ptr::null_mut();
    Ok(())
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_preagg_pdl_pg_derived_bind: sift_pg_base::FnTable<12> =
    sift_pg_base::FnTable([
        sync::sift_derived_base_close as *const ::core::ffi::c_void,
        sync::sift_derived_identity as *const ::core::ffi::c_void,
        sync::sift_derived_localize_base as *const ::core::ffi::c_void,
        sync::sift_derived_set_options as *const ::core::ffi::c_void,
        sync::sift_derived_sync_index_partitions as *const ::core::ffi::c_void,
        sync::sift_derived_sync_parent_depend as *const ::core::ffi::c_void,
        choose::sift_am_oid_is_derived as *const ::core::ffi::c_void,
        choose::sift_derived_base_of as *const ::core::ffi::c_void,
        choose::sift_derived_base_oid as *const ::core::ffi::c_void,
        choose::sift_derived_bind as *const ::core::ffi::c_void,
        choose::sift_derived_bound as *const ::core::ffi::c_void,
        choose::sift_derived_plan_base_oid as *const ::core::ffi::c_void,
    ]);
