use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_base::zero::FromZeros;
mod ops;
use crate::am::vm_recycle::sift_tbl_vm_recycle_drop_rel;
use crate::am::wal::check_publication_res;
use crate::cd::foreign::sift_col_delta_foreign_forget;
use crate::common::{INVALID_BLOCK_NUMBER, SNAPSHOT_ANY};
use crate::common::{TABLE_ERR_FEATURE_NOT_SUPPORTED, raise_pg_err};
use crate::f2::api_cache::sift_f2_gcache_forget;
use crate::f2::defaults_paths::sift_rs_tbl_f2_check_ncols;
use crate::host::{
    manifest_invalidate, sift_del_route, sift_del_route_finish, sift_f2_forget_file, sift_fsm_cache_discard_rel,
    sift_l0_lock_range, sift_mem_budget_bytes, sift_mem_maint_kb, sift_r3_stage_discard, sift_r3_stage_flush,
    sift_r3_stage_flush_with_deletes, sift_tbl_vm_fractions, sift_tbl_vm_lease_release, sift_xact_touch,
    sift_xact_track_file, store_open_impl,
};
pub use crate::leaf::am::ops::*;
use crate::leaf::{
    CSiftF2PgIo, FIRST_NORMAL_XID, SIFT_TBL_ROWS_PER_VBLOCK, c_op, sift_f2_pg_point, sift_f2_pg_slot_tid,
    sift_f2_pg_xid_flags,
};
use crate::lock::tier1::sift_tbl_rowlock_forget_rel;
use crate::row::orch::{sift_row_state_at, sift_row_version_at};
use crate::types::{CPendDelRec, CSiftPartitionEntry};
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::{BLCKSZ, FROZEN_XID};
use sift_host::SiftError;
use sift_pg_base::c::sift_host_free;
use sift_table_am::vac_runs_engine::{F2ValidateBitmap, increment_bound_key};
const SIFT_TBL_PROGRESS_ROWS: i64 = 4096;
use crate::leaf::dml::sift_tbl_f2_tid_reset;
use crate::leaf::scan::{
    sift_tbl_f2_scan_judge_alive, sift_tbl_f2_scan_location, sift_tbl_f2_scan_row_alive, sift_tbl_f2_scan_saw_col_delta,
};
use crate::types::RELPERSISTENCE_TEMP;
use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::abi::consts_shared::SIFT_FORMAT2_MAJOR;
#[repr(C)]
#[derive(Copy, Clone)]
struct DeadVer {
    key: [u8; SIFT_BOUND_BYTES],
    rec: CPendDelRec,
}
struct RewriteState<'a> {
    rel: &'a HostRel,
    store: &'a crate::types::CSiftF2Store,
    oldest: u32,
    hide: Vec<u32>,
    dead: Vec<DeadVer>,
    maxdead: usize,
    counts: RewriteCounts,
}
#[derive(Default)]
struct RewriteCounts {
    live: f64,
    vacuumed: f64,
    recently_dead: f64,
}
unsafe fn forget_file(rel: &HostRel) {
    let sloc = crate::leaf::rel_locator(rel);
    unsafe {
        sift_f2_forget_file(rel.as_ptr());
        sift_f2_gcache_forget(sloc);
        sift_col_delta_foreign_forget(sloc);
        sift_tbl_vm_recycle_drop_rel(&sloc);
    }
}
pub unsafe fn am_set_new_filelocator_try(
    rel: &HostRel,
    nl: &CRelFileLocator,
    pers: c_char,
) -> Result<(u32, u32), SiftError> {
    if BLCKSZ != 8192 {
        return Err(raise_pg_err(
            TABLE_ERR_FEATURE_NOT_SUPPORTED,
            "sift_table needs BLCKSZ 8192",
            Some(&format!("This server has BLCKSZ {BLCKSZ}.")),
            Some("Use a PostgreSQL build with the default 8 kB block size."),
        ));
    }
    let natts = crate::leaf::aux::rel_natts(rel)?;
    let mut live = 0;
    for a in 1..=natts {
        let mut io = CSiftF2PgIo { p0: rel.as_ptr().cast(), a: a as u32, ..Default::default() };
        c_op(32, &mut io)?;
        if (io.u0 & (1 << 4)) == 0 {
            live += 1;
        }
    }
    sift_rs_tbl_f2_check_ncols(rel, live)?;
    check_publication_res(rel)?;
    sift_xact_touch();
    let mut io = CSiftF2PgIo { cp0: ptr::from_ref(nl).cast(), a: pers as u8 as u32, ..Default::default() };
    c_op(1, &mut io)?;
    unsafe { sift_r3_stage_flush_with_deletes(rel.as_ptr()) }?;
    unsafe { sift_r3_stage_discard(rel.as_ptr()) }?;
    sift_fsm_cache_discard_rel(rel);
    let sloc = crate::leaf::rel_locator(rel);
    unsafe {
        manifest_invalidate(&sloc)?;
        sift_xact_track_file(ptr::from_ref(nl).cast());
    }
    if pers != RELPERSISTENCE_TEMP as c_char {
        let mut init_io = CSiftF2PgIo { cp0: ptr::from_ref(nl).cast(), a: pers as u8 as u32, ..Default::default() };
        c_op(2, &mut init_io)?;
    }
    Ok((io.a, io.b))
}
pub unsafe fn am_truncate_try(rel: &HostRel) -> Result<(), sift_host::SiftError> {
    unsafe { forget_file(rel) };
    let sloc = crate::leaf::rel_locator(rel);
    sift_tbl_rowlock_forget_rel(&sloc)?;
    c_op(3, &mut CSiftF2PgIo { p0: rel.as_ptr().cast(), ..Default::default() })?;
    c_op(2, &mut CSiftF2PgIo { p0: rel.as_ptr().cast(), ..Default::default() })?;
    let store = store_open_impl(rel.as_ptr())?;
    unsafe {
        sift_tbl_f2_tid_reset(&*store);
        sift_tbl_vm_lease_release(rel.as_ptr());
    }
    c_op(4, &mut CSiftF2PgIo { p0: rel.as_ptr().cast(), ..Default::default() })?;
    Ok(())
}
pub unsafe fn am_copy_data_try(rel: &HostRel, nl: &CRelFileLocator) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_stage_flush_with_deletes(rel.as_ptr())?;
        forget_file(rel);
        c_op(5, &mut CSiftF2PgIo { p0: rel.as_ptr().cast(), cp0: ptr::from_ref(nl).cast(), ..Default::default() })?;
        Ok(())
    }
}
pub unsafe fn am_estimate_size_try(rel: &HostRel, widths: Option<&mut [i32]>) -> Result<(u32, f64, f64), SiftError> {
    let mut av = 0.0;
    let (mut u1, mut u2) = (0u32, 0u32);
    unsafe { sift_tbl_vm_fractions(rel.as_ptr(), 0, &mut u1, &mut u2, &mut av) };
    let mut io = CSiftF2PgIo {
        p0: rel.as_ptr().cast(),
        p1: widths.map_or(ptr::null_mut(), |a| a.as_mut_ptr().cast()),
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
    Ok((if rows == 0 { 0 } else { nblks.max(1) }, rows as f64, av))
}
fn rw_seen_all(oldest: u32, x: u32) -> bool {
    x < FIRST_NORMAL_XID || sift_abi::xid::xid_precedes(x, oldest)
}
fn rw_same_xact(a: u32, b: u32) -> Result<bool, SiftError> {
    if a == b {
        return Ok(true);
    }
    if a < FIRST_NORMAL_XID || b < FIRST_NORMAL_XID {
        return Ok(false);
    }
    let mut io_a = CSiftF2PgIo { a, ..Default::default() };
    let mut io_b = CSiftF2PgIo { a: b, ..Default::default() };
    c_op(8, &mut io_a)?;
    c_op(8, &mut io_b)?;
    Ok(io_a.a == io_b.a)
}
fn rw_write_dels(r: &mut RewriteState<'_>) -> Result<(), SiftError> {
    unsafe {
        let rel = r.rel.as_ptr();
        sift_r3_stage_flush(rel)?;
        sift_host::sort::sort_by(&mut r.dead[..], &mut |a, b| a.key.cmp(&b.key));
        let mut hi = r.dead[r.dead.len() - 1].key;
        increment_bound_key(&mut hi);
        let mr = crate::leaf::partitions(&*rel, Some(&r.dead[0].key), Some(&hi))?;
        let mut recs: Vec<CPendDelRec> = Vec::with_capacity(r.dead.len());
        let mut m = 0usize;
        let mut rest = r.dead.as_slice();
        while let Some(first) = rest.first() {
            crate::leaf::check_interrupts()?;
            m += mr[m + 1..].partition_point(|entry| entry.key_lo <= first.key);
            let split = if m + 1 < mr.len() { rest.partition_point(|d| d.key < mr[m + 1].key_lo) } else { rest.len() };
            recs.clear();
            recs.extend(rest[..split].iter().map(|d| d.rec));
            let mut e: CSiftPartitionEntry = FromZeros::new_zeroed();
            let next_lo = if m + 1 < mr.len() { mr[m + 1].key_lo.as_ptr() } else { ptr::null() };
            let _ok =
                sift_l0_lock_range(rel, mr[m].part_id, mr[m].key_lo.as_ptr(), next_lo, ptr::from_mut(&mut e).cast());
            let spec = ptr::from_ref(&r.store.spec);
            let bsl = sift_del_route(rel, e.part_id, e.key_lo.as_ptr(), recs.as_ptr(), recs.len() as i32, spec);
            PartLock::Change.of(r.rel, e.part_id).release(LockMode::EXCLUSIVE);
            sift_del_route_finish(rel, e.part_id, e.key_lo.as_ptr(), spec, bsl);
            rest = &rest[split..];
        }
        r.counts.recently_dead += r.dead.len() as f64;
        r.dead.clear();
        Ok(())
    }
}
fn rw_put_ver(
    r: &mut RewriteState<'_>,
    sl: &sift_abi::HostSlot,
    ins_xmin: u32,
    ins_cmin: u32,
    xmax: u32,
    cmax: u32,
) -> Result<(), SiftError> {
    let mut key = [0u8; SIFT_BOUND_BYTES];
    let fr = rw_seen_all(r.oldest, ins_xmin);
    let is_cur_ins = (unsafe { sift_f2_pg_xid_flags(ins_xmin) } & 1) != 0;
    let xmin_arg = if fr { FROZEN_XID } else { ins_xmin };
    let cmin_arg = if fr || !is_cur_ins { 0 } else { ins_cmin };
    let packed = crate::leaf::dml::dml_stage_ver(r.rel, r.store, sl, xmin_arg, cmin_arg, &mut key)?;
    crate::leaf::check_interrupts()?;
    if xmax == 0 {
        r.counts.live += 1.0;
        return Ok(());
    }
    if r.dead.len() == r.maxdead {
        rw_write_dels(r)?;
    }
    let is_cur_del = (unsafe { sift_f2_pg_xid_flags(xmax) } & 1) != 0;
    r.dead.push(DeadVer { key, rec: CPendDelRec { tid: packed, xmax, cmax: if is_cur_del { cmax } else { 0 } } });
    Ok(())
}
pub(super) fn scan_next_slot(sc: &sift_abi::HostScan, sl: &sift_abi::HostSlot) -> Result<bool, SiftError> {
    let mut nxt = CSiftF2PgIo { p1: sc.as_ptr().cast(), p2: sl.as_ptr().cast(), ..Default::default() };
    c_op(13, &mut nxt)?;
    if !nxt.b0 {
        return Ok(false);
    }
    crate::leaf::check_interrupts()?;
    Ok(true)
}
fn rw_run(ot: &HostRel, nt: &HostRel, ox: u32, v2: bool) -> Result<RewriteCounts, SiftError> {
    unsafe {
        let budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4).min(MAX_ALLOC_SIZE);
        let s_nt = store_open_impl(nt.as_ptr())?;
        let s_ot = store_open_impl(ot.as_ptr())?;
        crate::leaf::ddl::ddl_adopt_layout_try(nt, &mut *s_nt, &*s_ot)?;
        let store = &*s_nt;
        crate::leaf::dml::bi_stage_bulk_try(nt, store)?;
        let mut r = RewriteState {
            rel: nt,
            store,
            oldest: ox,
            hide: Vec::new(),
            dead: Vec::new(),
            maxdead: (budget / size_of::<DeadVer>()).max(64),
            counts: RewriteCounts::default(),
        };
        let mut sl_io = CSiftF2PgIo { p0: ot.as_ptr().cast(), ..Default::default() };
        c_op(10, &mut sl_io)?;
        let sl = sl_io.p1;
        let slot = &*sl.cast();
        let before = if v2 {
            let mut b_io = CSiftF2PgIo { p0: ot.as_ptr().cast(), ..Default::default() };
            c_op(10, &mut b_io)?;
            Some(b_io.p1)
        } else {
            None
        };
        let mut sc_io = CSiftF2PgIo { p0: ot.as_ptr().cast(), a: if v2 { 1 } else { 2 }, ..Default::default() };
        c_op(12, &mut sc_io)?;
        let sc = sc_io.p2;
        let owned_sd = sc_io.p3;
        let scan_res = (|| -> Result<(), SiftError> {
            while scan_next_slot(&*sc.cast(), slot)? {
                if let Some(before) = before {
                    let loc = sift_tbl_f2_scan_location(&*sc.cast());
                    let tid = sift_f2_pg_slot_tid(slot);
                    let rs = sift_row_state_at(ot, tid, &loc);
                    let xm_fl = if rs.xmax != 0 { sift_f2_pg_xid_flags(rs.xmax) } else { 0 };
                    let xm = if rs.xmax != 0 && (xm_fl & 0b101) != 0 { rs.xmax } else { 0 };
                    if xm != 0 && (rw_seen_all(r.oldest, xm) || (rw_same_xact(xm, rs.xmin)? && (xm_fl & 1) == 0)) {
                        r.counts.vacuumed += 1.0;
                        continue;
                    }
                    let sa = crate::leaf::snapshot_any()?;
                    let mut ins = sift_row_version_at(ot, tid, sa.as_ptr(), &loc, rs);
                    rw_put_ver(&mut r, slot, ins.xmin, ins.cmin, xm, rs.cmax)?;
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
                            !rw_same_xact(ins.xmin, rs.xmin)? && !rw_seen_all(r.oldest, ins.xmin)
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
                            p0: ot.as_ptr().cast(),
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
                        ins = sift_row_version_at(ot, tid, sn.cast(), &loc, rs);
                        rw_put_ver(&mut r, &*before.cast(), ins.xmin, ins.cmin, rep.xmin, rep.cmin)?;
                        sift_pg_base::guard::free_opt(sn);
                    }
                } else {
                    let mut sa = CSiftF2PgIo { p0: ot.as_ptr().cast(), p1: sl, ..Default::default() };
                    c_op(16, &mut sa)?;
                    let (xm, cm) = if sa.b0 { (sa.c, sa.u0 as u32) } else { (0, 0) };
                    rw_put_ver(&mut r, slot, sa.a, sa.b, xm, cm)?;
                }
            }
            Ok(())
        })();
        let _ = c_op(14, &mut CSiftF2PgIo { p1: sc, ..Default::default() });
        if let Some(before) = before {
            let _ = c_op(11, &mut CSiftF2PgIo { p1: before, ..Default::default() });
        }
        let _ = c_op(11, &mut CSiftF2PgIo { p1: sl, ..Default::default() });
        sift_pg_base::guard::free_opt(owned_sd);
        scan_res?;
        if !r.dead.is_empty() {
            rw_write_dels(&mut r)?;
        }
        sift_r3_stage_flush_with_deletes(nt.as_ptr())?;
        sift_r3_stage_discard(nt.as_ptr())?;
        Ok(r.counts)
    }
}
