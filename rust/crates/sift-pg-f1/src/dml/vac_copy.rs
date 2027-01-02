use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::dml::aux_bulk::key_order_rs;
use crate::dml::bulk::BulkWriter;
use crate::dml::core::{ensure_init_rs, refresh};
use crate::dml::core_fetch::fetch_row;
use crate::dml::core_orch::tbl_rel;
use crate::dml::leaf::{SIFT_TBL_KEY_MAX, key_tid};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::scan::SiftTblScan;
use crate::dml::scan::exec::scan_next_stored_rs;
use crate::dml::seg_layout::layout_adopt_rs;
use crate::dml::vac::VacOracle;
use crate::host::sift_mem_budget_bytes;
use crate::table::common::tbl_pg_void;
use crate::table::f2::leaf::heap_freetuple;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::sys::pg::ValidateIndexState;
use sift_table_f1::vac_engine::{F1CopyCounter, F1ValidateTidSet};
/* ---- CLUSTER / VACUUM FULL rewrite copy ---- */
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_relation_copy_for_cluster_rs(
    old_table: &sift_abi::HostRel,
    new_table: &sift_abi::HostRel,
    old_index: Option<&sift_abi::HostRel>,
    oldest_xmin: u32,
    xid_cutoff: &mut u32,
    multi_cutoff: &mut u32,
    num_tuples: &mut f64,
    tups_vacuumed: &mut f64,
    tups_recently_dead: &mut f64,
) {
    // SAFETY: PostgreSQL passes open relations and valid output pointers.
    unsafe {
        tbl_pg_void(new_table.as_ptr().cast(), || {
            let new_st = tbl_rel(new_table)?;
            let old_st = tbl_rel(old_table)?;
            let mut counter = F1CopyCounter::new(oldest_xmin);
            let mut oracle = VacOracle::new(old_st);
            let res: Result<(), SiftError> = (|| {
                new_st.fresh.set(true);
                layout_adopt_rs(new_table, new_st, old_table)?;
                ensure_init_rs(new_table)?;
                refresh(old_table, old_st)?;
                old_st.tomb_sync_all_res(old_table, true)?;
                let mut keep = |rv: &CSiftTblRowVer| counter.classify(&mut oracle, rv.key, rv.flags, rv.xmin);
                let mut bulk = BulkWriter::begin(new_table, new_st)?;
                let mut att = [0i16; SIFT_TBL_KEY_MAX];
                let mode = if let Some(old_index) = old_index {
                    if sift_pg_base::pg::RelFields::access_method(old_index) == sift_pg_base::abi::consts::BTREE_AM_OID
                    {
                        1
                    } else {
                        2
                    }
                } else {
                    let nk = key_order_rs(old_table, old_st, &mut att)?;
                    if nk > 0 { 3 + (nk as i64) * 16 } else { 0 }
                };
                if mode == 1 {
                    let sort = crate::table::f2::pg::cluster_sort(
                        old_table.as_ptr().cast(),
                        old_index.map_or(core::ptr::null_mut(), sift_abi::HostRel::as_ptr).cast(),
                    )?;
                    let scan = crate::table::f2::pg::begin_scan(old_table.as_ptr().cast(), ptr::null_mut(), false)?;
                    while let Some(mut rv) = scan_next_stored_rs(&mut *scan.cast::<SiftTblScan<'_>>())? {
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        if keep(&rv)? {
                            crate::table::f2::pg::put_tuple(
                                sort,
                                ptr::from_mut(rv.take_tuple()?.as_data_mut()).cast(),
                            )?;
                        }
                    }
                    crate::table::f2::pg::finish_scan(scan, sort)?;
                    loop {
                        let tup = crate::table::f2::pg::get_tuple(sort)?;
                        if tup.is_null() {
                            break;
                        }
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        bulk.add_tuple(&*tup.cast())?;
                    }
                    crate::table::f2::pg::end_sort(core::ptr::NonNull::new(sort))?;
                } else if mode == 2 {
                    let iscan = crate::table::f2::pg::begin_index_scan(
                        old_table.as_ptr().cast(),
                        old_index.map_or(core::ptr::null_mut(), sift_abi::HostRel::as_ptr).cast(),
                    )?;
                    loop {
                        let tid_a = crate::table::f2::pg::next_tid(iscan)?;
                        if !tid_a.ok {
                            break;
                        }
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        let mut rv = CSiftTblRowVer::default();
                        if !fetch_row(old_table, old_st, key_tid(tid_a.key), &mut rv, false)? {
                            continue;
                        }
                        if keep(&rv)? {
                            bulk.add_tuple(rv.tuple_ref()?)?;
                        }
                    }
                    crate::table::f2::pg::end_index_scan(iscan)?;
                } else if (mode & 15) == 3 {
                    let nk = (mode >> 4) as usize;
                    let ks = crate::table::f2::tuple::sort_keys(
                        old_table,
                        att.get(..nk).ok_or_else(|| SiftError::invariant("key order exceeds table key capacity"))?,
                    )?;
                    let (sort, in_slot) = (ks.sort, ks.slot);
                    let scan = crate::table::f2::pg::begin_scan(old_table.as_ptr().cast(), ptr::null_mut(), false)?;
                    while let Some(mut rv) = scan_next_stored_rs(&mut *scan.cast::<SiftTblScan<'_>>())? {
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        if keep(&rv)? {
                            crate::table::f2::pg::put_slot(
                                sort.cast(),
                                in_slot.cast(),
                                ptr::from_mut(rv.take_tuple()?.as_data_mut()).cast(),
                            )?;
                        }
                    }
                    let sorted = crate::table::f2::tuple::sort_finish(
                        old_table,
                        sift_pg_base::pg::borrow::PgRef::from_raw(scan.cast())
                            .ok_or_else(|| SiftError::invariant("missing copy scan"))?,
                        ks,
                    )?;
                    loop {
                        let gt = crate::table::f2::pg::get_slot(sorted.sort, sorted.slot)?;
                        if !gt.ok {
                            break;
                        }
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        let r = bulk.add_tuple(&*gt.tuple.cast());
                        if gt.owned {
                            heap_freetuple(gt.tuple.cast());
                        }
                        r?;
                    }
                    crate::table::f2::tuple::drop_sort(sorted)?;
                } else if !bulk.copy_from(old_table, old_st, &mut keep)? {
                    let scan = crate::table::f2::pg::begin_scan(old_table.as_ptr().cast(), ptr::null_mut(), false)?;
                    while let Some(rv) = scan_next_stored_rs(&mut *scan.cast::<SiftTblScan<'_>>())? {
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        if keep(&rv)? {
                            bulk.add_tuple(rv.tuple_ref()?)?;
                        }
                    }
                    crate::table::f2::pg::finish_scan(scan, ptr::null_mut())?;
                }
                bulk.finish()
            })();
            *num_tuples = counter.num_tuples;
            *tups_vacuumed = counter.tups_vacuumed;
            *tups_recently_dead = counter.tups_recently_dead;
            res?;
            *xid_cutoff = oldest_xmin;
            *multi_cutoff = sift_pg_sys::pg::GetOldestMultiXactId();
            Ok(())
        });
    }
}
/* ---- Concurrent index validation scan ---- */
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_index_validate_scan(
    table_rel: &sift_abi::HostRel,
    index_rel: &sift_abi::HostRel,
    index_info: &sift_abi::PgIndexInfo,
    snapshot: &sift_abi::HostSnap,
    state: &mut ValidateIndexState,
) {
    // SAFETY: PostgreSQL passes open relations, index info, snapshot, and live `ValidateIndexState`.
    unsafe {
        tbl_pg_void(table_rel.as_ptr().cast(), || {
            let st = tbl_rel(table_rel)?;
            let mut oracle = VacOracle::new(st);
            let init = crate::table::f2::pg::prepare_executor(table_rel.as_ptr().cast(), index_info.as_ptr())?;
            let (estate, econtext, slot) = (init.estate, init.context, init.slot);
            let cap = (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / size_of::<CItemPointerData>()).max(1024);
            let mut have = F1ValidateTidSet::new(cap);
            let res: Result<(), SiftError> = (|| {
                let mut more_a = crate::table::f2::pg::validation_next(state)?;
                while more_a.ok && !have.is_full() {
                    have.push(more_a.key);
                    state.itups += 1.0;
                    more_a = crate::table::f2::pg::validation_next(state)?;
                }
                if more_a.ok {
                    let mut pending = Some(more_a.key as i64);
                    let mut next_indexed = |state: &mut ValidateIndexState| -> Result<Option<i64>, SiftError> {
                        if let Some(addr) = have.next_addr() {
                            return Ok(Some(addr as i64));
                        }
                        let Some(addr) = pending else {
                            return Ok(None);
                        };
                        state.itups += 1.0;
                        let next = crate::table::f2::pg::validation_next(state)?;
                        pending = next.ok.then_some(next.key as i64);
                        Ok(Some(addr))
                    };
                    let m = crate::table::f2::pg::root_sort(table_rel.as_ptr().cast(), snapshot.as_ptr())?;
                    let (mine, rows, scan) = (m.sort, m.output, m.scan);
                    while let Some(key) = crate::table::f2::tuple::next_row(&*scan.cast(), &*slot)? {
                        let rk = oracle.chain_root(key)?;
                        crate::table::f2::tuple::put_root(&m, rk, key)?;
                        state.htups += 1.0;
                    }
                    crate::table::f2::pg::finish_scan(scan, mine)?;
                    let mut addr = next_indexed(state)?;
                    loop {
                        let r = crate::table::f2::pg::next_root(mine, rows)?;
                        if !r.ok {
                            break;
                        }
                        let (root, own) = (r.root, r.own);
                        while addr.is_some_and(|a| a < root) {
                            addr = next_indexed(state)?;
                        }
                        if addr == Some(root) {
                            continue;
                        }
                        crate::table::f2::pg::validate_version(
                            table_rel.as_ptr().cast(),
                            index_rel.as_ptr(),
                            index_info.as_ptr(),
                            estate,
                            econtext,
                            slot.cast(),
                            snapshot.as_ptr(),
                            state,
                            root,
                            own,
                        )?;
                    }
                    crate::table::f2::tuple::drop_roots(m)?;
                } else {
                    let scan = crate::table::f2::pg::begin_scan(table_rel.as_ptr().cast(), snapshot.as_ptr(), true)?;
                    while let Some(key) = crate::table::f2::tuple::next_row(&*scan.cast(), &*slot)? {
                        let rk = oracle.chain_root(key)?;
                        let missing = !have.contains(rk);
                        state.htups += 1.0;
                        if missing {
                            crate::table::f2::pg::validate_tuple(
                                table_rel.as_ptr().cast(),
                                index_rel.as_ptr(),
                                index_info.as_ptr(),
                                estate,
                                econtext,
                                slot.cast(),
                                state,
                                rk,
                            )?;
                        }
                    }
                    crate::table::f2::pg::finish_scan(scan, ptr::null_mut())?;
                }
                Ok(())
            })();
            let _ =
                crate::table::f2::pg::end_executor(ptr::null_mut(), slot.cast(), estate, index_info.as_ptr(), false);
            res
        });
    }
}
