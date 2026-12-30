pub(super) mod prelude {
    pub(crate) use crate::crt::test::CtResult;
    pub(crate) use crate::crt::test::ct_ereport;
    pub(crate) use crate::crt::test::ct_err;
    pub(crate) use crate::crt::test::ct_err_code;
    pub(crate) use crate::crt::test::f1_store::alloc_many_rs;
    pub(crate) use crate::crt::test::f1_store::close_rel;
    pub(crate) use crate::crt::test::f1_store::find_segment_rs;
    pub(crate) use crate::crt::test::f1_store::maint_lock;
    pub(crate) use crate::crt::test::f1_store::maint_unlock;
    pub(crate) use crate::crt::test::f1_store::open_index;
    pub(crate) use crate::crt::test::f1_store::open_store;
    pub(crate) use crate::crt::test::f1_store::read_buf_mode_ct;
    pub(crate) use crate::crt::test::f1_store::read_segment_rs;
    pub(crate) use crate::crt::test::f1_store::seg_drop_rs;
    pub(crate) use crate::crt::test::f1_store::seg_write_rs;
    pub(crate) use crate::crt::test::f1_store::sleep_ms_rs;
    pub(crate) use crate::crt::test::f1_store::sweep_rs;
    pub(crate) use crate::crt::test::f1_store::wt_finish_ct;
    pub(crate) use crate::crt::test::f1_store::wt_open_ct;
    pub(crate) use crate::crt::test::fc_bool;
    pub(crate) use crate::crt::test::fc_i32;
    pub(crate) use crate::crt::test::fc_i64;
    pub(crate) use crate::crt::test::fc_oid;
    pub(crate) use crate::crt::test::fc_text;
    pub(crate) use crate::crt::test::make_sqlstate;
    pub(crate) use crate::crt::test::res_row;
    pub(crate) use crate::crt::test::sift_core_test_guc_var;
    pub(crate) use crate::crt::test::sift_mix64;
    pub(crate) use crate::crt::test::srf_init;
    pub(crate) use crate::crt::test::srf_put;
    pub(crate) use crate::crt::test::text_datum;
    pub(crate) use crate::crt::verify::sift_rs_r3_store_orphans;
    pub(crate) use crate::f1::consts::{SIFT_BLCKSZ, SIFT_MAX_EXTENTS, SIFT_PAGE_DATA_OFFSET};
    pub(crate) use crate::f1::core::freelist_profile::sift_store_space_written;
    pub(crate) use crate::f1::lane::live::{
        CSiftLive2Dead, CSiftLiveBridge, SiftLive2WriteArgs, sift_live_clear, sift_live_copy,
        sift_live_dirty, sift_live_write, sift_live2_clear, sift_live2_dirty, sift_live2_write,
    };
    pub(crate) use crate::f1::store::freelist_ops::sift_rs_f1_recycle;
    pub(crate) use crate::f1::store::host::{
        CSiftXlog, GetCurrentTimestamp, MarkBufferDirty, PG_ACCESS_EXCLUSIVE_LOCK,
        PG_ACCESS_SHARE_LOCK, PG_BUF_EXCL, PG_BUF_SHARE, PG_ELEVEL_DEBUG2, PG_ELEVEL_ERROR,
        PG_ELEVEL_LOG, PG_ELEVEL_WARNING, PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED, PG_ROW_EXCLUSIVE_LOCK,
        RecoveryInProgress, SIFT_METAPAGE_BLKNO, SIFT_PT_LIVE, UnlockReleaseBuffer, bms_free,
        buf_page_info, page_set_used, rel_nblocks, sift_page_edit_begin, sift_page_edit_end,
        xlog_finish, xlog_register, xlog_start,
    };
    pub(crate) use crate::f1::store::ops::{
        dir_read_rs, freelist_walk_rs, meta_update_rs, sift_dir_free, sift_wal_flush_inserted,
        store_free_stats_rs,
    };
    pub(crate) use crate::f1::store::space::CFreeStats;
    pub(crate) use crate::f1::store::space_ops::{
        sift_rs_f1_maint_truncate, sift_rs_f1_space_budget,
    };
    pub(crate) use crate::f1::store::store::sift_rs_f1_store_new_gen;
    pub(crate) use crate::f1::store::types::CSiftExtent;
    pub(crate) use crate::table::col::live::SiftLive2HeaderDataC;
    pub(crate) use core::ffi::c_void;
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use sift_abi::pg::INVALID_BLOCK_NUMBER;
}
pub(super) use crate::abi::consts::{
    ERRCODE_INVALID_PARAMETER_VALUE, SIFT_META_FAILURES_MASK, SIFT_META_LONG_WORDS,
};
pub(super) use crate::abi::engine::SIFT_META_SIZE;
use crate::crt::test::store::prelude::*;
pub(super) use crate::crt::test::store_ops_live::{
    run_live_clear, run_test_churn, run_test_seghdr, run_test_write,
};
use crate::crt::test::{TestRelation, TestRoot};
use crate::f1::store::host::{StoreBitmap, StoreWal};
pub(super) use sift_f1_store::wire::SIFT_META_BASE_SIZE;
pub(super) use sift_pg_base::abi::consts::PG_NOTICE as PG_ELEVEL_NOTICE;
use sift_pg_base::pg_leaf;
pub(super) const ERRCODE_DISK_FULL: u32 = make_sqlstate(*b"53100");
pub(super) use crate::abi::consts::SIFT_WRITE_SHARED;
pub(super) const SIFT_EDIT_HEAD: usize = 96;
use crate::maint::vacuum::sift_vacuum_rewrite_cap;
pub(super) unsafe extern "C" fn put_floor_xmin_cb(meta: *mut c_void, _arg: *mut c_void) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        unsafe {
            ptr::addr_of_mut!(
                (*meta.cast::<crate::maint::core::CMetaPageHead>()).scope_floor[0].xmin
            )
            .write_unaligned(7u32);
        }
        true
    })
}
pub(super) fn truncate_tail_rs(index: *mut sift_abi::HostRel) -> CtResult<i64> {
    let mut before = 0u32;
    sift_pg_base::host_result!(rel_nblocks(index, &mut before))?;
    maint_lock(index, true)?;
    let res = unsafe { sift_rs_f1_maint_truncate(index, PG_ELEVEL_NOTICE) };
    maint_unlock(index, true);
    res?;
    let mut after = 0u32;
    sift_pg_base::host_result!(rel_nblocks(index, &mut after))?;
    Ok(i64::from(before) - i64::from(after))
}
pub(crate) fn dispatch(id: u32, fc: *mut c_void) -> CtResult<Option<u64>> {
    match id {
        96 => {
            let idx = open_store(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK)?;
            let nb = fc_i32(fc.cast(), 1)?;
            let cnt = fc_i32(fc.cast(), 2)?;
            let rel = fc_i32(fc.cast(), 3)?;
            if nb <= 0 || cnt < 0 {
                let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
                return Err(ct_err_code(
                    ERRCODE_INVALID_PARAMETER_VALUE,
                    &format!("invalid allocation: {nb} blocks, {cnt} times"),
                    None,
                ));
            }
            let r = alloc_many_rs(idx.cast(), nb as u32, cnt, rel);
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
            r.map(|v| Some(u64::from(v)))
        }
        97 => {
            let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
            let mut n = 0;
            let res = unsafe { sift_rs_f1_recycle(idx.cast(), &mut n) };
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
            res.map(|()| Some(n as u64))
        }
        98 => {
            let standby = unsafe { RecoveryInProgress() };
            let mode = if standby {
                PG_ACCESS_SHARE_LOCK
            } else {
                PG_ROW_EXCLUSIVE_LOCK
            };
            let oid = fc_oid(fc.cast(), 0)?;
            let idx = open_store(oid, mode)?;
            let ea = unsafe { pg_leaf!(TestRelation; n0: 2, p0: idx).try_run()? };
            if ea.b0 {
                close_rel(idx.cast(), mode)?;
                unsafe { pg_leaf!(TestRelation; n1: oid, n0: 18).try_call()? };
                return Ok(Some(0));
            }
            if !standby {
                maint_lock(idx.cast(), true)?;
            }
            let vres = unsafe { pg_leaf!(TestRelation; n0: 19, p0: idx).try_call() };
            let mut n = 0i64;
            let r = vres.and_then(|()| {
                let mut orph = ptr::null_mut();
                unsafe {
                    sift_pg_base::host_result!(sift_rs_r3_store_orphans(
                        idx.cast(),
                        ptr::null_mut(),
                        &mut orph,
                    ))?;
                }
                let mut ba = StoreBitmap::default();
                ba.n0 = 1;
                ba.p0 = orph;
                let res = unsafe { ba.try_call() };
                unsafe { bms_free(ba.p2.cast()) };
                res?;
                n = ba.i0;
                Ok(())
            });
            if !standby {
                maint_unlock(idx.cast(), true);
            }
            close_rel(idx.cast(), mode)?;
            r.map(|()| Some(n as u64))
        }
        99 => {
            let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
            let r = sweep_rs(idx.cast());
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
            r.map(|v| Some(v as u64))
        }
        100 => {
            let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
            let r = truncate_tail_rs(idx.cast());
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
            r.map(|v| Some(v as u64))
        }
        101 => {
            let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ACCESS_EXCLUSIVE_LOCK, None)?;
            let before = sift_store_space_written();
            maint_lock(idx.cast(), true)?;
            let cap = sift_vacuum_rewrite_cap();
            let mut freed = 0u32;
            let res = unsafe {
                sift_rs_f1_space_budget(
                    idx.cast(),
                    ptr::null(),
                    PG_ELEVEL_DEBUG2 as i32,
                    cap,
                    &mut freed,
                )
            };
            let written = sift_store_space_written().wrapping_sub(before);
            maint_unlock(idx.cast(), true);
            close_rel(idx.cast(), PG_ACCESS_EXCLUSIVE_LOCK)?;
            res.map(|()| Some(written))
        }
        102 => {
            let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ACCESS_SHARE_LOCK, None)?;
            srf_init(fc.cast())?;
            let mut snap = ptr::null_mut();
            if let Err(e) =
                sift_pg_base::host_result!(dir_read_rs(idx.cast(), true, ptr::null(), &mut snap))
            {
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK);
                return Err(e);
            }
            let mut fs = CFreeStats::default();
            if let Err(e) = sift_pg_base::host_result!(store_free_stats_rs(idx.cast(), &mut fs)) {
                unsafe { sift_dir_free(snap) };
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK);
                return Err(e);
            }
            let mut nb = 0u32;
            let _ = sift_pg_base::host_result!(rel_nblocks(idx.cast(), &mut nb));
            let sa = unsafe { pg_leaf!(TestRelation; n0: 3, p0: idx).try_run()? };
            let s = unsafe { &*snap };
            let flh = s.meta_u32(48);
            let rows: [(&str, i64); 11] = [
                ("high_water", i64::from(s.meta_u32(52))),
                ("nblocks", i64::from(nb)),
                ("init_blocks", sa.i0),
                ("next_gen", s.meta_u64(24) as i64),
                ("dir_version", i64::from(s.version)),
                ("nsegs", i64::from(s.nsegs)),
                (
                    "freelist_head",
                    if flh != INVALID_BLOCK_NUMBER {
                        i64::from(flh)
                    } else {
                        -1
                    },
                ),
                ("freelist_pages", fs.pages),
                ("free_extents", fs.records),
                ("free_blocks", fs.blocks),
                ("pending_blocks", fs.blocks - fs.reusable),
            ];
            for (k, v) in rows {
                srf_put(fc.cast(), &[text_datum(k)?, v as u64], &[false; 2])?;
            }
            unsafe { sift_dir_free(snap) };
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK)?;
            Ok(Some(0))
        }
        103 => {
            let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ACCESS_SHARE_LOCK, None)?;
            let mut snap = ptr::null_mut();
            let res =
                sift_pg_base::host_result!(dir_read_rs(idx.cast(), true, ptr::null(), &mut snap));
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK)?;
            res?;
            let f = unsafe { (*snap).meta_u32(20) & SIFT_META_FAILURES_MASK };
            unsafe { sift_dir_free(snap) };
            Ok(Some(u64::from(f)))
        }
        104 => run_meta_note(fc).map(|()| Some(0)),
        105 => {
            let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
            let res = sift_pg_base::host_result!(meta_update_rs(
                idx.cast(),
                put_floor_xmin_cb,
                ptr::null_mut(),
            ));
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
            res.map(|()| Some(0))
        }
        106 => Ok(Some(SIFT_META_SIZE as u64)),
        107 => {
            let a = unsafe { pg_leaf!(TestRelation; n0: 27).try_run()? };
            Ok(Some(a.i0 as u64))
        }
        108 => {
            let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ACCESS_SHARE_LOCK, None)?;
            srf_init(fc.cast())?;
            let (mb, _) = match read_buf_mode_ct(idx.cast(), SIFT_METAPAGE_BLKNO, 0, PG_BUF_SHARE) {
                Ok(v) => v,
                Err(e) => {
                    let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK);
                    return Err(e);
                }
            };
            let res = sift_pg_base::guard::call_host(|err| {
                freelist_walk_rs(
                    idx.cast(),
                    mb,
                    |blk, exts, eb| {
                        for e in exts {
                            if let Err(err_e) = srf_put(
                                fc.cast(),
                                &[
                                    u64::from(blk),
                                    u64::from(e.start),
                                    u64::from(e.nblocks),
                                    u64::from(e.safexid != 0),
                                ],
                                &[false; 4],
                            ) {
                                return Err(unsafe {
                                    sift_pg_base::guard::write_error(eb, &err_e)
                                });
                            }
                        }
                        Ok(true)
                    },
                    err,
                )
            });
            unsafe { UnlockReleaseBuffer(mb) };
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK)?;
            res.map(|()| Some(0))
        }
        109 => {
            let idx = open_store(fc_oid(fc.cast(), 0)?, PG_ACCESS_SHARE_LOCK)?;
            let blk = fc_i64(fc.cast(), 1)? as u32;
            let (buf, p) = match read_buf_mode_ct(idx.cast(), blk, 0, PG_BUF_SHARE) {
                Ok(v) => v,
                Err(e) => {
                    let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK);
                    return Err(e);
                }
            };
            let info = buf_page_info(buf);
            let (pt, g, lo, hi) = unsafe {
                let lo = ptr::read_unaligned(p.add(12).cast::<u16>());
                let hi = ptr::read_unaligned(p.add(14).cast::<u16>());
                if info.is_new {
                    (0u16, 0u64, lo, hi)
                } else {
                    let op = p.add(SIFT_BLCKSZ - 16);
                    (
                        ptr::read_unaligned(op.cast::<u16>()),
                        ptr::read_unaligned(op.add(8).cast::<u64>()),
                        lo,
                        hi,
                    )
                }
            };
            unsafe { UnlockReleaseBuffer(buf) };
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK)?;
            res_row(
                fc.cast(),
                &[u64::from(pt), g, u64::from(lo), u64::from(hi)],
                &[false; 4],
            )
            .map(Some)
        }
        110 => {
            let idx = open_store(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK)?;
            let blk = fc_i64(fc.cast(), 1)? as u32;
            let off = fc_i32(fc.cast(), 2)?;
            let val = fc_i64(fc.cast(), 3)?;
            let width = fc_i32(fc.cast(), 4)?;
            if off < 0 || !(1..=8).contains(&width) || off + width > SIFT_BLCKSZ as i32 {
                let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
                return Err(ct_err("invalid poke"));
            }
            let (buf, p) = match read_buf_mode_ct(idx.cast(), blk, 0, PG_BUF_EXCL) {
                Ok(v) => v,
                Err(e) => {
                    let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
                    return Err(e);
                }
            };
            unsafe {
                sift_pg_base::guard::copy_opt(
                    val.to_le_bytes().as_ptr(),
                    p.add(off as usize),
                    width as usize,
                );
                MarkBufferDirty(buf);
                UnlockReleaseBuffer(buf);
            }
            if blk == SIFT_METAPAGE_BLKNO {
                unsafe { pg_leaf!(TestRelation; n0: 21, p0: idx).try_call()? };
            }
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
            unsafe { pg_leaf!(TestRelation; n0: 22).try_call()? };
            Ok(Some(0))
        }
        111 => {
            let oid = fc_oid(fc.cast(), 0)?;
            let state = fc_text(fc.cast(), 1)?;
            let sb = state.as_bytes();
            if sb.len() != 5 {
                return Err(ct_err("invalid SQLSTATE"));
            }
            let mut ectx = [0u8; 256];
            let mut ea = unsafe {
                pg_leaf!(TestRoot; n2: oid, n1: 1, n0: 7, p0: ectx.as_mut_ptr()).try_run()?
            };
            let code = make_sqlstate([sb[0], sb[1], sb[2], sb[3], sb[4]]);
            let res = ct_ereport(
                PG_ELEVEL_ERROR,
                code,
                "raised by sift._test_raise",
                None,
                None,
            );
            ea.n1 = 2;
            let _ = unsafe { ea.try_call() };
            res.map(|()| Some(0))
        }
        112 => run_raise_extending(fc).map(|()| Some(0)),
        113 => {
            let first = open_index(fc_oid(fc.cast(), 0)?, PG_ACCESS_SHARE_LOCK, None)?;
            let other = open_index(fc_oid(fc.cast(), 1)?, PG_ACCESS_SHARE_LOCK, None)?;
            let mut a = unsafe { pg_leaf!(TestRoot; n1: 7, n0: 7, p0: other).try_run()? };
            a.n1 = 5;
            a.p0 = first;
            unsafe { a.try_call()? };
            a.n1 = 8;
            a.p0 = other;
            unsafe { a.try_call()? };
            a.n1 = 6;
            a.p0 = first;
            unsafe { a.try_call()? };
            close_rel(other.cast(), PG_ACCESS_SHARE_LOCK)?;
            close_rel(first.cast(), PG_ACCESS_SHARE_LOCK)?;
            Ok(Some(0))
        }
        114 => run_live_clear(fc, false).map(Some),
        115 => run_live_clear(fc, true).map(Some),
        116 => {
            let a = unsafe { pg_leaf!(TestRelation; n0: 23, i0: fc_i64(fc.cast(), 0)?).try_run()? };
            Ok(Some(u64::from(a.b0)))
        }
        117 => run_test_write(fc).map(|()| Some(0)),
        118 => run_test_seghdr(fc).map(Some),
        119 => run_test_churn(fc).map(Some),
        120 => Ok(Some(
            unsafe { sift_core_test_guc_var(120).cast::<i32>().read_unaligned() } as u64,
        )),
        121 => {
            unsafe { sift_wal_flush_inserted() };
            Ok(Some(0))
        }
        122 => {
            let n = fc_i32(fc.cast(), 0)?;
            for _ in 0..n {
                unsafe { pg_leaf!(TestRoot; n1: 9, n0: 7).try_call()? };
            }
            Ok(Some(0))
        }
        _ => Err(ct_err("unknown store_ops test id")),
    }
}
pub(super) fn run_meta_note(fc: *mut c_void) -> CtResult<()> {
    let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
    let mode = fc_text(fc.cast(), 1)?;
    let (buf, _) = match read_buf_mode_ct(idx.cast(), SIFT_METAPAGE_BLKNO, 0, PG_BUF_EXCL) {
        Ok(v) => v,
        Err(e) => {
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(e);
        }
    };
    let mut xs = CSiftXlog::default();
    let mut page = ptr::null_mut();
    let res = (|| -> CtResult<()> {
        sift_pg_base::host_result!(xlog_start(idx.cast(), &mut xs))?;
        sift_pg_base::host_result!(xlog_register(&mut xs, buf, 0, &mut page))?;
        unsafe {
            let m = page.add(SIFT_PAGE_DATA_OFFSET);
            let fl_p = m.add(20).cast::<u32>();
            match mode.as_str() {
                "old" => {
                    sift_pg_base::zero::zero_slice(
                        m.add(SIFT_META_BASE_SIZE),
                        SIFT_META_SIZE - SIFT_META_BASE_SIZE,
                    );
                    page_set_used(page, SIFT_META_BASE_SIZE as u32);
                    let f = ptr::read_unaligned(fl_p);
                    ptr::write_unaligned(
                        fl_p,
                        (f & !(SIFT_META_FAILURES_MASK | SIFT_META_LONG_WORDS)) | 1,
                    );
                    ptr::write_unaligned(m.add(56).cast::<i64>(), GetCurrentTimestamp());
                }
                "junk" => {
                    sift_pg_base::guard::opt_slice_mut(
                        m.add(SIFT_META_BASE_SIZE),
                        SIFT_META_SIZE - SIFT_META_BASE_SIZE,
                    )
                    .fill(0xFF);
                    let f = ptr::read_unaligned(fl_p);
                    ptr::write_unaligned(fl_p, (f & !SIFT_META_FAILURES_MASK) | 1);
                    page_set_used(page, SIFT_META_SIZE as u32);
                }
                "expired" => {
                    let past = GetCurrentTimestamp() - 3600 * 1_000_000;
                    let f = ptr::read_unaligned(fl_p);
                    ptr::write_unaligned(fl_p, (f & !SIFT_META_FAILURES_MASK) | 1);
                    let ft_p = m.add(688).cast::<u32>();
                    let ft = ptr::read_unaligned(ft_p);
                    ptr::write_unaligned(ft_p, ft.saturating_add(1).min(u32::MAX - 1));
                    ptr::write_unaligned(m.add(56).cast::<i64>(), past);
                    ptr::write_unaligned(m.add(64).cast::<i64>(), past);
                    ptr::write_unaligned(m.add(72).cast::<u32>(), ERRCODE_DISK_FULL);
                    sift_pg_base::zero::zero_slice(m.add(76), 256);
                    let msg = b"injected failure\0";
                    sift_pg_base::guard::write_slice(m.add(76), msg.as_ref());
                    page_set_used(page, SIFT_META_SIZE as u32);
                }
                _ => {
                    let _ = sift_pg_base::host_result!(xlog_abort_safe(&mut xs));
                    return Err(ct_err(&format!("sift test: unknown mode \"{mode}\"")));
                }
            }
        }
        sift_pg_base::host_result!(xlog_finish(&mut xs))
    })();
    unsafe { UnlockReleaseBuffer(buf) };
    if res.is_ok() && mode == "expired" {
        if let Err(e) = unsafe { pg_leaf!(TestRelation; n0: 20, p0: idx).try_call() } {
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(e);
        }
    }
    close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)?;
    res
}
pub(super) use crate::f1::store::host::xlog_abort as xlog_abort_safe;
pub(super) fn run_raise_extending(fc: *mut c_void) -> CtResult<()> {
    let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ACCESS_SHARE_LOCK, None)?;
    let kind = fc_text(fc.cast(), 1)?;
    let ext_first = fc_bool(fc.cast(), 2)?;
    let mut ectx = [0u8; 256];
    let mut a = unsafe {
        pg_leaf!(TestRoot; n2: fc_oid(fc.cast(), 0)?, n1: 1, n0: 7, p0: ectx.as_mut_ptr())
            .try_run()?
    };
    a.n1 = 4;
    unsafe { a.try_call()? };
    a.n1 = 5;
    a.p0 = idx;
    unsafe { a.try_call()? };
    let r: CtResult<()> = (|| {
        if ext_first {
            let mut nb = 0u32;
            sift_pg_base::host_result!(rel_nblocks(idx.cast(), &mut nb))?;
            let mut ea = StoreWal::default();
            ea.p0 = idx.cast();
            ea.n0 = 6;
            ea.n1 = nb + 1;
            unsafe { ea.try_call()? };
            unsafe { UnlockReleaseBuffer(ea.i0 as i32) };
        }
        let msg = c"raised under the extension lock".as_ptr().cast_mut();
        let mut da = pg_leaf!(TestRoot; n1: 10, n0: 7, p1: msg);
        match kind.as_str() {
            "index" | "data" | "scope" | "other_data" | "other_index" => {
                (da.p0, da.n2) = match kind.as_str() {
                    "index" => (idx, 0),
                    "data" => (idx, 1),
                    "scope" => (ptr::null_mut(), 1),
                    "other_data" => (ptr::null_mut(), 2),
                    _ => (ptr::null_mut(), 3),
                };
                unsafe { da.try_call()? };
            }
            "error" => {
                return ct_ereport(
                    PG_ELEVEL_ERROR,
                    PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                    "raised under the extension lock",
                    None,
                    None,
                );
            }
            "warning" => {
                ct_ereport(
                    PG_ELEVEL_WARNING,
                    0,
                    "raised under the extension lock",
                    None,
                    None,
                )?;
            }
            "log" => {
                ct_ereport(
                    PG_ELEVEL_LOG,
                    0,
                    "raised under the extension lock",
                    None,
                    None,
                )?;
            }
            _ => return Err(ct_err("invalid kind")),
        }
        Ok(())
    })();
    a.n1 = 6;
    a.p0 = idx;
    let _ = unsafe { a.try_call() };
    a.n1 = 2;
    a.p0 = ectx.as_mut_ptr().cast();
    let _ = unsafe { a.try_call() };
    let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK);
    r
}
