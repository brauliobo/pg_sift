//! Split companion module for `core_f1_eng.rs`.

#[allow(unused_imports)]
use super::core_f1_eng::prelude::*;
#[allow(unused_imports)]
use super::core_f1_eng::{
    CSiftCZone, CSiftTblSeg, CSiftXWait, F1_SLICE_POINTS, PredKeys, SIFT_BOUND_COMPS,
    SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW, SIFT_CT_ISNULL, SIFT_CT_RANGE,
    SIFT_CT_SET, SIFT_SEG_DIRTY, SIFT_SEG_XPENDING, SIFT_SEG_XSTAMP, SIFT_STAT_MAINT_ASKS,
    SIFT_STAT_ROWS_DIRTY, SIFT_WRITE_SHARED, SIFT_XID_ABORTED, SIFT_XID_COMMITTED, SIFT_XID_OPEN,
    SIFT_XSTAMP_OPEN_MAX, XST_ABORTED, XST_COMMITTED, XST_NONE, XST_OPEN, cseg_meta_query,
    cseg_zone_rs, dirpart_arrange_rs, seg_xstamp_of, sift_col_unit_net_dead,
    sift_col_unit_net_rows, sift_colk_aim_rows, sift_colk_first_unit, sift_colk_heap_sbs,
    sift_colk_rows_within, sift_colk_run_rows, sift_colk_segment_bound, sift_colk_slice_bounds,
    sift_colk_unit_head, sift_dir_parts_read, sift_dirpart_arrange, sift_f1_rel_close,
    sift_f1_rel_open, sift_f1_tbl_owns, sift_scope_paid, sift_scope_paid_flush,
    sift_scope_paid_pending, sift_xstamp_inputs, sift_xstamp_make, sift_xstamp_settle,
    xid_is_normal, xid_retreat,
};

