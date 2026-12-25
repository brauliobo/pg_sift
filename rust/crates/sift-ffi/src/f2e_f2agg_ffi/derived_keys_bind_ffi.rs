//! Thin C-ABI FFI shims for `two_preagg_derived_keys.c` and `two_preagg_derived.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::two_preagg::{derived_keys, derived_bind}`.

use core::ffi::c_int;
use core::ptr;

use sift_f2_agg::two_preagg::derived_bind::{
    BindAggItem, BindDimsInput, NnCheckCubeCand, bind_derived_agg_item, bind_derived_dims,
    build_month_day_spans, cal_grain_unusable, check_derived_schema_incompat,
    derived_list_elem_leaf, derived_outputs_match,
};
use sift_f2_agg::two_preagg::derived_keys::{
    ConstEqPred, DerivedKeySlotInput, JoinEqVarPair, const_entity_pred_matches,
    find_join_equiv_slot, match_derived_key_slots, plan_entity_key_match,
};

use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use crate::guard::{opt_slice, opt_slice_mut};

const SIFT_PREAGG_MAX_MEAS: usize = 16;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsDerivedKeySlotC {
    pub att: i16,
    pub src: u8,
    pub pad: u8,
    pub typid: u32,
    pub phys_leaf: i32,
}

impl F2RsDerivedKeySlotC {
    #[inline]
    const fn to_rs(self) -> DerivedKeySlotInput {
        DerivedKeySlotInput {
            att: self.att,
            src: self.src,
            typid: self.typid,
            phys_leaf: self.phys_leaf,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsConstEqPredC {
    pub op: u32,
    pub nvals: i32,
    pub phys_leaf: i32,
    pub isnull: bool,
    pub overflow: bool,
    pub pad: [u8; 2],
    pub val_i64: i64,
}

impl F2RsConstEqPredC {
    #[inline]
    const fn to_rs(self) -> ConstEqPred {
        ConstEqPred {
            op: self.op,
            nvals: self.nvals,
            isnull: self.isnull,
            overflow: self.overflow,
            phys_leaf: self.phys_leaf,
            val_i64: self.val_i64,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsJoinEqVarPairC {
    pub a_varno: u32,
    pub b_varno: u32,
    pub a_attno: i16,
    pub b_attno: i16,
}

impl F2RsJoinEqVarPairC {
    #[inline]
    const fn to_rs(self) -> JoinEqVarPair {
        JoinEqVarPair {
            a_varno: self.a_varno,
            a_attno: self.a_attno,
            b_varno: self.b_varno,
            b_attno: self.b_attno,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsBindDimsOutC {
    pub key_dim: i32,
    pub nf_dim: i32,
    pub nn_check_cube: i32,
    pub nn_check_dim_mask: u16,
    pub elem_only: bool,
    pub is_list: bool,
    pub reads_lookup: bool,
    pub pad: [u8; 3],
    pub gran_nn_mask: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsBindAggInC {
    pub src: u8,
    pub has_bin: bool,
    pub map_only_bin: bool,
    pub compiled_bin_ok: bool,
    pub compiled_bin_mask: u8,
    pub pad: [u8; 3],
    pub outer_kind: u32,
    pub arg_cls: u32,
    pub ecol: i32,
    pub agg_fclause: i32,
    pub meas_phys_leaf: i32,
    pub bin_phys_leaf: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsMonthDaySpanC {
    pub lo: i32,
    pub hi: i32,
    pub want_month: bool,
    pub pad: [u8; 3],
}

/// # Safety
/// `lk_key_attnum`/`raw_key_leaf` cover 2 entries; `keys` covers `nkeys`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_derived_match_key_slots(
    dim_null_safe: u32,
    lk_attr_attnum: i16,
    lk_key_attnum: *const i16,
    raw_key_leaf: *const i32,
    keys: *const F2RsDerivedKeySlotC,
    nkeys: i32,
) -> i32 {
    let mut out = -1i32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if lk_key_attnum.is_null() || raw_key_leaf.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid array pointers and `nkeys`.
        let (lk_att, rl, ksl) = unsafe {
            (
                opt_slice(lk_key_attnum, 2),
                opt_slice(raw_key_leaf, 2),
                opt_slice(keys, nkeys.max(0) as usize),
            )
        };
        let mapped: Vec<DerivedKeySlotInput> = ksl
            .iter()
            .copied()
            .map(F2RsDerivedKeySlotC::to_rs)
            .collect();
        out = match_derived_key_slots(
            dim_null_safe,
            lk_attr_attnum,
            [lk_att[0], lk_att[1]],
            [rl[0], rl[1]],
            &mapped,
        )
        .map_or(-1, |idx| idx as i32);
        Ok(())
    });
    out
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2rs_derived_plan_entity_key(
    mapping_entity_dim: i32,
    lookup_dims: u32,
    key_src: u8,
    key_dim: i32,
    dim_mode: u32,
    dim_null_safe: u32,
    dim_nkeys: i32,
    fk_raw_leaf: i32,
    fk_phys_leaf: i32,
    hdr_fk_leaf: i32,
) -> u8 {
    plan_entity_key_match(
        mapping_entity_dim,
        lookup_dims,
        key_src,
        key_dim,
        dim_mode,
        dim_null_safe,
        dim_nkeys,
        fk_raw_leaf,
        fk_phys_leaf,
        hdr_fk_leaf,
    ) as u8
}

/// # Safety
/// `preds` covers `npred` entries when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_derived_const_entity_matches(
    preds: *const F2RsConstEqPredC,
    npred: i32,
    fk_leaf: i32,
    pk_val: i64,
) -> bool {
    let mut ok = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: `preds` covers `npred` entries.
        let sl = unsafe { opt_slice(preds, npred.max(0) as usize) };
        let mapped: Vec<ConstEqPred> = sl.iter().copied().map(F2RsConstEqPredC::to_rs).collect();
        ok = const_entity_pred_matches(&mapped, fk_leaf, pk_val);
        Ok(())
    });
    ok
}

/// # Safety
/// `pairs` covers `npairs` entries; `eq_slot_out` writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_derived_join_equiv_slot(
    pairs: *const F2RsJoinEqVarPairC,
    npairs: i32,
    kvarno: u32,
    kattno: i16,
    pvarno: u32,
    eq_slot_out: *mut i16,
) -> bool {
    let mut found = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: `pairs` covers `npairs` entries.
        let sl = unsafe { opt_slice(pairs, npairs.max(0) as usize) };
        let mapped: Vec<JoinEqVarPair> =
            sl.iter().copied().map(F2RsJoinEqVarPairC::to_rs).collect();
        if let Some(slot) = find_join_equiv_slot(&mapped, kvarno, kattno, pvarno) {
            if !eq_slot_out.is_null() {
                // SAFETY: `eq_slot_out` is non-null and writable.
                unsafe { *eq_slot_out = slot };
            }
            found = true;
        }
        Ok(())
    });
    found
}

/// # Safety
/// All non-null pointers must satisfy their respective element counts.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_derived_outputs_match(
    jexpr_elem_slot: *const i8,
    jexpr_dead_pay: *const i8,
    njexpr: i32,
    resid_dead_pay: *const i8,
    nresid: i32,
    plan_out_attnum: *const i16,
    nplan_out: i32,
    hdr_out_attnum: *const i16,
    hdr_raw_key_leaf: *const i32,
    nhdr_out: i32,
    raw_elem_cols: u64,
    elem_raw_leaf: *const i32,
    elem_phys_leaf: *const i32,
    nelem: i32,
) -> bool {
    let mut ok = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nj = njexpr.max(0) as usize;
        // SAFETY: caller guarantees valid slice bounds for all input pointers.
        unsafe {
            ok = derived_outputs_match(
                opt_slice(jexpr_elem_slot, nj),
                opt_slice(jexpr_dead_pay, nj),
                opt_slice(resid_dead_pay, nresid.max(0) as usize),
                opt_slice(plan_out_attnum, nplan_out.max(0) as usize),
                opt_slice(hdr_out_attnum, nhdr_out.max(0) as usize),
                opt_slice(hdr_raw_key_leaf, nhdr_out.max(0) as usize),
                raw_elem_cols,
                opt_slice(elem_raw_leaf, nelem.max(0) as usize),
                opt_slice(elem_phys_leaf, nelem.max(0) as usize),
            );
        }
        Ok(())
    });
    ok
}

