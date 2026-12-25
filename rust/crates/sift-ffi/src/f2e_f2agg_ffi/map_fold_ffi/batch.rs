//! Batch preparation, group emission, and distinct-value decoding replacing `map_preagg.c`.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_pg_map_chunk_cx, sift_pg_map_dist_batch_read, sift_pg_map_dist_read,
    sift_pg_map_dist_values, sift_pg_map_elem_eval, sift_pg_map_float_overflow,
    sift_pg_map_group_update_cells, sift_pg_map_group_update_dist, sift_pg_map_my_pid,
    sift_pg_map_un_emit_derive, sift_pg_map_un_emit_derive_all,
};
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::agg::SVEC_I64;

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::f2e_f2agg_ffi::make_sift_vec;
use crate::f2e_f2agg_ffi::map_abi::CMapPreagg;
use crate::f2e_f2agg_ffi::map_emit_ffi::{
    map_dim_eval_jexpr_rs, sift_agg_map_dim_build_keys, sift_agg_map_dim_emit_prep,
};
use crate::f2e_f2agg_ffi::map_helpers::{map_set_corrupt, map_spec_nvec};
use crate::f2e_f2agg_ffi::preagg_live_ffi::{CLiveDistRef, CLiveGran};
use crate::r3_f2as_ffi::err_failed;

const SVD_PG_EXPR: u32 = 7;

/// Pure Rust equivalent of `prep_batch` (`map_preagg.c`).
///
/// # Safety
/// `m` and `err` must be valid pointers.
pub(crate) unsafe fn prep_batch_rs(
    m: *mut CMapPreagg,
    n: u32,
    eval_derives: bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `m`, `m.u`, `m.spec`, and `err` are valid per caller contract.
    unsafe {
        let mr = &mut *m;
        let em = &(*mr.u).em;
        let bs = em.obs;
        mr.keep.fill(0);
        let nel = (*mr.u).nel.max(0) as usize;
        for c in 0..nel {
            mr.ev[c].len = n as u16;
        }
        if !mr.eev.is_null()
            && !(mr.pb.bin_direct && mr.pb.where_bin_mask != 0x3F)
            && !mr.pb.enum_where
        {
            sift_pg_map_elem_eval(mr.eev, mr.ev.as_ptr(), n, mr.keep.as_mut_ptr(), err);
            if err_failed(err) {
                return;
            }
        } else {
            for i in 0..(n as usize) {
                mr.keep[i >> 6] |= 1u64 << (i & 63);
            }
        }
        if mr.month_key_idx >= 0 && !mr.dim_ctx.month_shifted {
            let slot = *(*(*mr.u).pipe).key_slot.add(mr.month_key_idx as usize) as usize;
            **em.out.add(slot) = make_sift_vec(
                *em.out_data.add(slot),
                *em.out_valid.add(slot),
                n as u16,
                false,
                true,
                SVEC_I64,
                ptr::null(),
            );
        }
        sift_agg_map_dim_emit_prep(m, n);
        for i in 0..(n as usize) {
            *em.eidx.add(i) = i as u32;
        }
        let em_nel = em.nel.max(0) as usize;
        let em_ncols = em.ncols.max(0) as usize;
        for c in 0..em_nel {
            if *em.eused.add(c) {
                crate::flip5_agg_exec::gather::sift_vec_gather(
                    *em.out.add(em_ncols + c),
                    *em.out_valid.add(em_ncols + c),
                    *em.out_data.add(em_ncols + c),
                    &mr.ev[c],
                    em.eidx,
                    n,
                );
            }
        }
        *bs = core::mem::zeroed();
        (*bs).n_raw = n as u16;
        let nwords = (n as usize).div_ceil(64);
        let mut active = 0u16;
        for w in 0..nwords {
            let word = mr.keep[w];
            (*bs).mask[w] = word;
            active = active.wrapping_add(word.count_ones() as u16);
        }
        (*bs).n_active = active;
        (*bs).all_active = active == n as u16;
        if active == 0 {
            return;
        }
        if mr.dim_ctx.nresid > 0 {
            let _ = crate::r3_f2as_ffi::agg_qual_dim::sift_r3_rs_map_dim_eval_resid(
                m.cast(),
                bs.cast(),
                err,
            );
            if err_failed(err) || (*bs).n_active == 0 {
                return;
            }
        }
        if !eval_derives {
            return;
        }
        let em_ptr = ptr::addr_of!((*mr.u).em).cast::<c_void>();
        if mr.dim_ctx.has_ldim_derive {
            let nderive = (*mr.spec).nderive.max(0) as usize;
            for k in 0..nderive {
                if mr.dim_ctx.derive_on[k] {
                    let is_pg = (*mr.spec).derive[k].kind == SVD_PG_EXPR;
                    sift_pg_map_un_emit_derive(em_ptr, k as c_int, is_pg, n, err);
                    if err_failed(err) {
                        return;
                    }
                }
            }
        } else {
            sift_pg_map_un_emit_derive_all(em_ptr, n, err);
            if err_failed(err) {
                return;
            }
        }
        if (*bs).n_active == 0 {
            return;
        }
        map_dim_eval_jexpr_rs(m, bs, err);
        if err_failed(err) {
            return;
        }
        sift_agg_map_dim_build_keys(m, n);
    }
}

