//! Pure Rust Format 1 CLUSTER/VACUUM FULL rewrite copy and concurrent index validation
//! — zero legacy `OP_F1_CLUSTER_IO` / `OP_F1_VALIDATE_IO` / `OP_F1_COLW_IO`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

use crate::f1_tbl_dml_ffi::f1_aux_bulk::{
    bulk_begin_rs, bulk_copy_rs, bulk_finish_rs, bulk_tuple_rs, key_order_rs,
};
use crate::f1_tbl_dml_ffi::f1_c_prims::{f1_tup, f1_xact, ptr_at, rd_at, rel_off, wr_at};
use crate::f1_tbl_dml_ffi::f1_core_ops::{ensure_init_rs, fetch_row_rs, free_row_rs, refresh_rs};
use crate::f1_tbl_dml_ffi::f1_core_orch::{tbl_rel_impl, zero_row_ver};
use crate::f1_tbl_dml_ffi::f1_leaf::{Q_F1_VAC_FIELDS, SIFT_TBL_KEY_MAX, key_tid};
use crate::f1_tbl_dml_ffi::f1_scan_exec::scan_next_stored_rs;
use crate::f1_tbl_dml_ffi::f1_seg_layout::layout_adopt_rs;
use crate::f1_tbl_dml_ffi::f1_vac_ffi::{
    sift_rs_f1_copy_finish, sift_rs_f1_copy_keep, sift_rs_f1_copy_new, sift_rs_f1_tidset_free,
    sift_rs_f1_tidset_full, sift_rs_f1_tidset_has, sift_rs_f1_tidset_new, sift_rs_f1_tidset_next,
    sift_rs_f1_tidset_push, sift_rs_f1_validate_root,
};
use crate::r3_core_ffi::memtrack::sift_mem_budget_bytes;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::sift_tomb_sync_all;
use crate::r3_tbl2_ffi::tbl_leaf::{heap_freetuple, tbl_q};
use crate::r3_tbl2_ffi::tbl_pg_void;
use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;


#[inline]
fn encode_tid_key(k: u64) -> i64 {
    let blk = (k >> 16) as u64;
    let off = k & 0xFFFF;
    ((blk << 16) | off) as i64
}

