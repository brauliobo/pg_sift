use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_f2_agg::preagg::{
    FloatMeasInput, IntMeasInput, MeasAccResult, dim_key_meas_acc, float_sum_overflowed,
    strview_pack_inline, try_float_meas_acc, try_int_meas_acc, uuid_be_words,
};
use sift_vec::VEC_LEN;

use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PDIM_MONTH, pag_month_first_day};
use crate::preagg::filter::{
    sift_agg_preagg_cells_to, sift_agg_preagg_dist_to, sift_agg_preagg_fcols_put,
    sift_agg_preagg_fcols_reset,
};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::source::totals::CAggAcc;
use sift_pg_agg_exec::{
    CSiftStrView, CSiftStrViewTail, CSiftVec, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW, SVEC_UUID,
};

use super::*;
use sift_abi::{HostPreaggBlock, SiftErrBuf};

#[inline]
unsafe fn float_meas_input(pm: &CSiftPreaggMeasure) -> FloatMeasInput {
    // SAFETY: caller guarantees `pm` holds float measure union variant.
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
unsafe fn float_sum_lost(agg_kind: u32, is_float: bool, pm: &CSiftPreaggMeasure) -> bool {
    if !is_float {
        return false;
    }
    // SAFETY: `is_float` is true.
    float_sum_overflowed(agg_kind, true, unsafe { float_meas_input(pm) })
}

#[inline]
unsafe fn write_meas_result(res: MeasAccResult, out: *mut CAggAcc) -> bool {
    match res {
        MeasAccResult::Direct { n, v0, v1 } => {
            // SAFETY: `out` is valid writable memory.
            unsafe {
                (*out).n = n;
                (*out).v0 = v0;
                (*out).v1 = v1;
            }
            true
        }
        MeasAccResult::FloatSum { hi, lo, n } => {
            // SAFETY: `out` is valid writable memory.
            unsafe { sift_f2e_pg_cells_f64_sum_acc(hi, lo, n, out) };
            true
        }
        MeasAccResult::Overflow => false,
    }
}

unsafe fn try_meas_acc_inner(
    kind: u32,
    is_float: bool,
    pm: &CSiftPreaggMeasure,
    out: *mut CAggAcc,
) -> bool {
    let res = if !is_float {
        // SAFETY: integer measure union variant.
        let im = unsafe { pm.u.i };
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
        // SAFETY: float measure union variant.
        let fm = unsafe { float_meas_input(pm) };
        let nan_val = if kind == SAGG_AVG {
            // SAFETY: float measure NaN extraction.
            unsafe { pm_nan_avg(pm) }
        } else if kind == SAGG_SUM {
            // SAFETY: float measure NaN extraction.
            unsafe { pm_nan_sum(pm) }
        } else {
            // SAFETY: float measure NaN extraction.
            unsafe { pm_nan(pm) }
        };
        try_float_meas_acc(kind, fm, nan_val, f8_inf_nan())
    };
    // SAFETY: `out` is valid.
    unsafe { write_meas_result(res, out) }
}

/// Convert a `SiftPreaggMeasure` into an `AggAcc`; returns false on float sum overflow.
///
/// # Safety
/// `a`, `pm`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_try_meas_acc(
    a: *const c_void,
    pm: *const CSiftPreaggMeasure,
    out: *mut CAggAcc,
) -> bool {
    let mut kind = 0u32;
    let mut is_float = false;
    // SAFETY: `a` and `pm` are valid.
    unsafe {
        crate::abi_readers::cells_call_info(a, &mut kind, &mut is_float);
        try_meas_acc_inner(kind, is_float, &*pm, out)
    }
}

