//! Split companion module for `core_f1_eng.rs`.

use crate::store::eng::prelude::*;
use crate::store::eng::{
    COL_TEST_IS_NULL, COL_TEST_RANGE, COL_TEST_SET, CSiftTblSeg, PredKeys, SIFT_SEG_DIRTY,
    SIFT_STAT_ROWS_DIRTY, SIFT_WRITE_SHARED, SIFT_XID_ABORTED, SIFT_XID_COMMITTED, SIFT_XID_OPEN,
    STORE_MAINTENANCE_REQUESTS, XST_ABORTED, XST_COMMITTED, XST_NONE, XST_OPEN,
};
use crate::store::host::{
    InspectLimits, InspectRuntime, InspectSnapshot, StoreCatalog, StoreColumn, StoreLock,
};
use sift_pg_base::pg_leaf;

pub(crate) fn tbl_seg_load_rs(
    rel: *mut sift_abi::HostRel,
    seg: &mut CSiftTblSeg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    seg.npages = 0;
    let mut a = pg_leaf!(StoreCatalog; n0: 9, p0: rel.cast(), p1: ptr::from_mut(seg).cast(), n2: 0);
    unsafe { a.call(err) }
}

pub unsafe fn sift_tbl_seg_load(rel: *mut sift_abi::HostRel, seg: *mut CSiftTblSeg) {
    unsafe { pg_rs_call(rel, |eb| tbl_seg_load_rs(rel, &mut *seg, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_load_vblock_in(
    rel: *mut sift_abi::HostRel,
    segs: *mut CSiftTblSeg,
    nsegs: c_int,
    vblock: u32,
    copy: *mut u8,
    gen_out: *mut u64,
    held: *mut bool,
) -> bool {
    unsafe { *held = false };
    let mut found = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            for i in 0..nsegs.max(0) as usize {
                let seg = &mut *segs.add(i);
                let vbase = seg.vbase as u32;
                if vblock < vbase || vblock >= vbase + seg.vcap {
                    continue;
                }
                *held = true;
                let mut a = pg_leaf!(StoreCatalog; n0: 9, p0: rel.cast(), p1: ptr::from_mut(seg).cast(), n2: vblock - vbase);
                crate::try_status!(a.call(eb));
                let blk = a.n2;
                if blk == INVALID_BLOCK_NUMBER {
                    return SiftStatus::Ok;
                }
                let (buf, p) = match crate::store::host::read_checked_buf(
                    rel,
                    blk,
                    PG_BUF_SHARE,
                    SIFT_PT_WBUFDATA as u32,
                    seg.gen_id,
                    eb,
                ) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                ptr::copy_nonoverlapping(p, copy, SIFT_BLCKSZ);
                *gen_out = seg.gen_id;
                found = true;
                UnlockReleaseBuffer(buf);
                return SiftStatus::Ok;
            }
            SiftStatus::Ok
        });
    }
    found
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_lock_page(
    rel: *mut sift_abi::HostRel,
    seg: *const CSiftTblSeg,
    idx: u32,
) -> i32 {
    let mut buf = INVALID_BUFFER;
    unsafe {
        let s = &*seg;
        let blk = s.page[idx as usize];
        pg_rs_call(rel, |eb| {
            match crate::store::host::read_checked_buf(
                rel,
                blk,
                PG_BUF_EXCL,
                SIFT_PT_WBUFDATA as u32,
                s.gen_id,
                eb,
            ) {
                Ok((b, _)) => {
                    buf = b;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    buf
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_net_refresh(rel: *mut sift_abi::HostRel, st_rel: *mut c_void) {
    if unsafe { RecoveryInProgress() } || rel_info(rel).is_temp {
        return;
    }
    let mut qa = pg_leaf!(InspectRuntime; n0: 12);
    unsafe { qa.read() };
    if !qa.b0 {
        return;
    }
    unsafe {
        pg_rs_call(rel, |eb| {
            let dir_p = match crate::store::host::tbl_refresh_dir_op(rel, st_rel, false, eb) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let snap = sift_dir_copy(dir_p.cast());
            let mut ma = pg_leaf!(StoreColumn; n0: 10, p0: current_mcxt(), p1: c"sift_table net pass".as_ptr().cast_mut().cast());
            let st = ma.call(eb);
            if !st.is_ok() {
                sift_dir_free(snap);
                return st;
            }
            let segcx = ma.p2;
            let mut wrote = false;
            let mut err_st = SiftStatus::Ok;
            for e in (*snap).segs_slice() {
                if e.kind != SiftSegKind::Immutable as u8 || (e.flags & SIFT_SEG_DIRTY) == 0 {
                    continue;
                }
                let old = switch_mcxt(segcx);
                let mut oa = pg_leaf!(StoreCatalog; n0: 4, p0: rel.cast(), p1: ptr::from_ref(e).cast_mut().cast(), p3: segcx);
                let st = oa.call(eb);
                if !st.is_ok() {
                    switch_mcxt(old);
                    err_st = st;
                    break;
                }
                let seg = oa.p2;
                let mut na = pg_leaf!(StoreColumn; n0: 12, p0: seg);
                let st = na.call(eb);
                if st.is_ok() && !na.p2.is_null() {
                    let start = GetCurrentTimestamp();
                    let mut wa =
                        pg_leaf!(StoreLock; n0: 11, p0: rel.cast(), n1: SIFT_WRITE_SHARED as u32);
                    let st = wa.call(eb);
                    if st.is_ok() {
                        let wt = wa.p1;
                        let mut nw = pg_leaf!(StoreColumn; n0: 13, p0: seg, p1: wt, p2: ptr::from_ref(e).cast_mut().cast(), p3: na.p2);
                        let st = nw.call(eb);
                        if !st.is_ok() {
                            err_st = st;
                        } else if nw.u0 == 0 {
                            sift_wt_abort(wt);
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
                    } else {
                        err_st = st;
                    }
                } else if !st.is_ok() {
                    err_st = st;
                }
                sift_cseg_close(seg);
                switch_mcxt(old);
                MemoryContextReset(segcx);
                if !err_st.is_ok() {
                    break;
                }
            }
            MemoryContextDelete(segcx);
            if err_st.is_ok() && wrote {
                let mut ra2 = pg_leaf!(StoreCatalog; n0: 7, p0: rel.cast(), p1: st_rel);
                err_st = ra2.call(eb);
            }
            sift_dir_free(snap);
            err_st
        });
    }
}

/* ---- 5. `f1_pg_eng.c` wrappers ---- */

pub unsafe extern "C" fn sift_f1_idx_preagg(index: *mut sift_abi::HostRel, pa: *mut c_void) {
    let mut spec = [0u8; 4096];
    unsafe {
        pg_rs_call(index, |eb| {
            let mut a =
                pg_leaf!(StoreColumn; n0: 17, p0: index.cast(), p1: spec.as_mut_ptr().cast());
            a.call(eb)
        });
        sift_src_preagg_spec(spec.as_ptr().cast(), pa.cast());
    }
}

pub unsafe extern "C" fn sift_f1_idx_key_leaf(index: *mut sift_abi::HostRel) -> c_int {
    let mut qa = pg_leaf!(InspectRuntime; n0: 20, p0: index.cast());
    unsafe { qa.read() };
    if !qa.b0 {
        return -1;
    }
    let (keys, _) = crate::store::host::col_rel_key_info(index.cast());
    unsafe { *(keys.cast::<c_int>()) }
}

fn with_open_card_idx<F>(relid: u32, f: F)
where
    F: FnOnce(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
{
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let idx =
                match crate::store::host::open_idx_op(relid, true, STORE_ACCESS_SHARE_LOCK, eb) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            let st = f(idx, eb);
            crate::store::host::close_idx_op(idx.cast(), STORE_ACCESS_SHARE_LOCK, eb);
            st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_card_leaf(relid: u32, col: c_int) -> c_int {
    let mut leaf = -1;
    with_open_card_idx(relid, |idx, eb| {
        let mut la = pg_leaf!(StoreCatalog; n0: 17, p0: idx, i0: i64::from(col));
        let st = unsafe { la.call(eb) };
        if st.is_ok() {
            leaf = la.i1 as c_int;
        }
        st
    });
    leaf
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_card_view(relid: u32, is_table: bool) -> *const c_void {
    if is_table {
        return ptr::null();
    }
    let mut view = ptr::null();
    with_open_card_idx(relid, |idx, eb| {
        let mut st_buf = vec![0u8; 13888];
        let mut sa = pg_leaf!(StoreCatalog; n0: 18, p0: idx, p2: st_buf.as_mut_ptr().cast());
        let st = unsafe { sa.call(eb) };
        if st.is_ok() {
            view = unsafe {
                sift_rs_f1_card_view(sa.p1.cast(), st_buf.as_ptr().cast(), sa.p3.cast()).cast()
            };
        }
        st
    });
    view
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_made(index: u32) {
    sift_rs_f1_track_made_push(index, unsafe { GetCurrentCommandId(false) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_made_before(index: u32, snap: *const c_void) -> bool {
    let mut qa = pg_leaf!(InspectSnapshot; p0: snap.cast_mut());
    unsafe { qa.read() };
    sift_rs_f1_track_made_before(index, qa.n0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_maint_tick(indexoid: u32, dirty_rows: i64) {
    unsafe { sift_stat_add(SIFT_STAT_ROWS_DIRTY, dirty_rows) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let open_close = |op_code: u32, eb2: *mut SiftErrBuf| -> Result<bool, SiftStatus> {
                let idx =
                    crate::store::host::open_idx_op(indexoid, false, STORE_ACCESS_SHARE_LOCK, eb2)?;
                let mut fa = pg_leaf!(StoreCatalog; n0: op_code, p0: idx);
                let st = fa.call(eb2);
                crate::store::host::close_idx_op(idx.cast(), STORE_ACCESS_SHARE_LOCK, eb2);
                if st.is_ok() { Ok(fa.b0) } else { Err(st) }
            };
            if sift_reads_pending(indexoid) {
                if let Err(st) = open_close(14, eb) {
                    return st;
                }
            }
            let mut qa = InspectLimits::default();
            qa.read();
            if !qa.b1 || !qa.b0 {
                return SiftStatus::Ok;
            }
            let marked = sift_col_marks_take();
            if !sift_rs_f1_maint_tick_due(indexoid, GetCurrentTimestamp(), qa.i1) {
                return SiftStatus::Ok;
            }
            let idx =
                match crate::store::host::open_idx_op(indexoid, false, STORE_ACCESS_SHARE_LOCK, eb)
                {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            let mut pa = pg_leaf!(StoreCatalog; n0: 15, p0: idx);
            let st = pa.call(eb);
            let mut ask = st.is_ok() && pa.b0;
            if st.is_ok() && !ask && marked {
                let mut fa = pg_leaf!(StoreCatalog; n0: 16, p0: idx);
                let st2 = fa.call(eb);
                if !st2.is_ok() {
                    crate::store::host::close_idx_op(idx.cast(), STORE_ACCESS_SHARE_LOCK, eb);
                    return st2;
                }
                ask = fa.b0;
            }
            if ask {
                sift_stat_add(STORE_MAINTENANCE_REQUESTS, 1);
            }
            let mut ca = pg_leaf!(StoreCatalog; n0: 13, p0: idx, i0: STORE_ACCESS_SHARE_LOCK);
            let _ = ca.call(eb);
            st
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
            let mut a = pg_leaf!(StoreCatalog; n0: 19, p0: pk.index.cast());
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
        // `SiftColPred` has `int col` at offset 0 and stride `sizeof(SiftColPred)` = 48? Let's verify!

        let pred_sz = size_of::<crate::core::ctest::SiftColPredC>();
        for i in 0..pk.npreds.max(0) as usize {
            let p = pk
                .preds
                .add(i * pred_sz)
                .cast::<crate::core::ctest::SiftColPredC>();
            if (*p).col != leaf {
                continue;
            }
            let mut t: SiftCTestC = core::mem::zeroed();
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_key_range_by(
    index: *mut sift_abi::HostRel,
    leaf_keys: unsafe extern "C" fn(c_int, *const c_void, *mut i64, *mut i64, *mut bool) -> bool,
    arg: *const c_void,
    out: *mut c_void,
) -> bool {
    let (keys, nkeys) = crate::store::host::col_rel_key_info(index);
    unsafe { sift_rs_f1_key_range_build(keys.cast(), nkeys, Some(leaf_keys), arg, out.cast()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_key_range(
    index: *mut sift_abi::HostRel,
    preds: *const u8,
    npreds: c_int,
    out: *mut c_void,
) -> bool {
    let pk = PredKeys {
        index,
        preds,
        npreds,
    };
    unsafe { sift_col_key_range_by(index, pred_keys_cb, ptr::from_ref(&pk).cast(), out) }
}

pub unsafe fn sift_f1_src_vet(s_ptr: *mut SiftF1SrcC, b_ptr: *mut SiftAggBatchC) -> bool {
    let (s, b) = unsafe { (&mut *s_ptr, &mut *b_ptr) };
    let n = b.n.max(0) as usize;
    let words = n.div_ceil(64);
    let bit_words = (s.unit.nrow as usize).div_ceil(512).max(1) * 8;
    let mut left = 0u64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let bits = sift_host_alloc(
                s.batch_cx.cast(),
                ptr::null_mut(),
                bit_words * 8,
                8,
                true,
                eb,
            )
            .cast::<u64>();
            if bits.is_null() {
                return SiftStatus::ErrOom;
            }
            let smask = s.mask.as_mut_ptr();
            if b.mask != smask {
                ptr::write_bytes(smask, 0xFF, words);
                if (n & 63) != 0 {
                    *smask.add(words - 1) = (1u64 << (n & 63)) - 1;
                }
                if !b.mask.is_null() {
                    for w in 0..words {
                        *smask.add(w) &= *b.mask.add(w);
                    }
                }
                b.mask = smask;
            }
            let vf = s.vet_from.max(0) as usize;
            for r in vf..n {
                if ((*smask.add(r / 64) >> (r % 64)) & 1) != 0 {
                    let ord = s.ords[r - vf] as usize;
                    *bits.add(ord / 64) |= 1u64 << (ord % 64);
                }
            }
            let mut va = pg_leaf!(StoreColumn; n0: 14, p0: s_ptr.cast(), p1: bits.cast());
            crate::try_status!(va.call(eb));
            for r in vf..n {
                let ord = s.ords[r - vf] as usize;
                if ((*bits.add(ord / 64) >> (ord % 64)) & 1) == 0 {
                    *smask.add(r / 64) &= !(1u64 << (r % 64));
                }
            }
            for w in 0..words {
                left |= *smask.add(w);
            }
            SiftStatus::Ok
        });
    }
    left != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_bridge_begin(s_ptr: *mut SiftF1SrcC, bridge: *const c_void) {
    let s = unsafe { &mut *s_ptr };
    s.bridge = bridge.cast();
    if !bridge.is_null() && s.r#in.is_table {
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                let mut a = pg_leaf!(StoreCatalog; n0: 10, p0: s.rels.heap.cast());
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

pub unsafe fn sift_f1_src_bridge_narrow(s_ptr: *mut SiftF1SrcC, b_ptr: *mut SiftAggBatchC) -> bool {
    let (s, b) = unsafe { (&mut *s_ptr, &mut *b_ptr) };
    let n = b.n.max(0) as usize;
    let words = n.div_ceil(64);
    let mut live = [u64::MAX; SIFT_VEC_WORDS];
    if (n & 63) != 0 && words > 0 {
        live[words - 1] = (1u64 << (n & 63)) - 1;
    }
    let mut root = [0u64; SIFT_VEC_LEN];
    let mut keys_ptr = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut a = pg_leaf!(StoreColumn; n0: 15, p0: s_ptr.cast(), p1: b.tag.cast_mut().cast(), i0: i64::from(b.n), p3: root.as_mut_ptr().cast());
            let st = a.call(eb);
            if st.is_ok() {
                keys_ptr = a.p2.cast();
            }
            st
        });
    }
    let kept = unsafe {
        sift_tidbridge_probe_vec(
            s.bridge.cast(),
            keys_ptr,
            live.as_ptr(),
            i32::from(b.n),
            s.kept.as_mut_ptr(),
            s.score.as_mut_ptr(),
        )
    };
    s.rows_bridge += kept as u64;
    if kept == 0 {
        return false;
    }
    if s.score_col >= 0 {
        let sc = s.score_col as usize;
        unsafe {
            let dst = s.data[sc].cast::<f64>();
            for r in 0..n {
                *dst.add(r) = f64::from(s.score[r]);
            }
            ptr::copy_nonoverlapping(live.as_ptr(), s.valid[sc], words);
        }
    }
    b.mask = s.kept.as_mut_ptr();
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_bridge_unit(s_ptr: *mut SiftF1SrcC) -> bool {
    let mut ok = true;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut a = pg_leaf!(StoreColumn; n0: 16, p0: s_ptr.cast());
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
    if id < 4 {
        unsafe { space_step_cb_dispatch(id, p0.cast(), p1, p2) };
        0
    } else {
        unsafe { insp_cb_dispatch(id, p0, p1, p2, b0) }
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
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
            let mut bu = c;
            let mut fu = d;
            unsafe { sift_rs_f1_tbl_add_col_price(a as u8, b, &mut bu, &mut fu) };
            if id == 1 { bu } else { fu }
        }
        3 => sift_rs_f1_tbl_index_price(flag, a, b, c, d, e, f),
        4 => sift_rs_f1_tbl_bitmap_price(a, b, c),
        5 => sift_rs_f1_tbl_seq_cost_add(a, b, c),
        _ => 0.0,
    }
}
