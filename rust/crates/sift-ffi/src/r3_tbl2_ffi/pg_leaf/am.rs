//! Direct Rust replacement for `src/host_pg/table_f2_am_pg.c`.

#[path = "am_ops.rs"]
mod ops;
pub(crate) use ops::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::{BLCKSZ, FROZEN_XID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftPartitionEntry};
use sift_host::SiftError;
use sift_shm::RelFileLocator;

use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::fsm_rt_release::sift_fsm_cache_discard_rel;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftSourcePage;
use crate::f2_fsm_manifest_ffi::mf_rt_read::collect_range_inner;
use crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_col_meta_read_try;
use crate::f2_storage::store::store_open_impl;
use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::f2d_storage_ffi::abi_structs::{CSiftF2Store, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::ffi_guard;
use crate::flip4_table_f2::cd_foreign::sift_col_delta_foreign_forget;
use crate::flip4_table_f2::tbl_wal::check_publication_res;
use crate::flip4_table_f2::vm_recycle::sift_tbl_vm_recycle_drop_rel;
use crate::guard::host_try;
use crate::r3_core_ffi::dispatch::sift_xact_touch;
use crate::r3_core_ffi::memtrack::{sift_mem_budget_bytes, sift_mem_maint_kb};
use crate::r3_core_ffi::ops_inspect::sift_xact_track_file;
use crate::r3_core_ffi::part_lock::sift_part_lock_release;
use crate::r3_f2_gp_ffi::build_ffi::build::sift_f2_forget_file;
use crate::r3_f2_gp_ffi::del_ops_ffi::route_slab::{sift_del_route, sift_del_route_finish};
use crate::r3_f2_gp_ffi::l0_ffi::l0_api::sift_l0_lock_range;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::{
    sift_r3_stage_discard, sift_r3_stage_flush, sift_r3_stage_flush_with_deletes,
};
use crate::r3_tbl2_ffi::lock_tier1::sift_tbl_rowlock_drop_rel;
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, FIRST_NORMAL_XID, SIFT_TBL_ROWS_PER_VBLOCK, c_op, sift_f2_pg_point,
    sift_f2_pg_rel_info, sift_f2_pg_slot_tid, sift_f2_pg_xid_flags,
};
use crate::r3_tbl2_ffi::tbl_ddl::sift_rs_tbl_f2_adopt_layout;
use crate::r3_tbl2_ffi::tbl_defaults_paths::sift_rs_tbl_f2_check_ncols;
use crate::r3_tbl2_ffi::tbl_dml::{
    sift_rs_tbl_f2_bulk_add, sift_rs_tbl_f2_bulk_begin, sift_rs_tbl_f2_bulk_end,
};
use crate::r3_tbl2_ffi::tbl_f2_api_cache::sift_f2_gcache_forget;
use crate::r3_tbl2_ffi::tbl_f2_api_slot_vac::sift_vac_runs_finish_rs;
use crate::r3_tbl2_ffi::tbl_page_sample::sift_rs_tbl_f2_nvblocks;
use crate::r3_tbl2_ffi::tbl_row_orch::{sift_row_state_at, sift_row_version_at};
use crate::r3_tbl2_ffi::tbl_scan::{
    sift_rs_tbl_f2_scan_set_snapshot, sift_rs_tbl_f2_scan_set_tidrange,
    sift_rs_tbl_f2_validate_window,
};
use crate::r3_tbl2_ffi::tbl_vac_dml_scan::{
    CStrayRange, CVacItemMeta, CVacSpoolIo, sift_rs_f2_bound_key_inc, sift_rs_f2_val_bmp_clear,
    sift_rs_f2_val_bmp_free, sift_rs_f2_val_bmp_mark, sift_rs_f2_val_bmp_new,
    sift_rs_f2_val_bmp_test,
};
use crate::r3_tbl2_ffi::{INVALID_BLOCK_NUMBER, SNAPSHOT_ANY};
use crate::tbc_rest_ffi::shm_manifest_epoch::sift_shm_manifest_invalidate;
use crate::tbc_rest_ffi::tbl_vac_runs::sift_rs_vac_key_cmp;
use crate::tbc_rest_ffi::tbl_vm_lease::{sift_tbl_vm_fractions, sift_tbl_vm_lease_release};