/// # Safety
/// All non-null pointers must satisfy their respective element counts.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_derived_list_elem_leaf(
    mapped: bool,
    raw_leaf: i32,
    phys_leaf: i32,
    jexpr_elem_slot: *const i8,
    jexpr_dead_pay: *const i8,
    njexpr: i32,
    resid_dead_pay: *const i8,
    nresid: i32,
    plan_out_attnum: *const i16,
    nplan_out: i32,
    hdr_out_attnum: *const i16,
    nhdr_out: i32,
    col: i32,
) -> i32 {
    let mut out = -1i32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nj = njexpr.max(0) as usize;
        // SAFETY: caller guarantees valid slice bounds.
        unsafe {
            out = derived_list_elem_leaf(
                mapped,
                raw_leaf,
                phys_leaf,
                opt_slice(jexpr_elem_slot, nj),
                opt_slice(jexpr_dead_pay, nj),
                opt_slice(resid_dead_pay, nresid.max(0) as usize),
                opt_slice(plan_out_attnum, nplan_out.max(0) as usize),
                opt_slice(hdr_out_attnum, nhdr_out.max(0) as usize),
                col.max(0) as usize,
            );
        }
        Ok(())
    });
    out
}

/// # Safety
/// `cd`, `cubes`, `cube_has_bytes`, `dim_is_row_leaf`, `elem_leaves`, `elem_vtypes`, `cdim_out`,
/// and `out` must be valid for their declared lengths.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_derived_bind_dims(
    is_map: bool,
    cd: *const CSiftPreaggCubeDesc,
    dim_is_row_leaf: *const bool,
    part_flags: u32,
    cubes: *const CSiftPreaggCubeDesc,
    cube_has_bytes: *const bool,
    ncubes: i32,
    inner_elem_dims: u64,
    elem_where_cols: u64,
    mapped_elem_where_cols: u64,
    mapped_notnull_elem_mask: u64,
    mapped_null_elem_mask: u64,
    elem_where_multi_cols: u64,
    mapped_elem_multi_in_cols: u64,
    eev_cols: u64,
    elem_leaves: *const i32,
    elem_vtypes: *const u32,
    nel: i32,
    cdim_out: *mut i32,
    out: *mut F2RsBindDimsOutC,
) -> bool {
    let mut ok = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if cd.is_null() || out.is_null() {
            return Ok(());
        }
        let nu = nel.max(0) as usize;
        let nc = ncubes.max(0) as usize;
        // SAFETY: pointers validated non-null and bounded by `nu`, `nc`, and `cd.ndims`.
        let (cdr, row_sl, csl, bsl, el, ev, co) = unsafe {
            let cdr = &*cd;
            let nd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
            (
                cdr,
                opt_slice(dim_is_row_leaf, nd),
                opt_slice(cubes, nc),
                opt_slice(cube_has_bytes, nc),
                opt_slice(elem_leaves, nu),
                opt_slice(elem_vtypes, nu),
                opt_slice_mut(cdim_out, nu),
            )
        };
        let nd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let cands: Vec<NnCheckCubeCand<'_>> = csl
            .iter()
            .enumerate()
            .map(|(k, c)| NnCheckCubeCand {
                flags: c.flags,
                has_bytes: bsl.get(k).copied().unwrap_or(false),
                dim_leaves: &c.dim_leaf[..usize::from(c.ndims).min(SIFT_PREAGG_MAX_DIMS)],
            })
            .collect();
        let inp = BindDimsInput {
            is_map,
            cd_flags: cdr.flags,
            dim_leaves: &cdr.dim_leaf[..nd],
            dim_kinds: &cdr.dim_kind[..nd],
            dim_is_row_leaf: row_sl,
            inner_elem_dims,
            elem_where_cols,
            mapped_elem_where_cols,
            mapped_notnull_elem_mask,
            mapped_null_elem_mask,
            elem_where_multi_cols,
            mapped_elem_multi_in_cols,
            eev_cols,
            elem_leaves: el,
            elem_vtypes: ev,
        };
        if let Some(res) = bind_derived_dims(&inp, part_flags, &cands, co) {
            // SAFETY: `out` is non-null and writable.
            unsafe {
                *out = F2RsBindDimsOutC {
                    key_dim: res.key_dim,
                    nf_dim: res.nf_dim,
                    nn_check_cube: res.nn_check_cube,
                    nn_check_dim_mask: res.nn_check_dim_mask,
                    elem_only: res.elem_only,
                    is_list: res.is_list,
                    reads_lookup: res.reads_lookup,
                    pad: [0; 3],
                    gran_nn_mask: res.gran_nn_mask,
                };
            }
            ok = true;
        }
        Ok(())
    });
    ok
}

