//! Direct Rust replacement for `src/host_pg/table_f2_am_pg.c`.

use crate::common::CSiftTblF2Bulk;
use sift_pg_core::sys::runtime::spool::{
    sift_spool_close, sift_spool_len, sift_spool_pool, sift_spool_read, sift_spool_rewind,
    sift_spool_seek, sift_spool_write,
};
mod ops;
pub use crate::leaf::am::ops::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::{BLCKSZ, FROZEN_XID};
use sift_host::SiftError;

use crate::am::vm_recycle::sift_tbl_vm_recycle_drop_rel;
use crate::am::wal::check_publication_res;
use crate::cd::foreign::sift_col_delta_foreign_forget;
use crate::common::{INVALID_BLOCK_NUMBER, SNAPSHOT_ANY};
use crate::f2::api_cache::sift_f2_gcache_forget;
use crate::f2::api_slot_vac::sift_vac_runs_finish_rs;
use crate::f2::defaults_paths::sift_rs_tbl_f2_check_ncols;

use crate::f2::vac_dml_scan::{
    CStrayRange, CVacItemMeta, CVacSpoolIo, sift_rs_f2_bound_key_inc, sift_rs_f2_val_bmp_clear,
    sift_rs_f2_val_bmp_free, sift_rs_f2_val_bmp_mark, sift_rs_f2_val_bmp_new,
    sift_rs_f2_val_bmp_test,
};
use crate::host::{
    collect_range_inner, sift_del_route, sift_del_route_finish, sift_f2_forget_file,
    sift_fsm_cache_discard_rel, sift_l0_lock_range, sift_mem_budget_bytes, sift_mem_maint_kb,
    sift_part_lock_release, sift_r3_stage_discard, sift_r3_stage_flush,
    sift_r3_stage_flush_with_deletes, sift_shm_manifest_invalidate, sift_tbl_vm_fractions,
    sift_tbl_vm_lease_release, sift_xact_touch, sift_xact_track_file, store_open_impl,
};
use crate::leaf::CSiftF2PgIo;
use crate::leaf::FIRST_NORMAL_XID;
use crate::leaf::SIFT_TBL_ROWS_PER_VBLOCK;
use crate::leaf::c_op;
use crate::leaf::sift_f2_pg_point;
use crate::leaf::sift_f2_pg_slot_tid;
use crate::leaf::sift_f2_pg_xid_flags;
use crate::lock::tier1::sift_tbl_rowlock_drop_rel;
use crate::row::orch::{sift_row_state_at, sift_row_version_at};
use crate::types::{CPendDelRec, CSiftPartitionEntry, CSiftSourcePage};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::c::sift_host_free;
use sift_pg_core::sys::shm::tbl_vac_runs::sift_rs_vac_key_cmp;

const SIFT_TBL_PROGRESS_ROWS: i64 = 4096;
use crate::common::SIFT_PART_CHANGE;
use crate::types::RELPERSISTENCE_TEMP;
use sift_pg_base::abi::consts::{EXCLUSIVE_LOCK as PG_EXCLUSIVE_LOCK, SIFT_BUDGET_MAINT_MEM};
use sift_pg_base::abi::consts_shared::SIFT_FORMAT2_MAJOR;
const SIFT_COMPACT_STRAY_BYTES: u64 = 16384;
use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;

use crate::leaf::dml::sift_tbl_f2_tid_reset;
use crate::leaf::scan::sift_tbl_f2_scan_judge_alive;
use crate::leaf::scan::sift_tbl_f2_scan_location;
use crate::leaf::scan::sift_tbl_f2_scan_row_alive;
use crate::leaf::scan::sift_tbl_f2_scan_saw_col_delta;

#[repr(C)]
#[derive(Copy, Clone)]
struct DeadVer {
    key: [u8; SIFT_BOUND_BYTES],
    rec: CPendDelRec,
}

struct RewriteState {
    _old: *mut c_void,
    oldest: u32,
    bulk: CSiftTblF2Bulk,
    hide: Vec<u32>,
    dead: Vec<DeadVer>,
    maxdead: usize,
    live: f64,
    vacuumed: f64,
    recently_dead: f64,
}

pub fn dml_blcksz() -> c_int {
    BLCKSZ as c_int
}

unsafe fn forget_file(rel: *mut HostRel) {
    let sloc = crate::leaf::rel_locator(rel);
    unsafe {
        sift_f2_forget_file(rel);
        sift_f2_gcache_forget(&sloc);
        sift_col_delta_foreign_forget(&sloc);
        sift_tbl_vm_recycle_drop_rel(&sloc);
    }
}