const SIFT_TBL_PROGRESS_ROWS: i64 = 4096;
const SIFT_PART_CHANGE: c_int = 20986;
const PG_EXCLUSIVE_LOCK: c_int = 7;
const SIFT_BUDGET_MAINT_MEM: c_int = 2;
const SIFT_FORMAT2_MAJOR: u32 = 2;
const RELPERSISTENCE_TEMP: c_char = b't' as c_char;
const SIFT_COMPACT_STRAY_BYTES: u64 = 16384;
const MAX_ALLOC_SIZE: usize = 0x3FFF_FFFF;

use crate::r3_tbl2_ffi::pg_leaf::dml::sift_tbl_f2_tid_reset;
use crate::r3_tbl2_ffi::pg_leaf::scan::{
    sift_tbl_f2_scan_judge_alive, sift_tbl_f2_scan_location, sift_tbl_f2_scan_row_alive,
    sift_tbl_f2_scan_saw_col_delta,
};

unsafe extern "C" {
    fn sift_spool_pool(pool: *mut c_void) -> *mut c_void;
    fn sift_spool_close(s: *mut c_void);
    fn sift_spool_rewind(s: *mut c_void);
    fn sift_spool_len(s: *mut c_void) -> u64;
    fn sift_spool_seek(s: *mut c_void, pos: u64);
    fn sift_spool_read(s: *mut c_void, dst: *mut c_void, len: usize);
    fn sift_spool_write(s: *mut c_void, src: *const c_void, len: usize);
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftTblF2Bulk {
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    stage: *mut c_void,
    nrows: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct DeadVer {
    key: [u8; SIFT_BOUND_BYTES],
    rec: CPendDelRec,
}

struct RewriteState {
    old: *mut c_void,
    oldest: u32,
    bulk: CSiftTblF2Bulk,
    hide: Vec<u32>,
    dead: Vec<DeadVer>,
    maxdead: usize,
    live: f64,
    vacuumed: f64,
    recently_dead: f64,
}

pub(crate) fn dml_blcksz() -> c_int {
    BLCKSZ as c_int
}

unsafe fn forget_file(rel: *mut c_void) {
    let sloc = crate::r3_tbl2_ffi::pg_leaf::rel_locator(rel);
    unsafe {
        sift_f2_forget_file(rel);
        sift_f2_gcache_forget(&sloc);
        sift_col_delta_foreign_forget(&sloc);
        sift_tbl_vm_recycle_drop_rel(&sloc);
    }
}

pub(crate) unsafe fn am_set_new_filelocator_try(
    rel: *mut c_void,
    nl: *const c_void,
    pers: c_char,
    fx: *mut u32,
    mm: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let natts = unsafe { crate::r3_tbl2_ffi::pg_leaf::aux::def_natts(rel) };
        let mut live = 0;
        for a in 1..=natts {
            let mut io = CSiftF2PgIo {
                p0: rel,
                a: a as u32,
                ..Default::default()
            };
            c_op(32, &mut io)?;
            if (io.u0 & (1 << 4)) == 0 {
                live += 1;
            }
        }
        host_try(|eb| unsafe { sift_rs_tbl_f2_check_ncols(rel, live, eb) })?;
        let _ = unsafe { check_publication_res(rel)? };
        unsafe { sift_xact_touch() };
        let mut io = CSiftF2PgIo {
            cp0: nl,
            a: pers as u8 as u32,
            ..Default::default()
        };
        c_op(1, &mut io)?;
        unsafe {
            *fx = io.a;
            *mm = io.b;
        }
        host_try(|eb| unsafe { sift_r3_stage_flush_with_deletes(rel, eb) })?;
        host_try(|eb| unsafe { sift_r3_stage_discard(rel, eb) })?;
        unsafe { sift_fsm_cache_discard_rel(rel) };
        let sloc = crate::r3_tbl2_ffi::pg_leaf::rel_locator(rel);
        unsafe { sift_shm_manifest_invalidate(&sloc) };
        unsafe { sift_xact_track_file(nl.cast()) };
        if pers != RELPERSISTENCE_TEMP {
            let mut init_io = CSiftF2PgIo {
                cp0: nl,
                a: pers as u8 as u32,
                ..Default::default()
            };
            c_op(2, &mut init_io)?;
        }
        Ok(())
    })
}

pub(crate) unsafe fn am_truncate_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { forget_file(rel) };
        let sloc = crate::r3_tbl2_ffi::pg_leaf::rel_locator(rel);
        unsafe { sift_tbl_rowlock_drop_rel(&sloc) };
        c_op(
            3,
            &mut CSiftF2PgIo {
                p0: rel,
                ..Default::default()
            },
        )?;
        c_op(
            2,
            &mut CSiftF2PgIo {
                p0: rel,
                ..Default::default()
            },
        )?;
        let store = store_open_impl(rel)?;
        unsafe {
            sift_tbl_f2_tid_reset(store.cast());
            sift_tbl_vm_lease_release(rel);
        }
        c_op(
            4,
            &mut CSiftF2PgIo {
                p0: rel,
                ..Default::default()
            },
        )?;
        Ok(())
    })
}