/// # Safety
/// `cd`, `item`, `cdim`, `meas_out`, and `bin_mask_out` must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_derived_bind_agg_item(
    cd: *const CSiftPreaggCubeDesc,
    item: *const F2RsBindAggInC,
    fact_agg_blocked: bool,
    elem_only: bool,
    is_list: bool,
    comp_cube: i32,
    enum_used: bool,
    nn_meas: i32,
    cdim: *const i32,
    ncdim: i32,
    meas_out: *mut i32,
    bin_mask_out: *mut u8,
) -> bool {
    let mut ok = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if cd.is_null() || item.is_null() {
            return Ok(());
        }
        // SAFETY: `cd` and `item` are non-null; `cdim` covers `ncdim`.
        let (cdr, it, cdsl) = unsafe { (&*cd, &*item, opt_slice(cdim, ncdim.max(0) as usize)) };
        let nm = usize::from(cdr.nmeasures).min(SIFT_PREAGG_MAX_MEAS);
        let bi = BindAggItem {
            src: it.src,
            outer_kind: it.outer_kind,
            arg_cls: it.arg_cls,
            ecol: it.ecol,
            agg_fclause: it.agg_fclause,
            meas_phys_leaf: it.meas_phys_leaf,
            bin_phys_leaf: it.bin_phys_leaf,
            has_bin: it.has_bin,
            map_only_bin: it.map_only_bin,
            compiled_bin_ok: it.compiled_bin_ok,
            compiled_bin_mask: it.compiled_bin_mask,
        };
        if let Some((meas, bmask)) = bind_derived_agg_item(
            &bi,
            fact_agg_blocked,
            elem_only,
            is_list,
            comp_cube,
            enum_used,
            nn_meas,
            cdr.bin_meas,
            cdsl,
            &cdr.meas_leaf[..nm],
            &cdr.meas_kind[..nm],
        ) {
            // SAFETY: writes non-null out pointers.
            unsafe {
                if !meas_out.is_null() {
                    *meas_out = meas;
                }
                if !bin_mask_out.is_null() {
                    *bin_mask_out = bmask;
                }
            }
            ok = true;
        }
        Ok(())
    });
    ok
}

