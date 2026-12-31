use crate::dml::core::{free_row_rs, nvblocks_rs, store_tuple_free_rs};
use crate::dml::fetch::{BuildRules, IndexedAs};
use crate::dml::gscan_exec::gscan_want_rs;
use crate::dml::leaf::{Q_F1_GUC_VAL, SIFT_TBL_MAX_OFF, key_tid};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::open_table::F1Table;
use crate::dml::scan::exec::{scan_store_rs, sift_tbl_scan_begin, sift_tbl_scan_end};
use crate::dml::scan::reader::build_verdict;
use crate::dml::scan::{SiftTblScan, rv_to_c};
use crate::table::common::tbl_pg_val;
use crate::table::f2::leaf::tbl_q;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, HostSlot, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_sys::pg::{TM_IndexDeleteOp, TupleTableSlot};
use sift_table_f1::scan_engine::INVALID_BLOCK_NUMBER;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_fetch_row_version(
    rel: *mut HostRel,
    tid: *mut CItemPointerData,
    snap: *mut HostSnap,
    slot: *mut HostSlot,
) -> bool {
    // SAFETY: PostgreSQL passes an open relation, tid, snapshot, and slot.
    unsafe {
        tbl_pg_val(rel, || {
            F1Table::open(&*rel)?.in_context(|table| {
                crate::table::f2::pg::predicate_lock(rel, snap)?;
                table.sync()?;
                Ok(table.fetch_visible(*tid, &*snap, &mut *slot, false, true)?.0)
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_tid_valid(
    scan: *mut sift_abi::handles::SiftAggScan,
    tid: *mut CItemPointerData,
) -> bool {
    // SAFETY: PostgreSQL passes a live scan and tid.
    unsafe {
        let ip = *tid;
        let off = u32::from(ip.ip_posid);
        if !(1..=SIFT_TBL_MAX_OFF).contains(&off) {
            return false;
        }
        let rel = SiftTblScan::from_raw(scan).rel();
        tbl_pg_val(rel, || Ok(u64::from(ip.block()) < nvblocks_rs(&*rel)?))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_satisfies_snapshot(
    rel: *mut HostRel,
    slot: *mut HostSlot,
    snap: *mut HostSnap,
) -> bool {
    // SAFETY: PostgreSQL passes an open relation, live slot, and snapshot.
    unsafe {
        tbl_pg_val(rel, || {
            let mut table = F1Table::open(&*rel)?;
            table.sync()?;
            let pg_tid = (*slot.cast::<TupleTableSlot>()).tts_tid;
            let tid = CItemPointerData {
                bi_hi: pg_tid.ip_blkid.bi_hi,
                bi_lo: pg_tid.ip_blkid.bi_lo,
                ip_posid: pg_tid.ip_posid,
            };
            let Some(mut row) = table.find(tid)? else {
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
    slot: *mut HostSlot,
    recheck: *mut bool,
    lossy_pages: *mut u64,
    exact_pages: *mut u64,
) -> bool {
    // SAFETY: PostgreSQL passes a live scan, slot, and output pointers.
    unsafe {
        let s = SiftTblScan::from_raw(scan);
        let rel = s.rel();
        tbl_pg_val(rel, || {
            loop {
                let no_vis = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 4) != 0;
                let bulk_rows = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 5) as u32;
                let found =
                    s.in_context(|s| s.run_engine(slot, ptr::null_mut(), |eng, host| eng.bitmap_emit(host, no_vis)))?;
                if found {
                    return Ok(true);
                }
                let mut offsets = [0u16; 292];
                let it = crate::table::f2::pg::bitmap_next(scan.cast(), offsets.as_mut_ptr().cast())?;
                if !it.ok {
                    return Ok(false);
                }
                let (blk, lossy, rc, n) = (it.block, it.lossy, it.recheck, it.count);
                let offs = (!lossy).then(|| offsets.get(..n.max(0) as usize).unwrap_or(&[]));
                s.in_context(|s| {
                    s.run_engine(ptr::null_mut(), ptr::null_mut(), |eng, host| {
                        eng.bitmap_page(host, blk, offs, true, bulk_rows, no_vis)
                    })
                })?;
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
pub unsafe extern "C" fn sift_tbl_index_delete_tuples(rel: *mut HostRel, delstate: *mut TM_IndexDeleteOp) -> u32 {
    // SAFETY: PostgreSQL passes an open table, and the entries of one index page with a status for each.
    unsafe {
        let op = &mut *delstate;
        tbl_pg_val(rel, || {
            let mut table = F1Table::open(&*rel)?;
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
    // SAFETY: PostgreSQL passes a live scan and read stream.
    unsafe {
        let s = SiftTblScan::from_raw(scan);
        let rel = s.rel();
        tbl_pg_val(rel, || {
            if !crate::table::f2::pg::read_next(stream.cast())? {
                return Ok(false);
            }
            s.run_engine(ptr::null_mut(), ptr::null_mut(), |eng, host| eng.analyze_next_block(host))?;
            Ok(true)
        })
    }
}
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_index_build_range_scan(
    table_rel: *mut HostRel,
    index_rel: *mut HostRel,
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
    // SAFETY: PostgreSQL passes open table/index relations and valid build state.
    unsafe {
        tbl_pg_val(table_rel.cast(), || {
            let end = if numblocks == INVALID_BLOCK_NUMBER {
                INVALID_BLOCK_NUMBER
            } else {
                start_blockno.wrapping_add(numblocks)
            };
            let init = crate::table::f2::tuple::index_build(table_rel, index_info, scan_in.cast())?;
            let (estate, econtext, slot, snapshot, index_attrs) =
                (init.estate, init.context, init.slot, init.snapshot, init.attrs);
            let (temp_snap, mvcc, oldest) = (init.temporary != 0, init.mvcc != 0, init.oldest as u32);
            let scan_raw = if scan_in.is_null() {
                sift_tbl_scan_begin(table_rel.cast(), snapshot, 0, ptr::null_mut(), ptr::null_mut(), 1 | 4)
            } else {
                scan_in
            };
            let s = SiftTblScan::from_raw(scan_raw);
            s.want = index_attrs;
            if !s.g.is_null() {
                gscan_want_rs(&mut *s.g, index_attrs);
            }
            let mvcc = if mvcc { snapshot.cast::<HostSnap>().as_ref() } else { None };
            let rules = BuildRules { oldest, any_visible: anyvisible, mvcc };
            let mut reltuples = 0.0f64;
            let loop_res: Result<(), SiftError> = (|| -> Result<(), SiftError> {
                loop {
                    let Some(meta) =
                        s.run_engine(ptr::null_mut(), ptr::null_mut(), |eng, host| eng.next_version(host))?
                    else {
                        break;
                    };
                    let mut rv = rv_to_c(&meta);
                    let blk = (rv.key >> 16) as u32;
                    if blk < start_blockno || blk >= end {
                        continue;
                    }
                    crate::table::f2::leaf_fast::check_interrupts()?;
                    let mut table = s.table();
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
                        store_tuple_free_rs(&mut *slot.cast(), last.tuple.cast())?;
                    } else {
                        let in_groups = s.in_groups();
                        scan_store_rs(s, in_groups, &mut rv, &mut *slot.cast())?;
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
            sift_tbl_scan_end(scan_raw.cast());
            let _ = crate::table::f2::pg::end_executor(snapshot, slot, estate, index_info, temp_snap);
            loop_res?;
            Ok(reltuples)
        })
    }
}