pub(crate) unsafe fn am_copy_data_try(
    rel: *mut c_void,
    nl: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        host_try(|eb| unsafe { sift_r3_stage_flush_with_deletes(rel, eb) })?;
        unsafe { forget_file(rel) };
        c_op(
            5,
            &mut CSiftF2PgIo {
                p0: rel,
                cp0: nl,
                ..Default::default()
            },
        )?;
        Ok(())
    })
}

pub(crate) unsafe fn am_estimate_size_try(
    rel: *mut c_void,
    aw: *mut i32,
    pg: *mut u32,
    tp: *mut f64,
    av: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (mut u1, mut u2) = (0u32, 0u32);
        unsafe { sift_tbl_vm_fractions(rel, 0, &mut u1, &mut u2, av) };
        let mut io = CSiftF2PgIo {
            p0: rel,
            p1: aw.cast(),
            ..Default::default()
        };
        c_op(6, &mut io)?;
        let nblks = io.a;
        let mut rows = 0u64;
        if nblks > 0 {
            let mut m = SiftColMetaPageData::default();
            host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut m, eb) })?;
            rows = m.total_rows.saturating_sub(m.total_dead);
            if m.total_rows == 0 && io.i0 > 0 {
                rows = io.i0 as u64;
            }
        }
        unsafe {
            *tp = rows as f64;
            *pg = if rows == 0 { 0 } else { nblks.max(1) };
        }
        Ok(())
    })
}

fn xid_precedes(a: u32, b: u32) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        a,
        b,
        ..Default::default()
    };
    c_op(7, &mut io)?;
    Ok(io.b0)
}

fn rw_seen_all(oldest: u32, x: u32) -> Result<bool, SiftError> {
    if x < FIRST_NORMAL_XID {
        return Ok(true);
    }
    xid_precedes(x, oldest)
}

fn rw_same_xact(a: u32, b: u32) -> Result<bool, SiftError> {
    if a == b {
        return Ok(true);
    }
    if a < FIRST_NORMAL_XID || b < FIRST_NORMAL_XID {
        return Ok(false);
    }
    let mut io_a = CSiftF2PgIo {
        a,
        ..Default::default()
    };
    let mut io_b = CSiftF2PgIo {
        a: b,
        ..Default::default()
    };
    c_op(8, &mut io_a)?;
    c_op(8, &mut io_b)?;
    Ok(io_a.a == io_b.a)
}

fn rw_write_dels(r: &mut RewriteState) -> Result<(), SiftError> {
    let rel = r.bulk.rel;
    host_try(|eb| unsafe { sift_r3_stage_flush(rel, eb) })?;
    r.dead.sort_by(|a, b| a.key.cmp(&b.key));
    let mut hi = r.dead[r.dead.len() - 1].key;
    unsafe { sift_rs_f2_bound_key_inc(hi.as_mut_ptr()) };
    let mut meta = SiftColMetaPageData::default();
    host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut meta, eb) })?;
    let (mr, _) = if meta.partdir_root_blk == INVALID_BLOCK_NUMBER {
        (Vec::new(), 0)
    } else {
        collect_range_inner(
            rel,
            meta.partdir_root_blk,
            meta.partdir_level as u16,
            Some(&r.dead[0].key),
            Some(&hi),
            false,
        )?
    };
    let mut recs: Vec<CPendDelRec> = Vec::with_capacity(r.dead.len());
    let mut i = 0;
    let mut m = 0;
    while i < r.dead.len() {
        host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
        while m + 1 < mr.len() && mr[m + 1].key_lo <= r.dead[i].key {
            m += 1;
        }
        recs.clear();
        let mut j = i;
        while j < r.dead.len() && (m + 1 >= mr.len() || r.dead[j].key < mr[m + 1].key_lo) {
            recs.push(r.dead[j].rec);
            j += 1;
        }
        let mut e: CSiftPartitionEntry = unsafe { zeroed() };
        let next_lo = if m + 1 < mr.len() {
            mr[m + 1].key_lo.as_ptr()
        } else {
            ptr::null()
        };
        let _ok = unsafe {
            sift_l0_lock_range(
                rel,
                mr[m].part_id,
                mr[m].key_lo.as_ptr(),
                next_lo,
                ptr::from_mut(&mut e).cast(),
            )
        };
        let spec = ptr::from_ref(unsafe { &(*r.bulk.store).spec }).cast();
        let bsl = unsafe {
            sift_del_route(
                rel,
                e.part_id,
                e.key_lo.as_ptr(),
                recs.as_ptr().cast(),
                recs.len() as c_int,
                spec,
            )
        };
        unsafe {
            sift_part_lock_release(rel, e.part_id as u32, SIFT_PART_CHANGE, PG_EXCLUSIVE_LOCK);
            sift_del_route_finish(rel, e.part_id, e.key_lo.as_ptr(), spec, bsl);
        }
        i = j;
    }
    r.recently_dead += r.dead.len() as f64;
    r.dead.clear();
    Ok(())
}