/// # Safety
/// `cd` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_derived_cal_grain_unusable(
    cd: *const CSiftPreaggCubeDesc,
    month_leaf: c_int,
    month_phys: c_int,
    month_key_dim: c_int,
    has_gd: bool,
) -> bool {
    let mut out = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if cd.is_null() {
            return Ok(());
        }
        // SAFETY: `cd` is non-null.
        let cdr = unsafe { &*cd };
        let nd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
        out = cal_grain_unusable(
            month_leaf,
            month_phys,
            month_key_dim,
            has_gd,
            &cdr.dim_leaf[..nd],
            &cdr.dim_kind[..nd],
        );
        Ok(())
    });
    out
}

/// # Safety
/// `boundary_lo`/`boundary_hi` cover `nboundary`; `spans_out` covers 3 entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_derived_month_day_spans(
    interior_lo: i32,
    interior_hi: i32,
    boundary_lo: *const i32,
    boundary_hi: *const i32,
    nboundary: i32,
    spans_out: *mut F2RsMonthDaySpanC,
) -> i32 {
    let mut n = 0i32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nb = nboundary.max(0) as usize;
        // SAFETY: caller guarantees valid slice bounds.
        let (blo, bhi, out) = unsafe {
            (
                opt_slice(boundary_lo, nb),
                opt_slice(boundary_hi, nb),
                opt_slice_mut(spans_out, 3),
            )
        };
        let (spans, cnt) = build_month_day_spans(interior_lo, interior_hi, blo, bhi);
        for i in 0..cnt.min(out.len()) {
            out[i] = F2RsMonthDaySpanC {
                lo: spans[i].lo,
                hi: spans[i].hi,
                want_month: spans[i].want_month,
                pad: [0; 3],
            };
        }
        n = cnt as i32;
        Ok(())
    });
    n
}

/// # Safety
/// `elem_raw_leaf` and `elem_phys_leaf` cover `nel` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_derived_schema_incompat(
    outer_dims: u64,
    elem_raw_leaf: *const i32,
    elem_phys_leaf: *const i32,
    nel: i32,
) -> bool {
    let mut out = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nu = nel.max(0) as usize;
        // SAFETY: caller guarantees valid slice bounds.
        let (rl, pl) = unsafe { (opt_slice(elem_raw_leaf, nu), opt_slice(elem_phys_leaf, nu)) };
        out = check_derived_schema_incompat(outer_dims, rl, pl);
        Ok(())
    });
    out
}