pub(crate) fn tbl_seg_load_rs(
    rel: *mut c_void,
    seg: &mut CSiftTblSeg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    seg.npages = 0;
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 9;
    a.p[0] = rel;
    a.p[1] = ptr::from_mut(seg).cast();
    a.n[2] = 0;
    pg_op(18, &mut a, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_seg_load(rel: *mut c_void, seg: *mut CSiftTblSeg) {
    unsafe { pg_rs_call(rel, |eb| tbl_seg_load_rs(rel, &mut *seg, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_load_vblock_in(
    rel: *mut c_void,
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
                if vblock < seg.vbase || vblock >= seg.vbase + seg.vcap {
                    continue;
                }
                *held = true;
                let mut a = SiftF1PgArgs::default();
                a.n[0] = 9;
                a.p[0] = rel;
                a.p[1] = ptr::from_mut(seg).cast();
                a.n[2] = vblock - seg.vbase;
                crate::r3_core_ffi::st_try!(pg_op(18, &mut a, eb));
                let blk = a.n[2];
                if blk == INVALID_BLOCK_NUMBER {
                    return SiftStatus::Ok;
                }
                let (buf, p) = match crate::r3_f1_ct_ffi::f1_host::read_checked_buf(
                    rel,
                    blk,
                    PG_BUF_SHARE,
                    SIFT_PT_WBUFDATA,
                    seg.generation,
                    eb,
                ) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                ptr::copy_nonoverlapping(p, copy, SIFT_BLCKSZ);
                *gen_out = seg.generation;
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
    rel: *mut c_void,
    seg: *const CSiftTblSeg,
    idx: u32,
) -> i32 {
    let mut buf = INVALID_BUFFER;
    unsafe {
        let s = &*seg;
        let blk = s.page[idx as usize];
        pg_rs_call(
            rel,
            |eb| match crate::r3_f1_ct_ffi::f1_host::read_checked_buf(
                rel,
                blk,
                PG_BUF_EXCL,
                SIFT_PT_WBUFDATA,
                s.generation,
                eb,
            ) {
                Ok((b, _)) => {
                    buf = b;
                    SiftStatus::Ok
                }
                Err(st) => st,
            },
        );
    }
    buf
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_net_refresh(rel: *mut c_void, st_rel: *mut c_void) {
    if unsafe { RecoveryInProgress() } || rel_info(rel).is_temp {
        return;
    }
    let mut qa = SiftF1PgArgs::default();
    qa.n[0] = 12;
    pg_query(7, &mut qa);
    if !qa.b[0] {
        return;
    }
    unsafe {
        pg_rs_call(rel, |eb| {
            let dir_p =
                match crate::r3_f1_ct_ffi::f1_host::tbl_refresh_dir_op(rel, st_rel, false, eb) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            let snap = sift_dir_copy(dir_p.cast());
            let mut ma = SiftF1PgArgs::default();
            ma.n[0] = 10;
            ma.p[0] = current_mcxt();
            ma.p[1] = c"sift_table net pass".as_ptr().cast_mut().cast();
            let st = pg_op(19, &mut ma, eb);
            if !st.is_ok() {
                sift_dir_free(snap);
                return st;
            }
            let segcx = ma.p[2];
            let mut wrote = false;
            let mut err_st = SiftStatus::Ok;
            for e in (*snap).segs_slice() {
                if e.kind != SiftSegKind::Immutable as u8 || (e.flags & SIFT_SEG_DIRTY) == 0 {
                    continue;
                }
                let old = switch_mcxt(segcx);
                let mut oa = SiftF1PgArgs::default();
                oa.n[0] = 4;
                oa.p[0] = rel;
                oa.p[1] = ptr::from_ref(e).cast_mut().cast();
                oa.p[3] = segcx;
                let st = pg_op(18, &mut oa, eb);
                if !st.is_ok() {
                    switch_mcxt(old);
                    err_st = st;
                    break;
                }
                let seg = oa.p[2];
                let mut na = SiftF1PgArgs::default();
                na.n[0] = 12;
                na.p[0] = seg;
                let st = pg_op(19, &mut na, eb);
                if st.is_ok() && !na.p[2].is_null() {
                    let start = GetCurrentTimestamp();
                    let mut wa = SiftF1PgArgs::default();
                    wa.n[0] = 11;
                    wa.p[0] = rel;
                    wa.n[1] = SIFT_WRITE_SHARED;
                    let st = pg_op(5, &mut wa, eb);
                    if st.is_ok() {
                        let wt = wa.p[1];
                        let mut nw = SiftF1PgArgs::default();
                        nw.n[0] = 13;
                        nw.p[0] = seg;
                        nw.p[1] = wt;
                        nw.p[2] = ptr::from_ref(e).cast_mut().cast();
                        nw.p[3] = na.p[2];
                        let st = pg_op(19, &mut nw, eb);
                        if !st.is_ok() {
                            err_st = st;
                        } else if nw.u[0] == 0 {
                            sift_wt_abort(wt);
                        } else {
                            sift_log_maint(
                                rel,
                                c"wrote the net pre-aggregates of".as_ptr(),
                                start,
                                e.ndocs as i64,
                                (nw.u[0] * SIFT_BLCKSZ as u64) as i64,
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
                let mut ra2 = SiftF1PgArgs::default();
                ra2.n[0] = 7;
                ra2.p[0] = rel;
                ra2.p[1] = st_rel;
                err_st = pg_op(18, &mut ra2, eb);
            }
            sift_dir_free(snap);
            err_st
        });
    }
}

/* ---- 5. `f1_pg_eng.c` wrappers ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_idx_preagg(index: *mut c_void, pa: *mut c_void) {
    let mut spec = [0u8; 4096];
    unsafe {
        pg_rs_call(index, |eb| {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 17;
            a.p[0] = index;
            a.p[1] = spec.as_mut_ptr().cast();
            pg_op(19, &mut a, eb)
        });
        sift_src_preagg_spec(spec.as_ptr().cast(), pa.cast());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_idx_key_leaf(index: *mut c_void) -> c_int {
    let mut qa = SiftF1PgArgs::default();
    qa.n[0] = 20;
    qa.p[0] = index;
    pg_query(7, &mut qa);
    if !qa.b[0] {
        return -1;
    }
    let (keys, _) = crate::r3_f1_ct_ffi::f1_host::col_rel_key_info(index);
    unsafe { *(keys.cast::<c_int>()) }
}

fn with_open_card_idx<F>(relid: u32, f: F)
where
    F: FnOnce(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
{
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let idx = match crate::r3_f1_ct_ffi::f1_host::open_idx_op(
                relid,
                true,
                PG_ACCESS_SHARE_LOCK,
                eb,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let st = f(idx, eb);
            crate::r3_f1_ct_ffi::f1_host::close_idx_op(idx, PG_ACCESS_SHARE_LOCK, eb);
            st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_card_leaf(relid: u32, col: c_int) -> c_int {
    let mut leaf = -1;
    with_open_card_idx(relid, |idx, eb| {
        let mut la = SiftF1PgArgs::default();
        la.n[0] = 17;
        la.p[0] = idx;
        la.i[0] = i64::from(col);
        let st = pg_op(18, &mut la, eb);
        if st.is_ok() {
            leaf = la.i[1] as c_int;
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
        let mut sa = SiftF1PgArgs::default();
        sa.n[0] = 18;
        sa.p[0] = idx;
        sa.p[2] = st_buf.as_mut_ptr().cast();
        let st = pg_op(18, &mut sa, eb);
        if st.is_ok() {
            view = unsafe {
                sift_rs_f1_card_view(sa.p[1].cast(), st_buf.as_ptr().cast(), sa.p[3].cast()).cast()
            };
        }
        st
    });
    view
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wbuf_xst_of(x: u32) -> u8 {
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
    let mut qa = SiftF1PgArgs::default();
    qa.p[0] = snap.cast_mut();
    pg_query(6, &mut qa);
    sift_rs_f1_track_made_before(index, qa.n[0])
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_maint_tick(indexoid: u32, dirty_rows: i64) {
    unsafe { sift_stat_add(SIFT_STAT_ROWS_DIRTY, dirty_rows) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let open_close = |op_code: u32, eb2: *mut SiftErrBuf| -> Result<bool, SiftStatus> {
                let idx = crate::r3_f1_ct_ffi::f1_host::open_idx_op(
                    indexoid,
                    false,
                    PG_ACCESS_SHARE_LOCK,
                    eb2,
                )?;
                let mut fa = SiftF1PgArgs::default();
                fa.n[0] = op_code;
                fa.p[0] = idx;
                let st = pg_op(18, &mut fa, eb2);
                crate::r3_f1_ct_ffi::f1_host::close_idx_op(idx, PG_ACCESS_SHARE_LOCK, eb2);
                if st.is_ok() { Ok(fa.b[0]) } else { Err(st) }
            };
            if sift_reads_pending(indexoid) {
                if let Err(st) = open_close(14, eb) {
                    return st;
                }
            }
            let mut qa = SiftF1PgArgs::default();
            pg_query(3, &mut qa);
            if !qa.b[1] || !qa.b[0] {
                return SiftStatus::Ok;
            }
            let marked = sift_col_marks_take();
            if !sift_rs_f1_maint_tick_due(indexoid, GetCurrentTimestamp(), qa.i[1]) {
                return SiftStatus::Ok;
            }
            let idx = match crate::r3_f1_ct_ffi::f1_host::open_idx_op(
                indexoid,
                false,
                PG_ACCESS_SHARE_LOCK,
                eb,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut pa = SiftF1PgArgs::default();
            pa.n[0] = 15;
            pa.p[0] = idx;
            let st = pg_op(18, &mut pa, eb);
            let mut ask = st.is_ok() && pa.b[0];
            if st.is_ok() && !ask && marked {
                let mut fa = SiftF1PgArgs::default();
                fa.n[0] = 16;
                fa.p[0] = idx;
                let st2 = pg_op(18, &mut fa, eb);
                if !st2.is_ok() {
                    crate::r3_f1_ct_ffi::f1_host::close_idx_op(idx, PG_ACCESS_SHARE_LOCK, eb);
                    return st2;
                }
                ask = fa.b[0];
            }
            if ask {
                sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
            }
            let mut ca = SiftF1PgArgs::default();
            ca.n[0] = 13;
            ca.p[0] = idx;
            ca.i[0] = PG_ACCESS_SHARE_LOCK;
            let _ = pg_op(18, &mut ca, eb);
            st
        });
    }
}

pub(super) unsafe extern "C" fn pred_keys_cb(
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
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 19;
            a.p[0] = pk.index;
            let st = pg_op(18, &mut a, eb);
            if st.is_ok() {
                r = a.p[1];
            }
            st
        });
        let mut ca = SiftF1PgArgs::default();
        ca.n[0] = 18;
        ca.p[0] = r;
        pg_query(7, &mut ca);
        let def = ca.p[2].cast::<u8>().add(leaf as usize * ca.i[1] as usize);
        *lo = i64::MIN;
        *hi = i64::MAX;
        *null_out = false;
        let mut found = false;
        // `SiftColPred` has `int col` at offset 0 and stride `sizeof(SiftColPred)` = 48? Let's verify!
        // Note: `SiftColPredC` is defined in `flip2_f1::ctest::SiftColPredC`!
        let pred_sz = size_of::<crate::flip2_f1::ctest::SiftColPredC>();
        for i in 0..pk.npreds.max(0) as usize {
            let p = pk
                .preds
                .add(i * pred_sz)
                .cast::<crate::flip2_f1::ctest::SiftColPredC>();
            if (*p).col != leaf {
                continue;
            }
            let mut t: SiftCTestC = core::mem::zeroed();
            sift_ctest_make(def.cast(), ptr::null_mut(), p, &mut t);
            if t.kind == SIFT_CT_RANGE || t.kind == SIFT_CT_SET {
                *lo = (*lo).max(t.lo);
                *hi = (*hi).min(t.hi);
                found = true;
            } else if t.kind == SIFT_CT_ISNULL {
                *null_out = true;
                found = true;
            }
        }
        found
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_key_range_by(
    index: *mut c_void,
    leaf_keys: unsafe extern "C" fn(c_int, *const c_void, *mut i64, *mut i64, *mut bool) -> bool,
    arg: *const c_void,
    out: *mut c_void,
) -> bool {
    let (keys, nkeys) = crate::r3_f1_ct_ffi::f1_host::col_rel_key_info(index);
    unsafe { sift_rs_f1_key_range_build(keys.cast(), nkeys, Some(leaf_keys), arg, out.cast()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_key_range(
    index: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_vet(
    s_ptr: *mut SiftF1SrcC,
    b_ptr: *mut SiftAggBatchC,
) -> bool {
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
            let mut va = SiftF1PgArgs::default();
            va.n[0] = 14;
            va.p[0] = s_ptr.cast();
            va.p[1] = bits.cast();
            crate::r3_core_ffi::st_try!(pg_op(19, &mut va, eb));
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
                let mut a = SiftF1PgArgs::default();
                a.n[0] = 10;
                a.p[0] = s.rels.heap;
                let st = pg_op(18, &mut a, eb);
                if st.is_ok() {
                    s.hot = a.p[1];
                }
                st
            });
        }
    } else {
        s.hot = ptr::null_mut();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_bridge_narrow(
    s_ptr: *mut SiftF1SrcC,
    b_ptr: *mut SiftAggBatchC,
) -> bool {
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
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 15;
            a.p[0] = s_ptr.cast();
            a.p[1] = b.tag.cast_mut().cast();
            a.i[0] = i64::from(b.n);
            a.p[3] = root.as_mut_ptr().cast();
            let st = pg_op(19, &mut a, eb);
            if st.is_ok() {
                keys_ptr = a.p[2].cast();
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
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 16;
            a.p[0] = s_ptr.cast();
            let st = pg_op(19, &mut a, eb);
            if st.is_ok() {
                ok = a.b[0];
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
        unsafe { space_step_cb_dispatch(id, p0, p1, p2) };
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