pub unsafe fn am_set_new_filelocator_try(
    rel: *mut HostRel,
    nl: *const c_void,
    pers: c_char,
    fx: *mut u32,
    mm: *mut u32,
) -> Result<(), sift_host::SiftError> {
    let natts = unsafe { crate::leaf::aux::def_natts(rel) };
    let mut live = 0;
    for a in 1..=natts {
        let mut io = CSiftF2PgIo {
            p0: rel.cast(),
            a: a as u32,
            ..Default::default()
        };
        c_op(32, &mut io)?;
        if (io.u0 & (1 << 4)) == 0 {
            live += 1;
        }
    }
    unsafe { sift_rs_tbl_f2_check_ncols(rel, live) }?;
    let _ = unsafe { check_publication_res(rel)? };
    sift_xact_touch();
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
    unsafe { sift_r3_stage_flush_with_deletes(rel) }?;
    unsafe { sift_r3_stage_discard(rel) }?;
    unsafe { sift_fsm_cache_discard_rel(rel) };
    let sloc = crate::leaf::rel_locator(rel);
    unsafe {
        sift_shm_manifest_invalidate(&sloc);
        sift_xact_track_file(nl.cast());
    }
    if pers != RELPERSISTENCE_TEMP as c_char {
        let mut init_io = CSiftF2PgIo {
            cp0: nl,
            a: pers as u8 as u32,
            ..Default::default()
        };
        c_op(2, &mut init_io)?;
    }
    Ok(())
}

pub unsafe fn am_truncate_try(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    unsafe { forget_file(rel) };
    let sloc = crate::leaf::rel_locator(rel);
    unsafe { sift_tbl_rowlock_drop_rel(&sloc) };
    c_op(
        3,
        &mut CSiftF2PgIo {
            p0: rel.cast(),
            ..Default::default()
        },
    )?;
    c_op(
        2,
        &mut CSiftF2PgIo {
            p0: rel.cast(),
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
            p0: rel.cast(),
            ..Default::default()
        },
    )?;
    Ok(())
}

pub unsafe fn am_copy_data_try(
    rel: *mut HostRel,
    nl: *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_stage_flush_with_deletes(rel) }?;
    unsafe { forget_file(rel) };
    c_op(
        5,
        &mut CSiftF2PgIo {
            p0: rel.cast(),
            cp0: nl,
            ..Default::default()
        },
    )?;
    Ok(())
}

pub unsafe fn am_estimate_size_try(
    rel: *mut HostRel,
    aw: *mut i32,
    pg: *mut u32,
    tp: *mut f64,
    av: *mut f64,
) -> Result<(), sift_host::SiftError> {
    let (mut u1, mut u2) = (0u32, 0u32);
    unsafe { sift_tbl_vm_fractions(rel, 0, &mut u1, &mut u2, av) };
    let mut io = CSiftF2PgIo {
        p0: rel.cast(),
        p1: aw.cast(),
        ..Default::default()
    };
    c_op(6, &mut io)?;
    let nblks = io.a;
    let mut rows = 0u64;
    if nblks > 0 {
        let m = crate::leaf::read_col_meta(rel)?;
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let rel = r.bulk.rel;
        sift_r3_stage_flush(rel)?;
        r.dead.sort_by(|a, b| a.key.cmp(&b.key));
        let mut hi = r.dead[r.dead.len() - 1].key;
        sift_rs_f2_bound_key_inc(hi.as_mut_ptr());
        let meta = crate::leaf::read_col_meta(rel)?;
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
            crate::leaf::check_interrupts()?;
            while m + 1 < mr.len() && mr[m + 1].key_lo <= r.dead[i].key {
                m += 1;
            }
            recs.clear();
            let mut j = i;
            while j < r.dead.len() && (m + 1 >= mr.len() || r.dead[j].key < mr[m + 1].key_lo) {
                recs.push(r.dead[j].rec);
                j += 1;
            }
            let mut e: CSiftPartitionEntry = zeroed();
            let next_lo = if m + 1 < mr.len() {
                mr[m + 1].key_lo.as_ptr()
            } else {
                ptr::null()
            };
            let _ok = sift_l0_lock_range(
                rel,
                mr[m].part_id,
                mr[m].key_lo.as_ptr(),
                next_lo,
                ptr::from_mut(&mut e).cast(),
            );
            let spec = ptr::from_ref(&(*r.bulk.store).spec);
            let bsl = sift_del_route(
                rel,
                e.part_id,
                e.key_lo.as_ptr(),
                recs.as_ptr(),
                recs.len() as c_int,
                spec,
            );

            sift_part_lock_release(rel, e.part_id as u32, SIFT_PART_CHANGE, PG_EXCLUSIVE_LOCK);
            sift_del_route_finish(rel, e.part_id, e.key_lo.as_ptr(), spec, bsl);

            i = j;
        }
        r.recently_dead += r.dead.len() as f64;
        r.dead.clear();
        Ok(())
    }
}

