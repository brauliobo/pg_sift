//! Rust orchestration replacing the loops and multi-step PG sequences from
//! `f2_scope_pg_lin_leaf.c`, `f2_scope_pg_rel.c`, `f2_scope_pg_w4_leaf.c`,
//! and `f2_scope_pg_w6a_leaf.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CSiftExtent;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::host::p_list_free;
use crate::host::p_list_len;
use crate::host::p_list_nth_oid;
use sift_pg_base::abi::sift_types::CSiftPartDesc;

use crate::scope::store::abi::CExtVec;
use crate::scope::store::lineage::handoff::CSiftHandoffAffPart;
use crate::scope::store::lineage::remap::CScopeGenerationRunV3;
use crate::scope::store::lineage::remap::CSiftHandoffRemap;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::part_manifest::sift_pg_part_blocks;
use crate::scope::store::pg::part_manifest::sift_pg_part_open;
use crate::scope::store::pg::sift_scope_am_pairs;
use crate::scope::store::prebuilt_lineage::CSiftLineageLog;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::types::CGenMap;
use crate::scope::store::types::CSiftPart;

use crate::scope::store::pg::lin::*;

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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut part_to_aff: CGenMap = core::mem::zeroed();
        let mut retired_set = [0u64; 135]; // SiftU64Set (1080 bytes)
        let mut added_set = [0u64; 135];
        crate::try_status!(host_try_copy(err, || {
            crate::scope::store::slot_rt::sift_f2s_gen_map_init(&mut part_to_aff, naff.max(4));
            for a in 0..naff {
                crate::scope::store::slot_rt::sift_f2s_gen_map_put(
                    &mut part_to_aff,
                    (*aff.add(a as usize)).part_id + 1,
                    a,
                );
            }
        }));
        let d = &*diff;
        crate::try_status!({
            crate::scope::store::pg::storage::sift_f2s_pg_u64set_init(
                retired_set.as_mut_ptr().cast(),
                u64::from(d.nretired.max(4)),
                err,
            )
        });
        crate::try_status!({
            crate::scope::store::pg::storage::sift_f2s_pg_u64set_init(
                added_set.as_mut_ptr().cast(),
                u64::from(d.nadded.max(4)),
                err,
            )
        });
        for i in 0..d.nretired as usize {
            crate::try_status!({
                crate::scope::store::pg::storage::sift_f2s_pg_u64set_add(
                    retired_set.as_mut_ptr().cast(),
                    *d.retired.add(i),
                    err,
                )
            });
        }
        for i in 0..d.nadded as usize {
            crate::try_status!(crate::scope::store::pg::storage::sift_f2s_pg_u64set_add(
                added_set.as_mut_ptr().cast(),
                (*d.added.add(i)).part_gen,
                err,
            ));
        }
        let st3 = host_try_copy(err, || {
            *ok_out = crate::scope::store::lineage::api::sift_f2s_lineage_plan_remap(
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
        });

        if !part_to_aff.gen_arr.is_null() {
            sift_host_free(part_to_aff.gen_arr);
        }
        if !part_to_aff.val_arr.is_null() {
            sift_host_free(part_to_aff.val_arr);
        }

        let _ = crate::scope::store::pg::storage::sift_f2s_pg_u64set_free(
            retired_set.as_mut_ptr().cast(),
            err,
        );

        let _ = crate::scope::store::pg::storage::sift_f2s_pg_u64set_free(
            added_set.as_mut_ptr().cast(),
            err,
        );

        st3
    }
}

