use crate::bm25::SiftSegEntry;
use crate::core::wide::SiftW128C;
use crate::guard::opt_slice;
use crate::guard::opt_slice_mut;
use crate::pagg::types::{DecodedRollup, SiftCHistDimC};
use core::ffi::c_int;
use core::ptr;
use sift_f1_col::f1_c_logic::{
    HistView, HistViewMut, MeasColsMut, MeasColsRef, RollupDimRef, RollupView, RollupViewMut, hist_subtract_groups,
    merge_slice_room, par_participants, rollup_find_finish, rollup_find_pop, rollup_is_done, rollup_subtract_tuples,
};
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_par_participants(rows: f64, cols: c_int, point_dir: bool, maxp: c_int) -> c_int {
    par_participants(rows, cols, point_dir, maxp)
}
pub fn sift_rs_col_merge_slice_room(
    in_segs: &[SiftSegEntry],

    writer_budget: u64,
    nslices: c_int,
    max_segs: u64,
) -> c_int {
    let segs = in_segs;
    let bytes: Vec<u64> = segs.iter().map(|s| s.bytes).collect();
    merge_slice_room(&bytes, writer_budget, nslices, max_segs)
}
struct OwnedMergeMeas {
    nn: Vec<u32>,
    sum: Option<Vec<i128>>,
    sumf: Option<Vec<f64>>,
}
fn meas_views_mut(owned: &mut [OwnedMergeMeas]) -> Vec<MeasColsMut<'_>> {
    owned
        .iter_mut()
        .map(|o| MeasColsMut { nn: &mut o.nn, sum: o.sum.as_deref_mut(), sumf: o.sumf.as_deref_mut() })
        .collect()
}
fn meas_views_ref(owned: &[OwnedMergeMeas]) -> Vec<MeasColsRef<'_>> {
    owned.iter().map(|o| MeasColsRef { nn: &o.nn, sum: o.sum.as_deref(), sumf: o.sumf.as_deref() }).collect()
}
struct MeasColsSrc<'a> {
    nmeas: usize,
    len: usize,
    nn: &'a [*mut u32],
    sum: &'a [*mut SiftW128C],
    sumf: &'a [*mut f64],
}
fn copy_meas_from_c(src: MeasColsSrc<'_>) -> Vec<OwnedMergeMeas> {
    unsafe {
        let mut out = Vec::with_capacity(src.nmeas);
        for m in 0..src.nmeas {
            let nn_v = opt_slice(src.nn[m], src.len).to_vec();
            let sum_v = if src.sum[m].is_null() {
                None
            } else {
                let s = crate::guard::opt_slice(src.sum[m], src.len);
                Some(s.iter().map(|w| w.to_i128()).collect())
            };
            let sumf_v =
                if src.sumf[m].is_null() { None } else { Some(crate::guard::opt_slice(src.sumf[m], src.len).to_vec()) };
            out.push(OwnedMergeMeas { nn: nn_v, sum: sum_v, sumf: sumf_v });
        }
        out
    }
}
struct MeasTargets<'a> {
    nmeas: &'a mut c_int,
    meas: &'a mut [i16],
    nn: &'a mut [*mut u32],
    sum: &'a mut [*mut SiftW128C],
    sumf: &'a mut [*mut f64],
    min: &'a mut [*mut i64],
    max: &'a mut [*mut i64],
    minf: Option<&'a mut [*mut f64]>,
    maxf: Option<&'a mut [*mut f64]>,
}
fn write_back_and_drop(mut t: MeasTargets<'_>, bad: &[bool], owned: &[OwnedMergeMeas], len: usize) {
    unsafe {
        let n = (*t.nmeas).max(0) as usize;
        let mut to = 0usize;
        for m in 0..n {
            if bad[m] {
                continue;
            }
            if !t.nn[m].is_null() {
                crate::guard::opt_slice_mut(t.nn[m], len).copy_from_slice(&owned[m].nn);
            }
            if let (false, Some(sv)) = (t.sum[m].is_null(), &owned[m].sum) {
                let dst = crate::guard::opt_slice_mut(t.sum[m], len);
                for (d, &v) in dst.iter_mut().zip(sv) {
                    *d = SiftW128C::from_i128(v);
                }
            }
            if let (false, Some(sf)) = (t.sumf[m].is_null(), &owned[m].sumf) {
                crate::guard::opt_slice_mut(t.sumf[m], len).copy_from_slice(sf);
            }
            t.meas[to] = t.meas[m];
            t.nn[to] = t.nn[m];
            t.sum[to] = t.sum[m];
            t.sumf[to] = t.sumf[m];
            t.min[to] = ptr::null_mut();
            t.max[to] = ptr::null_mut();
            if let Some(ref mut mnf) = t.minf {
                mnf[to] = ptr::null_mut();
            }
            if let Some(ref mut mxf) = t.maxf {
                mxf[to] = ptr::null_mut();
            }
            to += 1;
        }
        *t.nmeas = to as i32;
    }
}
pub(crate) unsafe fn sift_rs_col_hist_subtract(hr: &mut SiftCHistDimC, xr: &SiftCHistDimC) -> bool {
    unsafe {
        let (h_len, x_len) = (hr.ngroups as usize, xr.ngroups as usize);
        let h_nm = hr.nmeas.max(0) as usize;
        let x_nm = xr.nmeas.max(0) as usize;
        let (h_keys, h_count, x_keys, x_count, mut h_owned, x_owned) = (
            opt_slice(hr.key, h_len),
            opt_slice_mut(hr.count, h_len),
            opt_slice(xr.key, x_len),
            opt_slice(xr.count, x_len),
            copy_meas_from_c(MeasColsSrc { nmeas: h_nm, len: h_len, nn: &hr.nn, sum: &hr.sum, sumf: &hr.sumf }),
            copy_meas_from_c(MeasColsSrc { nmeas: x_nm, len: x_len, nn: &xr.nn, sum: &xr.sum, sumf: &xr.sumf }),
        );
        let mut h_views = meas_views_mut(&mut h_owned);
        let x_views = meas_views_ref(&x_owned);
        let mut h_view = HistViewMut {
            keys: h_keys,
            has_null: hr.has_null,
            count: h_count,
            meas_ids: &hr.meas[..h_nm],
            meas: &mut h_views,
        };
        let x_view = HistView {
            keys: x_keys,
            has_null: xr.has_null,
            count: x_count,
            meas_ids: &xr.meas[..x_nm],
            meas: &x_views,
        };
        let Some(bad) = hist_subtract_groups(&mut h_view, &x_view) else {
            return false;
        };
        hr.minmax = false;
        let targets = MeasTargets {
            nmeas: &mut hr.nmeas,
            meas: &mut hr.meas,
            nn: &mut hr.nn,
            sum: &mut hr.sum,
            sumf: &mut hr.sumf,
            min: &mut hr.min,
            max: &mut hr.max,
            minf: None,
            maxf: None,
        };
        write_back_and_drop(targets, &bad, &h_owned, h_len);
        true
    }
}
fn rollup_dims<'a>(rr: &'a DecodedRollup<'_>) -> Option<Vec<RollupDimRef<'a>>> {
    (0..rr.ndims as usize)
        .map(|k| Some(RollupDimRef { keys: rr.key[k].as_deref()?, isnull: rr.isnull[k].as_deref() }))
        .collect()
}
fn rollup_measures(rr: &DecodedRollup<'_>) -> Option<Vec<OwnedMergeMeas>> {
    (0..rr.nmeas as usize)
        .map(|m| {
            Some(OwnedMergeMeas {
                nn: rr.nn[m].as_deref()?.to_vec(),
                sum: rr.sum[m].as_ref().map(|s| s.iter().map(|w| w.to_i128()).collect()),
                sumf: rr.sumf[m].as_ref().map(|s| s.to_vec()),
            })
        })
        .collect()
}
pub(crate) fn sift_rs_col_rollup_subtract(rr: &mut DecodedRollup<'_>, xr: &DecodedRollup<'_>) -> bool {
    let (Some(mut r_owned), Some(x_owned)) = (rollup_measures(rr), rollup_measures(xr)) else { return false };
    let r_count = core::mem::take(&mut rr.count);
    let (Some(dims), Some(xdims)) = (rollup_dims(rr), rollup_dims(xr)) else {
        rr.count = r_count;
        return false;
    };
    let mut r_view = RollupViewMut {
        dim_ids: &rr.dim[..rr.ndims as usize],
        dims: &dims,
        count: r_count,
        meas_ids: &rr.meas[..rr.nmeas as usize],
        meas: &mut meas_views_mut(&mut r_owned),
    };
    let x_view = RollupView {
        dim_ids: &xr.dim[..xr.ndims as usize],
        dims: &xdims,
        count: xr.count,
        meas_ids: &xr.meas[..xr.nmeas as usize],
        meas: &meas_views_ref(&x_owned),
    };
    let result = rollup_subtract_tuples(&mut r_view, &x_view);
    rr.count = r_count;
    let Some(bad) = result else {
        return false;
    };
    let mut to = 0;
    for (m, values) in r_owned.iter().enumerate() {
        if bad[m] {
            continue;
        }
        let Some(nn) = &mut rr.nn[m] else { return false };
        nn.copy_from_slice(&values.nn);
        if let (Some(dst), Some(src)) = (&mut rr.sum[m], &values.sum) {
            for (d, &v) in dst.iter_mut().zip(src) {
                *d = SiftW128C::from_i128(v);
            }
        }
        if let (Some(dst), Some(src)) = (&mut rr.sumf[m], &values.sumf) {
            dst.copy_from_slice(src);
        }
        rr.meas[to] = rr.meas[m];
        rr.nn.swap(to, m);
        rr.sum.swap(to, m);
        rr.sumf.swap(to, m);
        rr.min[to] = None;
        rr.max[to] = None;
        rr.minf[to] = None;
        rr.maxf[to] = None;
        to += 1;
    }
    rr.nmeas = to as c_int;
    true
}
pub use sift_f1_store::root_c_logic_exports_wire_types::{RollupDoneC, RollupReqC};
pub(crate) fn sift_rs_col_rollup_is_done(done: &[RollupDoneC], index: u32, seg_gen: u64, hash: u32) -> bool {
    let s = done;
    let tuples: Vec<(u32, u64, u32)> = s.iter().map(|d| (d.index, d.seg_gen, d.hash)).collect();
    rollup_is_done(&tuples, index, seg_gen, hash)
}
pub(crate) fn sift_rs_col_rollup_find_pop(reqs: &[RollupReqC], db: u32, index: u32) -> c_int {
    let tuples: Vec<(u32, u32, bool)> = reqs.iter().map(|r| (r.db, r.index, r.busy)).collect();
    rollup_find_pop(&tuples, db, index).map_or(-1, |i| i as i32)
}
pub(crate) fn sift_rs_col_rollup_find_finish(reqs: &[RollupReqC], db: u32, index: u32, seg_gen: u64) -> c_int {
    let tuples: Vec<(u32, u32, u64)> = reqs.iter().map(|r| (r.db, r.index, r.seg_gen)).collect();
    rollup_find_finish(&tuples, db, index, seg_gen).map_or(-1, |i| i as i32)
}
