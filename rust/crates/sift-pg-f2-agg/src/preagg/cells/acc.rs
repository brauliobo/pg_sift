use super::*;

use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PDIM_MONTH, pag_month_first_day};
use crate::preagg::filter::{
    cells_to, sift_agg_preagg_dist_to, sift_agg_preagg_fcols_put, sift_agg_preagg_fcols_reset,
};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::HostPreaggBlock;
use sift_abi::acc::Acc;
use sift_abi::handles::SiftAggPreagg;
use sift_f2_agg::preagg::{
    FloatMeasInput, IntMeasInput, MeasAccResult, dim_key_meas_acc, float_sum_overflowed, try_float_meas_acc,
    try_int_meas_acc, uuid_be_words,
};
use sift_host::SiftError;
use sift_pg_agg_abi::svec_typed::SvecMut;
use sift_pg_agg_exec::abi::vec::make_strview;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec, CSiftVecParts, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW, SVEC_UUID};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::alloc_typed;
use sift_pg_core::sys::hll::{SiftHll, sift_hll_check, sift_hll_init, sift_hll_merge_blob};
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggDistRef;
use sift_pg_f2_storage::storage::preagg::v2_read::section::{PreaggSection, distinct_values_batch};
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
use sift_vec::VEC_LEN;
#[inline]
fn float_meas_input(pm: &CSiftPreaggMeasure) -> FloatMeasInput {
    let f = unsafe { pm.u.f };
    FloatMeasInput {
        count_nonnull: pm.count_nonnull,
        flags: pm.flags,
        sum_hi: f.sum_hi,
        sum_lo: f.sum_lo,
        min_f: f.min_f,
        max_f: f.max_f,
    }
}
#[inline]
fn float_sum_lost(agg_kind: u32, is_float: bool, pm: &CSiftPreaggMeasure) -> bool {
    if !is_float {
        return false;
    }
    float_sum_overflowed(agg_kind, true, float_meas_input(pm))
}
#[inline]
unsafe fn write_meas_result(res: MeasAccResult, out: &mut Acc) -> bool {
    unsafe {
        match res {
            MeasAccResult::Direct { n, v0, v1 } => {
                let o = out;
                o.n = n;
                o.v0 = v0;
                o.v1 = v1;
                true
            }
            MeasAccResult::FloatSum { hi, lo, n } => {
                sift_f2e_pg_cells_f64_sum_acc(hi, lo, n, out);
                true
            }
            MeasAccResult::Overflow => false,
        }
    }
}
pub(crate) unsafe fn try_meas_acc_inner(kind: u32, is_float: bool, pm: &CSiftPreaggMeasure, out: &mut Acc) -> bool {
    unsafe {
        let res = if !is_float {
            let im = pm.u.i;
            try_int_meas_acc(
                kind,
                IntMeasInput {
                    count_nonnull: pm.count_nonnull,
                    sum_lo: im.sum_lo,
                    sum_hi: im.sum_hi,
                    min_i: im.min_i,
                    max_i: im.max_i,
                },
            )
        } else {
            let fm = float_meas_input(pm);
            let nan_val = if kind == SAGG_AVG {
                pm_nan_avg(pm)
            } else if kind == SAGG_SUM {
                pm_nan_sum(pm)
            } else {
                pm_nan(pm)
            };
            try_float_meas_acc(kind, fm, nan_val, f8_inf_nan())
        };
        write_meas_result(res, out)
    }
}
pub(crate) unsafe fn sift_agg_preagg_try_meas_acc(
    a: &sift_pg_base::abi::agg_types::CSiftAggCall,
    pm: &CSiftPreaggMeasure,
    out: &mut Acc,
) -> bool {
    let is_float = sift_pg_agg_exec::compat::agg1_exec_ffi::agg_class_of_oid(a.arg.typid) == SAGG_C_F64;
    unsafe { try_meas_acc_inner(a.kind, is_float, pm, out) }
}
pub(super) unsafe fn cell_acc(
    pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    cd: &CSiftPreaggCubeDesc,
    gran: &CPreaggGran,
    granule: u32,
    cell_idx: u32,
    gr: StoredCell<'_>,
    out_sl: &mut [MaybeUninit<Acc>],
) -> Result<bool, SiftError> {
    unsafe {
        for (ju, slot) in out_sl.iter_mut().enumerate() {
            let j = ju as c_int;
            let mut ai = CCellsAggInfo::default();
            sift_f2e_pg_cells_agg_info(pa.as_ptr().cast(), pb.as_ptr(), j, &mut ai);
            let dst = slot.write(Acc::default());
            let is_float = ai.arg_class == SAGG_C_F64;
            match ai.src {
                ASRC_ROWS => dst.n = gr.row_count as i64,
                ASRC_DIM => {
                    let d = ai.idx as usize;
                    let nonnull = if cd.dim_kind[d] == SIFT_PDIM_NULLFLAG {
                        gr.keys[d] != 0
                    } else {
                        ((gr.dim_null_mask >> (d as u32)) & 1) == 0
                    };
                    let res = dim_key_meas_acc(ai.agg_kind, gr.keys[d], gr.row_count, nonnull);
                    if !write_meas_result(res, dst) {
                        return Ok(false);
                    }
                }
                ASRC_MEAS => {
                    let pm = gr.measure(ai.idx);
                    let ok = if ai.linear {
                        sift_f2e_pg_cells_line_acc(pb.as_ptr(), j, pm, dst)
                    } else {
                        !float_sum_lost(ai.agg_kind, is_float, pm) && try_meas_acc_inner(ai.agg_kind, is_float, pm, dst)
                    };
                    if !ok {
                        return Ok(false);
                    }
                }
                ASRC_HLL => {
                    let sk_ref = gr.sketch(ai.idx as usize);
                    if sk_ref.len != 0 {
                        let blob = PreaggSection::new(sift_pg_base::pg::held(gran.rel), &*gran.pp)
                            .read_values(u64::from(sk_ref.off), u64::from(sk_ref.len))?;
                        if !sift_hll_check(blob.as_ptr(), sk_ref.len) {
                            return Ok(false);
                        }
                        let hll = alloc_typed::<SiftHll>(1, false)?;
                        sift_hll_init(hll, sift_pg_f2_storage::storage::leaf::pg_mcxt_current());
                        sift_hll_merge_blob(hll, blob.as_ptr());
                        dst.n = AGGGEN_INIT;
                        dst.v0 = hll as u64;
                    }
                }
                ASRC_COND_STREAM => {
                    let mut rc = 0u64;
                    let mut meas = CSiftPreaggMeasure {
                        count_nonnull: 0,
                        flags: 0,
                        scale_or_special: 0,
                        u: CSiftPreaggMeasureU { i: CSiftPreaggMeasI::default() },
                    };
                    if sift_f2e_pg_cells_cond_lookup(pb.as_ptr(), granule, cell_idx, ai.idx as u16, &mut rc, &mut meas)
                    {
                        if ai.agg_kind == SAGG_COUNT_STAR {
                            dst.n = rc as i64;
                        } else if float_sum_lost(ai.agg_kind, is_float, &meas)
                            || !try_meas_acc_inner(ai.agg_kind, is_float, &meas, dst)
                        {
                            return Ok(false);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(true)
    }
}
#[inline]
pub(crate) unsafe fn put_image(
    v: &mut CSiftVec,
    dict: &CSiftGranuleDict,
    code: u32,
    row: usize,
) -> Result<(), SiftError> {
    if code >= dict.n {
        return Err(super::code_past_dictionary());
    }
    if dict.off.is_null() || dict.bytes.is_null() {
        return Err(SiftError::invariant("invalid preaggregate dictionary entry"));
    }
    unsafe {
        let mut dst = SvecMut::from_raw(v.ty(), v.data_mut_ptr(), row + 1)?;
        let i = code as usize;
        let offsets = opt_slice(dict.off, i + 2);
        let (start, end) = (offsets[i], offsets[i + 1]);
        let bytes = opt_slice(dict.bytes.add(start as usize).cast::<u8>(), (end - start) as usize);
        match dst {
            SvecMut::Uuid(_) => {
                dst.write_key(row, uuid_be_words(bytes))?;
            }
            SvecMut::StrView(xs) => {
                xs[row].write(make_strview(bytes));
            }
            _ => return Err(SiftError::invariant("invalid dictionary image vector")),
        }
        Ok(())
    }
}
pub(super) unsafe fn kb_reset(v: &CPreaggCellsView, pb: &HostPreaggBlock) -> Result<(), SiftError> {
    unsafe {
        *v.kb_n = 0;
        if !v.fc.is_null() && v.eval_fclause_mask != 0 {
            sift_agg_preagg_fcols_reset(&mut *v.fc, pb)?;
        }
        let nkeys = v.nkeys.max(0) as usize;
        opt_slice_mut(v.kb_valid, nkeys).fill([0; VEC_WORDS]);
        opt_slice_mut(v.kb_any_null, nkeys).fill(false);
        let (key_types, key_scales, kb_datas) =
            (opt_slice(v.key_type, nkeys), opt_slice(v.key_scale, nkeys), opt_slice(v.kb_data, nkeys));
        let kb_vec_mu: *mut MaybeUninit<CSiftVec> = v.kb_vec.cast();
        let kb_vp_mu: *mut MaybeUninit<*mut CSiftVec> = v.kb_vp.cast();
        let (kb_vecs, kb_vps) = (opt_slice_mut(kb_vec_mu, nkeys), opt_slice_mut(kb_vp_mu, nkeys));
        for (i, &d) in opt_slice(v.key_dim, nkeys).iter().enumerate() {
            let kt = key_types[i];
            let dict = if d >= 0 && kt == SVEC_DICT32 {
                ptr::from_ref(&opt_slice(v.dict, (d as usize) + 1)[d as usize].d).cast()
            } else {
                ptr::null()
            };
            let vp = kb_vecs[i].write(CSiftVec::from_parts(CSiftVecParts {
                data: kb_datas[i].cast(),
                dense: true,
                r#type: kt,
                scale: key_scales[i] as i16,
                dict,
                ..Default::default()
            })?);
            kb_vps[i].write(vp);
        }
    }
    Ok(())
}
pub(super) unsafe fn kb_put(
    pb: &HostPreaggBlock,
    v: &CPreaggCellsView,
    cd: &CSiftPreaggCubeDesc,
    grp: &CSiftPreaggGroupHdr,
) -> Result<(), SiftError> {
    unsafe {
        let r = *v.kb_n as usize;
        *v.kb_n += 1;
        let gr = grp;
        let nkeys = v.nkeys.max(0) as usize;
        let (key_types, kb_datas) = (opt_slice(v.key_type, nkeys), opt_slice(v.kb_data, nkeys));
        let (kb_valids, kb_any_nulls, kb_vecs) =
            (opt_slice_mut(v.kb_valid, nkeys), opt_slice_mut(v.kb_any_null, nkeys), opt_slice_mut(v.kb_vec, nkeys));
        for (i, &d) in opt_slice(v.key_dim, nkeys).iter().enumerate() {
            if d < 0 {
                continue;
            }
            let du = d as usize;
            let is_null = ((gr.dim_null_mask >> (d as u32)) & 1) != 0;
            let kt = key_types[i];
            if !is_null {
                if kt == SVEC_DICT32 {
                    let dp: *mut MaybeUninit<u32> = kb_datas[i].cast();
                    opt_slice_mut(dp, r + 1)[r].write(dict_code(gr.keys[du], &opt_slice(v.dict, du + 1)[du].d)?);
                } else if kt == SVEC_UUID || kt == SVEC_STRVIEW {
                    let dict = &opt_slice(v.dict, du + 1)[du].d;
                    put_image(&mut kb_vecs[i], dict, dict_code(gr.keys[du], dict)?, r)?;
                } else {
                    let val = if !v.bin_out[i].is_null() && cd.dim_kind[du] == SIFT_PDIM_MONTH {
                        i64::from(pag_month_first_day(gr.keys[du] as i32))
                    } else {
                        gr.keys[du]
                    };
                    let dp: *mut MaybeUninit<i64> = kb_datas[i].cast();
                    opt_slice_mut(dp, r + 1)[r].write(val);
                }
                kb_valids[i][r >> 6] |= 1u64 << (r & 63);
            } else if kt == SVEC_DICT32 {
                let dp: *mut MaybeUninit<u32> = kb_datas[i].cast();
                opt_slice_mut(dp, r + 1)[r].write(opt_slice(v.dict, du + 1)[du].d.n);
            }
            kb_any_nulls[i] |= is_null;
        }
        if !v.fc.is_null() && v.eval_fclause_mask != 0 {
            sift_agg_preagg_fcols_put(&mut *v.fc, pb, gr, r as i32)?;
        }
        Ok(())
    }
}
unsafe fn kb_finish(pa: &SiftAggPreagg, pb: &HostPreaggBlock, v: &CPreaggCellsView) -> Result<(), SiftError> {
    unsafe {
        let n = *v.kb_n as u16;
        let nkeys = v.nkeys.max(0) as usize;
        let (any_nulls, kb_valids, kb_vecs) =
            (opt_slice(v.kb_any_null, nkeys), opt_slice_mut(v.kb_valid, nkeys), opt_slice_mut(v.kb_vec, nkeys));
        for i in 0..nkeys {
            let vp = &mut kb_vecs[i];
            let any_null = any_nulls[i];
            *vp = CSiftVec::from_parts(CSiftVecParts {
                len: n,
                all_valid: !any_null,
                valid: if any_null { kb_valids[i].as_mut_ptr() } else { ptr::null_mut() },
                ..vp.parts()
            })?;
            if !v.bin_out[i].is_null() {
                sift_f2e_pg_cells_kb_bin_key(pa.as_ptr().cast(), pb.as_ptr(), i as i32, vp)?;
            }
        }
    }
    Ok(())
}
pub(super) unsafe fn cells_flush(
    pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    v: &CPreaggCellsView,
    acc: &[Acc],
) -> Result<(), SiftError> {
    unsafe {
        kb_finish(pa, pb, v)?;
        let n = *v.kb_n as u16;
        cells_to(v, pb, acc, n)?;
        kb_reset(v, pb)?;
        Ok(())
    }
}
pub(super) unsafe fn merge_cells(
    pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    v: &CPreaggCellsView,
    stored: PreaggCells<'_>,
    cells: &[c_int],
    acc: &[Acc],
) -> Result<(), SiftError> {
    unsafe {
        let cd = stored.cube();
        kb_reset(v, pb)?;
        for (iu, &ci) in cells.iter().enumerate() {
            let i = iu as c_int;
            if ci >= 0 {
                kb_put(pb, v, cd, stored.get(ci as u32).header())?;
            } else {
                *v.kb_n += 1;
            }
            let kbn = *v.kb_n;
            if kbn == (VEC_LEN as i32) || iu + 1 == cells.len() {
                let start = ((i + 1 - kbn) as usize) * (v.naggs as usize);
                cells_flush(pa, pb, v, &acc[start..])?;
            }
        }
        Ok(())
    }
}
pub(super) struct DistSetVec {
    pub(super) vals: Vec<Vec<i64>>,
}
pub(super) unsafe fn read_dist(
    pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    v: &CPreaggCellsView,
    stored: PreaggCells<'_>,
    cells: &[c_int],
    j: c_int,
) -> Result<Option<DistSetVec>, SiftError> {
    unsafe {
        let mut ai = CCellsAggInfo::default();
        sift_f2e_pg_cells_agg_info(pa.as_ptr().cast(), pb.as_ptr(), j, &mut ai);
        let nc = cells.len();
        let cells_sl = cells;
        let mut vals = Vec::with_capacity(nc);
        if ai.src == ASRC_DIM_DIST {
            let d = ai.idx as usize;
            for &cell in cells_sl {
                let gr = stored.get(cell as u32);
                if ((gr.dim_null_mask >> (d as u32)) & 1) != 0 {
                    vals.push(Vec::new());
                } else {
                    vals.push(vec![gr.keys[d]]);
                }
            }
            return Ok(Some(DistSetVec { vals }));
        }
        let by_dict = preagg_dict_dim(ai.dist_kind);
        let mut refs: Vec<&SiftPreaggDistRef> = Vec::with_capacity(nc.max(1));
        let mut payloads: Vec<&[u8]> = vec![&[]; nc];
        for &cell in cells_sl {
            let r_ref = stored.get(cell as u32).dist(ai.idx as usize);
            let mode = r_ref.mode & SIFT_PDIST_MODE_MASK;
            if mode == SIFT_PDIST_OVERFLOW
                || (mode != SIFT_PDIST_EMPTY && sift_f2_preagg::merge_exec::is_int_dist_mode(mode) == by_dict)
            {
                return Ok(None);
            }
            refs.push(r_ref);
        }
        if nc > 0 {
            distinct_values_batch(stored.gran(), &refs, &mut payloads[..nc])?;
        }
        for i in 0..nc {
            let n = sift_preagg_dist_values(
                ptr::from_ref(refs[i]).cast(),
                payloads[i].as_ptr(),
                v.scratch,
                SIFT_PAG_DIST_BM_BITS as u32,
            );
            if n > SIFT_PAG_DIST_BM_BITS as u32 {
                return Ok(None);
            }
            vals.push(if n > 0 { opt_slice(v.scratch, n as usize).to_vec() } else { Vec::new() });
        }
        Ok(Some(DistSetVec { vals }))
    }
}
#[inline]
pub(super) unsafe fn dist_flush(
    pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    v: &CPreaggCellsView,
    j: c_int,
) -> Result<(), SiftError> {
    unsafe {
        kb_finish(pa, pb, v)?;
        let n = *v.kb_n as u16;
        let dv = &mut *v.dvec;
        *dv = CSiftVec::from_parts(CSiftVecParts {
            len: n,
            all_valid: true,
            valid: ptr::null_mut(),
            dense: true,
            ..dv.parts()
        })?;
        sift_agg_preagg_dist_to(v, j, n)?;
        kb_reset(v, pb)?;
        Ok(())
    }
}
#[inline]
pub(super) unsafe fn dist_put_val(
    pb: &HostPreaggBlock,
    v: &CPreaggCellsView,
    cd: &CSiftPreaggCubeDesc,
    kd: Option<&CSiftKeyDict>,
    kind: u8,
    val: i64,
    grp: &CSiftPreaggGroupHdr,
) -> Result<(), SiftError> {
    unsafe {
        let r = *v.kb_n as usize;
        if kind == SIFT_PDIM_IMAGE32 {
            let dict = &kd.ok_or_else(|| SiftError::invariant("missing distinct image dictionary"))?.d;
            put_image(&mut *v.dvec, dict, dict_code(val, dict)?, r)?;
        } else {
            sift_agg_preagg_dict_str_vec(&*v.dvec, kd, val, r as u32)?;
        }
        kb_put(pb, v, cd, grp)
    }
}
pub(super) unsafe fn merge_dist(
    pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    v: &CPreaggCellsView,
    stored: PreaggCells<'_>,
    cells: &[c_int],
    j: c_int,
    sets: &DistSetVec,
) -> Result<(), SiftError> {
    unsafe {
        let mut ai = CCellsAggInfo::default();
        sift_f2e_pg_cells_agg_info(pa.as_ptr().cast(), pb.as_ptr(), j, &mut ai);
        let kd = if ai.src == ASRC_DIM_DIST { v.dict.add(ai.idx as usize) } else { v.dist_dict.add(j as usize) };
        let dtype = if ai.arg_typid == UUIDOID {
            SVEC_UUID
        } else if preagg_dict_dim(ai.dist_kind) {
            SVEC_STRVIEW
        } else {
            SVEC_I64
        };
        *v.dvec = crate::common::make_sift_vec(v.ddata.cast(), ptr::null_mut(), 0, false, true, dtype, ptr::null())?;
        kb_reset(v, pb)?;
        for (i, &cell) in cells.iter().enumerate() {
            sift_pg_base::pg::error::check_interrupts()?;
            let grp = stored.get(cell as u32);
            for &val in &sets.vals[i] {
                dist_put_val(pb, v, stored.cube(), kd.as_ref(), ai.dist_kind, val, &grp)?;
                if *v.kb_n == (VEC_LEN as i32) {
                    dist_flush(pa, pb, v, j)?;
                }
            }
        }
        if *v.kb_n > 0 {
            dist_flush(pa, pb, v, j)?;
        }
        Ok(())
    }
}