/* ---- CLUSTER / VACUUM FULL rewrite copy ---- */

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_relation_copy_for_cluster_rs(
    old_table: *mut c_void,
    new_table: *mut c_void,
    old_index: *mut c_void,
    oldest_xmin: u32,
    xid_cutoff: *mut u32,
    multi_cutoff: *mut u32,
    num_tuples: *mut f64,
    tups_vacuumed: *mut f64,
    tups_recently_dead: *mut f64,
) {
    unsafe {
        tbl_pg_void(new_table, || {
            let new_st = tbl_rel_impl(new_table)?;
            let old_st = tbl_rel_impl(old_table)?;
            let cctx = sift_rs_f1_copy_new(old_st, oldest_xmin);
            *num_tuples = 0.0;
            *tups_vacuumed = 0.0;
            *tups_recently_dead = 0.0;
            let res: Result<(), SiftError> = (|| {
                wr_at::<bool>(new_st, rel_off::FRESH, true);
                layout_adopt_rs(new_table, new_st, old_table)?;
                ensure_init_rs(new_table)?;
                refresh_rs(old_table, old_st)?;
                let tomb_ptr = ptr_at(old_st, rel_off::TOMB);
                sift_tomb_sync_all(old_table, tomb_ptr.cast());
                let mut bulk = bulk_begin_rs(new_table, new_st)?;
                let mut att = [0i16; SIFT_TBL_KEY_MAX];
                let mode = if !old_index.is_null() {
                    if tbl_q(Q_F1_VAC_FIELDS, old_index, ptr::null(), 9) != 0 {
                        1
                    } else {
                        2
                    }
                } else {
                    let nk = key_order_rs(old_table, old_st, &mut att)?;
                    if nk > 0 { 3 + (nk as i64) * 16 } else { 0 }
                };
                if mode == 1 {
                    let sort = f1_tup(53, &[old_table, old_index], &[], 0, 0)?.p[0];
                    let scan = f1_tup(53, &[old_table, ptr::null_mut()], &[], 1, 0)?.p[0];
                    let mut rv = zero_row_ver();
                    while scan_next_stored_rs(scan, &mut rv)? {
                        let _ = f1_xact(24, &[], &[], 0)?;
                        if sift_rs_f1_copy_keep((&raw const rv).cast(), cctx) {
                            let _ = f1_tup(53, &[sort, rv.tuple], &[], 2, 0)?;
                        }
                        free_row_rs(&mut rv);
                    }
                    let _ = f1_tup(53, &[scan, sort], &[], 3, 0)?;
                    loop {
                        let tup = f1_tup(53, &[sort], &[], 4, 0)?.p[0];
                        if tup.is_null() {
                            break;
                        }
                        let _ = f1_xact(24, &[], &[], 0)?;
                        bulk_tuple_rs(&mut bulk, tup)?;
                    }
                    let _ = f1_tup(53, &[sort], &[], 5, 0)?;
                } else if mode == 2 {
                    let iscan = f1_tup(53, &[old_table, old_index], &[], 6, 0)?.p[0];
                    loop {
                        let tid_a = f1_tup(53, &[iscan], &[], 7, 0)?;
                        if tid_a.u[0] == 0 {
                            break;
                        }
                        let _ = f1_xact(24, &[], &[], 0)?;
                        let mut rv = zero_row_ver();
                        if !fetch_row_rs(old_table, old_st, key_tid(tid_a.u[1]), &mut rv)? {
                            continue;
                        }
                        if sift_rs_f1_copy_keep((&raw const rv).cast(), cctx) {
                            bulk_tuple_rs(&mut bulk, rv.tuple)?;
                        }
                        free_row_rs(&mut rv);
                    }
                    let _ = f1_tup(53, &[iscan], &[], 8, 0)?;
                } else if (mode & 15) == 3 {
                    let nk = mode >> 4;
                    let ks = f1_tup(53, &[old_table, att.as_mut_ptr().cast()], &[], 9, nk)?;
                    let sort = ks.p[0];
                    let in_slot = ks.p[1];
                    let scan = f1_tup(53, &[old_table, ptr::null_mut()], &[], 1, 0)?.p[0];
                    let mut rv = zero_row_ver();
                    while scan_next_stored_rs(scan, &mut rv)? {
                        let _ = f1_xact(24, &[], &[], 0)?;
                        if sift_rs_f1_copy_keep((&raw const rv).cast(), cctx) {
                            let _ = f1_tup(53, &[sort, in_slot, rv.tuple], &[], 10, 0)?;
                        }
                        free_row_rs(&mut rv);
                    }
                    let out_slot = f1_tup(53, &[old_table, scan, sort, in_slot], &[], 11, 0)?.p[0];
                    loop {
                        let gt = f1_tup(53, &[sort, out_slot], &[], 12, 0)?;
                        if gt.u[0] == 0 {
                            break;
                        }
                        let _ = f1_xact(24, &[], &[], 0)?;
                        let r = bulk_tuple_rs(&mut bulk, gt.p[0]);
                        if gt.u[1] != 0 {
                            heap_freetuple(gt.p[0]);
                        }
                        r?;
                    }
                    let _ = f1_tup(53, &[sort, out_slot], &[], 13, 0)?;
                } else if !bulk_copy_rs(&mut bulk, old_table, old_st, |rv| {
                    sift_rs_f1_copy_keep(
                        (rv as *const crate::r3_f1_ct_ffi::tbl_mvcc::CSiftTblRowVer).cast(),
                        cctx,
                    )
                })? {
                    let scan = f1_tup(53, &[old_table, ptr::null_mut()], &[], 1, 0)?.p[0];
                    let mut rv = zero_row_ver();
                    while scan_next_stored_rs(scan, &mut rv)? {
                        let _ = f1_xact(24, &[], &[], 0)?;
                        if sift_rs_f1_copy_keep((&raw const rv).cast(), cctx) {
                            bulk_tuple_rs(&mut bulk, rv.tuple)?;
                        }
                        free_row_rs(&mut rv);
                    }
                    let _ = f1_tup(53, &[scan, ptr::null_mut()], &[], 3, 0)?;
                }
                bulk_finish_rs(bulk)
            })();
            sift_rs_f1_copy_finish(cctx, num_tuples, tups_vacuumed, tups_recently_dead);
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
    table_rel: *mut c_void,
    index_rel: *mut c_void,
    index_info: *mut c_void,
    snapshot: *mut c_void,
    state: *mut c_void,
) {
    unsafe {
        tbl_pg_void(table_rel, || {
            let st = tbl_rel_impl(table_rel)?;
            let tomb_ptr = ptr_at(st, rel_off::TOMB);
            let init = f1_tup(51, &[table_rel, index_info], &[], 4, 0)?;
            let estate = init.p[0];
            let econtext = init.p[1];
            let slot = init.p[2];
            let cap = (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1)
                / size_of::<CItemPointerData>())
            .max(1024);
            let have = sift_rs_f1_tidset_new(cap);
            let res: Result<(), SiftError> = (|| {
                let mut more_a = f1_tup(53, &[state], &[], 14, 0)?;
                while more_a.u[0] != 0 && !sift_rs_f1_tidset_full(have) {
                    let _ = sift_rs_f1_tidset_push(have, more_a.u[1]);
                    let itups: f64 = rd_at(state, 16);
                    wr_at(state, 16, itups + 1.0);
                    more_a = f1_tup(53, &[state], &[], 14, 0)?;
                }
                if more_a.u[0] != 0 {
                    let mut have_next = true;
                    let mut next_val = more_a.u[1] as i64;
                    let m = f1_tup(53, &[table_rel, snapshot], &[], 15, 0)?;
                    let mine = m.p[0];
                    let put = m.p[1];
                    let rows = m.p[2];
                    let scan = m.p[3];
                    loop {
                        let s = f1_tup(53, &[scan, slot], &[], 16, 0)?;
                        if s.u[0] == 0 {
                            break;
                        }
                        let rk = sift_rs_f1_validate_root(tomb_ptr, s.u[1]);
                        let _ = f1_tup(
                            53,
                            &[mine, put],
                            &[encode_tid_key(rk) as u64, encode_tid_key(s.u[1]) as u64],
                            17,
                            0,
                        )?;
                        let htups: f64 = rd_at(state, 8);
                        wr_at(state, 8, htups + 1.0);
                    }
                    let _ = f1_tup(53, &[scan, mine], &[], 3, 0)?;
                    let mut addr = 0i64;
                    let mut has_addr = if sift_rs_f1_tidset_next(have, &mut addr) {
                        true
                    } else if have_next {
                        addr = next_val;
                        let itups: f64 = rd_at(state, 16);
                        wr_at(state, 16, itups + 1.0);
                        let nxt = f1_tup(53, &[state], &[], 14, 0)?;
                        have_next = nxt.u[0] != 0;
                        next_val = nxt.u[1] as i64;
                        true
                    } else {
                        false
                    };
                    loop {
                        let r = f1_tup(53, &[mine, rows], &[], 18, 0)?;
                        if r.u[0] == 0 {
                            break;
                        }
                        let root = r.i[0];
                        let own = r.i[1];
                        while has_addr && addr < root {
                            if sift_rs_f1_tidset_next(have, &mut addr) {
                                has_addr = true;
                            } else if have_next {
                                addr = next_val;
                                let itups: f64 = rd_at(state, 16);
                                wr_at(state, 16, itups + 1.0);
                                let nxt = f1_tup(53, &[state], &[], 14, 0)?;
                                have_next = nxt.u[0] != 0;
                                next_val = nxt.u[1] as i64;
                                has_addr = true;
                            } else {
                                has_addr = false;
                            }
                        }
                        if has_addr && addr == root {
                            continue;
                        }
                        let _ = f1_tup(
                            51,
                            &[
                                table_rel, index_rel, index_info, estate, econtext, slot, snapshot,
                                state,
                            ],
                            &[root as u64, own as u64],
                            5,
                            0,
                        )?;
                    }
                    let _ = f1_tup(53, &[put, rows, mine], &[], 19, 0)?;
                } else {
                    let scan = f1_tup(53, &[table_rel, snapshot], &[], 1, 1)?.p[0];
                    loop {
                        let s = f1_tup(53, &[scan, slot], &[], 16, 0)?;
                        if s.u[0] == 0 {
                            break;
                        }
                        let rk = sift_rs_f1_validate_root(tomb_ptr, s.u[1]);
                        let enc = encode_tid_key(rk) as u64;
                        let missing = !sift_rs_f1_tidset_has(have, enc);
                        let htups: f64 = rd_at(state, 8);
                        wr_at(state, 8, htups + 1.0);
                        if missing {
                            let _ = f1_tup(
                                51,
                                &[
                                    table_rel, index_rel, index_info, estate, econtext, slot, state,
                                ],
                                &[rk],
                                6,
                                0,
                            )?;
                        }
                    }
                    let _ = f1_tup(53, &[scan, ptr::null_mut()], &[], 3, 0)?;
                }
                Ok(())
            })();
            sift_rs_f1_tidset_free(have);
            let _ = f1_tup(51, &[ptr::null_mut(), slot, estate, index_info], &[0], 2, 0);
            res
        });
    }
}
