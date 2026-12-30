use crate::c::sift_host_free;
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::f2::scope::store::common;
use crate::host::{p_list_free, p_list_len};
use crate::scope::store::abi::CExtVec;
use crate::scope::store::lineage::api;
use crate::scope::store::lineage::handoff::CSiftHandoffAffPart;
use crate::scope::store::lineage::remap::{CScopeGenerationRunV3, CSiftHandoffRemap};
use crate::scope::store::pg::access;
use crate::scope::store::pg::lin::*;
use crate::scope::store::pg::part_manifest::{sift_pg_part_blocks, sift_pg_part_open};
use crate::scope::store::pg::{host_try_copy, sift_scope_am_pairs};
use crate::scope::store::pg::{reads, storage};
use crate::scope::store::prebuilt_lineage::CSiftLineageLog;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::slot_rt;
use crate::scope::store::types::CGenMap;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftExtent;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard;
pub(crate) unsafe fn sift_pg_w4_v3_remap_run(
    old: *const SiftScopeMetaC,
    diff: *const CSiftF2PartDiff,
    log: *const CSiftLineageLog,
    aff: *mut CSiftHandoffAffPart,
    naff: u32,
    naff_runs: u32,
    runs: *mut CScopeGenerationRunV3,
    read_bloom: u64,
    ok_out: *mut bool,
    out: *mut CSiftHandoffRemap,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut part_to_aff = CGenMap::default();
        let mut retired_set = [0u64; 135]; // SiftU64Set (1080 bytes)
        let mut added_set = [0u64; 135];
        sift_pg_base::guard::call_host(|err| {
            host_try_copy(err, || {
                slot_rt::sift_f2s_gen_map_init(&mut part_to_aff, naff.max(4));
                let aff_s = sift_pg_base::guard::opt_slice(aff, (naff) as usize);
                for a in 0..naff {
                    slot_rt::sift_f2s_gen_map_put(
                        &mut part_to_aff,
                        aff_s[a as usize].part_id + 1,
                        a,
                    );
                }
            })
        })?;
        let d = &*diff;
        let res: Result<(), sift_host::SiftError> = (|| {
            sift_pg_base::guard::call_host(|err| {
                storage::sift_f2s_pg_u64set_init(
                    retired_set.as_mut_ptr().cast(),
                    u64::from(d.nretired.max(4)),
                    err,
                )
            })?;
            sift_pg_base::guard::call_host(|err| {
                storage::sift_f2s_pg_u64set_init(
                    added_set.as_mut_ptr().cast(),
                    u64::from(d.nadded.max(4)),
                    err,
                )
            })?;
            let retired_s = sift_pg_base::guard::opt_slice(d.retired, d.nretired as usize);
            for i in 0..d.nretired as usize {
                sift_pg_base::guard::call_host(|err| {
                    storage::sift_f2s_pg_u64set_add(
                        retired_set.as_mut_ptr().cast(),
                        retired_s[i],
                        err,
                    )
                })?;
            }
            let added_s = sift_pg_base::guard::opt_slice(d.added, d.nadded as usize);
            for i in 0..d.nadded as usize {
                sift_pg_base::guard::call_host(|err| {
                    storage::sift_f2s_pg_u64set_add(
                        added_set.as_mut_ptr().cast(),
                        added_s[i].part_gen,
                        err,
                    )
                })?;
            }
            sift_pg_base::guard::call_host(|err| {
                host_try_copy(err, || {
                    *ok_out = api::sift_f2s_lineage_plan_remap(
                        old.cast(),
                        diff,
                        log.cast(),
                        aff.cast(),
                        naff,
                        naff_runs,
                        runs,
                        (&raw const part_to_aff).cast(),
                        retired_set.as_ptr().cast(),
                        added_set.as_ptr().cast(),
                        read_bloom,
                        out,
                    )
                })
            })
        })();
        if !part_to_aff.gen_arr.is_null() {
            sift_host_free(part_to_aff.gen_arr);
        }
        if !part_to_aff.val_arr.is_null() {
            sift_host_free(part_to_aff.val_arr);
        }
        let mut ign = sift_abi::SiftErrBuf::default();
        let _ = storage::sift_f2s_pg_u64set_free(retired_set.as_mut_ptr().cast(), &mut ign);
        let _ = storage::sift_f2s_pg_u64set_free(added_set.as_mut_ptr().cast(), &mut ign);
        res
    }
}
pub(crate) unsafe fn sift_pg_w4_preagg_candidates(
    heap: *mut HostRel,
    oids_out: &mut *mut u32,
    n_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut oids: *mut u8 = ptr::null_mut();
        sift_pg_base::guard::call_host(|err| {
            host_try_copy(err, || {
                oids = crate::host::sift_preagg_stored_candidates(heap, 0, ptr::null()).cast();
            })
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
    index: *mut HostRel,
    creating: bool,
    pred_attnos: *mut i16,
    max_attnos: i32,
    nattnos_out: &mut i32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *nattnos_out = 0;
        *ok_out = false;
        let specs = {
            let mut result_p1 = ptr::null_mut();
            reads::sift_f2s_pg_scope_specs_w6a_validate_index_shape(
                index.cast(),
                &raw mut result_p1,
            ) as usize as *const ScopeSpecsPrefix
        };
        let mut exprs = ptr::null_mut();
        sift_pg_base::guard::call_host(|err| {
            storage::sift_f2s_pg_relation_get_index_expressions(index.cast(), &raw mut exprs, err)
        })?;
        let mut pred = ptr::null_mut();
        sift_pg_base::guard::call_host(|err| {
            storage::sift_f2s_pg_relation_get_index_predicate(index.cast(), &raw mut pred, err)
        })?;
        let nkey = i32::from(sift_pg_sys::pg_pg_index_nkeyatts(
            sift_pg_sys::pg_relation_index(index.cast()),
        ));
        let pairs = sift_scope_am_pairs(index);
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
            || specs.is_null()
            || (*specs).n != 1
            || !(*(*specs).s.as_ptr().read()).cols.is_null()
            || (*(*specs).s.as_ptr().read()).max_multiplicity != 0.0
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
        let mut atts = ptr::null_mut();
        let mut nvars = 0i32;
        crate::scope::store::pg::pred::sift_pg_pull_var_attnos(
            pred.cast_const().cast(),
            &mut atts,
            &mut nvars,
        )?;
        let n = nvars.min(max_attnos).max(0) as usize;
        let pred_attnos_s = sift_pg_base::guard::opt_slice_mut(pred_attnos, n);
        let atts_s = sift_pg_base::guard::opt_slice(atts, n);
        for i in 0..n {
            pred_attnos_s[i] = atts_s[i] as i16;
        }
        *nattnos_out = n as i32;
        *ok_out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_pg_w6a_part_blocks_add(
    index: *mut HostRel,
    hdr: u32,
    gen_val: u64,
    vec: &mut CExtVec,
) -> Result<(), sift_host::SiftError> {
    let mut cp = ptr::null_mut();
    unsafe { sift_pg_part_open(index, hdr, gen_val, 0, &mut cp) }?;
    let mut cb = 0i32;
    let mut cext = ptr::null_mut();
    unsafe { sift_pg_part_blocks(cp, &mut cb, &mut cext) }?;
    for &e in unsafe { guard::opt_slice(cext, cb.max(0) as usize) } {
        let st3 = unsafe {
            crate::scope::store::pg::part_manifest::sift_pg_w6a_ext_vec_add(vec, e.start, e.nblocks)
        };
        st3?;
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_pg_w6a_part_blocks_init(
    _index: *mut u8,
    part: *mut sift_pg_col::host::types::CSiftPart,
    vec: &mut CExtVec,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut nb, mut base) = (0i32, ptr::null_mut());
        let st = sift_pg_part_blocks(part, &mut nb, &mut base);
        if st.is_ok() {
            vec.ext = base;
            vec.n = nb;
            vec.cap = nb;
        }
        st
    }
}
pub(crate) unsafe fn sift_pg_w6a_bridge_rel_flags(
    rel: *mut HostRel,
    is_col_or_tbl_out: &mut bool,
    is_scoped_out: &mut bool,
    has_deps_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let ok = unsafe { reads::sift_f2s_pg_w6a_bridge_rel_flags(rel.cast()) != 0 };
    *is_col_or_tbl_out = ok;
    *is_scoped_out = false;
    *has_deps_out = false;
    if !ok {
        return Ok(());
    }
    let scoped = unsafe { reads::sift_f2s_pg_f2_scoped(rel.cast()) != 0 };
    *is_scoped_out = scoped;
    if !scoped {
        let mut scopes: *mut u8 = ptr::null_mut();
        sift_pg_base::guard::call_host(|err| unsafe {
            host_try_copy(err, || {
                scopes = api::sift_f2s_scope_dependents(rel).cast();
            })
        })?;
        *has_deps_out = !scopes.is_null();
        p_list_free(scopes.cast());
    }
    Ok(())
}
pub(crate) unsafe fn sift_pg_w6a_bridge_part_extents<D>(
    rel: *mut HostRel,
    part_id: u64,
    desc: *const D,
    dvext_out: &mut *mut CSiftExtent,
    ndv_out: &mut i32,
    blocks_out: &mut *mut CSiftExtent,
    nblocks_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *dvext_out = ptr::null_mut();
        *blocks_out = ptr::null_mut();
        *nblocks_out = 0;
        {
            crate::scope::store::pg::pg_try_copy(|| {
                *ndv_out = crate::host::sift_dv_extents(rel, desc.cast(), dvext_out)
            })
        }?;
        let d = &*desc.cast::<CSiftPartDesc>();
        if (d.ext_flags & 1) == 0 {
            let mut part = ptr::null_mut();
            crate::scope::store::pg::part_manifest::sift_pg_part_open_desc(
                rel,
                ptr::from_ref(d).cast(),
                part_id as u32,
                &mut part,
            )?;
            if !(*(part)).is_packed {
                return sift_pg_part_blocks(part, nblocks_out, blocks_out);
            }
        }
        Ok(())
    }
}
