use crate::dml::c_prims::{rd_at, scan_off, wr_at};
use crate::dml::core::{free_row_rs, nvblocks_rs, store_tuple_free_rs};
use crate::dml::fetch::{BuildRules, IndexedAs};
use crate::dml::gscan_exec::{GscanState, gscan_want_rs};
use crate::dml::leaf::{Q_F1_GUC_VAL, SIFT_TBL_MAX_OFF, key_tid};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::open_table::F1Table;
use crate::dml::scan::exec::{scan_store_rs, sift_tbl_scan_begin, sift_tbl_scan_end};
use crate::dml::scan::reader::build_verdict;
use crate::dml::scan::{
    sift_rs_f1_scan_analyze_blk, sift_rs_f1_scan_bitmap_emit, sift_rs_f1_scan_bitmap_page, sift_rs_f1_scan_next_ver,
};
use crate::guard::call_host;
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::table::common::tbl_pg_val;
use crate::table::f2::leaf::{Q_REL_OID, tbl_q};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostSnap;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_sys::pg::TM_IndexDeleteOp;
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
            F1Table::open(rel)?.in_context(|table| {
                crate::table::f2::pg::predicate_lock(rel, snap)?;
                table.sync()?;
                Ok(table.fetch_visible(*tid, &*snap, &*slot, false, true)?.0)
            })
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
            let mut table = F1Table::open(rel)?;
            table.sync()?;
            let Some(mut row) = table.find(rd_at(slot, scan_off::slot_tid()))? else {
                return Ok(false);
            };
            let seen = table.sees(&*snap, &row)?;
            free_row_rs(&mut row);
            Ok(seen)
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
                let em = sift_rs_f1_scan_bitmap_emit(rs.cast(), scan.cast(), slot, no_vis, &mut found);
                sift_errctx_pop(errctx.as_mut_ptr().cast());
                em?;
                if found {
                    return Ok(true);
                }
                let mut offsets = [0u16; 292];
                let it = crate::table::f2::pg::bitmap_next(scan.cast(), offsets.as_mut_ptr().cast())?;
                if !it.ok {
                    return Ok(false);
                }
                let blk = it.block;
                let lossy = it.lossy;
                let rc = it.recheck;
                let n = it.count;
                sift_errctx_push(errctx.as_mut_ptr().cast(), relid);
                let (rows, count) = if lossy { (ptr::null(), -1) } else { (offsets.as_ptr(), n) };
                let pg = call_host(|eb| {
                    crate::guard::run_ffi(eb, || {
                        sift_rs_f1_scan_bitmap_page(rs.cast(), scan.cast(), blk, rows, count, true, bulk_rows, no_vis)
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
    delstate: *mut TM_IndexDeleteOp,
) -> u32 {
    // SAFETY: PostgreSQL passes an open table, and the entries of one index page with a status for each.
    unsafe {
        let op = &mut *delstate;
        tbl_pg_val(rel, || {
            let mut table = F1Table::open(rel)?;
            table.sync()?;
            let n = usize::try_from(op.ndeltids).unwrap_or(0);
            let (entries, status) = (opt_slice_mut(op.deltids, n), opt_slice_mut(op.status, n));
            let space_goal = op.bottomup.then_some(op.bottomupfreespace);
            let (count, horizon) = table.mark_deletable(entries, status, space_goal)?;
            op.ndeltids = count as c_int;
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
                sift_tbl_scan_begin(table_rel.cast(), snapshot, 0, ptr::null_mut(), ptr::null_mut(), 1 | 4)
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
            let mvcc = if mvcc { snapshot.cast::<HostSnap>().as_ref() } else { None };
            let rules = BuildRules { oldest, any_visible: anyvisible, mvcc };
            let mut reltuples = 0.0f64;
            let loop_res: Result<(), SiftError> = (|| -> Result<(), SiftError> {
                loop {
                    let mut rv = CSiftTblRowVer::default();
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
                    let mut table = F1Table::with_state(table_rel.cast(), st);
                    let (root, entry) = match table.indexed_as(rv.key)? {
                        IndexedAs::Earlier => continue,
                        IndexedAs::Root(root) => (root, Some(table.chain_entry(&rv, rules)?)),
                        IndexedAs::Itself => (rv.key, None),
                    };
                    let verdict = match entry {
                        Some(entry) => entry.verdict,
                        None => build_verdict(&mut table, &rv, rules)?,
                    };
                    if entry.is_some_and(|entry| entry.broken) {
                        crate::table::f2::tuple::broken_chain(index_info)?;
                    }
                    if verdict == 0 {
                        continue;
                    }
                    if let Some(entry) = entry {
                        let mut last = CSiftTblRowVer { key: entry.key, ..Default::default() };
                        table.read_tuple(key_tid(entry.key), &mut last)?;
                        store_tuple_free_rs(slot.cast(), last.tuple.cast())?;
                    } else {
                        scan_store_rs(table_rel.cast(), scan, &mut rv, slot.cast())?;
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
                        verdict == 1,
                    )?;
                }
                Ok(())
            })();
            sift_tbl_scan_end(scan.cast());
            let _ = crate::table::f2::pg::end_executor(snapshot, slot, estate, index_info, temp_snap);
            loop_res?;
            Ok(reltuples)
        })
    }
}