fn rw_put_ver(
    r: &mut RewriteState,
    sl: *mut sift_abi::HostSlot,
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
    unsafe {
        crate::leaf::dml::dml_bulk_add_try(
            ptr::from_mut(&mut r.bulk).cast(),
            sl,
            xmin_arg,
            cmin_arg,
            ptr::from_mut(&mut tid).cast(),
            key.as_mut_ptr(),
        )
    }?;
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

pub(super) fn scan_next_slot(
    sc: *mut sift_abi::HostScan,
    sl: *mut sift_abi::HostSlot,
) -> Result<bool, SiftError> {
    let mut nxt = CSiftF2PgIo {
        p1: sc.cast(),
        p2: sl.cast(),
        ..Default::default()
    };
    c_op(13, &mut nxt)?;
    if !nxt.b0 {
        return Ok(false);
    }
    crate::leaf::check_interrupts()?;
    Ok(true)
}

fn rw_run(ot: *mut c_void, nt: *mut c_void, ox: u32, v2: bool) -> Result<RewriteState, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4).min(MAX_ALLOC_SIZE);
        let mut r = RewriteState {
            _old: ot,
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
        let s_nt = store_open_impl(nt.cast())?;
        let s_ot = store_open_impl(ot.cast())?;
        crate::leaf::ddl::ddl_adopt_layout_try(nt, s_nt.cast(), s_ot.cast())?;

        crate::leaf::dml::dml_bulk_begin_try(ptr::from_mut(&mut r.bulk).cast(), nt.cast())?;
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
            while scan_next_slot(sc.cast(), sl.cast())? {
                if v2 {
                    let loc = sift_tbl_f2_scan_location(sc.cast());
                    let tid = sift_f2_pg_slot_tid(sl.cast());
                    let rs = sift_row_state_at(ot.cast(), tid, ptr::from_ref(&loc).cast());
                    let xm_fl = if rs.xmax != 0 {
                        sift_f2_pg_xid_flags(rs.xmax)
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
                    crate::leaf::d2_op(7, &mut sa_io)?;
                    let mut ins = sift_row_version_at(
                        ot.cast(),
                        tid,
                        sa_io.p1.cast(),
                        ptr::from_ref(&loc).cast(),
                        rs,
                    );
                    rw_put_ver(&mut r, sl.cast(), ins.xmin, ins.cmin, xm, rs.cmax)?;
                    r.hide.clear();
                    if xm != 0 {
                        r.hide.push(xm);
                    }
                    let mut ccid = 0u32;
                    loop {
                        let ins_cur = (sift_f2_pg_xid_flags(ins.xmin) & 1) != 0;
                        let rs_cur = (sift_f2_pg_xid_flags(rs.xmin) & 1) != 0;
                        let more = if ins_cur {
                            !rs_cur || ins.cmin > rs.cmin
                        } else {
                            !rw_same_xact(ins.xmin, rs.xmin)? && !rw_seen_all(r.oldest, ins.xmin)?
                        };
                        if !more {
                            break;
                        }
                        let rep = ins;
                        if (sift_f2_pg_xid_flags(rep.xmin) & 1) != 0 {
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
                        ins = sift_row_version_at(
                            ot.cast(),
                            tid,
                            sn.cast(),
                            ptr::from_ref(&loc).cast(),
                            rs,
                        );
                        rw_put_ver(
                            &mut r,
                            before.cast(),
                            ins.xmin,
                            ins.cmin,
                            rep.xmin,
                            rep.cmin,
                        )?;
                        sift_pg_base::guard::free_opt(sn);
                    }
                } else {
                    let mut sa = CSiftF2PgIo {
                        p0: ot,
                        p1: sl,
                        ..Default::default()
                    };
                    c_op(16, &mut sa)?;
                    let (xm, cm) = if sa.b0 { (sa.c, sa.u0 as u32) } else { (0, 0) };
                    rw_put_ver(&mut r, sl.cast(), sa.a, sa.b, xm, cm)?;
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
        sift_pg_base::guard::free_opt(owned_sd);
        scan_res?;
        if !r.dead.is_empty() {
            rw_write_dels(&mut r)?;
        }
        crate::leaf::dml::dml_bulk_end_try(ptr::from_mut(&mut r.bulk).cast())?;
        Ok(r)
    }
}