pub(super) unsafe fn cell_acc(
    pa: *const c_void,
    pb: *const HostPreaggBlock,
    cd: &CSiftPreaggCubeDesc,
    gran: *const c_void,
    granule: u32,
    cell_idx: u32,
    grp: *const CSiftPreaggGroupHdr,
    naggs: c_int,
    out: *mut CAggAcc,
) -> bool {
    // SAFETY: `grp` is valid.
    let gr = unsafe { &*grp };
    for j in 0..naggs {
        let mut ai = CCellsAggInfo::default();
        // SAFETY: `j < naggs`.
        let dst = unsafe {
            sift_f2e_pg_cells_agg_info(pa, pb, j, &mut ai);
            let dst = out.add(j as usize);
            *dst = CAggAcc::default();
            dst
        };
        let is_float = ai.arg_class == SAGG_C_F64;
        match ai.src {
            ASRC_ROWS => {
                // SAFETY: `dst` is valid.
                unsafe { (*dst).n = gr.row_count as i64 };
            }
            ASRC_DIM => {
                let d = ai.idx as usize;
                let nonnull = if cd.dim_kind[d] == SIFT_PDIM_NULLFLAG {
                    gr.keys[d] != 0
                } else {
                    ((gr.dim_null_mask >> (d as u32)) & 1) == 0
                };
                let res = dim_key_meas_acc(ai.agg_kind, gr.keys[d], gr.row_count, nonnull);
                // SAFETY: `dst` is valid writable memory.
                if !unsafe { write_meas_result(res, dst) } {
                    return false;
                }
            }
            ASRC_MEAS => {
                // SAFETY: `ai.idx < cd.nmeasures`.
                let pm = unsafe { &*pag_measure(grp, ai.idx) };
                if ai.linear {
                    // SAFETY: computes linear transform accumulator.
                    if !unsafe { sift_f2e_pg_cells_line_acc(pb, j, pm, dst) } {
                        return false;
                    }
                } else {
                    // SAFETY: checks float sum overflow before converting.
                    if unsafe { float_sum_lost(ai.agg_kind, is_float, pm) } {
                        return false;
                    }
                    // SAFETY: converts measure to accumulator.
                    if !unsafe { try_meas_acc_inner(ai.agg_kind, is_float, pm, dst) } {
                        return false;
                    }
                }
            }
            ASRC_HLL => {
                // SAFETY: `ai.idx < cd.nsketches`.
                let sk_ref = unsafe { &*pag_sketch(cd, grp, ai.idx) };
                if sk_ref.len != 0 {
                    // SAFETY: merges HLL sketch blob.
                    if !unsafe {
                        sift_f2e_pg_cells_hll_acc(
                            pb,
                            gran,
                            ai.idx,
                            sk_ref,
                            dst,
                            SiftErrBuf::uninit_header().as_mut_ptr(),
                        )
                    } {
                        return false;
                    }
                    // SAFETY: ensures `AGGGEN_INIT` is set.
                    unsafe { (*dst).n = AGGGEN_INIT };
                }
            }
            ASRC_COND_STREAM => {
                let mut rc = 0u64;
                let mut meas = CSiftPreaggMeasure {
                    count_nonnull: 0,
                    flags: 0,
                    scale_or_special: 0,
                    u: CSiftPreaggMeasureU {
                        i: CSiftPreaggMeasI::default(),
                    },
                };
                // SAFETY: looks up conditional stream entry.
                let found = unsafe {
                    sift_f2e_pg_cells_cond_lookup(
                        pb,
                        granule,
                        cell_idx,
                        ai.idx as u16,
                        &mut rc,
                        &mut meas,
                    )
                };
                if found {
                    if ai.agg_kind == SAGG_COUNT_STAR {
                        // SAFETY: `dst` is valid.
                        unsafe { (*dst).n = rc as i64 };
                    } else {
                        // SAFETY: checks float overflow and converts.
                        if unsafe { float_sum_lost(ai.agg_kind, is_float, &meas) } {
                            return false;
                        }
                        // SAFETY: converts conditional measure.
                        if !unsafe { try_meas_acc_inner(ai.agg_kind, is_float, &meas, dst) } {
                            return false;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    true
}

#[inline]
unsafe fn put_image(v: &mut CSiftVec, dict: *const CSiftKeyDict, key: i64, row: usize) {
    // SAFETY: `dict` and `v` are valid.
    unsafe {
        let gd = &(*dict).d;
        let code = dict_code(key, gd);
        let off = *gd.off.add(code as usize) as usize;
        let len = (*gd.off.add(code as usize + 1) as usize) - off;
        let image = gd.bytes.add(off).cast::<u8>();
        let bytes = core::slice::from_raw_parts(image, len);
        if v.r#type == SVEC_UUID {
            *v.data.cast::<[u64; 2]>().add(row) = uuid_be_words(bytes);
        } else {
            let (prefix, tail, is_inline) = strview_pack_inline(bytes);
            let sv = CSiftStrView {
                len: len as u32,
                prefix,
                u: if is_inline {
                    CSiftStrViewTail { tail }
                } else {
                    CSiftStrViewTail {
                        ptr: image.cast::<c_char>(),
                    }
                },
            };
            *v.data.cast::<CSiftStrView>().add(row) = sv;
        }
    }
}

pub(super) unsafe fn kb_reset(v: &CPreaggCellsView, pb: *const HostPreaggBlock) {
    // SAFETY: `v.kb_*` pointers are valid.
    unsafe {
        *v.kb_n = 0;
        if !v.fc.is_null() && v.eval_fclause_mask != 0 {
            sift_agg_preagg_fcols_reset(v.fc, pb);
        }
        ptr::write_bytes(v.kb_valid, 0, v.nkeys as usize);
        ptr::write_bytes(v.kb_any_null, 0, v.nkeys as usize);
        for (i, &d) in sift_pg_base::guard::opt_slice(v.key_dim, v.nkeys as usize)
            .iter()
            .enumerate()
        {
            let kt = *v.key_type.add(i);
            let dict = if d >= 0 && kt == SVEC_DICT32 {
                (&raw const (*v.dict.add(d as usize)).d).cast::<c_void>()
            } else {
                ptr::null()
            };
            let vp = v.kb_vec.add(i);
            *vp = CSiftVec {
                data: *v.kb_data.add(i),
                valid: ptr::null_mut(),
                sel: ptr::null_mut(),
                len: 0,
                all_valid: false,
                dense: true,
                r#type: kt,
                scale: *v.key_scale.add(i) as i16,
                nan: ptr::null(),
                dict,
                typid: 0,
                typlen: 0,
                typbyval: false,
            };
            *v.kb_vp.add(i) = vp;
        }
    }
}

pub(super) unsafe fn kb_put(
    pa: *const c_void,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    cd: &CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
) {
    // SAFETY: `v.kb_*` and `grp` are valid.
    unsafe {
        let r = *v.kb_n as usize;
        *v.kb_n += 1;
        let gr = &*grp;
        for (i, &d) in sift_pg_base::guard::opt_slice(v.key_dim, v.nkeys as usize)
            .iter()
            .enumerate()
        {
            if d < 0 {
                continue;
            }
            let du = d as usize;
            let is_null = ((gr.dim_null_mask >> (d as u32)) & 1) != 0;
            let kt = *v.key_type.add(i);
            if !is_null {
                if kt == SVEC_DICT32 {
                    *(*v.kb_data.add(i)).cast::<u32>().add(r) =
                        dict_code(gr.keys[du], &(*v.dict.add(du)).d);
                } else if kt == SVEC_UUID || kt == SVEC_STRVIEW {
                    put_image(&mut *(v.kb_vec.add(i)), v.dict.add(du), gr.keys[du], r);
                } else if sift_f2e_pg_cells_has_bin_out(pa, i as c_int)
                    && cd.dim_kind[du] == SIFT_PDIM_MONTH
                {
                    *(*v.kb_data.add(i)).cast::<i64>().add(r) =
                        i64::from(pag_month_first_day(gr.keys[du] as i32));
                } else {
                    *(*v.kb_data.add(i)).cast::<i64>().add(r) = gr.keys[du];
                }
                (*v.kb_valid.add(i))[r >> 6] |= 1u64 << (r & 63);
            } else if kt == SVEC_DICT32 {
                *(*v.kb_data.add(i)).cast::<u32>().add(r) = (*v.dict.add(du)).d.n;
            }
            *v.kb_any_null.add(i) |= is_null;
        }
        if !v.fc.is_null() && v.eval_fclause_mask != 0 {
            sift_agg_preagg_fcols_put(v.fc, pb, grp, r as c_int);
        }
    }
}

unsafe fn kb_finish(
    pa: *mut c_void,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
) -> *const *mut CSiftVec {
    // SAFETY: `v.kb_*` are valid.
    unsafe {
        let n = *v.kb_n as u16;
        for i in 0..(v.nkeys as usize) {
            let vp = v.kb_vec.add(i);
            let any_null = *v.kb_any_null.add(i);
            (*vp).len = n;
            (*vp).all_valid = !any_null;
            (*vp).valid = if any_null {
                (*v.kb_valid.add(i)).as_mut_ptr()
            } else {
                ptr::null_mut()
            };
            if sift_f2e_pg_cells_has_bin_out(pa, i as c_int) {
                sift_f2e_pg_cells_kb_bin_key(
                    pa,
                    pb,
                    i as c_int,
                    vp,
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                );
            }
        }
    }
    v.kb_vp as *const *mut CSiftVec
}

pub(super) unsafe fn cells_flush(
    pa: *mut c_void,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    acc: *const CAggAcc,
) {
    // SAFETY: finishes batch, delivers to group, and resets key batch.
    unsafe {
        let keys = kb_finish(pa, pb, v);
        let n = *v.kb_n as u16;
        let fc = if v.eval_fclause_mask != 0 {
            v.fc
        } else {
            ptr::null_mut()
        };
        sift_agg_preagg_cells_to(v.group, fc, pb, keys, acc, n);
        kb_reset(v, pb);
    }
}

/// Merge pre-computed cell accumulators into `pa->group` in `VEC_LEN` batches.
///
/// # Safety
/// `pa`, `pb`, `gran`, `cells`, and `acc` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_merge_cells(
    pa: *mut c_void,
    pb: *const HostPreaggBlock,
    gran: *const c_void,
    cells: *const c_int,
    ncells: c_int,
    acc: *const CAggAcc,
) {
    let mut v = CPreaggCellsView::default();
    // SAFETY: extracts view.
    unsafe { sift_f2e_pg_cells_view(pa, pb, gran, &mut v) };
    // SAFETY: `v.cd` is valid.
    let cd = unsafe { &*v.cd };
    // SAFETY: resets key batch.
    unsafe { kb_reset(&v, pb) };
    for i in 0..ncells {
        // SAFETY: `i < ncells`.
        let ci = unsafe { *cells.add(i as usize) };
        if ci >= 0 {
            // SAFETY: `ci` is a valid cell index.
            let grp = unsafe { pag_group(cd, v.gran_cells, ci as u32) };
            // SAFETY: populates key batch row.
            unsafe { kb_put(pa, pb, &v, cd, grp) };
        } else {
            // SAFETY: increments `kb->n`.
            unsafe { *v.kb_n += 1 };
        }
        // SAFETY: reads `kb->n`.
        let kbn = unsafe { *v.kb_n };
        if kbn == (VEC_LEN as c_int) || i == ncells - 1 {
            let start = ((i + 1 - kbn) as usize) * (v.naggs as usize);
            // SAFETY: `start` is within `acc`.
            unsafe { cells_flush(pa, pb, &v, acc.add(start)) };
        }
    }
}

pub(super) struct DistSetVec {
    pub(super) vals: Vec<Vec<i64>>,
}

pub(super) unsafe fn read_dist(
    pa: *const c_void,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    cd: &CSiftPreaggCubeDesc,
    gran: *const c_void,
    cells: *const c_int,
    ncells: c_int,
    j: c_int,
) -> Option<DistSetVec> {
    let mut ai = CCellsAggInfo::default();
    // SAFETY: `j < v.naggs`.
    unsafe { sift_f2e_pg_cells_agg_info(pa, pb, j, &mut ai) };
    let nc = ncells.max(0) as usize;
    let mut vals = Vec::with_capacity(nc);

    if ai.src == ASRC_DIM_DIST {
        let d = ai.idx as usize;
        for i in 0..nc {
            // SAFETY: `i < nc`.
            let ci = unsafe { *cells.add(i) } as u32;
            // SAFETY: `ci` is a valid cell index.
            let gr = unsafe { &*pag_group(cd, v.gran_cells, ci) };
            if ((gr.dim_null_mask >> (d as u32)) & 1) != 0 {
                vals.push(Vec::new());
            } else {
                vals.push(vec![gr.keys[d]]);
            }
        }
        return Some(DistSetVec { vals });
    }

    let by_dict = preagg_dict_dim(ai.dist_kind);
    let mut refs: Vec<*const CSiftPreaggDistRef> = Vec::with_capacity(nc.max(1));
    let mut payloads: Vec<*const u8> = vec![ptr::null(); nc.max(1)];
    for i in 0..nc {
        // SAFETY: `i < nc`.
        let ci = unsafe { *cells.add(i) } as u32;
        // SAFETY: `ci` is a valid cell index.
        let grp = unsafe { pag_group(cd, v.gran_cells, ci) };
        // SAFETY: `ai.idx` is a valid distinct slot.
        let r = unsafe { pag_dist(cd, grp, ai.idx) };
        // SAFETY: `r` is valid.
        let mode = unsafe { (*r).mode } & SIFT_PDIST_MODE_MASK;
        if mode == SIFT_PDIST_OVERFLOW
            || (mode != SIFT_PDIST_EMPTY && pag_dist_integer(mode) == by_dict)
        {
            return None;
        }
        refs.push(r);
    }
    if nc > 0 {
        // SAFETY: batch-reads distinct payloads.
        if !unsafe {
            sift_f2e_pg_cells_dist_batch_read(
                gran,
                refs.as_ptr(),
                ncells,
                payloads.as_mut_ptr(),
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        } {
            return None;
        }
    }
    for i in 0..nc {
        // SAFETY: decodes distinct values into `v.scratch`.
        let n = unsafe {
            sift_preagg_dist_values(
                (refs[i]).cast(),
                payloads[i],
                v.scratch,
                SIFT_PAG_DIST_BM_BITS as u32,
            )
        };
        if n > SIFT_PAG_DIST_BM_BITS as u32 {
            return None;
        }
        if n > 0 {
            // SAFETY: `v.scratch` holds `n` initialized i64s.
            let sl = unsafe { core::slice::from_raw_parts(v.scratch, n as usize) };
            vals.push(sl.to_vec());
        } else {
            vals.push(Vec::new());
        }
    }
    Some(DistSetVec { vals })
}

#[inline]
pub(super) unsafe fn dist_flush(
    pa: *mut c_void,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    j: c_int,
) {
    // SAFETY: finishes batch, delivers distinct values, resets batch.
    unsafe {
        let keys = kb_finish(pa, pb, v);
        let n = *v.kb_n as u16;
        let dv = &mut *v.dvec;
        dv.len = n;
        dv.all_valid = true;
        dv.valid = ptr::null_mut();
        dv.dense = true;
        let fc = if v.eval_fclause_mask != 0 {
            v.fc
        } else {
            ptr::null_mut()
        };
        sift_agg_preagg_dist_to(v.group, fc, pb, j, keys, v.dvec, n);
        kb_reset(v, pb);
    }
}

#[inline]
pub(super) unsafe fn dist_put_val(
    pa: *const c_void,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    cd: &CSiftPreaggCubeDesc,
    kd: *const CSiftKeyDict,
    kind: u8,
    val: i64,
    grp: *const CSiftPreaggGroupHdr,
) {
    // SAFETY: puts distinct value into `dvec` and key row into `kb`.
    unsafe {
        let r = *v.kb_n as usize;
        if kind == SIFT_PDIM_IMAGE32 {
            put_image(&mut *(v.dvec), kd, val, r);
        } else {
            sift_agg_preagg_dict_str_vec(v.dvec, kd, val, r as u32);
        }
        kb_put(pa, pb, v, cd, grp);
    }
}

pub(super) unsafe fn merge_dist(
    pa: *mut c_void,
    pb: *const HostPreaggBlock,
    v: &CPreaggCellsView,
    cd: &CSiftPreaggCubeDesc,
    cells: *const c_int,
    ncells: c_int,
    j: c_int,
    sets: &DistSetVec,
) {
    let mut ai = CCellsAggInfo::default();
    // SAFETY: `j < v.naggs`.
    unsafe { sift_f2e_pg_cells_agg_info(pa, pb, j, &mut ai) };
    let kd = if ai.src == ASRC_DIM_DIST {
        // SAFETY: `ai.idx` is a valid dim index.
        unsafe { v.dict.add(ai.idx as usize) }
    } else {
        // SAFETY: `j < v.naggs`.
        unsafe { v.dist_dict.add(j as usize) }
    };
    let dtype = if ai.arg_typid == UUIDOID {
        SVEC_UUID
    } else if preagg_dict_dim(ai.dist_kind) {
        SVEC_STRVIEW
    } else {
        SVEC_I64
    };
    // SAFETY: initializes `dvec` and resets `kb`.
    unsafe {
        *v.dvec = crate::common::make_sift_vec(
            v.ddata,
            ptr::null_mut(),
            0,
            false,
            true,
            dtype,
            ptr::null(),
        );
        kb_reset(v, pb);
    }
    for i in 0..(ncells as usize) {
        // SAFETY: interrupt check.
        if unsafe { sift_pg_base::c_host::sift_host_interrupt_pending() } {
            // SAFETY: caller guarantees valid C-ABI pointers and bounds.
            let _ = unsafe {
                sift_pg_base::c_host::sift_host_check_interrupts(
                    sift_abi::SiftErrBuf::uninit_header().as_mut_ptr(),
                )
            };
        }
        // SAFETY: `i < ncells`.
        let ci = unsafe { *cells.add(i) } as u32;
        // SAFETY: `ci` is a valid cell index.
        let grp = unsafe { pag_group(cd, v.gran_cells, ci) };
        for &val in &sets.vals[i] {
            // SAFETY: writes value and flushes when full.
            unsafe {
                dist_put_val(pa, pb, v, cd, kd, ai.dist_kind, val, grp);
                if *v.kb_n == (VEC_LEN as c_int) {
                    dist_flush(pa, pb, v, j);
                }
            }
        }
    }
    // SAFETY: flushes tail.
    unsafe {
        if *v.kb_n > 0 {
            dist_flush(pa, pb, v, j);
        }
    }
}
