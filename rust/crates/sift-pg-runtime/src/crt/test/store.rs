//! Core store_ops SQL tests (`sift_test_alloc` .. `sift_test_relcache_burn`),
//! replacing `src/host_pg/core_test_store_ops_pg.c`.

pub(super) mod prelude {
    pub(crate) use core::ffi::c_void;
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;

    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};

    pub(crate) use crate::crt::test::CtResult;
    pub(crate) use crate::crt::test::ct_err;
    pub(crate) use crate::crt::test::ct_err_code;
    pub(crate) use crate::crt::test::f1_store::alloc_many_rs;
    pub(crate) use crate::crt::test::f1_store::close_rel;
    pub(crate) use crate::crt::test::f1_store::find_segment_rs;
    pub(crate) use crate::crt::test::f1_store::maint_lock;
    pub(crate) use crate::crt::test::f1_store::maint_unlock;
    pub(crate) use crate::crt::test::f1_store::open_index;
    pub(crate) use crate::crt::test::f1_store::open_store;
    pub(crate) use crate::crt::test::f1_store::read_segment_rs;
    pub(crate) use crate::crt::test::f1_store::seg_drop_rs;
    pub(crate) use crate::crt::test::f1_store::seg_write_rs;
    pub(crate) use crate::crt::test::f1_store::sleep_ms_rs;
    pub(crate) use crate::crt::test::f1_store::sweep_rs;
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
        CSiftLive2Dead, CSiftLiveBridge, sift_live_clear, sift_live_copy, sift_live_dirty,
        sift_live_write, sift_live2_clear, sift_live2_dirty, sift_live2_write,
    };
    pub(crate) use crate::f1::store::freelist_ops::sift_rs_f1_recycle;
    pub(crate) use crate::f1::store::host::{
        CSiftXlog, GetCurrentTimestamp, MarkBufferDirty, PG_ACCESS_EXCLUSIVE_LOCK,
        PG_ACCESS_SHARE_LOCK, PG_BUF_EXCL, PG_BUF_SHARE, PG_ELEVEL_DEBUG2, PG_ELEVEL_ERROR,
        PG_ELEVEL_LOG, PG_ELEVEL_WARNING, PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED, PG_ROW_EXCLUSIVE_LOCK,
        RecoveryInProgress, SIFT_METAPAGE_BLKNO, SIFT_PT_LIVE, UnlockReleaseBuffer, bms_free,
        buf_page_info, page_set_used, raise_ereport, read_buf_op, rel_nblocks,
        sift_page_edit_begin, sift_page_edit_end, xlog_finish, xlog_register, xlog_start,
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
}
pub(super) use crate::abi::consts::{
    ERRCODE_INVALID_PARAMETER_VALUE, SIFT_META_FAILURES_MASK, SIFT_META_LONG_WORDS,
};
use crate::crt::test::TestRelation;
use crate::crt::test::TestRoot;
use crate::crt::test::store::prelude::*;
pub(super) use crate::crt::test::store_ops_live::run_live_clear;
pub(super) use crate::crt::test::store_ops_live::run_test_churn;
pub(super) use crate::crt::test::store_ops_live::run_test_seghdr;
pub(super) use crate::crt::test::store_ops_live::run_test_write;
use crate::f1::store::host::{StoreBitmap, StoreWal};
use sift_pg_base::pg_leaf;

pub(super) use crate::abi::engine::SIFT_META_SIZE;
pub(super) use sift_f1_store::wire::SIFT_META_BASE_SIZE;
pub(super) use sift_pg_base::abi::consts::PG_NOTICE as PG_ELEVEL_NOTICE;
pub(super) const ERRCODE_DISK_FULL: u32 = make_sqlstate(*b"53100");
pub(super) use crate::abi::consts::SIFT_WRITE_SHARED;
pub(super) const SIFT_EDIT_HEAD: usize = 96;

use crate::maint::vacuum::sift_vacuum_rewrite_cap;

pub(super) unsafe extern "C" fn put_floor_xmin_cb(meta: *mut c_void, _arg: *mut c_void) -> bool {
    // `SiftMetaPageData.scope_floor[0].xmin`: scope_floor is at 400 (after maint_errmsg+analyzer_config), xmin at +8.
    // Let's double-check exact offset: 76 + 256 (maint_errmsg) + 64 (analyzer_config) = 396 -> aligned 8 = 400; SiftMetaStamp { u64 lineage; u32 xmin; u32 res } -> 408.
    unsafe { ptr::write_unaligned(meta.byte_add(408).cast::<u32>(), 7u32) };
    true
}

