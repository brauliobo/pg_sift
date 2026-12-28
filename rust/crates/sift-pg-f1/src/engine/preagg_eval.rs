use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_int, c_void};
use sift_f1_col::engine::preagg_eval::{
    CubeAggMeta, IntRangeBound, LeafPredVerdictArgs, cube_bind_hist_slots, cube_seg_leaf_select,
    dict_count_implies, eval_cube_unit_verdict, eval_zone_tests_net, expand_presence_chunks,
    leaf_pred_passes_int, leaf_pred_passes_str_eq, leaf_pred_verdict, rollup_collect_dims,
    rollup_map_dims,
};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCubeAggMetaC {
    pub kind: c_int,
    pub leaf: c_int,
    pub is_float: bool,
    pub linear: bool,
    pub sketch: bool,
}
pub(crate) struct SiftRsEngLeafVerdictArgs<'a0> {
    pub(crate) kind: c_int,
    pub(crate) op: c_int,
    pub(crate) val: i64,
    pub(crate) set: &'a0 [i64],
    pub(crate) has_str: bool,
    pub(crate) nvals: i64,
    pub(crate) nnull: i64,
    pub(crate) has_minmax: bool,
    pub(crate) zmin: i64,
    pub(crate) zmax: i64,
    pub(crate) overflow: bool,
}
pub(crate) fn sift_rs_eng_leaf_verdict(
    SiftRsEngLeafVerdictArgs {
        kind,
        op,
        val,
        set,
        has_str,
        nvals,
        nnull,
        has_minmax,
        zmin,
        zmax,
        overflow,
    }: SiftRsEngLeafVerdictArgs<'_>,
) -> c_int {
    let s = set;
    leaf_pred_verdict(LeafPredVerdictArgs {
        kind,
        op,
        val,
        set: s,
        has_str,
        nvals,
        nnull,
        has_minmax,
        zmin,
        zmax,
        overflow,
    })
}
pub(crate) fn sift_rs_eng_leaf_passes_int(
    kind: c_int,
    op: c_int,
    val: i64,
    set: &[i64],

    is_null: bool,
    key: i64,
) -> bool {
    let s = set;
    leaf_pred_passes_int(kind, op, val, s, is_null, key)
}
pub(crate) unsafe fn sift_rs_eng_leaf_passes_str_eq(
    kind: c_int,
    op: c_int,
    ptrs: &[*const u8],
    lens: &[u32],
    n: c_int,
    val_bytes: &[u8],
) -> bool {
    unsafe {
        let nu = n.max(0) as usize;
        let (ps, ls, val) = (ptrs, lens, val_bytes);
        let mut needles = Vec::with_capacity(nu);
        for i in 0..nu {
            needles.push(opt_slice(ps[i], ls[i] as usize));
        }
        leaf_pred_passes_str_eq(kind, op, &needles, val)
    }
}
pub(crate) unsafe fn sift_rs_eng_zone_tests_net(
    kinds: &[c_int],
    leaves: &[c_int],
    n: c_int,
    verdict_cb: Option<unsafe fn(*mut c_void, c_int) -> c_int>,
    arg: *mut c_void,
) -> c_int {
    unsafe {
        let _nu = n.max(0) as usize;
        let (ks, ls) = (kinds, leaves);
        let pairs: Vec<(i32, i32)> = ks.iter().copied().zip(ls.iter().copied()).collect();
        eval_zone_tests_net(&pairs, |i| {
            let cb = verdict_cb?;
            let v = cb(arg, i as i32);
            if v < 0 { None } else { Some(v) }
        })
    }
}
pub(crate) struct SiftRsEngCubeUnitVerdictArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) kinds: &'a0 [c_int],
    pub(crate) leaves: &'a1 [c_int],
    pub(crate) n: c_int,
    pub(crate) hist_leaf: c_int,
    pub(crate) verdict_cb: Option<unsafe fn(*mut c_void, c_int) -> c_int>,
    pub(crate) arg: *mut c_void,
    pub(crate) except_out: &'a2 mut c_int,
    pub(crate) alone_out: &'a3 mut bool,
    pub(crate) by_group_out: *mut bool,
}
pub(crate) unsafe fn sift_rs_eng_cube_unit_verdict(
    SiftRsEngCubeUnitVerdictArgs {
        kinds,
        leaves,
        n,
        hist_leaf,
        verdict_cb,
        arg,
        except_out,
        alone_out,
        by_group_out,
    }: SiftRsEngCubeUnitVerdictArgs<'_, '_, '_, '_>,
) -> c_int {
    unsafe {
        let _nu = n.max(0) as usize;
        let (ks, ls) = (kinds, leaves);
        let pairs: Vec<(i32, i32)> = ks.iter().copied().zip(ls.iter().copied()).collect();
        let (v, exc, alone, by_grp) = eval_cube_unit_verdict(&pairs, hist_leaf, |i| {
            let cb = verdict_cb?;
            let r = cb(arg, i as i32);
            if r < 0 { None } else { Some(r) }
        });
        *except_out = exc;
        *alone_out = alone;
        *by_group_out = by_grp;
        v
    }
}
impl From<&SiftCubeAggMetaC> for CubeAggMeta {
    fn from(a: &SiftCubeAggMetaC) -> Self {
        Self {
            kind: a.kind,
            leaf: a.leaf,
            is_float: a.is_float,
            linear: a.linear,
            sketch: a.sketch,
        }
    }
}
pub(crate) struct SiftRsEngCubeBindHistArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) aggs: &'a0 [SiftCubeAggMetaC],
    pub(crate) naggs: c_int,
    pub(crate) key_leaf0: c_int,
    pub(crate) hist_leaf: c_int,
    pub(crate) hist_meas: &'a1 [c_int],
    pub(crate) has_sum: &'a2 [bool],
    pub(crate) has_sumf: &'a3 [bool],
    pub(crate) has_minmax: &'a4 [bool],
    pub(crate) nmeas: c_int,
    pub(crate) slots_out: *mut c_int,
}
pub(crate) unsafe fn sift_rs_eng_cube_bind_hist(
    SiftRsEngCubeBindHistArgs {
        aggs,
        naggs,
        key_leaf0,
        hist_leaf,
        hist_meas,
        has_sum,
        has_sumf,
        has_minmax,
        nmeas,
        slots_out,
    }: SiftRsEngCubeBindHistArgs<'_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let na = naggs.max(0) as usize;
        let _nm = nmeas.max(0) as usize;
        let aslice = aggs;
        let metas: Vec<CubeAggMeta> = aslice.iter().map(CubeAggMeta::from).collect();
        let slots_opt = cube_bind_hist_slots(
            &metas, key_leaf0, hist_leaf, hist_meas, has_sum, has_sumf, has_minmax,
        );
        let Some(slots) = slots_opt else {
            return false;
        };
        opt_slice_mut(slots_out, na).copy_from_slice(&slots);
        true
    }
}
pub(crate) fn sift_rs_eng_cube_seg_leaf(
    hist_leaf: c_int,
    hist_text: bool,
    nkeys: c_int,
    has_cal_key: bool,
    dist_leaf: c_int,
    pred_leaves: &[c_int],
) -> c_int {
    cube_seg_leaf_select(
        hist_leaf,
        hist_text,
        nkeys,
        has_cal_key,
        dist_leaf,
        pred_leaves,
    )
}
pub(crate) fn sift_rs_eng_rollup_collect_dims(
    key_leaves: &[c_int],
    pred_leaves: &[c_int],
    max_rdims: c_int,
    dims_out: &mut [c_int],
) -> c_int {
    let mr = max_rdims.max(0) as usize;
    let (ks, ps, out) = (key_leaves, pred_leaves, dims_out);
    match rollup_collect_dims(ks, ps, mr) {
        Some(dims) => {
            out[..dims.len()].copy_from_slice(&dims);
            dims.len() as i32
        }
        None => 0,
    }
}
pub(crate) struct SiftRsEngRollupMapDimsArgs {
    pub(crate) rdims: *const c_int,
    pub(crate) rhas_dict: *const bool,
    pub(crate) nrdims: c_int,
    pub(crate) key_leaves: *const c_int,
    pub(crate) key_text: *const bool,
    pub(crate) nkeys: c_int,
    pub(crate) pred_leaves: *const c_int,
    pub(crate) npred: c_int,
    pub(crate) kdim_out: *mut c_int,
    pub(crate) pdim_out: *mut c_int,
}
pub(crate) unsafe fn sift_rs_eng_rollup_map_dims(
    SiftRsEngRollupMapDimsArgs {
        rdims,
        rhas_dict,
        nrdims,
        key_leaves,
        key_text,
        nkeys,
        pred_leaves,
        npred,
        kdim_out,
        pdim_out,
    }: SiftRsEngRollupMapDimsArgs,
) -> bool {
    unsafe {
        let (nr, nk, np) = (
            nrdims.max(0) as usize,
            nkeys.max(0) as usize,
            npred.max(0) as usize,
        );
        let mapped = rollup_map_dims(
            opt_slice(rdims, nr),
            opt_slice(rhas_dict, nr),
            opt_slice(key_leaves, nk),
            opt_slice(key_text, nk),
            opt_slice(pred_leaves, np),
        );
        let Some((kd, pd)) = mapped else {
            return false;
        };
        opt_slice_mut(kdim_out, nk).copy_from_slice(&kd);
        opt_slice_mut(pdim_out, np).copy_from_slice(&pd);
        true
    }
}
pub(crate) unsafe fn sift_rs_eng_presence_chunks(
    keys: &[i64],

    wbase: i64,
    words: *const u8,
    nwords: u64,
    chunk_max: u32,
    flush_cb: Option<unsafe fn(*mut c_void, *const i64, u32)>,
    arg: *mut c_void,
) {
    unsafe {
        let (ks, ws) = (keys, opt_slice(words, (nwords as usize).saturating_mul(8)));
        if let Some(cb) = flush_cb {
            expand_presence_chunks(ks, wbase, ws, nwords, chunk_max.max(1) as usize, |chunk| {
                cb(arg, chunk.as_ptr(), chunk.len() as u32);
            });
        }
    }
}
pub(crate) fn sift_rs_eng_range_narrow_int(strat: c_int, x: i64, lo_io: &mut i64, hi_io: &mut i64) {
    let mut b = IntRangeBound {
        lo: *lo_io,
        hi: *hi_io,
    };
    b.apply(strat, x);
    *lo_io = b.lo;
    *hi_io = b.hi;
}
pub(crate) fn sift_rs_eng_dc_implies(
    d_leaf: c_int,
    d_op: c_int,
    d_val: &[u8],

    o_leaf: c_int,
    o_op: c_int,
    o_val: &[u8],
) -> bool {
    let (dv, ov) = (d_val, o_val);
    dict_count_implies(d_leaf, d_op, dv, o_leaf, o_op, ov)
}
