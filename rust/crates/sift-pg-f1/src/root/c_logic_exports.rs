use crate::bm25::SiftSegEntry;
use crate::core::wide::SiftW128C;
use crate::guard::opt_slice;
use crate::guard::opt_slice_mut;
use crate::pagg::types::{SiftCHistDimC, SiftCRollupC};
use core::ffi::c_int;
use core::ptr;
use sift_f1_col::f1_c_logic::{
    HistView, HistViewMut, MeasColsMut, MeasColsRef, RollupDimRef, RollupView, RollupViewMut,
    hist_subtract_groups, merge_slice_room, par_participants, rollup_find_finish, rollup_find_pop,
    rollup_is_done, rollup_subtract_tuples,
};
pub extern "C" fn sift_rs_col_par_participants(
    rows: f64,
    cols: c_int,
    point_dir: bool,
    maxp: c_int,
) -> c_int {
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
        .map(|o| MeasColsMut {
            nn: &mut o.nn,
            sum: o.sum.as_deref_mut(),
            sumf: o.sumf.as_deref_mut(),
        })
        .collect()
}
fn meas_views_ref(owned: &[OwnedMergeMeas]) -> Vec<MeasColsRef<'_>> {
    owned
        .iter()
        .map(|o| MeasColsRef {
            nn: &o.nn,
            sum: o.sum.as_deref(),
            sumf: o.sumf.as_deref(),
        })
        .collect()
}
unsafe fn copy_meas_from_c(
    nmeas: usize,
    len: usize,
    nn: &[*mut u32],
    sum: &[*mut SiftW128C],
    sumf: &[*mut f64],
) -> Vec<OwnedMergeMeas> {
    unsafe {
        let mut out = Vec::with_capacity(nmeas);
        for m in 0..nmeas {
            let nn_v = opt_slice(nn[m], len).to_vec();
            let sum_v = if sum[m].is_null() {
                None
            } else {
                let s = crate::guard::opt_slice(sum[m], len);
                Some(s.iter().map(|w| w.to_i128()).collect())
            };
            let sumf_v = if sumf[m].is_null() {
                None
            } else {
                Some(crate::guard::opt_slice(sumf[m], len).to_vec())
            };
            out.push(OwnedMergeMeas {
                nn: nn_v,
                sum: sum_v,
                sumf: sumf_v,
            });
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
pub(crate) unsafe fn sift_rs_col_hist_subtract(
    h: *mut SiftCHistDimC,
    x: *const SiftCHistDimC,
) -> bool {
    unsafe {
        if h.is_null() || x.is_null() {
            return false;
        }
        let (hr, xr) = (&mut *h, &*x);
        let (h_len, x_len) = (hr.ngroups as usize, xr.ngroups as usize);
        let h_nm = hr.nmeas.max(0) as usize;
        let x_nm = xr.nmeas.max(0) as usize;
        let (h_keys, h_count, x_keys, x_count, mut h_owned, x_owned) = (
            opt_slice(hr.key, h_len),
            opt_slice_mut(hr.count, h_len),
            opt_slice(xr.key, x_len),
            opt_slice(xr.count, x_len),
            copy_meas_from_c(h_nm, h_len, &hr.nn, &hr.sum, &hr.sumf),
            copy_meas_from_c(x_nm, x_len, &xr.nn, &xr.sum, &xr.sumf),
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
unsafe fn rollup_dims_from_c<'a>(
    nd: usize,
    len: usize,
    keys: &[*mut i64],
    isnulls: &[*mut u8],
) -> Vec<RollupDimRef<'a>> {
    unsafe {
        let mut dims = Vec::with_capacity(nd);
        for k in 0..nd {
            dims.push(RollupDimRef {
                keys: opt_slice(keys[k], len),
                isnull: if isnulls[k].is_null() {
                    None
                } else {
                    Some(crate::guard::opt_slice(isnulls[k], len))
                },
            });
        }
        dims
    }
}
pub(crate) unsafe fn sift_rs_col_rollup_subtract(
    r: *mut SiftCRollupC,
    x: *const SiftCRollupC,
) -> bool {
    unsafe {
        if r.is_null() || x.is_null() {
            return false;
        }
        let (rr, xr) = (&mut *r, &*x);
        let r_nd = rr.ndims.max(0) as usize;
        let x_nd = xr.ndims.max(0) as usize;
        let (r_len, x_len) = (rr.ntuples as usize, xr.ntuples as usize);
        let r_nm = rr.nmeas.max(0) as usize;
        let x_nm = xr.nmeas.max(0) as usize;
        let (r_dims, x_dims, r_count, x_count, mut r_owned, x_owned) = (
            rollup_dims_from_c(r_nd, r_len, &rr.key, &rr.isnull),
            rollup_dims_from_c(x_nd, x_len, &xr.key, &xr.isnull),
            opt_slice_mut(rr.count, r_len),
            opt_slice(xr.count, x_len),
            copy_meas_from_c(r_nm, r_len, &rr.nn, &rr.sum, &rr.sumf),
            copy_meas_from_c(x_nm, x_len, &xr.nn, &xr.sum, &xr.sumf),
        );
        let mut r_views = meas_views_mut(&mut r_owned);
        let x_views = meas_views_ref(&x_owned);
        let mut r_view = RollupViewMut {
            dim_ids: &rr.dim[..r_nd],
            dims: &r_dims,
            count: r_count,
            meas_ids: &rr.meas[..r_nm],
            meas: &mut r_views,
        };
        let x_view = RollupView {
            dim_ids: &xr.dim[..x_nd],
            dims: &x_dims,
            count: x_count,
            meas_ids: &xr.meas[..x_nm],
            meas: &x_views,
        };
        let Some(bad) = rollup_subtract_tuples(&mut r_view, &x_view) else {
            return false;
        };
        let targets = MeasTargets {
            nmeas: &mut rr.nmeas,
            meas: &mut rr.meas,
            nn: &mut rr.nn,
            sum: &mut rr.sum,
            sumf: &mut rr.sumf,
            min: &mut rr.min,
            max: &mut rr.max,
            minf: Some(&mut rr.minf),
            maxf: Some(&mut rr.maxf),
        };
        write_back_and_drop(targets, &bad, &r_owned, r_len);
        true
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct RollupDoneC {
    pub index: u32,
    pub _pad0: u32,
    pub seg_gen: u64,
    pub hash: u32,
    pub _pad1: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct RollupReqC {
    pub db: u32,
    pub index: u32,
    pub seg_gen: u64,
    pub hash: u32,
    pub units: u32,
    pub busy: bool,
    pub _pad: [u8; 7],
    pub at: i64,
}
pub(crate) fn sift_rs_col_rollup_is_done(
    done: &[RollupDoneC],

    index: u32,
    seg_gen: u64,
    hash: u32,
) -> bool {
    let s = done;
    let tuples: Vec<(u32, u64, u32)> = s.iter().map(|d| (d.index, d.seg_gen, d.hash)).collect();
    rollup_is_done(&tuples, index, seg_gen, hash)
}
pub(crate) unsafe fn sift_rs_col_rollup_find_pop(
    reqs: *const RollupReqC,
    nreq: c_int,
    db: u32,
    index: u32,
) -> c_int {
    let s = unsafe { opt_slice(reqs, nreq.max(0) as usize) };
    let tuples: Vec<(u32, u32, bool)> = s.iter().map(|r| (r.db, r.index, r.busy)).collect();
    rollup_find_pop(&tuples, db, index).map_or(-1, |i| i as i32)
}
pub(crate) unsafe fn sift_rs_col_rollup_find_finish(
    reqs: *const RollupReqC,
    nreq: c_int,
    db: u32,
    index: u32,
    seg_gen: u64,
) -> c_int {
    let s = unsafe { opt_slice(reqs, nreq.max(0) as usize) };
    let tuples: Vec<(u32, u32, u64)> = s.iter().map(|r| (r.db, r.index, r.seg_gen)).collect();
    rollup_find_finish(&tuples, db, index, seg_gen).map_or(-1, |i| i as i32)
}
