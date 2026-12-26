//! Format 1 table bitmap scan, index delete, analyze block, index build range scan,
//! and tuple fetch/validity/snapshot callbacks (split from `f1_scan_exec.rs` / `f1_scan_io.rs`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_table_f1::scan_engine::INVALID_BLOCK_NUMBER;

use crate::f1_dml::c_prims::{
    f1_buf, f1_tup, f1_xact, ptr_at, rd_at, rel_off, scan_off, sift_key_from_tid, wr_at,
};
use crate::f1_dml::core_ops::{
    fetch_lazy_rs, fetch_tuple_rs, free_row_rs, nvblocks_rs, refresh_rs, store_tuple_free_rs,
};
use crate::f1_dml::core_orch::{tbl_rel_impl, zero_row_ver};
use crate::f1_dml::fetch::{
    sift_rs_f1_build_chain, sift_rs_f1_index_delete_tuples, sift_rs_f1_scan_analyze_blk,
};
use crate::f1_dml::gscan_exec::gscan_want_rs;
use crate::f1_dml::leaf::{Q_F1_GUC_VAL, SIFT_TBL_MAX_OFF, key_tid};
use crate::f1_dml::scan::{
    CF1IndexDelItem, sift_rs_f1_scan_bitmap_emit, sift_rs_f1_scan_bitmap_page,
    sift_rs_f1_scan_next_ver,
};
use crate::f1_dml::scan_exec::{
    F1BuildCtxRs, F1FetchCtxRs, fetch_visible_rs, scan_store_rs, sift_tbl_scan_begin,
    sift_tbl_scan_end,
};
use crate::guard::host_try;
use crate::r3_core_ffi::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::sift_tomb_sync;
use crate::r3_f1_ct_ffi::tbl_mvcc::sift_tbl_visible;
use crate::r3_f1_ct_ffi::tbl_scan_reader::sift_rs_f1_build_verdict;
use crate::r3_tbl2_ffi::tbl_leaf::{Q_REL_OID, tbl_q};
use crate::r3_tbl2_ffi::tbl_pg_val;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_fetch_row_version(
    rel: *mut c_void,
    tid: *mut CItemPointerData,
    snap: *mut c_void,
    slot: *mut c_void,
) -> bool {
    unsafe {
        tbl_pg_val(rel, || {
            let st = tbl_rel_impl(rel)?;
            let mut errctx = [0u8; 200];
            let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
            sift_errctx_push(errctx.as_mut_ptr().cast(), relid);
            let res: Result<bool, SiftError> = (|| {
                let _ = f1_xact(7, &[rel, snap], &[], 0)?;
                refresh_rs(rel, st)?;
                let tomb_ptr = ptr_at(st, rel_off::TOMB);
                sift_tomb_sync(rel, tomb_ptr.cast());
                fetch_visible_rs(rel, st, *tid, snap, slot, ptr::null_mut(), true, false)
            })();
            sift_errctx_pop(errctx.as_mut_ptr().cast());
            res
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_tid_valid(
    scan: *mut c_void,
    tid: *mut CItemPointerData,
) -> bool {
    unsafe {
        let ip = *tid;
        let off = u32::from(ip.ip_posid);
        if off < 1 || off > SIFT_TBL_MAX_OFF {
            return false;
        }
        let rel: *mut c_void = rd_at(scan, scan_off::BASE_RS_RD);
        tbl_pg_val(rel, || Ok(u64::from(ip.block()) < nvblocks_rs(rel)?))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_satisfies_snapshot(
    rel: *mut c_void,
    slot: *mut c_void,
    snap: *mut c_void,
) -> bool {
    unsafe {
        tbl_pg_val(rel, || {
            let st = tbl_rel_impl(rel)?;
            refresh_rs(rel, st)?;
            let tomb_ptr = ptr_at(st, rel_off::TOMB);
            sift_tomb_sync(rel, tomb_ptr.cast());
            let tid_p = ptr_at(slot, scan_off::slot_tid()).cast::<CItemPointerData>();
            let tid_u64 = sift_key_from_tid(tid_p);
            let mut rv = zero_row_ver();
            if !fetch_lazy_rs(rel, st, key_tid(tid_u64), &mut rv)? {
                return Ok(false);
            }
            let ok = sift_tbl_visible(rel, st, snap, &rv);
            free_row_rs(&mut rv);
            Ok(ok)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_bitmap_next_tuple(
    scan: *mut c_void,
    slot: *mut c_void,
    recheck: *mut bool,
    lossy_pages: *mut u64,
    exact_pages: *mut u64,
) -> bool {
    unsafe {
        let rel: *mut c_void = rd_at(scan, scan_off::BASE_RS_RD);
        let rs: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_RS));
        let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
        tbl_pg_val(rel, || {
            loop {
                let no_vis = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 4) != 0;
                let bulk_rows = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 5) as u32;
                let mut errctx = [0u8; 200];
                sift_errctx_push(errctx.as_mut_ptr().cast(), relid);
                let mut found = false;
                let em = host_try(|eb| {
                    sift_rs_f1_scan_bitmap_emit(rs, scan, slot, no_vis, &mut found, eb)
                });
                sift_errctx_pop(errctx.as_mut_ptr().cast());
                em?;
                if found {
                    return Ok(true);
                }
                let mut offsets = [0u16; 292];
                let it = f1_tup(50, &[scan, offsets.as_mut_ptr().cast()], &[], 0, 0)?;
                if it.u[0] == 0 {
                    return Ok(false);
                }
                let blk = it.u[1] as u32;
                let lossy = it.u[2] != 0;
                let rc = it.u[3] != 0;
                let n = it.i[0] as c_int;
                sift_errctx_push(errctx.as_mut_ptr().cast(), relid);
                let pg = host_try(|eb| {
                    if lossy {
                        sift_rs_f1_scan_bitmap_page(
                            rs,
                            scan,
                            blk,
                            ptr::null(),
                            -1,
                            true,
                            bulk_rows,
                            no_vis,
                            eb,
                        )
                    } else {
                        sift_rs_f1_scan_bitmap_page(
                            rs,
                            scan,
                            blk,
                            offsets.as_ptr(),
                            n,
                            true,
                            bulk_rows,
                            no_vis,
                            eb,
                        )
                    }
                });
                sift_errctx_pop(errctx.as_mut_ptr().cast());
                pg?;
                if lossy {
                    *lossy_pages += 1;
                } else {
                    *exact_pages += 1;
                }
                *recheck = rc;
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_index_delete_tuples(
    rel: *mut c_void,
    delstate: *mut c_void,
) -> u32 {
    unsafe {
        tbl_pg_val(rel, || {
            let st = tbl_rel_impl(rel)?;
            refresh_rs(rel, st)?;
            let tomb_ptr = ptr_at(st, rel_off::TOMB);
            sift_tomb_sync(rel, tomb_ptr.cast());
            let mut fctx = F1FetchCtxRs {
                rel,
                st,
                snap: ptr::null_mut(),
                slot: ptr::null_mut(),
                sync: false,
            };
            let prep = f1_tup(51, &[delstate], &[], 10, 0)?;
            let n = prep.i[0] as usize;
            let bottomup = prep.u[0] != 0;
            let bfree = prep.i[1] as c_int;
            let mut items = vec![CF1IndexDelItem::default(); n];
            if n > 0 {
                let _ = f1_tup(51, &[delstate, items.as_mut_ptr().cast()], &[], 11, 0)?;
            }
            let mut final_n: c_int = 0;
            let mut horizon: u32 = 0;
            host_try(|eb| {
                sift_rs_f1_index_delete_tuples(
                    (&raw mut fctx).cast(),
                    bottomup,
                    bfree,
                    if n > 0 {
                        items.as_mut_ptr()
                    } else {
                        ptr::null_mut()
                    },
                    n as c_int,
                    &mut final_n,
                    &mut horizon,
                    eb,
                )
            })?;
            let _ = f1_tup(
                51,
                &[
                    delstate,
                    if n > 0 {
                        items.as_mut_ptr().cast()
                    } else {
                        ptr::null_mut()
                    },
                ],
                &[n as u64],
                12,
                i64::from(final_n),
            )?;
            Ok(horizon)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_analyze_next_block(
    scan: *mut c_void,
    stream: *mut c_void,
) -> bool {
    unsafe {
        let rel: *mut c_void = rd_at(scan, scan_off::BASE_RS_RD);
        let rs: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_RS));
        tbl_pg_val(rel, || {
            if f1_buf(23, &[stream], &[], 0)?.u[0] == 0 {
                return Ok(false);
            }
            host_try(|eb| sift_rs_f1_scan_analyze_blk(rs, scan, eb))?;
            Ok(true)
        })
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_index_build_range_scan(
    table_rel: *mut c_void,
    index_rel: *mut c_void,
    index_info: *mut c_void,
    _allow_sync: bool,
    anyvisible: bool,
    _progress: bool,
    start_blockno: u32,
    numblocks: u32,
    callback: *mut c_void,
    callback_state: *mut c_void,
    scan_in: *mut c_void,
) -> f64 {
    unsafe {
        tbl_pg_val(table_rel, || {
            let end = if numblocks == INVALID_BLOCK_NUMBER {
                INVALID_BLOCK_NUMBER
            } else {
                start_blockno.wrapping_add(numblocks)
            };
            let init = f1_tup(51, &[table_rel, index_info, scan_in], &[], 0, 0)?;
            let estate = init.p[0];
            let econtext = init.p[1];
            let slot = init.p[2];
            let snapshot = init.p[3];
            let index_attrs = init.p[4];
            let temp_snap = init.u[0] != 0;
            let mvcc = init.u[1] != 0;
            let oldest = init.u[2] as u32;
            let scan = if scan_in.is_null() {
                sift_tbl_scan_begin(
                    table_rel,
                    snapshot,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    1 | 4,
                )
            } else {
                scan_in
            };
            wr_at(scan, scan_off::scan(scan_off::SCAN_WANT), index_attrs);
            let cur_g: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_G));
            if !cur_g.is_null() {
                gscan_want_rs(cur_g, index_attrs);
            }
            let rs: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_RS));
            let st: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_ST));
            let mut reltuples = 0.0f64;
            let loop_res: Result<(), SiftError> = (|| -> Result<(), SiftError> {
                loop {
                    let mut rv = zero_row_ver();
                    let mut found = false;
                    host_try(|eb| {
                        sift_rs_f1_scan_next_ver(rs, scan, (&raw mut rv).cast(), &mut found, eb)
                    })?;
                    if !found {
                        break;
                    }
                    let blk = (rv.key >> 16) as u32;
                    if blk < start_blockno || blk >= end {
                        continue;
                    }
                    let _ = f1_xact(24, &[], &[], 0)?;
                    let mut bc = F1BuildCtxRs {
                        rel: table_rel,
                        st,
                        rv: &rv,
                        oldest,
                        anyvisible,
                        mvcc,
                        snap: snapshot,
                    };
                    let (mut chain, mut root, mut last, mut v, mut broken) =
                        (0, 0u64, 0u64, 0, false);
                    host_try(|eb| {
                        sift_rs_f1_build_chain(
                            (&raw mut bc).cast(),
                            rv.key,
                            &mut chain,
                            &mut root,
                            &mut last,
                            &mut v,
                            &mut broken,
                            eb,
                        )
                    })?;
                    if broken {
                        let _ = f1_tup(51, &[index_info], &[], 3, 0)?;
                    }
                    if chain == 1 {
                        continue;
                    }
                    if chain == 2 {
                        let mut lrv = zero_row_ver();
                        lrv.key = last;
                        fetch_tuple_rs(table_rel, st, key_tid(last), &mut lrv)?;
                        store_tuple_free_rs(slot, lrv.tuple)?;
                    } else {
                        host_try(|eb| {
                            sift_rs_f1_build_verdict(
                                table_rel,
                                st,
                                (&raw const rv).cast(),
                                oldest,
                                anyvisible,
                                mvcc,
                                snapshot,
                                &mut v,
                                eb,
                            )
                        })?;
                        if v == 0 {
                            continue;
                        }
                        scan_store_rs(table_rel, scan, &mut rv, slot)?;
                        root = rv.key;
                    }
                    reltuples += 1.0;
                    let _ = f1_tup(
                        51,
                        &[
                            index_rel,
                            index_info,
                            estate,
                            econtext,
                            slot,
                            callback,
                            callback_state,
                        ],
                        &[root, u64::from(v == 1)],
                        1,
                        0,
                    )?;
                }
                Ok(())
            })();
            sift_tbl_scan_end(scan);
            let _ = f1_tup(
                51,
                &[snapshot, slot, estate, index_info],
                &[u64::from(temp_snap)],
                2,
                0,
            );
            loop_res?;
            Ok(reltuples)
        })
    }
}