fn rw_put_ver(
    r: &mut RewriteState,
    sl: *mut c_void,
    ins_xmin: u32,
    ins_cmin: u32,
    xmax: u32,
    cmax: u32,
) -> Result<(), SiftError> {
    let mut tid = CItemPointerData::default();
    let mut key = [0u8; SIFT_BOUND_BYTES];
    let fr = rw_seen_all(r.oldest, ins_xmin)?;
    let is_cur_ins = (unsafe { sift_f2_pg_xid_flags(ins_xmin) } & 1) != 0;
    let xmin_arg = if fr { FROZEN_XID } else { ins_xmin };
    let cmin_arg = if fr || !is_cur_ins { 0 } else { ins_cmin };
    host_try(|eb| unsafe {
        sift_rs_tbl_f2_bulk_add(
            ptr::from_mut(&mut r.bulk).cast(),
            sl,
            xmin_arg,
            cmin_arg,
            ptr::from_mut(&mut tid).cast(),
            key.as_mut_ptr(),
            eb,
        )
    })?;
    if xmax == 0 {
        r.live += 1.0;
        return Ok(());
    }
    if r.dead.len() == r.maxdead {
        rw_write_dels(r)?;
    }
    let packed =
        ((u64::from(tid.bi_hi) << 16 | u64::from(tid.bi_lo)) << 16) | u64::from(tid.ip_posid);
    let is_cur_del = (unsafe { sift_f2_pg_xid_flags(xmax) } & 1) != 0;
    r.dead.push(DeadVer {
        key,
        rec: CPendDelRec {
            tid: packed,
            xmax,
            cmax: if is_cur_del { cmax } else { 0 },
        },
    });
    Ok(())
}

pub(super) fn scan_next_slot(sc: *mut c_void, sl: *mut c_void) -> Result<bool, SiftError> {
    let mut nxt = CSiftF2PgIo {
        p1: sc,
        p2: sl,
        ..Default::default()
    };
    c_op(13, &mut nxt)?;
    if !nxt.b0 {
        return Ok(false);
    }
    host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
    Ok(true)
}