pub(crate) unsafe fn sift_pg_w4_preagg_candidates(
    heap: *mut HostRel,
    oids_out: &mut *mut u32,
    n_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut oids: *mut c_void = ptr::null_mut();
        crate::try_status!(host_try_copy(err, || {
            oids = crate::host::sift_preagg_stored_candidates(heap, 0, ptr::null());
        }));
        let n = p_list_len(oids as usize as u64);
        let arr = if n > 0 {
            let p =
                crate::f2::scope::store::common::host_alloc_cur(n * size_of::<u32>(), false, err)
                    .cast::<u32>();
            if p.is_null() {
                p_list_free(oids as usize as u64);
                return SiftStatus::ErrOom;
            }
            for i in 0..n {
                *p.add(i) = p_list_nth_oid(oids as usize as u64, i);
            }
            p
        } else {
            ptr::null_mut()
        };
        p_list_free(oids as usize as u64);
        *oids_out = arr;
        *n_out = n as i32;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_pg_w4_preagg_pred_exact(
    derived: *mut c_void,
    scope_pred: *const c_void,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pa_p1 = core::ptr::null_mut();
    crate::try_status!(unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_relation_get_index_predicate(
            derived,
            &raw mut pa_p1,
            err,
        )
    });
    let pp = pa_p1;
    if scope_pred.is_null() {
        *ok_out = pp.is_null();
        return SiftStatus::Ok;
    }
    if pp.is_null() {
        *ok_out = false;
        return SiftStatus::Ok;
    }
    let mut a1_u1: u64 = 0;
    let st1 = unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_predicate_implied_by(
            pp,
            scope_pred.cast_mut(),
            &raw mut a1_u1,
            err,
        )
    };
    if st1 != SiftStatus::Ok || a1_u1 == 0 {
        *ok_out = false;
        return st1;
    }
    let mut a2_u1: u64 = 0;
    let st2 = unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_predicate_implied_by(
            scope_pred.cast_mut(),
            pp,
            &raw mut a2_u1,
            err,
        )
    };
    *ok_out = st2 == SiftStatus::Ok && a2_u1 != 0;
    st2
}

