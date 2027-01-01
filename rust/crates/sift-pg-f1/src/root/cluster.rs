use crate::abi::bm::{SIFT_COLK_SCALAR, SIFT_SEG_IMMUTABLE};
use crate::abi::pg_req::{RootArgument, RootCatalog, RootDescriptor, RootOptions};
use crate::bm25::SiftSegEntry;
use crate::common::invalid_err;
use crate::core::SIFT_COLZ_OVERFLOW;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::pg_callbacks::{cur_mcxt, dir_read_snap, mcxt_create, mcxt_delete, rel_meta_info};
use crate::root::{SiftClusterZoneC, SiftLeafClustC};
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::segment::Segment;
use crate::seg::zone_prune::leaf_zone;
use crate::table::col::api::{SIFT_COLS_INT, SiftColSchema};
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
#[unsafe(no_mangle)]
pub static sift_cluster_advice: AtomicBool = AtomicBool::new(true);
fn leaf_clustering_impl(segs: &[Segment<'_>], c: c_int, units: i64, width: f64) -> Result<SiftLeafClustC, SiftError> {
    unsafe {
        let mut za: Vec<SiftClusterZoneC> = Vec::with_capacity(units.max(0) as usize);
        let mut nbad = 0i64;
        for &seg in segs {
            let (nsb, sbdir) = (seg.nsb, seg.sbdir);
            for u in 0..nsb {
                let z = leaf_zone(seg, c, u)?;
                if (z.flags & SIFT_COLZ_OVERFLOW) != 0 {
                    nbad += 1;
                } else if z.nnull < z.nvals {
                    let id = (*sbdir.add(u as usize)).id;
                    za.push(SiftClusterZoneC { order: u64::from(id), lo: z.min as f64, hi: z.max as f64 });
                }
            }
        }
        let mut out = SiftLeafClustC::default();
        crate::host::sift_col_leaf_clustering(
            za.as_mut_ptr().cast(),
            za.len() as i64,
            nbad,
            width,
            (&raw mut out).cast(),
        );
        Ok(out)
    }
}
fn leaf_rows_per_value_impl(index: &HostRel, attno: i16, rows: f64) -> Result<f64, SiftError> {
    unsafe {
        let meta = rel_meta_info(index)?;
        let att = *meta.indkey.add((attno - 1) as usize);
        if att == 0 {
            return Ok(0.0);
        }
        let r = pg_leaf!(RootCatalog; i32s_0: i32::from(att), u32s_0: meta.indrelid).try_run()?;
        if !r.b1 {
            return Ok(0.0);
        }
        let mut nd = r.f64s_0;
        if nd < 0.0 {
            nd = -nd * rows;
        }
        Ok(if nd > 0.0 { rows / nd } else { 0.0 })
    }
}
fn col_zone_point_impl(segs: &[Segment<'_>], c: c_int, units: i64, point_out: &mut f64) -> Result<bool, SiftError> {
    let lc = leaf_clustering_impl(segs, c, units, 0.01)?;
    if lc.has_range {
        *point_out = lc.point;
        Ok(true)
    } else {
        Ok(false)
    }
}
pub(crate) fn sift_rs_col_zone_point(segs: &[Segment<'_>], c: c_int, units: i64) -> Result<Option<f64>, SiftError> {
    let mut pt = 0.0;
    Ok(col_zone_point_impl(segs, c, units, &mut pt)?.then_some(pt))
}
unsafe fn col_f1_clustering_impl(
    index: &HostRel,
    rsi: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::ReturnSetInfo>,
    cur_mcxt: &HostMemCtx,
    width_pct: f64,
) -> Result<(), SiftError> {
    let width = width_pct / 100.0;
    if !(0.0..=1.0).contains(&width) {
        return Err(invalid_err("width_pct must be between 0 and 100"));
    }
    let r_rel = unsafe { pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr()).try_run()? };
    let sc_ptr: *const SiftColSchema = r_rel.p3.cast();
    let (snap, entries_ptr, nentries, _, _, _, _, _, _) = unsafe { dir_read_snap(index, 1, false, false)? };
    let mut open_segs: Vec<*mut SiftColSegmentC> = Vec::new();
    let res: Result<(), SiftError> = (|| {
        let entries = unsafe { crate::guard::opt_slice(entries_ptr, nentries.max(0) as usize) };
        let mut units: i64 = 0;
        for e in entries {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let seg = unsafe {
                    cseg_open_impl(
                        index.as_ptr(),
                        e as *const SiftSegEntry,
                        sift_pg_base::pg::context(cur_mcxt.as_ptr()),
                    )?
                };
                units += i64::from(unsafe { (*seg).nsb });
                open_segs.push(seg);
            }
        }
        let handles: Vec<Segment<'_>> = open_segs.iter().map(|&p| unsafe { Segment::from_raw(p) }).collect();
        let sc = unsafe { &*sc_ptr };
        for (c, def) in sc.cols().iter().enumerate() {
            let scored = def.store == SIFT_COLS_INT && def.kind == SIFT_COLK_SCALAR && def.lane == 0 && units > 0;
            let lc = if scored {
                leaf_clustering_impl(&handles, c as c_int, units, width)?
            } else {
                SiftLeafClustC::default()
            };
            let _r_em = unsafe {
                pg_leaf!(RootArgument; i32s_0: 2, p0: rsi.as_ptr(), p1: index.as_ptr(), p2: core::ptr::from_ref(def).cast_mut(), p3: (&raw const lc).cast_mut(), i32s_2: c as c_int, i64s_0: units, b0: scored).try_run()?
            };
        }
        Ok(())
    })();
    for seg in open_segs {
        let _ = unsafe { cseg_close_impl(seg) };
    }
    if !snap.is_null() {
        unsafe { crate::execution_kernels::sift_dir_free(snap.cast()) };
    }
    res
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_clustering(fcinfo: *mut sift_abi::HostCallInfo) -> u64 {
    unsafe {
        pg_global::result(|| {
            let r_arg = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo, b0: true, b2: true).try_run()?;
            let (idxoid, width_pct) = (r_arg.u32s_0, r_arg.f64s_0);
            let index = super::pg_callbacks::col_open_inspect(idxoid)?;
            let res = (|| -> Result<(), SiftError> {
                if !(0.0..=1.0).contains(&(width_pct / 100.0)) {
                    return Err(invalid_err("width_pct must be between 0 and 100"));
                }
                let r_srf = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo, b5: true).try_run()?;
                let rsi = sift_pg_base::pg::borrow::PgRef::from_raw(r_srf.p1.cast())
                    .ok_or_else(|| SiftError::invariant("missing ReturnSetInfo"))?;
                col_f1_clustering_impl(&index, rsi, &*cur_mcxt(), width_pct)
            })();
            drop(index);
            res
        });
    }
    0
}
pub(crate) unsafe fn col_key_cut_note_impl(index: &HostRel) -> Result<*mut c_char, SiftError> {
    if !sift_cluster_advice.load(Ordering::Relaxed) {
        return Ok(ptr::null_mut());
    }
    let r_opt = unsafe { pg_leaf!(RootOptions; i32s_0: 0, p0: index.as_ptr()).try_run()? };
    let r_rel0 = unsafe { pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr()).try_run()? };
    if !r_opt.b1 || r_rel0.b5 {
        return Ok(ptr::null_mut());
    }
    let cx = unsafe { mcxt_create(ptr::null_mut(), c"sift_col key_cut report", false)? };
    let _old_cx_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
    let mut snap = ptr::null_mut();
    let mut open_segs: Vec<*mut SiftColSegmentC> = Vec::new();
    let mut key_attno: i16 = 0;
    let body_res: Result<(), SiftError> = (|| {
        let r_rel = unsafe { pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr(), p1: cx, b0: true).try_run()? };
        let sc_ptr: *const SiftColSchema = r_rel.p3.cast();
        let pagg = unsafe { &*(r_rel.p4.cast::<SiftCPaggSpecC>()) };
        let (sp, entries_ptr, nentries, _, _, _, _, _, _) = unsafe { dir_read_snap(index, 1, false, false)? };
        snap = sp;
        let entries = unsafe { crate::guard::opt_slice(entries_ptr, nentries.max(0) as usize) };
        let mut units: i64 = 0;
        let mut rows: f64 = 0.0;
        for e in entries {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let seg =
                    unsafe { cseg_open_impl(index.as_ptr(), e as *const SiftSegEntry, sift_pg_base::pg::context(cx))? };
                units += i64::from(unsafe { (*seg).nsb });
                rows += e.ndocs as f64;
                open_segs.push(seg);
            }
        }
        if units < 16 {
            return Ok(());
        }
        let sc = unsafe { &*sc_ptr };
        let ncols = sc.ncols();
        let mut key: i32 = -1;
        let mut best_point: f64 = 0.0;
        for c in 0..ncols {
            let is_cand = pagg.point_tid[c] || pagg.pres[c] || pagg.set[c];
            let def = &sc.cols()[c];
            if def.store != SIFT_COLS_INT || def.kind != SIFT_COLK_SCALAR || def.lane != 0 || !is_cand {
                continue;
            }
            let handles: Vec<Segment<'_>> = open_segs.iter().map(|&p| unsafe { Segment::from_raw(p) }).collect();
            let lc = leaf_clustering_impl(&handles, c as c_int, units, 0.01)?;
            if lc.has_range
                && unsafe { sift_pg_base::guard::opt_cstr_bytes(lc.verdict) } == b"scattered"
                && lc.point > best_point
            {
                let rpv = leaf_rows_per_value_impl(index, def.attno, rows)?;
                if rpv == 0.0 || rpv >= 2.0 {
                    key = c as i32;
                    best_point = lc.point;
                }
            }
        }
        if key >= 0 {
            let mut competing = false;
            for c in 0..ncols {
                if c as i32 == key {
                    continue;
                }
                let def = &sc.cols()[c];
                if def.store != SIFT_COLS_INT || def.kind != SIFT_COLK_SCALAR || def.lane != 0 {
                    continue;
                }
                let handles: Vec<Segment<'_>> = open_segs.iter().map(|&p| unsafe { Segment::from_raw(p) }).collect();
                let lc = leaf_clustering_impl(&handles, c as c_int, units, 0.01)?;
                if lc.has_range && unsafe { sift_pg_base::guard::opt_cstr_bytes(lc.verdict) } != b"scattered" {
                    competing = true;
                    break;
                }
            }
            if !competing {
                key_attno = sc.cols()[key as usize].attno;
            }
        }
        Ok(())
    })();
    for seg in open_segs {
        let _ = unsafe { cseg_close_impl(seg) };
    }
    drop(_old_cx_mcxt);
    let out_name = if body_res.is_ok() && key_attno > 0 {
        let mut r_at = pg_leaf!(RootDescriptor; i32s_0: i32::from(key_attno), p0: index.as_ptr(), b2: true);
        let ar = unsafe { r_at.try_call() };
        if !snap.is_null() {
            unsafe { crate::execution_kernels::sift_dir_free(snap.cast()) };
        }
        unsafe { mcxt_delete(cx) };
        ar?;
        r_at.p1.cast()
    } else {
        if !snap.is_null() {
            unsafe { crate::execution_kernels::sift_dir_free(snap.cast()) };
        }
        unsafe { mcxt_delete(cx) };
        ptr::null_mut()
    };
    body_res?;
    Ok(out_name)
}