/// Pure Rust equivalent of `sift_pg_mp_emit_group` (`map_preagg.c`).
///
/// # Safety
/// `m` and `err` must be valid pointers.
pub(super) unsafe fn emit_group_rs(m: *mut CMapPreagg, ndist: c_int, n: u32, err: *mut SiftErrBuf) {
    // SAFETY: `m`, `m.u`, `m.spec`, `m.argvec`, `m.keyvec` are valid.
    unsafe {
        let mr = &mut *m;
        let em = &(*mr.u).em;
        let p = &*em.pipe;
        let bs = em.obs;
        let nvec = map_spec_nvec(mr.spec);
        for j in 0..nvec {
            let slot = *p.arg_slot.add(j);
            *mr.argvec.add(j) = if slot < 0 {
                ptr::null_mut()
            } else {
                *em.out.add(slot as usize)
            };
        }
        if ndist > 0 {
            let d0 = *mr.dist_aggs as usize;
            let apply_filter = !mr.pb.bin_direct
                && !(!mr.pb.dist_nn_meas.is_null() && *mr.pb.dist_nn_meas.add(d0) >= 0);
            mr.dv.len = n as u16;
            for i in 0..(ndist as usize) {
                *mr.argvec.add(*mr.dist_aggs.add(i) as usize) = ptr::addr_of_mut!(mr.dv);
            }
            sift_pg_map_group_update_dist(
                p.group,
                mr.dist_aggs,
                ndist,
                bs,
                mr.keyvec,
                mr.argvec,
                apply_filter,
                err,
            );
        } else {
            let argvec = if mr.pb.bin_direct || mr.pb.enum_direct {
                ptr::null()
            } else {
                mr.argvec.cast_const()
            };
            sift_pg_map_group_update_cells(p.group, bs, mr.keyvec, argvec, mr.acc.cast(), err);
        }
    }
}

const CORRUPT_DIST_MSG: &[u8] =
    b"sift: a set of distinct values names more codes than its dictionary holds";

/// Pure Rust equivalent of `sift_pg_mp_dist_values_buf` (`map_preagg.c`).
///
/// # Safety
/// `rref`, `dvals`, and `err` must be valid pointers.
pub(super) unsafe fn dist_values_buf_rs(
    rref: *const CLiveDistRef,
    bytes: *const u8,
    dvals: *mut i64,
    cap: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    // SAFETY: `sift_pg_map_dist_values` is `SIFT_HOST_TRY`-wrapped.
    let nv = unsafe { sift_pg_map_dist_values(rref, bytes, dvals, cap, err) };
    if !err_failed(err) && nv > cap {
        // SAFETY: `err` is valid.
        unsafe { map_set_corrupt(err, CORRUPT_DIST_MSG) };
    }
    nv
}

/// Pure Rust equivalent of `sift_pg_mp_dist_read_one` (`map_preagg.c`).
///
/// # Safety
/// `gran`, `rref`, `dvals`, and `err` must be valid pointers.
pub(super) unsafe fn dist_read_one_rs(
    gran: *const CLiveGran,
    rref: *const CLiveDistRef,
    dvals: *mut i64,
    cap: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    // SAFETY: `rref` and `gran` are valid.
    unsafe {
        let bytes = if (*rref).len > 0 {
            let p = sift_pg_map_dist_read(gran, rref, err);
            if err_failed(err) {
                return 0;
            }
            p
        } else {
            ptr::null()
        };
        dist_values_buf_rs(rref, bytes, dvals, cap, err)
    }
}