pub(crate) unsafe fn sift_pg_w6a_validate_index_shape(
    index: *mut HostRel,
    creating: bool,
    pred_attnos: *mut i16,
    max_attnos: i32,
    nattnos_out: &mut i32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *nattnos_out = 0;
        *ok_out = false;
        let specs = {
            ({
                let mut result_p1 = core::ptr::null_mut();
                crate::scope::store::pg::reads::sift_f2s_pg_scope_specs_w6a_validate_index_shape(
                    index.cast(),
                    &raw mut result_p1,
                )
            }) as usize as *const ScopeSpecsPrefix
        };
        let mut ea_p1 = core::ptr::null_mut();
        crate::try_status!(
            crate::scope::store::pg::storage::sift_f2s_pg_relation_get_index_expressions(
                index.cast(),
                &raw mut ea_p1,
                err,
            )
        );
        let exprs = ea_p1;
        let mut pa_p1 = core::ptr::null_mut();
        crate::try_status!(
            crate::scope::store::pg::storage::sift_f2s_pg_relation_get_index_predicate(
                index.cast(),
                &raw mut pa_p1,
                err,
            )
        );
        let pred = pa_p1;
        let nkey =
            crate::scope::store::pg::reads::sift_f2s_pg_index_relation_get_number_of_key_attributes(
                index.cast(),
            ) as i32;
        let pairs = sift_scope_am_pairs(index);
        let mut pred_ok = true;
        if !pred.is_null() {
            let mut pok_u1: u64 = 0;
            crate::try_status!(
                crate::scope::store::pg::storage::sift_f2s_pg_derived_predicate_ok(
                    pred,
                    &raw mut pok_u1,
                    err
                )
            );
            pred_ok = pok_u1 != 0;
        }
        let reason: Option<&core::ffi::CStr> = if !exprs.is_null() || nkey > 2 {
            Some(c"Specify a member column and optionally a time column.")
        } else if pairs.is_null()
            || specs.is_null()
            || (*specs).n != 1
            || !(*(*specs).s[0]).cols.is_null()
            || (*(*specs).s[0]).max_multiplicity != 0.0
        {
            Some(c"Specify one pairs declaration.")
        } else if !pred_ok {
            Some(c"The predicate must use immutable built-in functions.")
        } else {
            None
        };
        if let Some(msg) = reason {
            if creating {
                return crate::scope::store::pg::access::sift_f2s_pg_error_w6a_validate_index_shape(
                    msg.as_ptr().cast_mut().cast(),
                    err,
                );
            }
            return SiftStatus::Ok;
        }
        let mut atts = ptr::null_mut();
        let mut nvars = 0i32;
        crate::try_status!(crate::scope::store::pg::pred::sift_pg_pull_var_attnos(
            pred, &mut atts, &mut nvars, err
        ));
        let n = nvars.min(max_attnos).max(0) as usize;
        for i in 0..n {
            *pred_attnos.add(i) = *atts.add(i) as i16;
        }
        *nattnos_out = n as i32;
        *ok_out = true;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_pg_w6a_part_blocks_add(
    index: *mut HostRel,
    hdr: u32,
    gen_val: u64,
    vec: &mut CExtVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cp = ptr::null_mut();
    crate::try_status!(unsafe { sift_pg_part_open(index, hdr, gen_val, 0, &mut cp, err) });
    let mut cb = 0i32;
    let mut cext = ptr::null_mut();
    crate::try_status!(unsafe { sift_pg_part_blocks(cp, &mut cb, &mut cext, err) });
    for &e in unsafe { sift_pg_base::guard::opt_slice(cext, cb.max(0) as usize) } {
        let st3 = unsafe {
            crate::scope::store::pg::part_manifest::sift_pg_w6a_ext_vec_add(
                vec, e.start, e.nblocks, err,
            )
        };
        sift_pg_base::try_status!(st3);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w6a_part_blocks_init(
    _index: *mut c_void,
    part: *mut sift_pg_col::host::types::CSiftPart,
    vec: &mut CExtVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nb = 0i32;
    let mut base = ptr::null_mut();
    let st = unsafe { sift_pg_part_blocks(part, &mut nb, &mut base, err) };
    if st == SiftStatus::Ok {
        vec.ext = base;
        vec.n = nb;
        vec.cap = nb;
    }
    st
}

pub(crate) unsafe fn sift_pg_w6a_bridge_rel_flags(
    rel: *mut HostRel,
    is_col_or_tbl_out: &mut bool,
    is_scoped_out: &mut bool,
    has_deps_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ok = unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_w6a_bridge_rel_flags(rel.cast()) != 0
    };
    *is_col_or_tbl_out = ok;
    *is_scoped_out = false;
    *has_deps_out = false;
    if !ok {
        return SiftStatus::Ok;
    }
    let scoped = unsafe { crate::scope::store::pg::reads::sift_f2s_pg_f2_scoped(rel.cast()) != 0 };
    *is_scoped_out = scoped;
    if !scoped {
        let mut scopes: *mut c_void = ptr::null_mut();
        crate::try_status!(unsafe {
            host_try_copy(err, || {
                scopes = crate::scope::store::lineage::api::sift_f2s_scope_dependents(rel);
            })
        });
        *has_deps_out = !scopes.is_null();
        p_list_free(scopes as usize as u64);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w6a_bridge_part_extents<D>(
    rel: *mut HostRel,
    part_id: u64,
    desc: *const D,
    dvext_out: &mut *mut CSiftExtent,
    ndv_out: &mut i32,
    blocks_out: &mut *mut CSiftExtent,
    nblocks_out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *dvext_out = ptr::null_mut();
        *blocks_out = ptr::null_mut();
        *nblocks_out = 0;
        crate::try_status!(host_try_copy(err, || {
            *ndv_out = crate::host::sift_dv_extents(rel, desc.cast(), dvext_out)
        }));
        let d = &*desc.cast::<CSiftPartDesc>();
        // SIFT_PART_EXT_REMOTE = 1 << 0 (0x01)
        if (d.ext_flags & 1) == 0 {
            let mut part = ptr::null_mut();
            crate::try_status!(
                crate::scope::store::pg::part_manifest::sift_pg_part_open_desc(
                    rel,
                    core::ptr::from_ref(d).cast(),
                    part_id as u32,
                    &mut part,
                    err,
                )
            );
            if !(*(part.cast::<CSiftPart>())).is_packed {
                return sift_pg_part_blocks(part, nblocks_out, blocks_out, err);
            }
        }
        SiftStatus::Ok
    }
}
