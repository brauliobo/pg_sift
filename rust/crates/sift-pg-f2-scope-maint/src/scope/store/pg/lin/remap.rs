use crate::f2::scope::store::common;
use crate::host::{p_list_free, p_list_len};

use crate::scope::store::lineage::api;
use crate::scope::store::pg::access;
use crate::scope::store::pg::part_manifest::sift_pg_part_blocks;
use crate::scope::store::pg::{host_try_copy, sift_scope_am_pairs};
use crate::scope::store::pg::{reads, storage};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftExtent;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard;
pub(crate) unsafe fn sift_pg_w4_preagg_candidates(
    heap: Option<&HostRel>,
    oids_out: &mut *mut u32,
    n_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut oids: *mut u8 = ptr::null_mut();
        crate::scope::store::pg::pg_try_copy(|| {
            oids = crate::host::sift_preagg_stored_candidates(
                heap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                0,
                ptr::null(),
            )
            .cast();
        })?;
        let n = p_list_len(oids.cast());
        let arr = if n > 0 {
            let p = match common::host_palloc(n * size_of::<u32>(), false) {
                Ok(p) => p.cast::<u32>(),
                Err(e) => {
                    p_list_free(oids.cast());
                    return Err(e);
                }
            };
            let p_s = sift_pg_base::guard::opt_slice_mut(p, n);
            for (slot, oid) in p_s.iter_mut().zip(sift_pg_base::pg::ast::list_iter_oid(oids.cast())) {
                *slot = oid;
            }
            p
        } else {
            ptr::null_mut()
        };
        p_list_free(oids.cast());
        *oids_out = arr;
        *n_out = n as i32;
        Ok(())
    }
}
pub(crate) unsafe fn sift_pg_w4_preagg_pred_exact(
    derived: *mut u8,
    scope_pred: *const u8,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut pp = ptr::null_mut();
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_relation_get_index_predicate(derived.cast(), &raw mut pp, err)
    })?;
    if scope_pred.is_null() {
        *ok_out = pp.is_null();
        return Ok(());
    }
    if pp.is_null() {
        *ok_out = false;
        return Ok(());
    }
    let mut a1_u1: u64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_predicate_implied_by(pp, scope_pred.cast(), &raw mut a1_u1, err)
    })?;
    if a1_u1 == 0 {
        *ok_out = false;
        return Ok(());
    }
    let mut a2_u1: u64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_predicate_implied_by(scope_pred.cast(), pp, &raw mut a2_u1, err)
    })?;
    *ok_out = a2_u1 != 0;
    Ok(())
}
pub(crate) unsafe fn sift_pg_w6a_validate_index_shape(
    index: &HostRel,
    creating: bool,
    pred_attnos: *mut i16,
    max_attnos: i32,
    nattnos_out: &mut i32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *nattnos_out = 0;
        *ok_out = false;
        let specs = super::super::probe::scope_specs(index.as_ptr().cast());
        let mut exprs = ptr::null_mut();
        sift_pg_base::guard::call_host(|err| {
            storage::sift_f2s_pg_relation_get_index_expressions(index.as_ptr().cast(), &raw mut exprs, err)
        })?;
        let mut pred = ptr::null_mut();
        sift_pg_base::guard::call_host(|err| {
            storage::sift_f2s_pg_relation_get_index_predicate(index.as_ptr().cast(), &raw mut pred, err)
        })?;
        let nkey = i32::from(sift_pg_sys::pg_pg_index_nkeyatts(sift_pg_sys::pg_relation_index(index.as_ptr().cast())));
        let pairs = sift_scope_am_pairs(index.as_ptr());
        let mut pred_ok = true;
        if !pred.is_null() {
            let mut pok_u1: u64 = 0;
            sift_pg_base::guard::call_host(|err| {
                storage::sift_f2s_pg_derived_predicate_ok(pred, &raw mut pok_u1, err)
            })?;
            pred_ok = pok_u1 != 0;
        }
        let reason: Option<&core::ffi::CStr> = if !exprs.is_null() || nkey > 2 {
            Some(c"Specify a member column and optionally a time column.")
        } else if pairs.is_null()
            || !specs.as_ref().is_some_and(|specs| {
                specs.n == 1
                    && specs
                        .s
                        .first()
                        .and_then(|spec| spec.as_ref())
                        .is_some_and(|spec| spec.cols.is_null() && spec.max_multiplicity == 0.0)
            })
        {
            Some(c"Specify one pairs declaration.")
        } else if !pred_ok {
            Some(c"The predicate must use immutable built-in functions.")
        } else {
            None
        };
        if let Some(msg) = reason {
            if creating {
                return sift_pg_base::guard::call_host(|err| {
                    access::sift_f2s_pg_error_w6a_validate_index_shape(msg.as_ptr().cast(), err)
                });
            }
            return Ok(());
        }
        let columns = crate::scope::store::pg::pred::clause_columns(pred.cast_const().cast())?;
        let n = columns.len().min(max_attnos.max(0) as usize);
        sift_pg_base::guard::opt_slice_mut(pred_attnos, n).copy_from_slice(&columns[..n]);
        *nattnos_out = n as i32;
        *ok_out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_pg_w6a_bridge_rel_flags(
    rel: &HostRel,
    is_col_or_tbl_out: &mut bool,
    is_scoped_out: &mut bool,
    has_deps_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let ok = unsafe { reads::sift_f2s_pg_w6a_bridge_rel_flags(rel.as_ptr().cast()) != 0 };
    *is_col_or_tbl_out = ok;
    *is_scoped_out = false;
    *has_deps_out = false;
    if !ok {
        return Ok(());
    }
    let scoped = unsafe { reads::sift_f2s_pg_f2_scoped(rel.as_ptr().cast()) != 0 };
    *is_scoped_out = scoped;
    if !scoped {
        let mut scopes: *mut u8 = ptr::null_mut();
        sift_pg_base::guard::call_host(|err| unsafe {
            host_try_copy(err, || {
                scopes = api::sift_f2s_scope_dependents(rel.as_ptr()).cast();
            })
        })?;
        *has_deps_out = !scopes.is_null();
        p_list_free(scopes.cast());
    }
    Ok(())
}
pub(crate) unsafe fn sift_pg_w6a_bridge_part_extents(
    rel: &HostRel,
    part_id: u64,
    desc: &crate::shared::SiftPartDesc,
    ext: &mut Vec<CSiftExtent>,
    limit: usize,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut dv = ptr::null_mut();
        let n = crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_dv_extents(rel, ptr::from_ref(desc).cast(), &mut dv)
        })?;
        let d = &*ptr::from_ref(desc).cast::<CSiftPartDesc>();
        let blocks = if d.ext_flags & 1 == 0 {
            let part = crate::scope::store::pg::part_manifest::sift_pg_part_open_desc(Some(rel), d, part_id as u32)?;
            sift_pg_part_blocks(part.as_ref())?
        } else {
            Vec::new()
        };
        let dv = guard::opt_slice(dv, n as usize);
        if ext.len() + blocks.len() + dv.len() + 1 > limit {
            return Ok(false);
        }
        ext.extend(blocks);
        if desc.flags & sift_abi::format::SIFT_PART_FLAG_PACKED_SLOT as u16 != 0 {
            ext.push(CSiftExtent { start: desc.header_blk, nblocks: 1 });
        }
        ext.extend_from_slice(dv);
        Ok(true)
    }
}
