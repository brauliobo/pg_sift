use crate::store::eng::prelude::*;
use crate::store::eng::{
    COL_TEST_IS_NULL, COL_TEST_RANGE, COL_TEST_SET, CSiftTblSeg, PredKeys, SIFT_SEG_DIRTY,
    SIFT_STAT_ROWS_DIRTY, SIFT_WRITE_SHARED, SIFT_XID_ABORTED, SIFT_XID_COMMITTED, SIFT_XID_OPEN,
    STORE_MAINTENANCE_REQUESTS, XST_ABORTED, XST_COMMITTED, XST_NONE, XST_OPEN,
};
use crate::store::host::{
    InspectLimits, InspectRuntime, InspectSnapshot, StoreCatalog, StoreColumn, StoreLock,
};
use core::ffi::c_void;
use sift_abi::handles::{SiftCardStatsView, SiftKeyRange, SiftTblRel, SiftTidBridge};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
pub(crate) fn tbl_seg_load_rs(
    rel: *mut sift_abi::HostRel,
    seg: &mut CSiftTblSeg,
) -> Result<(), sift_host::SiftError> {
    seg.npages = 0;
    unsafe { pg_leaf!(StoreCatalog; n0: 9, p0: rel, p1: ptr::from_mut(seg), n2: 0).try_call() }
}
pub unsafe extern "C" fn sift_tbl_load_vblock_in(
    rel: *mut sift_abi::HostRel,
    segs: *mut CSiftTblSeg,
    nsegs: c_int,
    vblock: u32,
    copy: *mut u8,
    gen_out: *mut u64,
    held: *mut bool,
) -> bool {
    unsafe {
        *held = false;
        sift_pg_base::pg::frame::pg_result_out(rel, false, |found| {
            for i in 0..nsegs.max(0) as usize {
                let seg = &mut *segs.add(i);
                let vbase = seg.vbase as u32;
                if vblock < vbase || vblock >= vbase + seg.vcap {
                    continue;
                }
                *held = true;
                let blk = pg_leaf!(StoreCatalog; n0: 9, p0: rel, p1: ptr::from_mut(seg), n2: vblock - vbase)
                    .try_run()?
                    .n2;
                if blk == INVALID_BLOCK_NUMBER {
                    return Ok(());
                }
                let (buf, p) = crate::store::host::try_read_checked_buf(
                    rel,
                    blk,
                    PG_BUF_SHARE,
                    SIFT_PT_WBUFDATA as u32,
                    seg.gen_id,
                )?;
                sift_pg_base::guard::copy_opt(p, copy, SIFT_BLCKSZ);
                *gen_out = seg.gen_id;
                *found = true;
                UnlockReleaseBuffer(buf);
                return Ok(());
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_tbl_lock_page(
    rel: *mut sift_abi::HostRel,
    seg: *const CSiftTblSeg,
    idx: u32,
) -> i32 {
    unsafe {
        let s = &*seg;
        let blk = s.page[idx as usize];
        sift_pg_base::pg::frame::pg_result_out(rel, INVALID_BUFFER, |buf| {
            let (b, _) = crate::store::host::try_read_checked_buf(
                rel,
                blk,
                PG_BUF_EXCL,
                SIFT_PT_WBUFDATA as u32,
                s.gen_id,
            )?;
            *buf = b;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_tbl_net_refresh(
    rel: *mut sift_abi::HostRel,
    st_rel: *mut SiftTblRel,
) {
    if unsafe { RecoveryInProgress() } || rel_info(rel).is_temp {
        return;
    }
    let mut qa = pg_leaf!(InspectRuntime; n0: 12);
    unsafe { qa.read() };
    if !qa.b0 {
        return;
    }
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            let dir_p = crate::store::host::tbl_refresh_dir_op(rel, st_rel.cast(), false)?;
            let snap = sift_dir_copy(dir_p.cast());
            let segcx = match pg_leaf!(StoreColumn; n0: 10, p0: current_mcxt(), p1: c"sift_table net pass".as_ptr().cast_mut())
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
                let old = switch_mcxt(segcx.cast());
                let step = (|| -> Result<(), sift_host::SiftError> {
                    let seg = pg_leaf!(StoreCatalog; n0: 4, p0: rel, p1: ptr::from_ref(e).cast_mut(), p3: segcx)
                        .try_run()?
                        .p2;
                    let inner = (|| -> Result<(), sift_host::SiftError> {
                        let na = pg_leaf!(StoreColumn; n0: 12, p0: seg).try_run()?;
                        if !na.p2.is_null() {
                            let start = GetCurrentTimestamp();
                            let wt =
                                pg_leaf!(StoreLock; n0: 11, p0: rel, n1: SIFT_WRITE_SHARED as u32)
                                    .try_run()?
                                    .p1;
                            let nw = pg_leaf!(StoreColumn; n0: 13, p0: seg, p1: wt, p2: ptr::from_ref(e).cast_mut(), p3: na.p2)
                                .try_run()?;
                            if nw.u0 == 0 {
                                sift_wt_abort(wt.cast());
                            } else {
                                sift_log_maint(
                                    rel,
                                    c"wrote the net pre-aggregates of".as_ptr(),
                                    start,
                                    e.ndocs as i64,
                                    (nw.u0 * SIFT_BLCKSZ as u64) as i64,
                                );
                                wrote = true;
                            }
                        }
                        Ok(())
                    })();
                    sift_cseg_close(seg.cast());
                    inner
                })();
                switch_mcxt(old);
                MemoryContextReset(segcx.cast());
                if step.is_err() {
                    res = step;
                    break;
                }
            }
            MemoryContextDelete(segcx.cast());
            if res.is_ok() && wrote {
                res = pg_leaf!(StoreCatalog; n0: 7, p0: rel, p1: st_rel).try_call();
            }
            sift_dir_free(snap);
            res
        });
    }
}
/* ---- 5. `f1_pg_eng.c` wrappers ---- */
pub unsafe extern "C" fn sift_f1_idx_preagg(index: *mut sift_abi::HostRel, pa: *mut c_void) {
    let mut spec = [0u8; 4096];
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            pg_leaf!(StoreColumn; n0: 17, p0: index, p1: spec.as_mut_ptr()).try_call()
        });
        sift_src_preagg_spec(spec.as_ptr().cast(), pa.cast());
    }
}
pub unsafe extern "C" fn sift_f1_idx_key_leaf(index: *mut sift_abi::HostRel) -> c_int {
    unsafe {
        let mut qa = pg_leaf!(InspectRuntime; n0: 20, p0: index);
        qa.read();
        if !qa.b0 {
            return -1;
        }
        let (keys, _) = crate::store::host::col_rel_key_info(index);
        *(keys.cast::<c_int>())
    }
}
fn with_open_card_idx<T>(
    relid: u32,
    init: T,
    f: impl FnOnce(*mut c_void) -> Result<T, sift_host::SiftError>,
) -> T {
    unsafe {
        pg_global::result_out(init, |out| {
            let idx = crate::store::host::open_idx_op(relid, true, STORE_ACCESS_SHARE_LOCK)?;
            let res = f(idx);
            crate::store::host::close_idx_op(idx.cast(), STORE_ACCESS_SHARE_LOCK);
            *out = res?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_card_leaf(relid: u32, col: c_int) -> c_int {
    with_open_card_idx(relid, -1, |idx| {
        Ok(
            unsafe { pg_leaf!(StoreCatalog; n0: 17, p0: idx, i0: i64::from(col)).try_run()? }.i1
                as i32,
        )
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_card_view(relid: u32, is_table: bool) -> *const SiftCardStatsView {
    if is_table {
        return ptr::null();
    }
    with_open_card_idx(relid, ptr::null(), |idx| {
        let mut st_buf = vec![0u8; 13888];
        let sa =
            unsafe { pg_leaf!(StoreCatalog; n0: 18, p0: idx, p2: st_buf.as_mut_ptr()).try_run()? };
        Ok(unsafe {
            sift_rs_f1_card_view(sa.p1.cast(), st_buf.as_ptr().cast(), sa.p3.cast()).cast()
        })
    })
}
pub unsafe fn wbuf_xst_of(x: u32) -> u8 {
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
pub unsafe extern "C" fn sift_col_track_made(index: u32) {
    sift_rs_f1_track_made_push(index, unsafe { GetCurrentCommandId(false) });
}
pub unsafe extern "C" fn sift_col_track_made_before(
    index: u32,
    snap: *const sift_abi::HostSnap,
) -> bool {
    let mut qa = pg_leaf!(InspectSnapshot; p0: snap.cast_mut());
    unsafe { qa.read() };
    sift_rs_f1_track_made_before(index, qa.n0)
}
pub unsafe extern "C" fn sift_col_maint_tick(indexoid: u32, dirty_rows: i64) {
    unsafe {
        sift_stat_add(SIFT_STAT_ROWS_DIRTY, dirty_rows);
        pg_global::result(|| {
            if sift_reads_pending(indexoid) {
                let idx =
                    crate::store::host::open_idx_op(indexoid, false, STORE_ACCESS_SHARE_LOCK)?;
                let res = pg_leaf!(StoreCatalog; n0: 14, p0: idx).try_call();
                crate::store::host::close_idx_op(idx.cast(), STORE_ACCESS_SHARE_LOCK);
                res?;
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
            let idx = crate::store::host::open_idx_op(indexoid, false, STORE_ACCESS_SHARE_LOCK)?;
            let step = (|| -> Result<bool, sift_host::SiftError> {
                let mut ask = pg_leaf!(StoreCatalog; n0: 15, p0: idx).try_run()?.b0;
                if !ask && marked {
                    ask = pg_leaf!(StoreCatalog; n0: 16, p0: idx).try_run()?.b0;
                }
                Ok(ask)
            })();
            crate::store::host::close_idx_op(idx.cast(), STORE_ACCESS_SHARE_LOCK);
            if step? {
                sift_stat_add(STORE_MAINTENANCE_REQUESTS, 1);
            }
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn pred_keys_cb(
    leaf: c_int,
    arg: *const c_void,
    lo: *mut i64,
    hi: *mut i64,
    null_out: *mut bool,
) -> bool {
    unsafe {
        let pk = &*(arg.cast::<PredKeys>());
        let mut r = ptr::null_mut();
        pg_rs_call(pk.index, |eb| {
            let mut a = pg_leaf!(StoreCatalog; n0: 19, p0: pk.index);
            let st = a.call(eb);
            if st.is_ok() {
                r = a.p1;
            }
            st
        });
        let mut ca = pg_leaf!(InspectRuntime; n0: 18, p0: r);
        ca.read();
        let def = ca.p2.cast::<u8>().add(leaf as usize * ca.i1 as usize);
        *lo = i64::MIN;
        *hi = i64::MAX;
        *null_out = false;
        let mut found = false;
        let pred_sz = size_of::<crate::core::ctest::SiftColPredC>();
        for i in 0..pk.npreds.max(0) as usize {
            let p = pk
                .preds
                .add(i * pred_sz)
                .cast::<crate::core::ctest::SiftColPredC>();
            if (*p).col != leaf {
                continue;
            }
            let mut t = SiftCTestC::default();
            sift_ctest_make(def.cast(), ptr::null_mut(), p, &mut t);
            if t.kind == COL_TEST_RANGE || t.kind == COL_TEST_SET {
                *lo = (*lo).max(t.lo);
                *hi = (*hi).min(t.hi);
                found = true;
            } else if t.kind == COL_TEST_IS_NULL {
                *null_out = true;
                found = true;
            }
        }
        found
    }
}
pub unsafe extern "C" fn sift_col_key_range_by(
    index: *mut sift_abi::HostRel,
    leaf_keys: unsafe extern "C" fn(c_int, *const c_void, *mut i64, *mut i64, *mut bool) -> bool,
    arg: *const c_void,
    out: *mut c_void,
) -> bool {
    let (keys, nkeys) = crate::store::host::col_rel_key_info(index);
    unsafe { sift_rs_f1_key_range_build(keys.cast(), nkeys, Some(leaf_keys), arg, out.cast()) }
}
pub unsafe extern "C" fn sift_col_key_range(
    index: *mut sift_abi::HostRel,
    preds: *const u8,
    npreds: c_int,
    out: *mut SiftKeyRange,
) -> bool {
    let pk = PredKeys {
        index,
        preds,
        npreds,
    };
    unsafe { sift_col_key_range_by(index, pred_keys_cb, ptr::from_ref(&pk).cast(), out.cast()) }
}
pub unsafe extern "C" fn sift_f1_src_bridge_begin(
    s_ptr: *mut SiftF1SrcC,
    bridge: *const SiftTidBridge,
) {
    let s = unsafe { &mut *s_ptr };
    s.bridge = bridge.cast();
    if !bridge.is_null() && s.r#in.is_table {
        unsafe {
            pg_global::call(|eb| {
                let mut a = pg_leaf!(StoreCatalog; n0: 10, p0: s.rels.heap);
                let st = a.call(eb);
                if st.is_ok() {
                    s.hot = a.p1;
                }
                st
            });
        }
    } else {
        s.hot = ptr::null_mut();
    }
}
pub unsafe extern "C" fn sift_f1_src_bridge_unit(s_ptr: *mut SiftF1SrcC) -> bool {
    let mut ok = true;
    unsafe {
        pg_global::call(|eb| {
            let mut a = pg_leaf!(StoreColumn; n0: 16, p0: s_ptr);
            let st = a.call(eb);
            if st.is_ok() {
                ok = a.b0;
            }
            st
        });
        if !ok {
            (*s_ptr).units_search += 1;
        }
    }
    ok
}
/* ---- Unified C -> Rust callbacks for `core_f1_pg.c` ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_pg_cb(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    _i0: i64,
    b0: bool,
) -> i64 {
    unsafe {
        if id < 4 {
            space_step_cb_dispatch(id, p0.cast(), p1, p2);
            0
        } else {
            insp_cb_dispatch(id, p0, p1, p2, b0)
        }
    }
}
pub extern "C" fn sift_rs_f1_tbl_cost_cb(
    id: u32,
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
    flag: bool,
) -> f64 {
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
