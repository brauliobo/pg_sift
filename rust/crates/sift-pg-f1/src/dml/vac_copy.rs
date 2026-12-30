use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::dml::aux_bulk::{
    bulk_begin_rs, bulk_copy_rs, bulk_finish_rs, bulk_tuple_rs, key_order_rs,
};
use crate::dml::c_prims::{rd_at, rel_off, wr_at};
use crate::dml::core::{ensure_init_rs, fetch_row_rs, free_row_rs, refresh_rs};
use crate::dml::core_orch::{tbl_rel_impl, zero_row_ver};
use crate::dml::leaf::{Q_F1_VAC_FIELDS, SIFT_TBL_KEY_MAX, key_tid};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::scan::exec::scan_next_stored_rs;
use crate::dml::seg_layout::layout_adopt_rs;
use crate::dml::vac::{VacOracle, sync_all_tombs};
use crate::host::sift_mem_budget_bytes;
use crate::table::common::tbl_pg_void;
use crate::table::f2::leaf::{heap_freetuple, tbl_q};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::ValidateIndexState;
use sift_host::SiftError;
use sift_table_f1::vac_engine::{F1CopyCounter, F1ValidateTidSet};
/* ---- CLUSTER / VACUUM FULL rewrite copy ---- */
pub unsafe extern "C" fn sift_tbl_relation_copy_for_cluster_rs(
    old_table: *mut sift_abi::HostRel,
    new_table: *mut sift_abi::HostRel,
    old_index: *mut sift_abi::HostRel,
    oldest_xmin: u32,
    xid_cutoff: *mut u32,
    multi_cutoff: *mut u32,
    num_tuples: *mut f64,
    tups_vacuumed: *mut f64,
    tups_recently_dead: *mut f64,
) {
    unsafe {
        tbl_pg_void(new_table.cast(), || {
            let new_st = tbl_rel_impl(new_table)?;
            let old_st = tbl_rel_impl(old_table)?;
            let mut counter = F1CopyCounter::new(oldest_xmin);
            let mut oracle = VacOracle::new(old_st.cast());
            *num_tuples = 0.0;
            *tups_vacuumed = 0.0;
            *tups_recently_dead = 0.0;
            let res: Result<(), SiftError> = (|| {
                wr_at::<bool>(new_st, rel_off::FRESH, true);
                layout_adopt_rs(new_table, new_st, old_table.cast())?;
                ensure_init_rs(new_table)?;
                refresh_rs(old_table, old_st.cast())?;
                sync_all_tombs(old_table, &oracle)?;
                let mut keep =
                    |rv: &CSiftTblRowVer| counter.classify(&mut oracle, rv.key, rv.flags, rv.xmin);
                let mut bulk = bulk_begin_rs(new_table, new_st.cast())?;
                let mut att = [0i16; SIFT_TBL_KEY_MAX];
                let mode = if !old_index.is_null() {
                    if tbl_q(Q_F1_VAC_FIELDS, old_index.cast(), ptr::null(), 9) != 0 {
                        1
                    } else {
                        2
                    }
                } else {
                    let nk = key_order_rs(old_table, old_st.cast(), &mut att)?;
                    if nk > 0 { 3 + (nk as i64) * 16 } else { 0 }
                };
                if mode == 1 {
                    let sort =
                        crate::table::f2::pg::cluster_sort(old_table.cast(), old_index.cast())?;
                    let scan =
                        crate::table::f2::pg::begin_scan(old_table.cast(), ptr::null_mut(), false)?;
                    let mut rv = zero_row_ver();
                    while scan_next_stored_rs(scan.cast(), &mut rv)? {
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        if keep(&rv)? {
                            crate::table::f2::pg::put_tuple(sort, rv.tuple.cast())?;
                        }
                        free_row_rs(&mut rv);
                    }
                    crate::table::f2::pg::finish_scan(scan, sort)?;
                    loop {
                        let tup = crate::table::f2::pg::get_tuple(sort)?;
                        if tup.is_null() {
                            break;
                        }
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        bulk_tuple_rs(&mut bulk, tup.cast())?;
                    }
                    crate::table::f2::pg::end_sort(sort)?;
                } else if mode == 2 {
                    let iscan =
                        crate::table::f2::pg::begin_index_scan(old_table.cast(), old_index.cast())?;
                    loop {
                        let tid_a = crate::table::f2::pg::next_tid(iscan)?;
                        if !tid_a.ok {
                            break;
                        }
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        let mut rv = zero_row_ver();
                        if !fetch_row_rs(old_table, old_st.cast(), key_tid(tid_a.key), &mut rv)? {
                            continue;
                        }
                        if keep(&rv)? {
                            bulk_tuple_rs(&mut bulk, rv.tuple.cast())?;
                        }
                        free_row_rs(&mut rv);
                    }
                    crate::table::f2::pg::end_index_scan(iscan)?;
                } else if (mode & 15) == 3 {
                    let nk = mode >> 4;
                    let ks = crate::table::f2::tuple::sort_keys(
                        nk,
                        old_table.cast(),
                        att.as_mut_ptr().cast(),
                    )?;
                    let sort = ks.sort;
                    let in_slot = ks.slot;
                    let scan =
                        crate::table::f2::pg::begin_scan(old_table.cast(), ptr::null_mut(), false)?;
                    let mut rv = zero_row_ver();
                    while scan_next_stored_rs(scan.cast(), &mut rv)? {
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        if keep(&rv)? {
                            crate::table::f2::pg::put_slot(
                                sort.cast(),
                                in_slot.cast(),
                                rv.tuple.cast(),
                            )?;
                        }
                        free_row_rs(&mut rv);
                    }
                    let out_slot = crate::table::f2::tuple::sort_finish(
                        old_table.cast(),
                        scan.cast(),
                        sort,
                        in_slot.cast(),
                    )?;
                    loop {
                        let gt = crate::table::f2::pg::get_slot(sort.cast(), out_slot.cast())?;
                        if !gt.ok {
                            break;
                        }
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        let r = bulk_tuple_rs(&mut bulk, gt.tuple.cast());
                        if gt.owned {
                            heap_freetuple(gt.tuple.cast());
                        }
                        r?;
                    }
                    crate::table::f2::tuple::drop_sort(sort, out_slot.cast())?;
                } else if !bulk_copy_rs(&mut bulk, old_table.cast(), old_st.cast(), &mut keep)? {
                    let scan =
                        crate::table::f2::pg::begin_scan(old_table.cast(), ptr::null_mut(), false)?;
                    let mut rv = zero_row_ver();
                    while scan_next_stored_rs(scan.cast(), &mut rv)? {
                        crate::table::f2::leaf_fast::check_interrupts()?;
                        if keep(&rv)? {
                            bulk_tuple_rs(&mut bulk, rv.tuple.cast())?;
                        }
                        free_row_rs(&mut rv);
                    }
                    crate::table::f2::pg::finish_scan(scan, ptr::null_mut())?;
                }
                bulk_finish_rs(bulk)
            })();
            *num_tuples = counter.num_tuples;
            *tups_vacuumed = counter.tups_vacuumed;
            *tups_recently_dead = counter.tups_recently_dead;
            res?;
            *xid_cutoff = oldest_xmin;
            *multi_cutoff = tbl_q(Q_F1_VAC_FIELDS, ptr::null(), ptr::null(), 10) as u32;
            Ok(())
        });
    }
}
/* ---- Concurrent index validation scan ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_index_validate_scan(
    table_rel: *mut sift_abi::HostRel,
    index_rel: *mut sift_abi::HostRel,
    index_info: *mut sift_abi::PgIndexInfo,
    snapshot: *mut sift_abi::HostSnap,
    state: *mut ValidateIndexState,
) {
    unsafe {
        tbl_pg_void(table_rel.cast(), || {
            let st = tbl_rel_impl(table_rel)?;
            let oracle = VacOracle::new(st.cast());
            let init = crate::table::f2::pg::prepare_executor(table_rel.cast(), index_info)?;
            let estate = init.estate;
            let econtext = init.context;
            let slot = init.slot;
            let cap = (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1)
                / size_of::<CItemPointerData>())
            .max(1024);
            let mut have = F1ValidateTidSet::new(cap);
            let res: Result<(), SiftError> = (|| {
                let mut more_a = crate::table::f2::pg::validation_next(state)?;
                while more_a.ok && !have.is_full() {
                    have.push(more_a.key);
                    let itups: f64 = rd_at(state, 16);
                    wr_at(state, 16, itups + 1.0);
                    more_a = crate::table::f2::pg::validation_next(state)?;
                }
                if more_a.ok {
                    let mut pending = Some(more_a.key as i64);
                    let mut next_indexed = || -> Result<Option<i64>, SiftError> {
                        if let Some(addr) = have.next_addr() {
                            return Ok(Some(addr as i64));
                        }
                        let Some(addr) = pending else {
                            return Ok(None);
                        };
                        let itups: f64 = rd_at(state, 16);
                        wr_at(state, 16, itups + 1.0);
                        let next = crate::table::f2::pg::validation_next(state)?;
                        pending = next.ok.then_some(next.key as i64);
                        Ok(Some(addr))
                    };
                    let m = crate::table::f2::pg::root_sort(table_rel.cast(), snapshot)?;
                    let mine = m.sort;
                    let put = m.input;
                    let rows = m.output;
                    let scan = m.scan;
                    loop {
                        let s = crate::table::f2::tuple::next_row(scan.cast(), slot)?;
                        if s.found == 0 {
                            break;
                        }
                        let rk = oracle.chain_root(s.key)?;
                        crate::table::f2::tuple::put_root(mine.cast(), put.cast(), rk, s.key)?;
                        let htups: f64 = rd_at(state, 8);
                        wr_at(state, 8, htups + 1.0);
                    }
                    crate::table::f2::pg::finish_scan(scan, mine)?;
                    let mut addr = next_indexed()?;
                    loop {
                        let r = crate::table::f2::pg::next_root(mine, rows)?;
                        if !r.ok {
                            break;
                        }
                        let root = r.root;
                        let own = r.own;
                        while addr.is_some_and(|a| a < root) {
                            addr = next_indexed()?;
                        }
                        if addr == Some(root) {
                            continue;
                        }
                        crate::table::f2::pg::validate_version(
                            table_rel.cast(),
                            index_rel,
                            index_info,
                            estate,
                            econtext,
                            slot.cast(),
                            snapshot,
                            state,
                            root,
                            own,
                        )?;
                    }
                    crate::table::f2::tuple::drop_roots(put.cast(), rows.cast(), mine.cast())?;
                } else {
                    let scan = crate::table::f2::pg::begin_scan(table_rel.cast(), snapshot, true)?;
                    loop {
                        let s = crate::table::f2::tuple::next_row(scan.cast(), slot)?;
                        if s.found == 0 {
                            break;
                        }
                        let rk = oracle.chain_root(s.key)?;
                        let missing = !have.contains(rk);
                        let htups: f64 = rd_at(state, 8);
                        wr_at(state, 8, htups + 1.0);
                        if missing {
                            crate::table::f2::pg::validate_tuple(
                                table_rel.cast(),
                                index_rel,
                                index_info,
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
            let _ = crate::table::f2::pg::end_executor(
                ptr::null_mut(),
                slot.cast(),
                estate,
                index_info,
                false,
            );
            res
        });
    }
}
