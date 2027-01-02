use crate::common::set_batch_rows;
use crate::consts::SVD_PG_EXPR;
pub(crate) use crate::leaf::ops::{
    sift_pg_map_chunk_cx, sift_pg_map_dist_values, sift_pg_map_elem_eval, sift_pg_map_float_overflow,
    sift_pg_map_group_update_cells, sift_pg_map_group_update_dist, sift_pg_map_my_pid, sift_pg_map_un_emit_derive,
    sift_pg_map_un_emit_derive_all,
};
use crate::map::abi::CMapPreagg;
use crate::map::emit::{sift_agg_map_dim_build_keys, sift_agg_map_dim_emit_prep};
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggDistRef;
use sift_pg_f2_storage::storage::preagg::v2_read::section::distinct_values;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;

use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::SVEC_I64;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::zero::FromZeros;
pub(crate) fn prep_batch_rs(mr: &mut CMapPreagg<'_>, n: u32, eval_derives: bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        let run = mr.run;
        let bs = run.out().batch();
        mr.keep.fill(0);
        let nel = mr.run.nel().max(0) as usize;
        for c in 0..nel {
            set_batch_rows(&mut mr.ev[c], n)?;
        }
        if !mr.eev.is_null()
            && !(mr.pb.bin_direct && mr.pb.where_bin_mask != 0x3F)
            && !mr.pb.enum_where
            && !mr.pb.key_eq_exact
        {
            sift_pg_map_elem_eval(&mut *mr.eev, &mr.ev[0], n, &mut mr.keep)?;
        } else {
            for i in 0..(n as usize) {
                mr.keep[i >> 6] |= 1u64 << (i & 63);
            }
        }
        if mr.month_key_idx >= 0 && !mr.dim_ctx.month_shifted {
            run.out().start(run.key_slot(mr.month_key_idx), SVEC_I64, n)?;
        }
        sift_agg_map_dim_emit_prep(mr, n)?;
        for c in 0..nel {
            let vec = CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
                sel: ptr::null_mut(),
                all_valid: false,
                dense: true,
                nan: ptr::null(),
                ..mr.ev[c].parts()
            })?;
            run.out().put_elem(c, vec);
        }
        let batch = &mut *bs;
        *batch = FromZeros::new_zeroed();
        batch.n_raw = n as u16;
        let nwords = (n as usize).div_ceil(64);
        let mut active = 0u16;
        for w in 0..nwords {
            let word = mr.keep[w];
            batch.mask[w] = word;
            active = active.wrapping_add(word.count_ones() as u16);
        }
        batch.n_active = active;
        batch.all_active = active == n as u16;
        if active == 0 {
            return Ok(());
        }
        if mr.dim_ctx.nresid > 0 {
            crate::source::qual_dim::sift_r3_rs_map_dim_eval_resid(mr, &mut *bs)?;
            if (*bs).n_active == 0 {
                return Ok(());
            }
        }
        if !eval_derives {
            return Ok(());
        }
        let em_ptr = ptr::addr_of!((*mr.run.raw()).em);
        if mr.dim_ctx.has_ldim_derive {
            let nderive = mr.run.spec().nderive.max(0) as usize;
            for k in 0..nderive {
                if mr.dim_ctx.derive_on[k] {
                    let is_pg = mr.run.spec().derive[k].kind == SVD_PG_EXPR;
                    sift_pg_map_un_emit_derive(&*em_ptr, k as i32, is_pg, n)?;
                }
            }
        } else {
            sift_pg_map_un_emit_derive_all(&*em_ptr, n)?;
        }
        if (*bs).n_active == 0 {
            return Ok(());
        }
        super::jexpr_memo::eval_jexpr_memo_rs(mr, &*bs)?;
        sift_agg_map_dim_build_keys(mr, n)?;
        Ok(())
    }
}
pub(super) fn emit_group_rs(mr: &mut CMapPreagg<'_>, ndist: c_int, n: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let run = mr.run;
        let (p, bs) = (&*run.pipe(), run.out().batch());
        for (j, slot) in run.cell_filter_slots() {
            *mr.argvec.add(j) = if slot < 0 { ptr::null_mut() } else { run.out().vec(slot) };
        }
        Ok(if ndist > 0 {
            let d0 = *mr.dist_aggs as usize;
            let apply_filter = !mr.pb.bin_direct && mr.pb.aggs.as_slice()[d0].nn_meas < 0;
            set_batch_rows(&mut mr.dv, n)?;
            for i in 0..(ndist as usize) {
                *mr.argvec.add(*mr.dist_aggs.add(i) as usize) = ptr::addr_of_mut!(mr.dv);
            }
            sift_pg_map_group_update_dist(
                &mut *p.group,
                sift_pg_base::guard::opt_slice(mr.dist_aggs, ndist as usize),
                &*bs,
                mr.keyvec.as_ref(),
                mr.argvec.as_ref(),
                apply_filter,
            )?;
        } else {
            let argvec = if mr.pb.bin_direct || mr.pb.enum_direct { None } else { mr.argvec.as_ref() };
            sift_pg_map_group_update_cells(&mut *p.group, &*bs, mr.keyvec.as_ref(), argvec, &*mr.acc)?;
        })
    }
}
const CORRUPT_DIST_MSG: &str = "sift: a set of distinct values names more codes than its dictionary holds";
pub(super) unsafe fn dist_values_buf_rs(
    rref: *const SiftPreaggDistRef,
    bytes: *const u8,
    dvals: *mut i64,
    cap: u32,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let nv =
            sift_pg_map_dist_values(&*rref, bytes.as_ref(), sift_pg_base::guard::opt_slice_mut(dvals, cap as usize))?;
        if nv > cap {
            return Err(sift_host::SiftError::corrupt_data(CORRUPT_DIST_MSG));
        }
        Ok(nv)
    }
}
pub(super) unsafe fn dist_read_one_rs(
    gran: &CPreaggGran,
    rref: *const SiftPreaggDistRef,
    dvals: *mut i64,
    cap: u32,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let p;
        let bytes = if (*rref).len > 0 {
            p = distinct_values(gran, &*rref)?;
            p.as_ptr()
        } else {
            ptr::null()
        };
        Ok(dist_values_buf_rs(rref, bytes, dvals, cap)?)
    }
}
