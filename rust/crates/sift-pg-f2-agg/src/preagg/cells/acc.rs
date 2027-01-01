use super::*;
use crate::preagg::core::host::run_pg_res;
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
unsafe fn write_meas_result(res: MeasAccResult, out: *mut Acc) -> bool {
    unsafe {
        match res {
            MeasAccResult::Direct { n, v0, v1 } => {
                let o = &mut *out;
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
unsafe fn try_meas_acc_inner(kind: u32, is_float: bool, pm: &CSiftPreaggMeasure, out: *mut Acc) -> bool {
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
pub unsafe extern "C" fn sift_agg_preagg_try_meas_acc(
    a: *const sift_abi::handles::SiftAggCall,
    pm: *const CSiftPreaggMeasure,
    out: *mut Acc,
) -> bool {
    let (mut kind, mut is_float) = (0u32, false);
    unsafe {
        crate::abi_readers::cells_call_info(a.cast(), &mut kind, &mut is_float);
        try_meas_acc_inner(kind, is_float, &*pm, out)
    }
}
pub(super) unsafe fn cell_acc(
    pa: *const SiftAggPreagg,
    pb: *const HostPreaggBlock,
    cd: &CSiftPreaggCubeDesc,
    gran: *const CPreaggGran,
    granule: u32,
    cell_idx: u32,
    grp: *const CSiftPreaggGroupHdr,
    naggs: c_int,
    out: *mut Acc,
) -> Result<bool, SiftError> {
    unsafe {
        let gr = &*grp;
        let out_mu: *mut MaybeUninit<Acc> = out.cast();
        let out_sl = opt_slice_mut(out_mu, naggs.max(0) as usize);
        for (ju, slot) in out_sl.iter_mut().enumerate() {
            let j = ju as c_int;
            let mut ai = CCellsAggInfo::default();
            sift_f2e_pg_cells_agg_info(pa.cast(), pb, j, &mut ai);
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
                    let pm = &*pag_measure(grp, ai.idx);
                    let ok = if ai.linear {
                        sift_f2e_pg_cells_line_acc(pb, j, pm, dst)
                    } else {
                        !float_sum_lost(ai.agg_kind, is_float, pm) && try_meas_acc_inner(ai.agg_kind, is_float, pm, dst)
                    };
                    if !ok {
                        return Ok(false);
                    }
                }
                ASRC_HLL => {
                    let sk_ref = &*pag_sketch(cd, grp, ai.idx);
                    if sk_ref.len != 0 {
                        let blob = PreaggSection::new((*gran).rel, (*gran).pp)
                            .values(u64::from(sk_ref.off), u64::from(sk_ref.len))?;
                        if !sift_hll_check(blob, sk_ref.len) {
                            return Ok(false);
                        }
                        let hll = alloc_typed::<SiftHll>(1, false)?;
                        sift_hll_init(hll, sift_pg_f2_storage::storage::leaf::pg_mcxt_current());
                        sift_hll_merge_blob(hll, blob);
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
                    if sift_f2e_pg_cells_cond_lookup(pb, granule, cell_idx, ai.idx as u16, &mut rc, &mut meas) {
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
pub(super) unsafe fn kb_reset(v: &CPreaggCellsView, pb: *const HostPreaggBlock) {
    unsafe {
        *v.kb_n = 0;
        if !v.fc.is_null() && v.eval_fclause_mask != 0 {
            sift_agg_preagg_fcols_reset(&mut *v.fc, pb);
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
            let vp = kb_vecs[i].write(
                CSiftVec::from_parts(CSiftVecParts {
                    data: kb_datas[i].cast(),
                    valid: ptr::null_mut(),
                    sel: ptr::null_mut(),
                    len: 0,
                    all_valid: false,
                    dense: true,
                    r#type: kt,
                    scale: key_scales[i] as i16,
                    nan: ptr::null(),
                    dict,
                    typid: 0,
                    typlen: 0,
                    typbyval: false,
                })
                .unwrap_or_else(|_| CSiftVec::empty_typed(kt)),
            );
            kb_vps[i].write(vp);
        }
    }
}
pub(super) unsafe fn kb_put(
    pa: *const SiftAggPreagg,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    cd: &CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
) -> Result<(), SiftError> {
    unsafe {
        let r = *v.kb_n as usize;
        *v.kb_n += 1;
        let gr = &*grp;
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
                    let val =
                        if sift_f2e_pg_cells_has_bin_out(pa.cast(), i as i32) && cd.dim_kind[du] == SIFT_PDIM_MONTH {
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
unsafe fn kb_finish(
    pa: *mut SiftAggPreagg,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
) -> Result<*const *mut CSiftVec, SiftError> {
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
            if sift_f2e_pg_cells_has_bin_out(pa.cast(), i as i32) {
                sift_f2e_pg_cells_kb_bin_key(pa.cast(), pb, i as i32, vp)?;
            }
        }
    }
    Ok(v.kb_vp as *const *mut CSiftVec)
}
pub(super) unsafe fn cells_flush(
    pa: *mut SiftAggPreagg,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    acc: *const Acc,
) -> Result<(), SiftError> {
    unsafe {
        let keys = kb_finish(pa, pb, v)?;
        let n = *v.kb_n as u16;
        let fc = if v.eval_fclause_mask != 0 { v.fc } else { ptr::null_mut() };
        cells_to(v.group.cast(), fc, pb, keys, acc, n)?;
        kb_reset(v, pb);
        Ok(())
    }
}
pub unsafe extern "C" fn sift_agg_preagg_merge_cells(
    pa: *mut SiftAggPreagg,
    pb: *const HostPreaggBlock,
    gran: *const CPreaggGran,
    cells: *const c_int,
    ncells: c_int,
    acc: *const Acc,
) {
    unsafe { run_pg_res((), || merge_cells(pa, pb, gran, cells, ncells, acc)) }
}
pub(super) unsafe fn merge_cells(
    pa: *mut SiftAggPreagg,
    pb: *const HostPreaggBlock,
    gran: *const CPreaggGran,
    cells: *const c_int,
    ncells: c_int,
    acc: *const Acc,
) -> Result<(), SiftError> {
    unsafe {
        let mut v = CPreaggCellsView::default();
        sift_f2e_pg_cells_view(pa.cast(), pb, gran.cast(), &mut v);
        let cd = &*v.cd;
        kb_reset(&v, pb);
        for (iu, &ci) in opt_slice(cells, ncells.max(0) as usize).iter().enumerate() {
            let i = iu as c_int;
            if ci >= 0 {
                let grp = pag_group(cd, v.gran_cells, ci as u32);
                kb_put(pa.cast_const(), pb, &v, cd, grp)?;
            } else {
                *v.kb_n += 1;
            }
            let kbn = *v.kb_n;
            if kbn == (VEC_LEN as i32) || i == ncells - 1 {
                let start = ((i + 1 - kbn) as usize) * (v.naggs as usize);
                cells_flush(pa, pb, &v, acc.add(start))?;
            }
        }
        Ok(())
    }
}
pub(super) struct DistSetVec {
    pub(super) vals: Vec<Vec<i64>>,
}
pub(super) unsafe fn read_dist(
    pa: *const SiftAggPreagg,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    cd: &CSiftPreaggCubeDesc,
    gran: *const CPreaggGran,
    cells: *const c_int,
    ncells: c_int,
    j: c_int,
) -> Result<Option<DistSetVec>, SiftError> {
    unsafe {
        let mut ai = CCellsAggInfo::default();
        sift_f2e_pg_cells_agg_info(pa.cast(), pb, j, &mut ai);
        let nc = ncells.max(0) as usize;
        let cells_sl = opt_slice(cells, nc);
        let mut vals = Vec::with_capacity(nc);
        if ai.src == ASRC_DIM_DIST {
            let d = ai.idx as usize;
            for &cell in cells_sl {
                let gr = &*pag_group(cd, v.gran_cells, cell as u32);
                if ((gr.dim_null_mask >> (d as u32)) & 1) != 0 {
                    vals.push(Vec::new());
                } else {
                    vals.push(vec![gr.keys[d]]);
                }
            }
            return Ok(Some(DistSetVec { vals }));
        }
        let by_dict = preagg_dict_dim(ai.dist_kind);
        let mut refs: Vec<*const SiftPreaggDistRef> = Vec::with_capacity(nc.max(1));
        let mut payloads: Vec<*const u8> = vec![ptr::null(); nc.max(1)];
        for &cell in cells_sl {
            let grp = pag_group(cd, v.gran_cells, cell as u32);
            let r = pag_dist(cd, grp, ai.idx);
            let r_ref = &*r;
            let mode = r_ref.mode & SIFT_PDIST_MODE_MASK;
            if mode == SIFT_PDIST_OVERFLOW
                || (mode != SIFT_PDIST_EMPTY && sift_f2_preagg::merge_exec::is_int_dist_mode(mode) == by_dict)
            {
                return Ok(None);
            }
            refs.push(r);
        }
        if nc > 0 {
            distinct_values_batch(&*gran, &refs, &mut payloads[..nc])?;
        }
        for i in 0..nc {
            let n = sift_preagg_dist_values(refs[i].cast(), payloads[i], v.scratch, SIFT_PAG_DIST_BM_BITS as u32);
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
    pa: *mut SiftAggPreagg,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    j: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let keys = kb_finish(pa, pb, v)?;
        let n = *v.kb_n as u16;
        let dv = &mut *v.dvec;
        *dv = CSiftVec::from_parts(CSiftVecParts {
            len: n,
            all_valid: true,
            valid: ptr::null_mut(),
            dense: true,
            ..dv.parts()
        })?;
        let fc = if v.eval_fclause_mask != 0 { v.fc } else { ptr::null_mut() };
        sift_agg_preagg_dist_to(v.group, fc, pb, j, keys, v.dvec, n)?;
        kb_reset(v, pb);
        Ok(())
    }
}
#[inline]
pub(super) unsafe fn dist_put_val(
    pa: *const SiftAggPreagg,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    cd: &CSiftPreaggCubeDesc,
    kd: *const CSiftKeyDict,
    kind: u8,
    val: i64,
    grp: *const CSiftPreaggGroupHdr,
) -> Result<(), SiftError> {
    unsafe {
        let r = *v.kb_n as usize;
        if kind == SIFT_PDIM_IMAGE32 {
            let dict = &(*kd).d;
            put_image(&mut *v.dvec, dict, dict_code(val, dict)?, r)?;
        } else {
            sift_agg_preagg_dict_str_vec(v.dvec, kd, val, r as u32)?;
        }
        kb_put(pa, pb, v, cd, grp)
    }
}
pub(super) unsafe fn merge_dist(
    pa: *mut SiftAggPreagg,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    cd: &CSiftPreaggCubeDesc,
    cells: *const c_int,
    ncells: c_int,
    j: c_int,
    sets: &DistSetVec,
) -> Result<(), SiftError> {
    unsafe {
        let mut ai = CCellsAggInfo::default();
        sift_f2e_pg_cells_agg_info(pa.cast(), pb, j, &mut ai);
        let kd = if ai.src == ASRC_DIM_DIST { v.dict.add(ai.idx as usize) } else { v.dist_dict.add(j as usize) };
        let dtype = if ai.arg_typid == UUIDOID {
            SVEC_UUID
        } else if preagg_dict_dim(ai.dist_kind) {
            SVEC_STRVIEW
        } else {
            SVEC_I64
        };
        *v.dvec = crate::common::make_sift_vec(v.ddata.cast(), ptr::null_mut(), 0, false, true, dtype, ptr::null());
        kb_reset(v, pb);
        for (i, &cell) in opt_slice(cells, ncells.max(0) as usize).iter().enumerate() {
            sift_pg_base::pg::error::check_interrupts()?;
            let grp = pag_group(cd, v.gran_cells, cell as u32);
            for &val in &sets.vals[i] {
                dist_put_val(pa.cast_const(), pb, v, cd, kd, ai.dist_kind, val, grp)?;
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
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_preagg_cells_acc: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([sift_agg_preagg_merge_cells as *const (), sift_agg_preagg_try_meas_acc as *const ()]);