fn rw_run(ot: *mut c_void, nt: *mut c_void, ox: u32, v2: bool) -> Result<RewriteState, SiftError> {
    let budget = unsafe { sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4) }.min(MAX_ALLOC_SIZE);
    let mut r = RewriteState {
        old: ot,
        oldest: ox,
        bulk: CSiftTblF2Bulk {
            rel: ptr::null_mut(),
            store: ptr::null_mut(),
            stage: ptr::null_mut(),
            nrows: 0,
        },
        hide: Vec::new(),
        dead: Vec::new(),
        maxdead: (budget / size_of::<DeadVer>()).max(64),
        live: 0.0,
        vacuumed: 0.0,
        recently_dead: 0.0,
    };
    let s_nt = store_open_impl(nt)?;
    let s_ot = store_open_impl(ot)?;
    host_try(|eb| unsafe { sift_rs_tbl_f2_adopt_layout(nt, s_nt.cast(), s_ot.cast(), eb) })?;
    host_try(|eb| unsafe { sift_rs_tbl_f2_bulk_begin(ptr::from_mut(&mut r.bulk).cast(), nt, eb) })?;
    let mut sl_io = CSiftF2PgIo {
        p0: ot,
        ..Default::default()
    };
    c_op(10, &mut sl_io)?;
    let sl = sl_io.p1;
    let mut before = ptr::null_mut();
    if v2 {
        let mut b_io = CSiftF2PgIo {
            p0: ot,
            ..Default::default()
        };
        c_op(10, &mut b_io)?;
        before = b_io.p1;
    }
    let mut sc_io = CSiftF2PgIo {
        p0: ot,
        a: if v2 { 1 } else { 2 },
        ..Default::default()
    };
    c_op(12, &mut sc_io)?;
    let sc = sc_io.p2;
    let owned_sd = sc_io.p3;
    let scan_res = (|| -> Result<(), SiftError> {
        while scan_next_slot(sc, sl)? {
            if v2 {
                let loc = unsafe { sift_tbl_f2_scan_location(sc) };
                let tid = unsafe { sift_f2_pg_slot_tid(sl) };
                let rs = unsafe { sift_row_state_at(ot, tid, ptr::from_ref(&loc).cast()) };
                let xm_fl = if rs.xmax != 0 {
                    unsafe { sift_f2_pg_xid_flags(rs.xmax) }
                } else {
                    0
                };
                let xm = if rs.xmax != 0 && (xm_fl & 0b101) != 0 {
                    rs.xmax
                } else {
                    0
                };
                if xm != 0
                    && (rw_seen_all(r.oldest, xm)?
                        || (rw_same_xact(xm, rs.xmin)? && (xm_fl & 1) == 0))
                {
                    r.vacuumed += 1.0;
                    continue;
                }
                let mut sa_io = CSiftF2PgIo {
                    a: 4,
                    ..Default::default()
                };
                crate::r3_tbl2_ffi::pg_leaf::d2_op(7, &mut sa_io)?;
                let mut ins = unsafe {
                    sift_row_version_at(ot, tid, sa_io.p1, ptr::from_ref(&loc).cast(), rs)
                };
                rw_put_ver(&mut r, sl, ins.xmin, ins.cmin, xm, rs.cmax)?;
                r.hide.clear();
                if xm != 0 {
                    r.hide.push(xm);
                }
                let mut ccid = 0u32;
                loop {
                    let ins_cur = (unsafe { sift_f2_pg_xid_flags(ins.xmin) } & 1) != 0;
                    let rs_cur = (unsafe { sift_f2_pg_xid_flags(rs.xmin) } & 1) != 0;
                    let more = if ins_cur {
                        !rs_cur || ins.cmin > rs.cmin
                    } else {
                        !rw_same_xact(ins.xmin, rs.xmin)? && !rw_seen_all(r.oldest, ins.xmin)?
                    };
                    if !more {
                        break;
                    }
                    let rep = ins;
                    if (unsafe { sift_f2_pg_xid_flags(rep.xmin) } & 1) != 0 {
                        ccid = rep.cmin;
                    } else {
                        r.hide.push(rep.xmin);
                    }
                    let mut f_io = CSiftF2PgIo {
                        p0: ot,
                        p1: before,
                        cp0: r.hide.as_ptr().cast(),
                        a: r.hide.len() as u32,
                        b: r.oldest,
                        c: ccid,
                        u0: tid,
                        ..Default::default()
                    };
                    c_op(15, &mut f_io)?;
                    let sn = f_io.p2;
                    ins =
                        unsafe { sift_row_version_at(ot, tid, sn, ptr::from_ref(&loc).cast(), rs) };
                    rw_put_ver(&mut r, before, ins.xmin, ins.cmin, rep.xmin, rep.cmin)?;
                    if !sn.is_null() {
                        unsafe { sift_host_free(sn) };
                    }
                }
            } else {
                let mut sa = CSiftF2PgIo {
                    p0: ot,
                    p1: sl,
                    ..Default::default()
                };
                c_op(16, &mut sa)?;
                let (xm, cm) = if sa.b0 { (sa.c, sa.u0 as u32) } else { (0, 0) };
                rw_put_ver(&mut r, sl, sa.a, sa.b, xm, cm)?;
            }
        }
        Ok(())
    })();
    let _ = c_op(
        14,
        &mut CSiftF2PgIo {
            p1: sc,
            ..Default::default()
        },
    );
    if !before.is_null() {
        let _ = c_op(
            11,
            &mut CSiftF2PgIo {
                p1: before,
                ..Default::default()
            },
        );
    }
    let _ = c_op(
        11,
        &mut CSiftF2PgIo {
            p1: sl,
            ..Default::default()
        },
    );
    if !owned_sd.is_null() {
        unsafe { sift_host_free(owned_sd) };
    }
    scan_res?;
    if !r.dead.is_empty() {
        rw_write_dels(&mut r)?;
    }
    host_try(|eb| unsafe { sift_rs_tbl_f2_bulk_end(ptr::from_mut(&mut r.bulk).cast(), eb) })?;
    Ok(r)
}
