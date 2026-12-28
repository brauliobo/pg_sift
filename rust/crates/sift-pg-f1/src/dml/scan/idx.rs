use crate::dml::c_prims::{ptr_at, rd_at, rel_off, scan_off, sift_key_from_tid, wr_at};
use crate::dml::core::{
    fetch_lazy_rs, fetch_tuple_rs, free_row_rs, nvblocks_rs, refresh_rs, store_tuple_free_rs,
};
use crate::dml::core_orch::{tbl_rel_impl, zero_row_ver};
use crate::dml::fetch::{
    sift_rs_f1_build_chain, sift_rs_f1_index_delete_tuples, sift_rs_f1_scan_analyze_blk,
};
use crate::dml::gscan_exec::{GscanState, gscan_want_rs};
use crate::dml::leaf::{Q_F1_GUC_VAL, SIFT_TBL_MAX_OFF, key_tid};
use crate::dml::mvcc::sift_tbl_visible;
use crate::dml::scan::exec::{
    F1BuildCtxRs, F1FetchCtxRs, FetchVisibleRsArgs, fetch_visible_rs, scan_store_rs,
    sift_tbl_scan_begin, sift_tbl_scan_end,
};
use crate::dml::scan::reader::{SiftRsF1BuildVerdictArgs, sift_rs_f1_build_verdict};
use crate::dml::scan::{
    CF1IndexDelItem, SiftRsF1ScanBitmapPageArgs, sift_rs_f1_scan_bitmap_emit,
    sift_rs_f1_scan_bitmap_page, sift_rs_f1_scan_next_ver,
};
use crate::guard::call_host;
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::table::common::tbl_pg_val;
use crate::table::f2::leaf::{Q_REL_OID, tbl_q};
use crate::tomb::entry::sift_tomb_sync;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_table_f1::scan_engine::INVALID_BLOCK_NUMBER;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_fetch_row_version(
    rel: *mut sift_abi::HostRel,
    tid: *mut CItemPointerData,
    snap: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    unsafe {
        tbl_pg_val(rel, || {
            let st = tbl_rel_impl(rel)?;
            let mut errctx = [0u64; 25];
            let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
            sift_errctx_push(errctx.as_mut_ptr().cast(), relid);
            let res: Result<bool, SiftError> = (|| {
                crate::table::f2::pg::predicate_lock(rel, snap)?;
                refresh_rs(rel, st.cast())?;
                let tomb_ptr = ptr_at(st.cast(), rel_off::TOMB);
                sift_tomb_sync(rel, tomb_ptr.cast());
                fetch_visible_rs(FetchVisibleRsArgs {
                    rel,
                    st: st.cast(),
                    tid: *tid,
                    snap,
                    slot,
                    all_dead: ptr::null_mut(),
                    sync: true,
                    chain: false,
                })
            })();
            sift_errctx_pop(errctx.as_mut_ptr().cast());
            res
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_tid_valid(
    scan: *mut sift_abi::handles::SiftAggScan,
    tid: *mut CItemPointerData,
) -> bool {
    unsafe {
        let ip = *tid;
        let off = u32::from(ip.ip_posid);
        if off < 1 || off > SIFT_TBL_MAX_OFF {
            return false;
        }
        let rel: *mut sift_abi::HostRel = rd_at(scan, scan_off::BASE_RS_RD);
        tbl_pg_val(rel, || Ok(u64::from(ip.block()) < nvblocks_rs(rel)?))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_satisfies_snapshot(
    rel: *mut sift_abi::HostRel,
    slot: *mut sift_abi::HostSlot,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    unsafe {
        tbl_pg_val(rel, || {
            let st = tbl_rel_impl(rel)?;
            refresh_rs(rel, st.cast())?;
            let tomb_ptr = ptr_at(st.cast(), rel_off::TOMB);
            sift_tomb_sync(rel, tomb_ptr.cast());
            let tid_p = ptr_at(slot.cast(), scan_off::slot_tid()).cast::<CItemPointerData>();
            let tid_u64 = sift_key_from_tid(tid_p);
            let mut rv = zero_row_ver();
            if !fetch_lazy_rs(rel, st.cast(), key_tid(tid_u64), &mut rv)? {
                return Ok(false);
            }
            let ok = sift_tbl_visible(rel, st.cast(), snap, &rv);
            free_row_rs(&mut rv);
            Ok(ok)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_bitmap_next_tuple(
    scan: *mut sift_abi::handles::SiftAggScan,
    slot: *mut sift_abi::HostSlot,
    recheck: *mut bool,
    lossy_pages: *mut u64,
    exact_pages: *mut u64,
) -> bool {
    unsafe {
        let rel: *mut sift_abi::HostRel = rd_at(scan, scan_off::BASE_RS_RD);
        let rs: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_RS));
        let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
        tbl_pg_val(rel, || {
            loop {
                let no_vis = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 4) != 0;
                let bulk_rows = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 5) as u32;
                let mut errctx = [0u64; 25];
                sift_errctx_push(errctx.as_mut_ptr().cast(), relid);
                let mut found = false;
                let em =
                    sift_rs_f1_scan_bitmap_emit(rs.cast(), scan.cast(), slot, no_vis, &mut found);
                sift_errctx_pop(errctx.as_mut_ptr().cast());
                em?;
                if found {
                    return Ok(true);
                }
                let mut offsets = [0u16; 292];
                let it =
                    crate::table::f2::pg::bitmap_next(scan.cast(), offsets.as_mut_ptr().cast())?;
                if !it.ok {
                    return Ok(false);
                }
                let blk = it.block;
                let lossy = it.lossy;
                let rc = it.recheck;
                let n = it.count;
                sift_errctx_push(errctx.as_mut_ptr().cast(), relid);
                let (rows, count) = if lossy {
                    (ptr::null(), -1)
                } else {
                    (offsets.as_ptr(), n)
                };
                let pg = call_host(|eb| {
                    crate::guard::run_ffi(eb, || {
                        sift_rs_f1_scan_bitmap_page(SiftRsF1ScanBitmapPageArgs {
                            rs: rs.cast(),
                            scan: scan.cast(),
                            vblock: blk,
                            offsets: rows,
                            n: count,
                            chain: true,
                            bulk_rows,
                            no_visible: no_vis,
                        })
                    })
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
    rel: *mut sift_abi::HostRel,
    delstate: *mut c_void,
) -> u32 {
    unsafe {
        tbl_pg_val(rel, || {
            let st = tbl_rel_impl(rel)?;
            refresh_rs(rel, st.cast())?;
            let tomb_ptr = ptr_at(st.cast(), rel_off::TOMB);
            sift_tomb_sync(rel, tomb_ptr.cast());
            let mut fctx = F1FetchCtxRs {
                rel,
                st: st.cast(),
                snap: ptr::null_mut(),
                slot: ptr::null_mut(),
                sync: false,
            };
            let prep = crate::table::f2::tuple::delete_state(delstate)?;
            let n = prep.count as usize;
            let bottomup = prep.bottomup != 0;
            let bfree = prep.space as c_int;
            let mut items = vec![CF1IndexDelItem::default(); n];
            if n > 0 {
                let _ = crate::table::f2::tuple::delete_items(delstate, items.as_mut_ptr().cast())?;
            }
            let mut final_n: c_int = 0;
            let mut horizon: u32 = 0;
            sift_rs_f1_index_delete_tuples(
                (&raw mut fctx).cast(),
                bottomup,
                bfree,
                opt_slice_mut(
                    if n > 0 {
                        items.as_mut_ptr()
                    } else {
                        ptr::null_mut()
                    },
                    (n as c_int).max(0) as usize,
                ),
                &mut final_n,
                &mut horizon,
            )?;
            crate::table::f2::tuple::apply_delete(
                i64::from(final_n),
                delstate,
                if n > 0 {
                    items.as_mut_ptr().cast()
                } else {
                    ptr::null_mut()
                },
                n as u64,
            )?;
            Ok(horizon)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_analyze_next_block(
    scan: *mut sift_abi::handles::SiftAggScan,
    stream: *mut sift_abi::HostReadStream,
) -> bool {
    unsafe {
        let rel: *mut sift_abi::HostRel = rd_at(scan, scan_off::BASE_RS_RD);
        let rs: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_RS));
        tbl_pg_val(rel, || {
            if !crate::table::f2::pg::read_next(stream.cast())? {
                return Ok(false);
            }
            sift_rs_f1_scan_analyze_blk(rs.cast(), scan.cast())?;
            Ok(true)
        })
    }
}
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_index_build_range_scan(
    table_rel: *mut sift_abi::HostRel,
    index_rel: *mut sift_abi::HostRel,
    index_info: *mut sift_abi::PgIndexInfo,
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
        tbl_pg_val(table_rel.cast(), || {
            let end = if numblocks == INVALID_BLOCK_NUMBER {
                INVALID_BLOCK_NUMBER
            } else {
                start_blockno.wrapping_add(numblocks)
            };
            let init = crate::table::f2::tuple::index_build(table_rel, index_info, scan_in.cast())?;
            let estate = init.estate;
            let econtext = init.context;
            let slot = init.slot;
            let snapshot = init.snapshot;
            let index_attrs = init.attrs;
            let temp_snap = init.temporary != 0;
            let mvcc = init.mvcc != 0;
            let oldest = init.oldest as u32;
            let scan = if scan_in.is_null() {
                sift_tbl_scan_begin(
                    table_rel.cast(),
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
            let cur_g: *mut GscanState = rd_at(scan, scan_off::scan(scan_off::SCAN_G));
            if !cur_g.is_null() {
                gscan_want_rs(cur_g, index_attrs);
            }
            let rs: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_RS));
            let st: *mut sift_abi::HostTableState = rd_at(scan, scan_off::scan(scan_off::SCAN_ST));
            let mut reltuples = 0.0f64;
            let loop_res: Result<(), SiftError> = (|| -> Result<(), SiftError> {
                loop {
                    let mut rv = zero_row_ver();
                    let mut found = false;
                    sift_rs_f1_scan_next_ver(rs.cast(), scan.cast(), (&raw mut rv), &mut found)?;
                    if !found {
                        break;
                    }
                    let blk = (rv.key >> 16) as u32;
                    if blk < start_blockno || blk >= end {
                        continue;
                    }
                    crate::table::f2::leaf_fast::check_interrupts()?;
                    let mut bc = F1BuildCtxRs {
                        rel: table_rel.cast(),
                        st,
                        rv: &rv,
                        oldest,
                        anyvisible,
                        mvcc,
                        snap: snapshot,
                    };
                    let (mut chain, mut root, mut last, mut v, mut broken) =
                        (0, 0u64, 0u64, 0, false);
                    sift_rs_f1_build_chain(
                        (&raw mut bc).cast(),
                        rv.key,
                        &mut chain,
                        &mut root,
                        &mut last,
                        &mut v,
                        &mut broken,
                    )?;
                    if broken {
                        crate::table::f2::tuple::broken_chain(index_info)?;
                    }
                    if chain == 1 {
                        continue;
                    }
                    if chain == 2 {
                        let mut lrv = zero_row_ver();
                        lrv.key = last;
                        fetch_tuple_rs(table_rel.cast(), st, key_tid(last), &mut lrv)?;
                        store_tuple_free_rs(slot.cast(), lrv.tuple.cast())?;
                    } else {
                        sift_pg_base::guard::call_host(|__err| {
                            sift_rs_f1_build_verdict(SiftRsF1BuildVerdictArgs {
                                rel: table_rel.cast(),
                                st,
                                rv: (&raw const rv),
                                oldest,
                                anyvisible,
                                mvcc,
                                snap: snapshot,
                                verdict_out: &mut v,
                                err: __err,
                            })
                        })?;
                        if v == 0 {
                            continue;
                        }
                        scan_store_rs(table_rel.cast(), scan, &mut rv, slot.cast())?;
                        root = rv.key;
                    }
                    reltuples += 1.0;
                    crate::table::f2::pg::build_callback(
                        index_rel,
                        index_info,
                        estate,
                        econtext.cast(),
                        slot,
                        callback,
                        callback_state,
                        root,
                        v == 1,
                    )?;
                }
                Ok(())
            })();
            sift_tbl_scan_end(scan.cast());
            let _ =
                crate::table::f2::pg::end_executor(snapshot, slot, estate, index_info, temp_snap);
            loop_res?;
            Ok(reltuples)
        })
    }
}
