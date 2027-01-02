use crate::store::eng::prelude::*;
use crate::store::eng::{
    COL_TEST_IS_NULL, COL_TEST_RANGE, COL_TEST_SET, SIFT_SEG_DIRTY, SIFT_STAT_ROWS_DIRTY, SIFT_WRITE_SHARED,
    SIFT_XID_ABORTED, SIFT_XID_COMMITTED, SIFT_XID_OPEN, STORE_MAINTENANCE_REQUESTS, XST_ABORTED, XST_COMMITTED,
    XST_NONE, XST_OPEN,
};
use crate::store::host::{InspectLimits, InspectRuntime, StoreCatalog, StoreColumn, StoreLock};
use core::ffi::c_void;
use sift_abi::handles::{SiftCardStatsView, SiftKeyRange, SiftTblRel, SiftTidBridge};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::pg_entry;
use sift_pg_base::pg_leaf;
#[pg_entry(abi = "C", relation = rel)]
pub fn sift_tbl_net_refresh(rel: &sift_abi::HostRel, st_rel: &mut SiftTblRel) -> Result<(), sift_host::SiftError> {
    if unsafe { RecoveryInProgress() } || rel_info(rel).is_temp {
        return Ok(());
    }
    let mut qa = pg_leaf!(InspectRuntime; n0: 12);
    unsafe { qa.read() };
    if !qa.b0 {
        return Ok(());
    }
    unsafe {
        let st_rel = crate::dml::core_orch::F1TblRel::from_host(&*ptr::from_mut(st_rel).cast());
        let dir_p = crate::store::host::tbl_refresh_dir_op(rel, st_rel, false)?;
        let snap = sift_dir_copy(dir_p);
        let segcx =
            match pg_leaf!(StoreColumn; n0: 10, p0: sift_pg_base::pg::mcxt_current(), p1: c"sift_table net pass".as_ptr().cast_mut())
                .try_run()
            {
                Ok(ma) => ma.p2,
                Err(e) => {
                    sift_dir_free(snap);
                    return Err(e);
                }
            };
        let mut wrote = false;
        let mut res: Result<(), sift_host::SiftError> = Ok(());
        for e in (*snap).segs_slice() {
            if e.kind != SiftSegKind::Immutable as u8 || (e.flags & SIFT_SEG_DIRTY) == 0 {
                continue;
            }
            let old = sift_pg_base::pg::PgMcxtGuard::switch(segcx.cast());
            let step = crate::store::host::with_segment(rel, e, |segment| -> Result<(), sift_host::SiftError> {
                let seg = ptr::from_ref(segment.record()).cast_mut();
                let na = pg_leaf!(StoreColumn; n0: 12, p0: seg).try_run()?;
                if !na.p2.is_null() {
                    let start = GetCurrentTimestamp();
                    let wt = pg_leaf!(StoreLock; n0: 11, p0: rel.as_ptr(), n1: SIFT_WRITE_SHARED as u32).try_run()?.p1;
                    let nw = pg_leaf!(StoreColumn; n0: 13, p0: seg, p1: wt, p2: ptr::from_ref(e).cast_mut(), p3: na.p2)
                        .try_run()?;
                    if nw.u0 == 0 {
                        sift_wt_abort(&*wt.cast());
                    } else {
                        sift_log_maint(
                            rel,
                            c"wrote the net pre-aggregates of",
                            start,
                            e.ndocs as i64,
                            (nw.u0 * SIFT_BLCKSZ as u64) as i64,
                        );
                        wrote = true;
                    }
                }
                Ok(())
            });
            drop(old);
            MemoryContextReset(segcx.cast());
            if step.is_err() {
                res = step;
                break;
            }
        }
        MemoryContextDelete(segcx.cast());
        if res.is_ok() && wrote {
            res = pg_leaf!(StoreCatalog; n0: 7, p0: rel.as_ptr(), p1: st_rel.as_host().as_ptr()).try_call();
        }
        sift_dir_free(snap);
        res
    }
}
/* ---- 5. `f1_pg_eng.c` wrappers ---- */
pub extern "C" fn sift_f1_idx_preagg(index: &sift_abi::HostRel, pa: sift_pg_base::pg::borrow::PgRef<'_, c_void>) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(index.as_ptr(), || {
            let spec = crate::engine::pg::pagg_rc::index_preagg(index)?;
            sift_src_preagg_spec(&spec, &mut *pa.as_ptr().cast());
            Ok(())
        });
    }
}
pub extern "C" fn sift_f1_idx_key_leaf(index: &sift_abi::HostRel) -> c_int {
    unsafe {
        let mut qa = pg_leaf!(InspectRuntime; n0: 20, p0: index.as_ptr());
        qa.read();
        if !qa.b0 {
            return -1;
        }
        crate::store::host::col_rel_key_info(index).0[0]
    }
}
fn with_open_card_idx<T>(
    relid: u32,
    init: T,
    f: impl FnOnce(&sift_abi::HostRel) -> Result<T, sift_host::SiftError>,
) -> T {
    unsafe {
        pg_global::result_out(init, |out| {
            *out = crate::store::host::with_index(relid, true, STORE_ACCESS_SHARE_LOCK, f)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_card_leaf(relid: u32, col: c_int) -> c_int {
    with_open_card_idx(relid, -1, |idx| {
        Ok(unsafe { pg_leaf!(StoreCatalog; n0: 17, p0: idx.as_ptr(), i0: i64::from(col)).try_run()? }.i1 as i32)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_card_view(relid: u32, is_table: bool) -> *const SiftCardStatsView {
    if is_table {
        return ptr::null();
    }
    with_open_card_idx(relid, ptr::null(), |idx| {
        use crate::core::store_card::{SiftColZonesC, SiftSrcLayoutC, SiftSrcStatsC};
        use sift_pg_base::zero::FromZeros;
        let mut stats = Box::new(SiftSrcStatsC::new_zeroed());
        unsafe {
            let sa = pg_leaf!(StoreCatalog; n0: 18, p0: idx.as_ptr(), p2: ptr::from_mut(&mut *stats)).try_run()?;
            let (Some(layout), Some(zones)) =
                (sa.p1.cast::<SiftSrcLayoutC>().as_ref(), sa.p3.cast::<SiftColZonesC>().as_ref())
            else {
                return Ok(ptr::null());
            };
            Ok(sift_rs_f1_card_view(sift_pg_base::pg::context(ptr::null_mut()), layout, &stats, zones)
                .map_or(ptr::null(), |view| ptr::from_mut(view).cast()))
        }
    })
}
pub fn wbuf_xst_of(x: u32) -> u8 {
    let cached = sift_rs_f1_wbuf_xst_cached(x);
    if cached != 0xFF {
        return cached;
    }
    let st = match unsafe { sift_xid_state(x) } {
        SIFT_XID_COMMITTED => XST_COMMITTED,
        SIFT_XID_OPEN => return XST_OPEN,
        SIFT_XID_ABORTED => XST_ABORTED,
        _ => return XST_NONE,
    };
    sift_rs_f1_wbuf_xst_store(x, st);
    st
}
pub extern "C" fn sift_col_track_made(index: u32) {
    sift_rs_f1_track_made_push(index, unsafe { GetCurrentCommandId(false) });
}
pub extern "C" fn sift_col_track_made_before(index: u32, snap: &sift_abi::HostSnap) -> bool {
    sift_rs_f1_track_made_before(index, crate::xact::command(snap))
}
pub extern "C" fn sift_col_maint_tick(indexoid: u32, dirty_rows: i64) {
    unsafe {
        sift_stat_add(SIFT_STAT_ROWS_DIRTY, dirty_rows);
        pg_global::result(|| {
            if sift_reads_pending(indexoid) {
                crate::store::host::with_index(indexoid, false, STORE_ACCESS_SHARE_LOCK, |idx| {
                    pg_leaf!(StoreCatalog; n0: 14, p0: idx.as_ptr()).try_call()
                })?;
            }
            let mut qa = InspectLimits::default();
            qa.read();
            if !qa.b1 || !qa.b0 {
                return Ok(());
            }
            let marked = sift_col_marks_take();
            if !sift_rs_f1_maint_tick_due(indexoid, GetCurrentTimestamp(), qa.i1) {
                return Ok(());
            }
            let step = crate::store::host::with_index(indexoid, false, STORE_ACCESS_SHARE_LOCK, |idx| {
                let mut ask = pg_leaf!(StoreCatalog; n0: 15, p0: idx.as_ptr()).try_run()?.b0;
                if !ask && marked {
                    ask = pg_leaf!(StoreCatalog; n0: 16, p0: idx.as_ptr()).try_run()?.b0;
                }
                Ok(ask)
            })?;
            if step {
                sift_stat_add(STORE_MAINTENANCE_REQUESTS, 1);
            }
            Ok(())
        });
    }
}
pub extern "C" fn sift_col_key_range(
    index: &sift_abi::HostRel,
    preds: Option<sift_pg_base::pg::borrow::PgRef<'_, u8>>,
    npreds: c_int,
    out: Option<&mut SiftKeyRange>,
) -> bool {
    let Some(out) = out else {
        return false;
    };
    unsafe {
        let preds = sift_pg_base::guard::opt_slice(
            preds.map_or(ptr::null(), |p| p.as_ptr().cast_const()).cast::<crate::core::ctest::SiftColPredC>(),
            npreds.max(0) as usize,
        );
        let (keys, columns) = crate::store::host::col_rel_key_info(index);
        let (range, bounded) = sift_rs_f1_key_range_build(keys, |leaf| {
            let def = &columns[leaf as usize];
            let (mut lo, mut hi, mut null_out) = (i64::MIN, i64::MAX, false);
            let mut found = false;
            for p in preds.iter().filter(|p| p.col == leaf) {
                let mut t = SiftCTestC::default();
                sift_ctest_make(def, ptr::null_mut(), p, &mut t);
                if t.kind == COL_TEST_RANGE || t.kind == COL_TEST_SET {
                    lo = lo.max(t.lo);
                    hi = hi.min(t.hi);
                    found = true;
                } else if t.kind == COL_TEST_IS_NULL {
                    null_out = true;
                    found = true;
                }
            }
            found.then_some((lo, hi, null_out))
        });
        ptr::from_mut(out).cast::<sift_abi::range::SiftKeyRange>().write(range);
        bounded
    }
}
pub(crate) fn sift_f1_src_bridge_begin<'a>(
    s: &mut SiftF1SrcC<'a>,
    bridge: Option<&'a SiftTidBridge>,
) -> Result<(), sift_host::SiftError> {
    s.set_bridge(bridge);
    let hot = if bridge.is_some() && s.r#in.is_table {
        unsafe {
            let a = pg_leaf!(StoreCatalog; n0: 10, p0: s.rels.heap).try_run()?;
            sift_pg_base::pg::borrow::PgRef::from_raw(a.p1.cast())
        }
    } else {
        None
    };
    s.set_hot(hot);
    Ok(())
}
pub(crate) fn sift_f1_src_bridge_unit(s: &mut SiftF1SrcC<'_>) -> Result<bool, sift_host::SiftError> {
    let ok = unsafe { pg_leaf!(StoreColumn; n0: 16, p0: ptr::from_mut(s)).try_run()?.b0 };
    if !ok {
        s.units_search += 1;
    }
    Ok(ok)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_tbl_cost_cb(id: u32, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64, flag: bool) -> f64 {
    match id {
        0 => sift_rs_f1_tbl_window_distinct(a, b, flag),
        1 | 2 => {
            let (mut bu, mut fu) = (c, d);
            sift_rs_f1_tbl_add_col_price(a as u8, b, &mut bu, &mut fu);
            if id == 1 { bu } else { fu }
        }
        3 => sift_rs_f1_tbl_index_price(flag, a, b, c, d, e, f),
        4 => sift_rs_f1_tbl_bitmap_price(a, b, c),
        5 => sift_rs_f1_tbl_seq_cost_add(a, b, c),
        _ => 0.0,
    }
}
