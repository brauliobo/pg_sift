//! Pure Rust replacement for `sift_pg_f1_core_op` (`table_f1_core_pg.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::f1_tbl_dml_ffi::f1_c_prims::{
    CSiftColVerSum, col_off, dir_off, f1_stor_a, f1_stor_b, f1_tup, f1_xact, mcxt_create_small,
    mcxt_delete, mcxt_reg_cb, ptr_at, rd_at, rel_off, scan_off, sift_key_from_tid, sift_key_to_tid,
    wr_at,
};
use crate::f1_tbl_dml_ffi::f1_core_ops::{
    append_rs, fetch_lazy_rs, fetch_row_impl, fetch_tuple_rs, free_row_rs, rec_flag_rs, refresh_rs,
    st_opts, store_tuple_free_rs,
};
use crate::f1_tbl_dml_ffi::f1_core_orch::{
    CF1CoreOp, sift_f1_tbl_cache_exit_cb, sift_f1_tbl_cache_xact_cb,
};
use crate::f1_tbl_dml_ffi::f1_gcache_ffi::sift_rs_f1_gcache_drop;
use crate::f1_tbl_dml_ffi::f1_gscan_exec::fetch_trim_rs;
use crate::f1_tbl_dml_ffi::f1_leaf::{SIFT_TBL_OPT_HOT_UPDATE, key_tid};
use crate::f1_tbl_dml_ffi::f1_seg_layout::seg_is_unfrozen;
use crate::f1_tbl_dml_ffi::f1_vac_exec::auto_defrag_tick_rs;
use crate::flip4_table_f2::tbl_wal::{sift_tbl_check_publication, sift_tbl_log_change};
use crate::r3_core_ffi::cachebudget_evict::sift_cache_register;
use crate::r3_core_ffi::dispatch::sift_xact_callback;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::core_tomb::CSiftTomb;
use crate::r3_f1_ct_ffi::core_tomb_runtime::sift_tomb_xact_end;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::sift_tomb_sync;
use crate::r3_f1_ct_ffi::tbl_mvcc::CSiftTblRowVer;
use crate::r3_tbl2_ffi::pg_alloc_in;
use crate::r3_tbl2_ffi::tbl_am_leaf::detoast_slot_tuple_rs;
use crate::r3_tbl2_ffi::tbl_leaf::{Q_REL_OID, tbl_q};
use crate::r3_tbl2_ffi::tbl_opts_leaf::{f1_opt_bool_rs, f1_opts_load_rs};

const EXCL_LOCK: i64 = 7;
const XLTW_DELETE: i64 = 3;
const XLTW_LOCK: i64 = 4;
const XLTW_INSERT_INDEX_UNIQUE: i64 = 1;
const REL_TGT_BLK: usize = 448;
const REL_TOMB_SPILL: usize = 72;

unsafe extern "C" {
    static sift_f1_tbl_cache_kind: c_void;
    fn heap_free_minimal_tuple(mtup: *mut c_void);
    fn sift_shm_register_before_exit(cb: unsafe extern "C" fn(c_int, usize), arg: usize);
}