pub(super) fn truncate_tail_rs(
    index: *mut sift_abi::HostRel,
    err: *mut SiftErrBuf,
) -> CtResult<i64> {
    let mut before = 0u32;
    let st = rel_nblocks(index, &mut before, err);
    if !st.is_ok() {
        return Err(st);
    }
    maint_lock(index, true, err)?;
    let st = unsafe {
        crate::guard::run_ffi(err, || sift_rs_f1_maint_truncate(index, PG_ELEVEL_NOTICE))
    };
    maint_unlock(index, true);
    if !st.is_ok() {
        return Err(st);
    }
    let mut after = 0u32;
    let st = rel_nblocks(index, &mut after, err);
    if !st.is_ok() {
        return Err(st);
    }
    Ok(i64::from(before) - i64::from(after))
}

pub(crate) fn dispatch(id: u32, fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<Option<u64>> {
    match id {
        96 => {
            let idx = open_store(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, err)?;
            let nb = fc_i32(fc.cast(), 1, err)?;
            let cnt = fc_i32(fc.cast(), 2, err)?;
            let rel = fc_i32(fc.cast(), 3, err)?;
            if nb <= 0 || cnt < 0 {
                let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
                return Err(ct_err_code(
                    ERRCODE_INVALID_PARAMETER_VALUE,
                    &format!("invalid allocation: {nb} blocks, {cnt} times"),
                    None,
                    err,
                ));
            }
            let r = alloc_many_rs(idx.cast(), nb as u32, cnt, rel, err);
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
            r.map(|v| Some(u64::from(v)))
        }
        97 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, None, err)?;
            let mut n = 0;
            let st =
                unsafe { crate::guard::run_ffi(err, || sift_rs_f1_recycle(idx.cast(), &mut n)) };
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
            if st.is_ok() {
                Ok(Some(n as u64))
            } else {
                Err(st)
            }
        }
        98 => {
            let standby = unsafe { RecoveryInProgress() };
            let mode = if standby {
                PG_ACCESS_SHARE_LOCK
            } else {
                PG_ROW_EXCLUSIVE_LOCK
            };
            let oid = fc_oid(fc.cast(), 0, err)?;
            let idx = open_store(oid, mode, err)?;
            let mut ea = pg_leaf!(TestRelation; n0: 2, p0: idx);
            crate::crt::test::checked(unsafe { ea.call(err) })?;
            if ea.b0 {
                close_rel(idx.cast(), mode, err)?;
                let mut ca = pg_leaf!(TestRelation; n1: oid, n0: 18);
                crate::crt::test::checked(unsafe { ca.call(err) })?;
                return Ok(Some(0));
            }
            if !standby {
                maint_lock(idx.cast(), true, err)?;
            }
            let mut va = pg_leaf!(TestRelation; n0: 19, p0: idx);
            let vres = crate::crt::test::checked(unsafe { va.call(err) });
            let mut n = 0i64;
            let r = vres.and_then(|()| {
                let mut orph = ptr::null_mut();
                let st = unsafe {
                    sift_rs_r3_store_orphans(idx.cast(), ptr::null_mut(), &mut orph, err)
                };
                if !st.is_ok() {
                    return Err(st);
                }
                let mut ba = StoreBitmap::default();
                ba.n0 = 1;
                ba.p0 = orph;
                let st = unsafe { ba.call(err) };
                unsafe { bms_free(ba.p2.cast()) };
                if !st.is_ok() {
                    return Err(st);
                }
                n = ba.i0;
                Ok(())
            });
            if !standby {
                maint_unlock(idx.cast(), true);
            }
            close_rel(idx.cast(), mode, err)?;
            r.map(|()| Some(n as u64))
        }
        99 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, None, err)?;
            let r = sweep_rs(idx.cast(), err);
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
            r.map(|v| Some(v as u64))
        }
        100 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, None, err)?;
            let r = truncate_tail_rs(idx.cast(), err);
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
            r.map(|v| Some(v as u64))
        }
        101 => {
            let idx = open_index(
                fc_oid(fc.cast(), 0, err)?,
                PG_ACCESS_EXCLUSIVE_LOCK,
                None,
                err,
            )?;
            let before = sift_store_space_written();
            maint_lock(idx.cast(), true, err)?;
            let cap = sift_vacuum_rewrite_cap();
            let mut freed = 0u32;
            let st = unsafe {
                crate::guard::run_ffi(err, || {
                    sift_rs_f1_space_budget(
                        idx.cast(),
                        ptr::null(),
                        PG_ELEVEL_DEBUG2 as i32,
                        cap,
                        &mut freed,
                    )
                })
            };
            let written = sift_store_space_written().wrapping_sub(before);
            maint_unlock(idx.cast(), true);
            close_rel(idx.cast(), PG_ACCESS_EXCLUSIVE_LOCK, err)?;
            if st.is_ok() {
                Ok(Some(written))
            } else {
                Err(st)
            }
        }
        102 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
            srf_init(fc.cast(), err)?;
            let mut snap = ptr::null_mut();
            let st = dir_read_rs(idx.cast(), true, ptr::null(), &mut snap, err);
            if !st.is_ok() {
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
                return Err(st);
            }
            let mut fs = CFreeStats::default();
            let st = store_free_stats_rs(idx.cast(), &mut fs, err);
            if !st.is_ok() {
                unsafe { sift_dir_free(snap) };
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
                return Err(st);
            }
            let mut nb = 0u32;
            let _ = rel_nblocks(idx.cast(), &mut nb, err);
            let mut sa = pg_leaf!(TestRelation; n0: 3, p0: idx);
            crate::crt::test::checked(unsafe { sa.call(err) })?;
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
                srf_put(
                    fc.cast(),
                    &[text_datum(k, err)?, v as u64],
                    &[false; 2],
                    err,
                )?;
            }
            unsafe { sift_dir_free(snap) };
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            Ok(Some(0))
        }
        103 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
            let mut snap = ptr::null_mut();
            let st = dir_read_rs(idx.cast(), true, ptr::null(), &mut snap, err);
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            if !st.is_ok() {
                return Err(st);
            }
            let f = unsafe { (*snap).meta_u32(20) & SIFT_META_FAILURES_MASK };
            unsafe { sift_dir_free(snap) };
            Ok(Some(u64::from(f)))
        }
        104 => run_meta_note(fc, err).map(|()| Some(0)),
        105 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, None, err)?;
            let st = meta_update_rs(idx.cast(), put_floor_xmin_cb, ptr::null_mut(), err);
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
            if st.is_ok() { Ok(Some(0)) } else { Err(st) }
        }
        106 => Ok(Some(SIFT_META_SIZE as u64)),
        107 => {
            let mut a = pg_leaf!(TestRelation; n0: 27);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(a.i0 as u64))
        }
        108 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
            srf_init(fc.cast(), err)?;
            let mut mb = INVALID_BUFFER;
            let mut _p = ptr::null_mut();
            let mut cond = false;
            let st = read_buf_op(
                idx.cast(),
                SIFT_METAPAGE_BLKNO,
                0,
                INVALID_BUFFER,
                PG_BUF_SHARE,
                &mut mb,
                &mut _p,
                &mut cond,
                err,
            );
            if !st.is_ok() {
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
                return Err(st);
            }
            let st = freelist_walk_rs(
                idx.cast(),
                mb,
                |blk, exts, eb| {
                    for e in exts {
                        srf_put(
                            fc.cast(),
                            &[
                                u64::from(blk),
                                u64::from(e.start),
                                u64::from(e.nblocks),
                                u64::from(e.safexid != 0),
                            ],
                            &[false; 4],
                            eb,
                        )?;
                    }
                    Ok(true)
                },
                err,
            );
            unsafe { UnlockReleaseBuffer(mb) };
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            if st.is_ok() { Ok(Some(0)) } else { Err(st) }
        }
        109 => {
            let idx = open_store(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, err)?;
            let blk = fc_i64(fc.cast(), 1, err)? as u32;
            let mut buf = INVALID_BUFFER;
            let mut p = ptr::null_mut();
            let mut cond = false;
            let st = read_buf_op(
                idx.cast(),
                blk,
                0,
                INVALID_BUFFER,
                PG_BUF_SHARE,
                &mut buf,
                &mut p,
                &mut cond,
                err,
            );
            if !st.is_ok() {
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
                return Err(st);
            }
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
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            res_row(
                fc.cast(),
                &[u64::from(pt), g, u64::from(lo), u64::from(hi)],
                &[false; 4],
                err,
            )
            .map(Some)
        }
        110 => {
            let idx = open_store(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, err)?;
            let blk = fc_i64(fc.cast(), 1, err)? as u32;
            let off = fc_i32(fc.cast(), 2, err)?;
            let val = fc_i64(fc.cast(), 3, err)?;
            let width = fc_i32(fc.cast(), 4, err)?;
            if off < 0 || !(1..=8).contains(&width) || off + width > SIFT_BLCKSZ as i32 {
                let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
                return Err(ct_err("invalid poke", err));
            }
            let mut buf = INVALID_BUFFER;
            let mut p = ptr::null_mut();
            let mut cond = false;
            let st = read_buf_op(
                idx.cast(),
                blk,
                0,
                INVALID_BUFFER,
                PG_BUF_EXCL,
                &mut buf,
                &mut p,
                &mut cond,
                err,
            );
            if !st.is_ok() {
                let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
                return Err(st);
            }
            unsafe {
                ptr::copy_nonoverlapping(
                    val.to_le_bytes().as_ptr(),
                    p.add(off as usize),
                    width as usize,
                );
                MarkBufferDirty(buf);
                UnlockReleaseBuffer(buf);
            }
            if blk == SIFT_METAPAGE_BLKNO {
                let mut ia = pg_leaf!(TestRelation; n0: 21, p0: idx);
                crate::crt::test::checked(unsafe { ia.call(err) })?;
            }
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
            let mut da = pg_leaf!(TestRelation; n0: 22);
            crate::crt::test::checked(unsafe { da.call(err) })?;
            Ok(Some(0))
        }
        111 => {
            let oid = fc_oid(fc.cast(), 0, err)?;
            let state = fc_text(fc.cast(), 1, err)?;
            let sb = state.as_bytes();
            if sb.len() != 5 {
                return Err(ct_err("invalid SQLSTATE", err));
            }
            let mut ectx = [0u8; 256];
            let mut ea = pg_leaf!(TestRoot; n2: oid, n1: 1, n0: 7, p0: ectx.as_mut_ptr());
            crate::crt::test::checked(unsafe { ea.call(err) })?;
            let code = make_sqlstate([sb[0], sb[1], sb[2], sb[3], sb[4]]);
            let st = raise_ereport(
                PG_ELEVEL_ERROR,
                code,
                "raised by sift._test_raise",
                None,
                None,
                err,
            );
            ea.n1 = 2;
            let _ = crate::crt::test::checked(unsafe { ea.call(err) });
            Err(st)
        }
        112 => run_raise_extending(fc, err).map(|()| Some(0)),
        113 => {
            let first = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
            let other = open_index(fc_oid(fc.cast(), 1, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
            let mut a = pg_leaf!(TestRoot; n1: 7, n0: 7, p0: other);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            a.n1 = 5;
            a.p0 = first;
            crate::crt::test::checked(unsafe { a.call(err) })?;
            a.n1 = 8;
            a.p0 = other;
            crate::crt::test::checked(unsafe { a.call(err) })?;
            a.n1 = 6;
            a.p0 = first;
            crate::crt::test::checked(unsafe { a.call(err) })?;
            close_rel(other.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            close_rel(first.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            Ok(Some(0))
        }
        114 => run_live_clear(fc, false, err).map(Some),
        115 => run_live_clear(fc, true, err).map(Some),
        116 => {
            let mut a = pg_leaf!(TestRelation; n0: 23, i0: fc_i64(fc.cast(), 0, err)?);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(u64::from(a.b0)))
        }
        117 => run_test_write(fc, err).map(|()| Some(0)),
        118 => run_test_seghdr(fc, err).map(Some),
        119 => run_test_churn(fc, err).map(Some),
        120 => Ok(Some(
            unsafe { *sift_core_test_guc_var(120).cast::<i32>() } as u64
        )),
        121 => {
            unsafe { sift_wal_flush_inserted() };
            Ok(Some(0))
        }
        122 => {
            let n = fc_i32(fc.cast(), 0, err)?;
            for _ in 0..n {
                let mut a = pg_leaf!(TestRoot; n1: 9, n0: 7);
                crate::crt::test::checked(unsafe { a.call(err) })?;
            }
            Ok(Some(0))
        }
        _ => Err(ct_err("unknown store_ops test id", err)),
    }
}

pub(super) fn run_meta_note(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, None, err)?;
    let mode = fc_text(fc.cast(), 1, err)?;
    let (buf, _) = match crate::f1::store::host::read_buf_mode(
        idx.cast(),
        SIFT_METAPAGE_BLKNO,
        0,
        PG_BUF_EXCL,
        err,
    ) {
        Ok(v) => v,
        Err(st) => {
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
            return Err(st);
        }
    };
    let mut xs = CSiftXlog::default();
    let mut page = ptr::null_mut();
    let mut st = xlog_start(idx.cast(), &mut xs, err);
    if st.is_ok() {
        st = xlog_register(&mut xs, buf, 0, &mut page, err);
    }
    if st.is_ok() {
        unsafe {
            let m = page.add(SIFT_PAGE_DATA_OFFSET);
            let fl_p = m.add(20).cast::<u32>();
            match mode.as_str() {
                "old" => {
                    ptr::write_bytes(
                        m.add(SIFT_META_BASE_SIZE),
                        0,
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
                    ptr::write_bytes(
                        m.add(SIFT_META_BASE_SIZE),
                        0xFF,
                        SIFT_META_SIZE - SIFT_META_BASE_SIZE,
                    );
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
                    ptr::write_bytes(m.add(76), 0, 256);
                    let msg = b"injected failure\0";
                    sift_pg_base::guard::write_slice(m.add(76), msg.as_ref());
                    page_set_used(page, SIFT_META_SIZE as u32);
                }
                _ => {
                    let _ = xlog_abort_safe(&mut xs, err);
                    UnlockReleaseBuffer(buf);
                    let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
                    return Err(ct_err(&format!("sift test: unknown mode \"{mode}\""), err));
                }
            }
        }
        st = xlog_finish(&mut xs, err);
    }
    unsafe { UnlockReleaseBuffer(buf) };
    if st.is_ok() && mode == "expired" {
        let mut ra = pg_leaf!(TestRelation; n0: 20, p0: idx);
        crate::crt::test::checked(unsafe { ra.call(err) })?;
    }
    close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
    if st.is_ok() { Ok(()) } else { Err(st) }
}

pub(super) fn xlog_abort_safe(xs: &mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    crate::f1::store::host::xlog_abort(xs, err)
}

pub(super) fn run_raise_extending(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
    let kind = fc_text(fc.cast(), 1, err)?;
    let ext_first = fc_bool(fc.cast(), 2, err)?;
    let mut ectx = [0u8; 256];
    let mut a =
        pg_leaf!(TestRoot; n2: fc_oid(fc.cast(), 0, err)?, n1: 1, n0: 7, p0: ectx.as_mut_ptr());
    crate::crt::test::checked(unsafe { a.call(err) })?;
    a.n1 = 4;
    crate::crt::test::checked(unsafe { a.call(err) })?;
    a.n1 = 5;
    a.p0 = idx;
    crate::crt::test::checked(unsafe { a.call(err) })?;
    let r: CtResult<()> = (|| {
        if ext_first {
            let mut nb = 0u32;
            let st = rel_nblocks(idx.cast(), &mut nb, err);
            if !st.is_ok() {
                return Err(st);
            }
            let mut ea = StoreWal::default();
            ea.p0 = idx;
            ea.n0 = 6;
            ea.n1 = nb + 1;
            let st = unsafe { ea.call(err) };
            if !st.is_ok() {
                return Err(st);
            }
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
                crate::crt::test::checked(unsafe { da.call(err) })?;
            }
            "error" => {
                return Err(raise_ereport(
                    PG_ELEVEL_ERROR,
                    PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                    "raised under the extension lock",
                    None,
                    None,
                    err,
                ));
            }
            "warning" => {
                let st = raise_ereport(
                    PG_ELEVEL_WARNING,
                    0,
                    "raised under the extension lock",
                    None,
                    None,
                    err,
                );
                if !st.is_ok() {
                    return Err(st);
                }
            }
            "log" => {
                let st = raise_ereport(
                    PG_ELEVEL_LOG,
                    0,
                    "raised under the extension lock",
                    None,
                    None,
                    err,
                );
                if !st.is_ok() {
                    return Err(st);
                }
            }
            _ => return Err(ct_err("invalid kind", err)),
        }
        Ok(())
    })();
    a.n1 = 6;
    a.p0 = idx;
    let _ = crate::crt::test::checked(unsafe { a.call(err) });
    a.n1 = 2;
    a.p0 = ectx.as_mut_ptr().cast();
    let _ = crate::crt::test::checked(unsafe { a.call(err) });
    let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
    r
}
