use crate::abi::consts::EXCLUSIVE_LOCK;
use crate::dml::c_prims::{
    CSiftColVerSum, col_off, dir_off, mcxt_create_small, mcxt_delete, mcxt_reg_cb, ptr_at, rd_at,
    rel_off, scan_off, sift_key_from_tid, sift_key_to_tid, wr_at,
};
use crate::dml::common::REL_TGT_BLK;
use crate::dml::core::{
    append_rs, fetch_lazy_rs, fetch_row_impl, fetch_tuple_rs, free_row_rs, rec_flag_rs, refresh_rs,
    st_opts, store_tuple_free_rs,
};
use crate::dml::core_orch::{CF1CoreOp, sift_f1_tbl_cache_exit_cb, sift_f1_tbl_cache_xact_cb};
use crate::dml::gcache::sift_rs_f1_gcache_drop;
use crate::dml::gscan_exec::fetch_trim_rs;
use crate::dml::leaf::{SIFT_TBL_OPT_HOT_UPDATE, key_tid};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::seg_layout::seg_is_unfrozen;
use crate::dml::vac_exec::auto_defrag_tick_rs;
use crate::host::{sift_cache_register, sift_shm_register_before_exit, sift_xact_callback};
use crate::pg::externs::heap_free_minimal_tuple;
use crate::store::types::CSiftSegEntry;
use crate::table::am::leaf::detoast_slot_tuple_rs;
use crate::table::am::opts::{f1_opt_bool_rs, f1_opts_load_rs};
use crate::table::am::wal::{sift_tbl_check_publication, sift_tbl_log_change};
use crate::table::common::pg_alloc_in;
use crate::table::f2::leaf::{Q_REL_OID, tbl_q};
use crate::tomb::entry::sift_tomb_sync;
use crate::tomb::runtime::sift_tomb_xact_end;
use crate::tomb::tomb::CSiftTomb;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
const XLTW_DELETE: i64 = 3;
const XLTW_LOCK: i64 = 4;
const XLTW_INSERT_INDEX_UNIQUE: i64 = 1;
const REL_TOMB_SPILL: usize = 72;
unsafe extern "C" {
    static sift_f1_tbl_cache_kind: c_void;
}
pub(crate) fn core_op_impl(op: c_int, io: &mut CF1CoreOp) -> Result<(), SiftError> {
    match op {
        1 => mcxt_delete(io.p0.cast())?,
        2 => {
            fetch_trim_rs(io.p0.cast())?;
            let tomb_ptr = unsafe { ptr_at(io.p0.cast(), rel_off::TOMB) };
            unsafe { sift_tomb_xact_end(tomb_ptr.cast()) };
        }
        3 => unsafe { wr_at::<bool>(io.p0, rel_off::INVALID, true) },
        4 => {
            let a = crate::table::f2::leaf_fast::table_cache(io.p0.cast())?;
            io.b0 = a.is_f1 != 0;
            io.u32_0 = a.id as u32;
            io.u32_1 = a.number as u32;
            io.b1 = a.cached != 0;
        }
        5 => unsafe {
            sift_xact_callback(Some(sift_f1_tbl_cache_xact_cb), ptr::null_mut());
            sift_shm_register_before_exit(sift_f1_tbl_cache_exit_cb, 0);
            sift_cache_register((&raw const sift_f1_tbl_cache_kind).cast());
        },
        6 => {
            let cxt = crate::table::f2::pg::cache_context()?;
            let st = pg_alloc_in(cxt.cast(), 544, true)?;
            mcxt_reg_cb(cxt.cast(), sift_rs_f1_gcache_drop, st.cast())?;
            let dir = pg_alloc_in(cxt.cast(), dir_off::SEGS, true)?;
            unsafe {
                wr_at::<u32>(st, rel_off::RELID, io.u32_0);
                wr_at::<u32>(st, rel_off::RELNUMBER, io.u32_1);
                wr_at(st, rel_off::CXT, cxt);
                wr_at::<u32>(st, REL_TGT_BLK, INVALID_BLOCK_NUMBER);
                wr_at(st, rel_off::DIR, dir);
            }
            let (tomb_ptr, dir_slot) =
                unsafe { (ptr_at(st, rel_off::TOMB), ptr_at(st, rel_off::DIR)) };
            crate::table::f2::pg::tomb_init(tomb_ptr.cast(), cxt, dir_slot.cast())?;
            unsafe { wr_at::<bool>(st, REL_TOMB_SPILL, true) };
            let opts = f1_opts_load_rs(io.u32_0, cxt.cast())?;
            unsafe { wr_at(st, rel_off::OPTS, opts) };
            io.p1 = st.cast();
            io.p2 = cxt.cast();
        }
        7 => {
            refresh_rs(io.p0.cast(), io.p1.cast())?;
            let tomb_ptr = unsafe { ptr_at(io.p1.cast(), rel_off::TOMB) };
            unsafe { sift_tomb_sync(io.p0.cast(), tomb_ptr.cast()) };
        }
        8 => {
            let tid = key_tid(io.u64_0);
            let rv = unsafe { &mut *io.p2.cast::<CSiftTblRowVer>() };
            io.b1 = fetch_row_impl(io.p0.cast(), io.p1.cast(), tid, rv, io.b0)?;
        }
        9 => free_row_rs(unsafe { &mut *io.p0.cast::<CSiftTblRowVer>() }),
        10 => {
            let r = io.p1;
            let dir = io.p2;
            let cxt = io.p3;
            let d_n = unsafe { rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize };
            let d_segs: *const CSiftSegEntry = unsafe { ptr_at(dir.cast(), dir_off::SEGS).cast() };
            let r_dir: *mut c_void = unsafe { rd_at(r, rel_off::DIR) };
            let r_n = unsafe { rd_at::<c_int>(r_dir, dir_off::NSEGS).max(0) as usize };
            let r_segs: *const CSiftSegEntry =
                unsafe { ptr_at(r_dir.cast(), dir_off::SEGS).cast() };
            let mut n = 0usize;
            for s in unsafe { sift_pg_base::guard::opt_slice(d_segs, d_n) } {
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
            for (i, s) in unsafe { sift_pg_base::guard::opt_slice(d_segs, d_n) }
                .iter()
                .enumerate()
            {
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
            for (k, s) in unsafe { sift_pg_base::guard::opt_slice(r_segs, r_n) }
                .iter()
                .enumerate()
            {
                unsafe { *live.add(d_n + k) = s.generation };
            }
            io.i0 = n as i32;
            io.i1 = nl as i32;
            io.p0 = ent.cast();
            io.p1 = gens.cast();
            io.p2 = live.cast();
        }
        11 => {
            let tmp = mcxt_create_small(ptr::null_mut(), c"sift_table versions")?;
            let ent = unsafe { io.p1.cast::<CSiftSegEntry>().add(io.i0 as usize) };
            let res = (|| -> Result<(u32, *mut c_void, *mut c_void), SiftError> {
                let seg = crate::dml::stor_direct::cseg_open(io.p0.cast(), ent.cast(), tmp)?;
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
                        let sb = crate::table::f2::pg::unit_sb(seg.cast(), u)?;
                        crate::dml::stor_direct::cseg_ver_sum(
                            seg,
                            unsafe { sums.add(u as usize).cast() },
                            u64::from(u),
                        )?;
                        unsafe { *sbs.add(u as usize) = sb };
                    }
                    Ok((nsb, sbs.cast(), sums.cast()))
                })();
                let _ = crate::dml::stor_direct::cseg_close(seg);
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
                crate::dml::stor_direct::cseg_close(io.p1.cast())?;
            }
            let ent = unsafe { io.p2.cast::<CSiftSegEntry>().add(io.i0 as usize) };
            io.p1 =
                crate::dml::stor_direct::cseg_open(io.p0.cast(), ent.cast(), io.p3.cast())?.cast();
        }
        13 => {
            let sbdir: *const u8 = unsafe { rd_at(io.p0, col_off::SEG_SBDIR) };
            io.u32_1 = unsafe { rd_at(sbdir.add(io.u32_0 as usize * col_off::SBDIR_ELEM), 4) };
        }
        14 => {
            let _ = crate::dml::stor_direct::cseg_ver_unit(
                io.p0.cast(),
                io.p1.cast(),
                io.p2.cast(),
                u64::from(io.u32_0),
            )?;
        }
        15 => {
            io.b0 = crate::dml::stor_direct::cseg_page_rows(
                io.p0.cast(),
                io.p1.cast(),
                io.u32_0,
                io.u32_1,
            )?;
        }
        16 => auto_defrag_tick_rs(io.p0.cast(), io.p1.cast())?,
        17 => {
            crate::table::f2::pg::lock_tuple(io.p0.cast(), io.p2.cast(), EXCLUSIVE_LOCK)?;
            refresh_rs(io.p0.cast(), io.p1.cast())?;
            let tomb_ptr = unsafe { ptr_at(io.p1.cast(), rel_off::TOMB) };
            unsafe { sift_tomb_sync(io.p0.cast(), tomb_ptr.cast()) };
            let tid = unsafe { *io.p2.cast::<CItemPointerData>() };
            let rv = unsafe { &mut *io.p3.cast::<CSiftTblRowVer>() };
            io.b1 = fetch_lazy_rs(io.p0.cast(), io.p1.cast(), tid, rv)?;
            if !io.b1 {
                crate::table::f2::pg::unlock_tuple(io.p0.cast(), io.p2.cast(), EXCLUSIVE_LOCK)?;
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
            crate::table::f2::pg::unlock_tuple(io.p0.cast(), io.p1.cast(), EXCLUSIVE_LOCK)?;
        }
        20 => unsafe {
            sift_key_to_tid(io.u64_0, io.p0.cast());
        },
        21 => {
            unsafe { wr_at::<u32>(io.p2, 8, io.u32_0) };
            crate::table::f2::pg::wait_xact(
                io.p0.cast(),
                io.p1.cast(),
                io.u32_0,
                (if io.b0 { XLTW_LOCK } else { XLTW_DELETE }) as i32,
            )?;
        }
        22 => {
            let tid = unsafe { *io.p2.cast::<CItemPointerData>() };
            let rv = unsafe { &mut *io.p3.cast::<CSiftTblRowVer>() };
            let xid = crate::table::f2::pg::current_xid()? as u64;
            let succ = if io.b0 {
                crate::table::f2::leaf_fast::moved_key()?
            } else {
                0
            };
            let tomb_log = unsafe { ptr_at(io.p1.cast(), rel_off::TOMB) };
            crate::table::f2::pg::tomb_append(
                io.p0.cast(),
                tomb_log.cast(),
                unsafe { sift_key_from_tid(&tid) },
                xid as u32,
                io.u32_0,
                0,
                succ,
                io.i0,
            )?;
            crate::table::f2::pg::check_conflict(
                io.p0.cast(),
                ptr::null_mut(),
                INVALID_BLOCK_NUMBER,
            )?;
            if io.b1 {
                fetch_tuple_rs(io.p0.cast(), io.p1.cast(), tid, rv)?;
                unsafe { sift_tbl_log_change(io.p0.cast(), io.i1, ptr::null_mut(), rv.tuple) };
            }
            crate::table::f2::pg::count_delete(io.p0.cast())?;
        }
        23 => {
            let old = key_tid(io.u64_0);
            let rv = unsafe { &mut *io.p3.cast::<CSiftTblRowVer>() };
            let (mt, fm) = detoast_slot_tuple_rs(io.p0.cast(), io.p2.cast())?;
            let want_hot = f1_opt_bool_rs(st_opts(io.p1.cast()), SIFT_TBL_OPT_HOT_UPDATE);
            let mut hot = false;
            if want_hot {
                let probe = crate::table::f2::pg::hot_attrs(io.p0.cast())?;
                if probe.ok {
                    fetch_tuple_rs(io.p0.cast(), io.p1.cast(), old, rv)?;
                    hot = crate::table::f2::tuple::hot_unchanged(
                        io.p0.cast(),
                        probe.attrs.cast(),
                        rv.tuple.cast(),
                        mt.cast(),
                    )? != 0;
                }
            }
            let xid = crate::table::f2::pg::current_xid()?;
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
                io.p0.cast(),
                io.p1.cast(),
                mt,
                xid,
                io.u32_0,
                0,
                &mut new_tid,
                (&raw mut upd).cast(),
            );
            if app_res.is_err() {
                if fm {
                    unsafe { heap_free_minimal_tuple(mt.cast()) };
                }
                return app_res;
            }
            let relid = tbl_q(Q_REL_OID, io.p0, ptr::null(), 0) as u32;
            unsafe {
                wr_at(io.p2, scan_off::slot_tid(), new_tid);
                wr_at(io.p2, scan_off::slot_table_oid(), relid);
            }
            if io.b0 {
                fetch_tuple_rs(io.p0.cast(), io.p1.cast(), old, rv)?;
                unsafe { sift_tbl_log_change(io.p0.cast(), io.i1, mt.cast(), rv.tuple) };
            }
            if fm {
                unsafe { heap_free_minimal_tuple(mt.cast()) };
            }
            crate::table::f2::pg::check_conflict(
                io.p0.cast(),
                ptr::null_mut(),
                INVALID_BLOCK_NUMBER,
            )?;
            crate::table::f2::pg::count_update(io.p0.cast(), hot, false)?;
            io.b0 = hot;
        }
        25 => unsafe { wr_at::<bool>(io.p0, 16, io.b0) },
        26 => {
            io.i0 = crate::table::f2::leaf_fast::follow_update(io.p0, io.p1)? as i32;
        }
        27 => {
            let tid = unsafe { *io.p2.cast::<CItemPointerData>() };
            let rv = unsafe {
                &mut *(core::ptr::with_exposed_provenance_mut::<CSiftTblRowVer>(io.u64_0 as usize))
            };
            if io.b0 {
                let xid = crate::table::f2::pg::current_xid()? as u64;
                let tomb_log = unsafe { ptr_at(io.p1.cast(), rel_off::TOMB) };
                crate::table::f2::pg::tomb_append(
                    io.p0.cast(),
                    tomb_log.cast(),
                    unsafe { sift_key_from_tid(&tid) },
                    xid as u32,
                    io.u32_0,
                    0,
                    0,
                    io.i0,
                )?;
            }
            crate::table::f2::pg::unlock_tuple(io.p0.cast(), io.p2.cast(), EXCLUSIVE_LOCK)?;
            fetch_tuple_rs(io.p0.cast(), io.p1.cast(), tid, rv)?;
            store_tuple_free_rs(io.p3.cast(), rv.tuple.cast())?;
            rv.tuple = ptr::null_mut();
        }
        28 => {
            let tid_p =
                unsafe { ptr_at(io.p2.cast(), scan_off::slot_tid()).cast::<CItemPointerData>() };
            let tid_u64 = unsafe { sift_key_from_tid(tid_p) };
            rec_flag_rs(
                io.p0.cast(),
                io.p1,
                key_tid(tid_u64),
                io.u32_0 as u16,
                io.u32_1 as u16,
            )?;
            if !io.b0 {
                crate::table::f2::pg::count_delete(io.p0.cast())?;
            } else if unsafe { sift_tbl_check_publication(io.p0.cast()) } {
                let (mt, fm) = detoast_slot_tuple_rs(io.p0.cast(), io.p2.cast())?;
                unsafe { sift_tbl_log_change(io.p0.cast(), io.i0, mt.cast(), ptr::null_mut()) };
                if fm {
                    unsafe { heap_free_minimal_tuple(mt.cast()) };
                }
            }
        }
        29 => {
            crate::table::f2::pg::wait_xact(
                io.p0.cast(),
                ptr::null_mut(),
                io.u32_0,
                XLTW_INSERT_INDEX_UNIQUE as i32,
            )?;
        }
        30 => io.b0 = unsafe { sift_tbl_check_publication(io.p0.cast()) },
        _ => {}
    }
    Ok(())
}
