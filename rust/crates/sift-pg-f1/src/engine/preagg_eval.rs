use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_int, c_void};
use sift_f1_col::engine::preagg_eval::{
    CubeAggMeta, IntRangeBound, cube_bind_hist_slots, cube_seg_leaf_select, dict_count_implies,
    eval_cube_unit_verdict, eval_zone_tests_net, expand_presence_chunks, leaf_pred_passes_int,
    leaf_pred_passes_str_eq, leaf_pred_verdict, rollup_collect_dims, rollup_map_dims,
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_eng_leaf_verdict(
    kind: c_int,
    op: c_int,
    val: i64,
    set: *const i64,
    n: c_int,
    has_str: bool,
    nvals: i64,
    nnull: i64,
    has_minmax: bool,
    zmin: i64,
    zmax: i64,
    overflow: bool,
) -> c_int {
    let s = unsafe { opt_slice(set, n.max(0) as usize) };
    leaf_pred_verdict(
        kind, op, val, s, has_str, nvals, nnull, has_minmax, zmin, zmax, overflow,
    )
}
pub(crate) unsafe extern "C" fn sift_rs_eng_leaf_passes_int(
    kind: c_int,
    op: c_int,
    val: i64,
    set: *const i64,
    n: c_int,
    is_null: bool,
    key: i64,
) -> bool {
    let s = unsafe { opt_slice(set, n.max(0) as usize) };
    leaf_pred_passes_int(kind, op, val, s, is_null, key)
}
pub(crate) unsafe extern "C" fn sift_rs_eng_leaf_passes_str_eq(
    kind: c_int,
    op: c_int,
    ptrs: *const *const u8,
    lens: *const u32,
    n: c_int,
    val_bytes: *const u8,
    val_len: u32,
) -> bool {
    unsafe {
        let nu = n.max(0) as usize;
        let (ps, ls, val) = (
            opt_slice(ptrs, nu),
            opt_slice(lens, nu),
            opt_slice(val_bytes, val_len as usize),
        );
        let mut needles = Vec::with_capacity(nu);
        for i in 0..nu {
            needles.push(opt_slice(ps[i], ls[i] as usize));
        }
        leaf_pred_passes_str_eq(kind, op, &needles, val)
    }
}
pub(crate) unsafe extern "C" fn sift_rs_eng_zone_tests_net(
    kinds: *const c_int,
    leaves: *const c_int,
    n: c_int,
    verdict_cb: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    arg: *mut c_void,
) -> c_int {
    unsafe {
        let nu = n.max(0) as usize;
        let (ks, ls) = (opt_slice(kinds, nu), opt_slice(leaves, nu));
        let pairs: Vec<(i32, i32)> = ks.iter().copied().zip(ls.iter().copied()).collect();
        eval_zone_tests_net(&pairs, |i| {
            let cb = verdict_cb?;
            let v = cb(arg, i as c_int);
            if v < 0 { None } else { Some(v) }
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_eng_cube_unit_verdict(
    kinds: *const c_int,
    leaves: *const c_int,
    n: c_int,
    hist_leaf: c_int,
    verdict_cb: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    arg: *mut c_void,
    except_out: *mut c_int,
    alone_out: *mut bool,
    by_group_out: *mut bool,
) -> c_int {
    unsafe {
        let nu = n.max(0) as usize;
        let (ks, ls) = (opt_slice(kinds, nu), opt_slice(leaves, nu));
        let pairs: Vec<(i32, i32)> = ks.iter().copied().zip(ls.iter().copied()).collect();
        let (v, exc, alone, by_grp) = eval_cube_unit_verdict(&pairs, hist_leaf, |i| {
            let cb = verdict_cb?;
            let r = cb(arg, i as c_int);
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_eng_cube_bind_hist(
    aggs: *const SiftCubeAggMetaC,
    naggs: c_int,
    key_leaf0: c_int,
    hist_leaf: c_int,
    hist_meas: *const c_int,
    has_sum: *const bool,
    has_sumf: *const bool,
    has_minmax: *const bool,
    nmeas: c_int,
    slots_out: *mut c_int,
) -> bool {
    unsafe {
        let na = naggs.max(0) as usize;
        let nm = nmeas.max(0) as usize;
        let aslice = opt_slice(aggs, na);
        let metas: Vec<CubeAggMeta> = aslice.iter().map(CubeAggMeta::from).collect();
        let slots_opt = cube_bind_hist_slots(
            &metas,
            key_leaf0,
            hist_leaf,
            opt_slice(hist_meas, nm),
            opt_slice(has_sum, nm),
            opt_slice(has_sumf, nm),
            opt_slice(has_minmax, nm),
        );
        let Some(slots) = slots_opt else {
            return false;
        };
        opt_slice_mut(slots_out, na).copy_from_slice(&slots);
        true
    }
}
pub(crate) unsafe extern "C" fn sift_rs_eng_cube_seg_leaf(
    hist_leaf: c_int,
    hist_text: bool,
    nkeys: c_int,
    has_cal_key: bool,
    dist_leaf: c_int,
    pred_leaves: *const c_int,
    npred: c_int,
) -> c_int {
    let pl = unsafe { opt_slice(pred_leaves, npred.max(0) as usize) };
    cube_seg_leaf_select(hist_leaf, hist_text, nkeys, has_cal_key, dist_leaf, pl)
}
pub(crate) unsafe extern "C" fn sift_rs_eng_rollup_collect_dims(
    key_leaves: *const c_int,
    nkeys: c_int,
    pred_leaves: *const c_int,
    npred: c_int,
    max_rdims: c_int,
    dims_out: *mut c_int,
) -> c_int {
    let mr = max_rdims.max(0) as usize;
    let (ks, ps, out) = unsafe {
        (
            opt_slice(key_leaves, nkeys.max(0) as usize),
            opt_slice(pred_leaves, npred.max(0) as usize),
            opt_slice_mut(dims_out, mr),
        )
    };
    match rollup_collect_dims(ks, ps, mr) {
        Some(dims) => {
            out[..dims.len()].copy_from_slice(&dims);
            dims.len() as c_int
        }
        None => 0,
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_eng_rollup_map_dims(
    rdims: *const c_int,
    rhas_dict: *const bool,
    nrdims: c_int,
    key_leaves: *const c_int,
    key_text: *const bool,
    nkeys: c_int,
    pred_leaves: *const c_int,
    npred: c_int,
    kdim_out: *mut c_int,
    pdim_out: *mut c_int,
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_eng_presence_chunks(
    keys: *const i64,
    nkeys: u32,
    wbase: i64,
    words: *const u8,
    nwords: u64,
    chunk_max: u32,
    flush_cb: Option<unsafe extern "C" fn(*mut c_void, *const i64, u32)>,
    arg: *mut c_void,
) {
    unsafe {
        let (ks, ws) = (
            opt_slice(keys, nkeys as usize),
            opt_slice(words, (nwords as usize).saturating_mul(8)),
        );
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_eng_dc_implies(
    d_leaf: c_int,
    d_op: c_int,
    d_val: *const u8,
    d_len: u32,
    o_leaf: c_int,
    o_op: c_int,
    o_val: *const u8,
    o_len: u32,
) -> bool {
    let (dv, ov) = unsafe {
        (
            opt_slice(d_val, d_len as usize),
            opt_slice(o_val, o_len as usize),
        )
    };
    dict_count_implies(d_leaf, d_op, dv, o_leaf, o_op, ov)
}