/// Direct Rust implementation replacing `sift_pg_f1_core_op` (`table_f1_core_pg.c`).
pub(crate) fn core_op_impl(op: c_int, io: &mut CF1CoreOp) -> Result<(), SiftError> {
    match op {
        1 => mcxt_delete(io.p0)?,
        2 => {
            fetch_trim_rs(io.p0)?;
            let tomb_ptr = unsafe { ptr_at(io.p0, rel_off::TOMB) };
            unsafe { sift_tomb_xact_end(tomb_ptr.cast()) };
        }
        3 => unsafe { wr_at::<bool>(io.p0, rel_off::INVALID, true) },
        4 => {
            let a = f1_tup(33, &[io.p0], &[], 0, 0)?;
            io.b0 = a.u[0] != 0;
            io.u32_0 = a.u[1] as u32;
            io.u32_1 = a.u[2] as u32;
            io.b1 = a.u[3] != 0;
        }
        5 => unsafe {
            sift_xact_callback(Some(sift_f1_tbl_cache_xact_cb), ptr::null_mut());
            sift_shm_register_before_exit(sift_f1_tbl_cache_exit_cb, 0);
            sift_cache_register((&raw const sift_f1_tbl_cache_kind).cast());
        },
        6 => {
            let cxt = f1_xact(34, &[], &[], 0)?.u[0] as usize as *mut c_void;
            let st = pg_alloc_in(cxt.cast(), 544, true)?;
            mcxt_reg_cb(cxt, sift_rs_f1_gcache_drop, st)?;
            let dir = pg_alloc_in(cxt.cast(), dir_off::SEGS, true)?;
            unsafe {
                wr_at::<u32>(st, rel_off::RELID, io.u32_0);
                wr_at::<u32>(st, rel_off::RELNUMBER, io.u32_1);
                wr_at(st, rel_off::CXT, cxt);
                wr_at::<u32>(st, REL_TGT_BLK, INVALID_BLOCK_NUMBER);
                wr_at(st, rel_off::DIR, dir);
            }
            let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
            let dir_slot = unsafe { ptr_at(st, rel_off::DIR) };
            let _ = f1_stor_a(8, &[tomb_ptr, cxt, dir_slot], &[], 0)?;
            unsafe { wr_at::<bool>(st, REL_TOMB_SPILL, true) };
            let opts = f1_opts_load_rs(io.u32_0, cxt.cast())?;
            unsafe { wr_at(st, rel_off::OPTS, opts) };
            io.p1 = st;
            io.p2 = cxt;
        }
        7 => {
            refresh_rs(io.p0, io.p1)?;
            let tomb_ptr = unsafe { ptr_at(io.p1, rel_off::TOMB) };
            unsafe { sift_tomb_sync(io.p0, tomb_ptr.cast()) };
        }
        8 => {
            let tid = key_tid(io.u64_0);
            let rv = unsafe { &mut *io.p2.cast::<CSiftTblRowVer>() };
            io.b1 = fetch_row_impl(io.p0, io.p1, tid, rv, io.b0)?;
        }
        9 => free_row_rs(unsafe { &mut *io.p0.cast::<CSiftTblRowVer>() }),
        10 => {
            let r = io.p1;
            let dir = io.p2;
            let cxt = io.p3;
            let d_n = unsafe { rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize };
            let d_segs: *const CSiftSegEntry = unsafe { ptr_at(dir, dir_off::SEGS).cast() };
            let r_dir: *mut c_void = unsafe { rd_at(r, rel_off::DIR) };
            let r_n = unsafe { rd_at::<c_int>(r_dir, dir_off::NSEGS).max(0) as usize };
            let r_segs: *const CSiftSegEntry = unsafe { ptr_at(r_dir, dir_off::SEGS).cast() };
            let mut n = 0usize;
            for i in 0..d_n {
                let s = unsafe { &*d_segs.add(i) };
                if seg_is_unfrozen(
                    u32::from(s.kind),
                    u32::from(s.flags),
                    u32::from(s.format),
                    s.reserved,
                ) {
                    n += 1;
                }
            }
            let nl = d_n + r_n;
            let ent = pg_alloc_in(cxt.cast(), n.max(1) * size_of::<CSiftSegEntry>(), false)?
                .cast::<CSiftSegEntry>();
            let gens = if n > 0 {
                pg_alloc_in(ptr::null_mut(), n * 8, false)?.cast::<u64>()
            } else {
                ptr::null_mut()
            };
            let live = if nl > 0 {
                pg_alloc_in(ptr::null_mut(), nl * 8, false)?.cast::<u64>()
            } else {
                ptr::null_mut()
            };
            let mut at = 0usize;
            for i in 0..d_n {
                let s = unsafe { &*d_segs.add(i) };
                if seg_is_unfrozen(
                    u32::from(s.kind),
                    u32::from(s.flags),
                    u32::from(s.format),
                    s.reserved,
                ) {
                    unsafe {
                        *ent.add(at) = *s;
                        *gens.add(at) = s.generation;
                    }
                    at += 1;
                }
                unsafe { *live.add(i) = s.generation };
            }
            for k in 0..r_n {
                let s = unsafe { &*r_segs.add(k) };
                unsafe { *live.add(d_n + k) = s.generation };
            }
            io.i0 = n as c_int;
            io.i1 = nl as c_int;
            io.p0 = ent.cast();
            io.p1 = gens.cast();
            io.p2 = live.cast();
        }
        11 => {
            let tmp = mcxt_create_small(ptr::null_mut(), c"sift_table versions")?;
            let ent = unsafe { io.p1.cast::<CSiftSegEntry>().add(io.i0 as usize) };
            let res = (|| -> Result<(u32, *mut c_void, *mut c_void), SiftError> {
                let seg =
                    f1_stor_b(10, &[io.p0, ent.cast(), tmp], &[], 0)?.u[0] as usize as *mut c_void;
                let step = (|| -> Result<(u32, *mut c_void, *mut c_void), SiftError> {
                    let nsb: u32 = unsafe { rd_at(seg, col_off::SEG_NSB) };
                    let sbs = if nsb > 0 {
                        pg_alloc_in(ptr::null_mut(), nsb as usize * 4, false)?.cast::<u32>()
                    } else {
                        ptr::null_mut()
                    };
                    let sums = if nsb > 0 {
                        pg_alloc_in(
                            ptr::null_mut(),
                            nsb as usize * size_of::<CSiftColVerSum>(),
                            false,
                        )?
                        .cast::<CSiftColVerSum>()
                    } else {
                        ptr::null_mut()
                    };
                    for u in 0..nsb {
                        let sb = f1_stor_b(48, &[seg], &[u64::from(u)], 0)?.u[0] as u32;
                        let _ = f1_stor_b(
                            12,
                            &[seg, unsafe { sums.add(u as usize).cast() }],
                            &[u64::from(u)],
                            0,
                        )?;
                        unsafe { *sbs.add(u as usize) = sb };
                    }
                    Ok((nsb, sbs.cast(), sums.cast()))
                })();
                let _ = f1_stor_b(11, &[seg], &[], 0);
                step
            })();
            let _ = mcxt_delete(tmp);
            let (nsb, sbs, sums) = res?;
            io.u32_0 = nsb;
            io.p2 = sbs;
            io.p3 = sums;
        }
        12 => {
            if !io.p1.is_null() {
                let _ = f1_stor_b(11, &[io.p1], &[], 0)?;
            }
            let ent = unsafe { io.p2.cast::<CSiftSegEntry>().add(io.i0 as usize) };
            io.p1 =
                f1_stor_b(10, &[io.p0, ent.cast(), io.p3], &[], 0)?.u[0] as usize as *mut c_void;
        }
        13 => {
            let sbdir: *const u8 = unsafe { rd_at(io.p0, col_off::SEG_SBDIR) };
            io.u32_1 =
                unsafe { rd_at(sbdir.add(io.u32_0 as usize * col_off::SBDIR_ELEM).cast(), 4) };
        }
        14 => {
            let _ = f1_stor_b(13, &[io.p0, io.p1, io.p2], &[u64::from(io.u32_0)], 0)?;
        }
        15 => {
            let r = f1_stor_b(
                56,
                &[io.p0, io.p1],
                &[u64::from(io.u32_0), u64::from(io.u32_1)],
                0,
            )?;
            io.b0 = r.u[0] != 0;
        }
        16 => auto_defrag_tick_rs(io.p0, io.p1)?,
        17 => {
            let _ = f1_xact(3, &[io.p0, io.p2], &[], EXCL_LOCK)?;
            refresh_rs(io.p0, io.p1)?;
            let tomb_ptr = unsafe { ptr_at(io.p1, rel_off::TOMB) };
            unsafe { sift_tomb_sync(io.p0, tomb_ptr.cast()) };
            let tid = unsafe { *io.p2.cast::<CItemPointerData>() };
            let rv = unsafe { &mut *io.p3.cast::<CSiftTblRowVer>() };
            io.b1 = fetch_lazy_rs(io.p0, io.p1, tid, rv)?;
            if !io.b1 {
                let _ = f1_xact(4, &[io.p0, io.p2], &[], EXCL_LOCK)?;
            }
        }
        18 => unsafe {
            let tid = *io.p1.cast::<CItemPointerData>();
            wr_at::<CItemPointerData>(io.p0, 0, tid);
            wr_at::<u32>(io.p0, 8, io.u32_0);
            wr_at::<u32>(io.p0, 12, io.u32_1);
        },
        19 => {
            free_row_rs(unsafe { &mut *io.p2.cast::<CSiftTblRowVer>() });
            let _ = f1_xact(4, &[io.p0, io.p1], &[], EXCL_LOCK)?;
        }
        20 => unsafe {
            sift_key_to_tid(io.u64_0, io.p0.cast());
        },
        21 => {
            unsafe { wr_at::<u32>(io.p2, 8, io.u32_0) };
            let _ = f1_xact(
                5,
                &[io.p0, io.p1],
                &[u64::from(io.u32_0)],
                if io.b0 { XLTW_LOCK } else { XLTW_DELETE },
            )?;
        }
        22 => {
            let tid = unsafe { *io.p2.cast::<CItemPointerData>() };
            let rv = unsafe { &mut *io.p3.cast::<CSiftTblRowVer>() };
            let xid = f1_xact(9, &[], &[], 0)?.u[0];
            let succ = if io.b0 {
                f1_tup(34, &[], &[], 0, 0)?.u[0]
            } else {
                0
            };
            let tomb_log = unsafe { ptr_at(io.p1, rel_off::TOMB) };
            let _ = f1_stor_a(
                6,
                &[io.p0, tomb_log],
                &[
                    unsafe { sift_key_from_tid(&tid) },
                    xid,
                    u64::from(io.u32_0),
                    0,
                    succ,
                ],
                i64::from(io.i0),
            )?;
            let _ = f1_xact(
                8,
                &[io.p0, ptr::null_mut()],
                &[u64::from(INVALID_BLOCK_NUMBER)],
                0,
            )?;
            if io.b1 {
                fetch_tuple_rs(io.p0, io.p1, tid, rv)?;
                unsafe { sift_tbl_log_change(io.p0, io.i1, ptr::null_mut(), rv.tuple) };
            }
            let _ = f1_xact(16, &[io.p0], &[], 1)?;
        }
        23 => {
            let old = key_tid(io.u64_0);
            let rv = unsafe { &mut *io.p3.cast::<CSiftTblRowVer>() };
            let (mt, fm) = detoast_slot_tuple_rs(io.p0, io.p2)?;
            let want_hot = f1_opt_bool_rs(st_opts(io.p1), SIFT_TBL_OPT_HOT_UPDATE);
            let mut hot = false;
            if want_hot {
                let probe = f1_tup(35, &[io.p0], &[], 0, 0)?;
                if probe.u[0] != 0 {
                    fetch_tuple_rs(io.p0, io.p1, old, rv)?;
                    hot = f1_tup(36, &[io.p0, probe.p[0], rv.tuple, mt], &[], 0, 0)?.u[0] != 0;
                }
            }
            let xid = f1_xact(9, &[], &[], 0)?.u[0] as u32;
            let mut upd = CSiftTomb {
                key: io.u64_0,
                xid,
                cid: io.u32_0,
                kind: io.i0 as u16,
                flags: if hot { 1 } else { 0 },
                seq: 0,
                succ: 0,
            };
            let mut new_tid = CItemPointerData::default();
            let app_res = append_rs(
                io.p0,
                io.p1,
                mt,
                xid,
                io.u32_0,
                0,
                &mut new_tid,
                (&raw mut upd).cast(),
            );
            if app_res.is_err() {
                if fm {
                    unsafe { heap_free_minimal_tuple(mt) };
                }
                return app_res;
            }
            let relid = tbl_q(Q_REL_OID, io.p0, ptr::null(), 0) as u32;
            unsafe {
                wr_at(io.p2, scan_off::SLOT_TID, new_tid);
                wr_at(io.p2, scan_off::SLOT_TABLE_OID, relid);
            }
            if io.b0 {
                fetch_tuple_rs(io.p0, io.p1, old, rv)?;
                unsafe { sift_tbl_log_change(io.p0, io.i1, mt, rv.tuple) };
            }
            if fm {
                unsafe { heap_free_minimal_tuple(mt) };
            }
            let _ = f1_xact(
                8,
                &[io.p0, ptr::null_mut()],
                &[u64::from(INVALID_BLOCK_NUMBER)],
                0,
            )?;
            let _ = f1_xact(16, &[io.p0], &[u64::from(hot), 0], 2)?;
            io.b0 = hot;
        }
        25 => unsafe { wr_at::<bool>(io.p0, 16, io.b0) },
        26 => {
            io.i0 = f1_tup(37, &[io.p0, io.p1], &[], 0, 0)?.i[0] as c_int;
        }
        27 => {
            let tid = unsafe { *io.p2.cast::<CItemPointerData>() };
            let rv = unsafe { &mut *(io.u64_0 as usize as *mut CSiftTblRowVer) };
            if io.b0 {
                let xid = f1_xact(9, &[], &[], 0)?.u[0];
                let tomb_log = unsafe { ptr_at(io.p1, rel_off::TOMB) };
                let _ = f1_stor_a(
                    6,
                    &[io.p0, tomb_log],
                    &[
                        unsafe { sift_key_from_tid(&tid) },
                        xid,
                        u64::from(io.u32_0),
                        0,
                        0,
                    ],
                    i64::from(io.i0),
                )?;
            }
            let _ = f1_xact(4, &[io.p0, io.p2], &[], EXCL_LOCK)?;
            fetch_tuple_rs(io.p0, io.p1, tid, rv)?;
            store_tuple_free_rs(io.p3, rv.tuple)?;
            rv.tuple = ptr::null_mut();
        }
        28 => {
            let tid_p = unsafe { ptr_at(io.p2, scan_off::SLOT_TID).cast::<CItemPointerData>() };
            let tid_u64 = unsafe { sift_key_from_tid(tid_p) };
            rec_flag_rs(
                io.p0,
                io.p1,
                key_tid(tid_u64),
                io.u32_0 as u16,
                io.u32_1 as u16,
            )?;
            if !io.b0 {
                let _ = f1_xact(16, &[io.p0], &[], 1)?;
            } else if unsafe { sift_tbl_check_publication(io.p0) } {
                let (mt, fm) = detoast_slot_tuple_rs(io.p0, io.p2)?;
                unsafe { sift_tbl_log_change(io.p0, io.i0, mt, ptr::null_mut()) };
                if fm {
                    unsafe { heap_free_minimal_tuple(mt) };
                }
            }
        }
        29 => {
            let _ = f1_xact(
                5,
                &[io.p0, ptr::null_mut()],
                &[u64::from(io.u32_0)],
                XLTW_INSERT_INDEX_UNIQUE,
            )?;
        }
        30 => io.b0 = unsafe { sift_tbl_check_publication(io.p0) },
        _ => {}
    }
    Ok(())
}
