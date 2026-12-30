use crate::crt::test::TestRelation;
use crate::crt::test::store::prelude::*;
use crate::crt::test::store::truncate_tail_rs;
use crate::crt::test::store::{ERRCODE_INVALID_PARAMETER_VALUE, SIFT_EDIT_HEAD, SIFT_WRITE_SHARED};
use sift_pg_base::pg_leaf;
fn open_shared_writer(idx: *mut sift_abi::HostRel) -> CtResult<*mut c_void> {
    wt_open_ct(idx, SIFT_WRITE_SHARED as u32).inspect_err(|_| {
        maint_unlock(idx, false);
        let _ = close_rel(idx, PG_ROW_EXCLUSIVE_LOCK);
    })
}
pub(super) fn run_live_clear(fc: *mut c_void, is_v2: bool) -> CtResult<u64> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
        let nsb = fc_i32(fc.cast(), 1)? as u32;
        let sbidx = fc_i32(fc.cast(), 2)? as u32;
        if is_v2 && (nsb == 0 || nsb > 1_000_000 || sbidx >= nsb) {
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(ct_err_code(
                ERRCODE_INVALID_PARAMETER_VALUE,
                "sift._test_live2_clear: nsb must be 1 to 1000000 and sbidx below it",
                None,
            ));
        }
        let mut dirty = vec![0u8; (nsb as usize).div_ceil(8)];
        let mut l = CSiftLiveBridge {
            index: idx.cast(),
            generation: 0,
            first: 0,
            npages: 0,
            nsb,
            _pad: 0,
            nbits: 64,
        };
        maint_lock(idx.cast(), false)?;
        if let Err(e) =
            sift_pg_base::host_result!(sift_rs_f1_store_new_gen(idx.cast(), &mut l.generation,))
        {
            maint_unlock(idx.cast(), false);
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(e);
        }
        let wt = open_shared_writer(idx.cast())?;
        let mut h = SiftLive2HeaderDataC::default();
        if is_v2 {
            let s1 = pg_leaf!(TestRelation; n0: 24).try_run()?;
            let s2 = pg_leaf!(TestRelation; n0: 24).try_run()?;
            sift_live2_write(SiftLive2WriteArgs {
                wt: wt.cast(),
                generation: l.generation,
                nsb,
                nslots: 4200,
                regions: s1.p0.cast(),
                rows: s2.p0.cast(),
                fields: false,
                first: &mut l.first,
                npages: &mut l.npages,
            });
        } else {
            sift_live_write(
                wt.cast(),
                l.generation,
                nsb,
                l.nbits,
                &mut l.first,
                &mut l.npages,
            );
        }
        let _ = wt_finish_ct(wt);
        if is_v2 {
            sift_live_copy(
                &l,
                0,
                size_of::<SiftLive2HeaderDataC>() as u64,
                ptr::from_mut(&mut h).cast(),
            );
            let bit = (h.tbl_off + 4200 * 4) * 8 - 1;
            let mut d = CSiftLive2Dead {
                dl: 7,
                fdl: [0; sift_bm25::SIFT_MAX_FIELDS],
            };
            sift_live2_clear(&l, &h, sbidx, &bit, 1, &mut d);
        } else {
            let dead = 5u64;
            sift_live_clear(&l, sbidx, &dead, 1);
        }
        let mut damaged = 0i32;
        for i in 0..l.npages {
            let (buf, p) = match read_buf_mode_ct(idx.cast(), l.first + i, 0, PG_BUF_SHARE) {
                Ok(v) => v,
                Err(e) => {
                    maint_unlock(idx.cast(), false);
                    let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
                    return Err(e);
                }
            };
            let op = p.add(SIFT_BLCKSZ - 16);
            let bad = u32::from(ptr::read_unaligned(op.cast::<u16>())) != SIFT_PT_LIVE
                || ptr::read_unaligned(op.add(2).cast::<u16>()) != 0
                || ptr::read_unaligned(op.add(4).cast::<u32>()) != 0
                || ptr::read_unaligned(op.add(8).cast::<u64>()) != l.generation;
            damaged += i32::from(bad);
            UnlockReleaseBuffer(buf);
        }
        if is_v2 {
            sift_live2_dirty(&l, &h, dirty.as_mut_ptr());
            sift_live_copy(
                &l,
                0,
                size_of::<SiftLive2HeaderDataC>() as u64,
                ptr::from_mut(&mut h).cast(),
            );
        } else {
            sift_live_dirty(&l, dirty.as_mut_ptr());
        }
        maint_unlock(idx.cast(), false);
        close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
        let dbit = ((dirty[sbidx as usize / 8] >> (sbidx % 8)) & 1) != 0;
        if is_v2 {
            res_row(
                fc.cast(),
                &[
                    damaged as u64,
                    u64::from(dbit),
                    u64::from(h.ndead),
                    h.dead_dl,
                ],
                &[false; 4],
            )
        } else {
            res_row(fc.cast(), &[damaged as u64, u64::from(dbit)], &[false; 2])
        }
    }
}
pub(super) fn run_test_write(fc: *mut c_void) -> CtResult<()> {
    let idx = open_store(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK)?;
    let blk = fc_i64(fc.cast(), 1)? as u32;
    let off = fc_i32(fc.cast(), 2)?;
    let len = fc_i32(fc.cast(), 3)?;
    let edit = fc_bool(fc.cast(), 4)?;
    if off < 0 || len < 1 || off + len > SIFT_BLCKSZ as i32 {
        let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
        return Err(ct_err("invalid write"));
    }
    let (buf, _) = match read_buf_mode_ct(idx.cast(), blk, 0, PG_BUF_EXCL) {
        Ok(v) => v,
        Err(e) => {
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(e);
        }
    };
    let r = if edit {
        let mut ed = vec![0u8; 8448];
        unsafe {
            sift_page_edit_begin(ed.as_mut_ptr().cast(), buf, SIFT_EDIT_HEAD);
            let pg = ptr::read_unaligned(ed.as_ptr().add(8).cast::<*mut u8>());
            sift_pg_base::guard::opt_slice_mut(pg.add(off as usize), len as usize).fill(0xFF);
            sift_page_edit_end(idx.cast(), ed.as_mut_ptr().cast(), 1);
        }
        Ok(())
    } else {
        let mut xs = CSiftXlog::default();
        let mut wp = ptr::null_mut();
        sift_pg_base::host_result!(xlog_start(idx.cast(), &mut xs))
            .and_then(|()| sift_pg_base::host_result!(xlog_register(&mut xs, buf, 0, &mut wp)))
            .and_then(|()| {
                unsafe {
                    sift_pg_base::guard::opt_slice_mut(wp.add(off as usize), len as usize)
                        .fill(0xFF)
                };
                sift_pg_base::host_result!(xlog_finish(&mut xs))
            })
    };
    unsafe { UnlockReleaseBuffer(buf) };
    close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
    r
}
pub(super) fn run_test_seghdr(fc: *mut c_void) -> CtResult<u64> {
    let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
    let n = (SIFT_MAX_EXTENTS as i32 + fc_i32(fc.cast(), 1)?).max(0) as u32;
    let extralen = fc_i32(fc.cast(), 2)?.max(0) as u32;
    let ext = vec![
        CSiftExtent {
            start: 0,
            nblocks: 0
        };
        n.max(1) as usize
    ];
    let extra = vec![0u8; extralen.max(1) as usize];
    let mut h = [0u8; 136];
    maint_lock(idx.cast(), false)?;
    let mut g = 0u64;
    if let Err(e) =
        unsafe { sift_pg_base::host_result!(sift_rs_f1_store_new_gen(idx.cast(), &mut g)) }
    {
        maint_unlock(idx.cast(), false);
        let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
        return Err(e);
    }
    h[0..8].copy_from_slice(&g.to_ne_bytes());
    let wt = match wt_open_ct(idx.cast(), SIFT_WRITE_SHARED as u32) {
        Ok(v) => v,
        Err(e) => {
            maint_unlock(idx.cast(), false);
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(e);
        }
    };
    let sa = match unsafe {
        pg_leaf!(TestRelation; n3: extralen, n2: n, n1: 0, n0: 10, p3: extra.as_ptr().cast_mut(), p2: ext.as_ptr().cast_mut(), p1: h.as_mut_ptr(), p0: wt).try_run()
    } {
        Ok(a) => a,
        Err(e) => {
            maint_unlock(idx.cast(), false);
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(e);
        }
    };
    let hdr_blk = sa.n1;
    let _ = wt_finish_ct(wt);
    let (buf, _) = match read_buf_mode_ct(idx.cast(), hdr_blk, 0, PG_BUF_SHARE) {
        Ok(v) => v,
        Err(e) => {
            maint_unlock(idx.cast(), false);
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(e);
        }
    };
    let used = buf_page_info(buf).used;
    unsafe { UnlockReleaseBuffer(buf) };
    maint_unlock(idx.cast(), false);
    close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
    res_row(
        fc.cast(),
        &[u64::from(used), SIFT_MAX_EXTENTS as u64],
        &[false; 2],
    )
}
pub(super) fn run_test_churn(fc: *mut c_void) -> CtResult<u64> {
    const ALIGNS: [u32; 4] = [0, 0, 8, 64];
    let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
    let mut rng = fc_i64(fc.cast(), 1)? as u64;
    let maxbytes = fc_i64(fc.cast(), 2)?.max(1) as u64;
    let op = sift_mix64(rng) % 100;
    rng = rng.wrapping_add(1);
    let mut snap = ptr::null_mut();
    if let Err(e) =
        sift_pg_base::host_result!(dir_read_rs(idx.cast(), true, ptr::null(), &mut snap))
    {
        let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
        return Err(e);
    }
    let (nsegs, pick) = unsafe {
        let sl = (*snap).segs_slice();
        let p = if !sl.is_empty() {
            let i = (sift_mix64(rng) as usize) % sl.len();
            rng = rng.wrapping_add(1);
            sl[i].generation
        } else {
            0
        };
        (sl.len(), p)
    };
    unsafe { sift_dir_free(snap) };
    let what = if op < 35 && nsegs < 96 {
        let r = sift_mix64(rng);
        let piece = if (r >> 40) % 3 == 0 {
            0
        } else {
            (1 + (r >> 20) % 70000) as u32
        };
        seg_write_rs(
            idx.cast(),
            r % maxbytes,
            r | 1,
            piece,
            ALIGNS[((r >> 50) & 3) as usize],
        )?;
        "write"
    } else if op < 60 && nsegs > 4 {
        seg_drop_rs(idx.cast(), pick)?;
        "drop"
    } else if op < 92 && pick != 0 {
        if let Some(seg) = find_segment_rs(idx.cast(), pick)? {
            let ms = (sift_mix64(rng) % 20) as i32;
            rng = rng.wrapping_add(1);
            sleep_ms_rs(ms)?;
            let mode = if seg.align != 0 {
                0
            } else {
                (sift_mix64(rng) % 2) as i32
            };
            read_segment_rs(idx.cast(), &seg, mode)?;
        }
        "read"
    } else if op < 94 {
        let mut n = 0;
        if let Err(e) = unsafe { sift_rs_f1_recycle(idx.cast(), &mut n) } {
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(e);
        }
        "recycle"
    } else if op < 95 {
        truncate_tail_rs(idx.cast())?;
        "truncate"
    } else if op < 99 {
        let r = sift_mix64(rng);
        alloc_many_rs(
            idx.cast(),
            (1 + r % 40) as u32,
            (1 + (r >> 32) % 8) as i32,
            1,
        )?;
        "alloc"
    } else {
        sweep_rs(idx.cast())?;
        "sweep"
    };
    close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
    text_datum(what)
}
