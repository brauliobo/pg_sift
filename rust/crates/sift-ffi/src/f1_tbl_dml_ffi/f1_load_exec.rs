//! Pure Rust Format 1 bulk load stream/parallel/ring lifecycle + xact/subxact
//! hooks (replacing `table_f1_seg_load_ext_pg.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering, fence};

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

use crate::f1_tbl_dml_ffi::f1_c_prims::{
    MemoryContextSwitchTo, box_in_mcxt, f1_stor_a, f1_stor_b, f1_tup, f1_xact, mcxt_create_small,
    mcxt_delete, mcxt_reset, ptr_at, rd_at, rel_off,
};
use crate::f1_tbl_dml_ffi::f1_core_gscan_ffi::{
    sift_rs_f1_load_reg_del, sift_rs_f1_load_reg_find, sift_rs_f1_load_reg_put,
    sift_rs_f1_load_reg_snap, sift_rs_f1_load_row_tid,
};
use crate::f1_tbl_dml_ffi::f1_core_ops::{dir_backpressure_rs, refresh_rs};
use crate::f1_tbl_dml_ffi::f1_core_orch::tbl_rel_impl;
use crate::f1_tbl_dml_ffi::f1_leaf::{
    LOAD_RING_UNITS, LOAD_SB_ROWS, LOAD_SBS, Q_F1_DIR_FIELDS, Q_F1_GUC_VAL, Q_F1_LOAD_FIELDS,
    SIFT_SB_PAGES, SIFT_TBL_MAX_OFF, SIFT_TBL_OPT_BACKPRESSURE, SIFT_TBL_OPT_INLINE_PROMOTE,
    SIFT_TBL_OPT_WRITE_BUFFER_LIMIT, SIFT_TBL_ROOM_STEPS, SIFT_TBL_SETTLE_STEPS,
    SIFT_TBL_VBLOCKS_SB,
};
use crate::f1_tbl_dml_ffi::f1_load_ring::{
    CDirChange, CLoadRec, CLoadRun, CPublished, LoadRingLeader, SIFT_ACTIVE_LOCK_BLKNO,
    SIFT_BUDGET_MAINT_MEM, SIFT_LOAD_LOCK_BLKNO, load_parallel_bytes_rs, load_pub_cb,
    max_parallel_maintenance_workers, maxalign, par_run_groups_rs, reserve_vb_cb,
    ring_publish_inline_rs, ring_reap_rs, ring_room_rs, ring_slot, ring_slot_rows, ring_start_rs,
    ring_stop_drain_rs, worker_main_rs,
};
use crate::f1_tbl_dml_ffi::f1_maint_orch::settle_rs;
use crate::f1_tbl_dml_ffi::f1_seg_layout::{
    CSealWriter, bulk_refusal_rs, layout_of_rs, layout_policy_rs,
    load_row_work_unsafe_in_parallel_mode_rs, seal_flush_rs, tbl_col_format_rs,
};
use crate::flip2_f1::batch::{sift_cbatch_create, sift_cbatch_reset};
use crate::r3_core_ffi::dispatch::{sift_subxact_callback, sift_xact_callback, sift_xact_touch};
use crate::r3_core_ffi::memtrack::sift_mem_budget_bytes;
use crate::r3_f1_bm_ffi::seg_write::types::sift_colw_full;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::f1_store_entry_ffi::sift_dir_reload;
use crate::r3_f1_ct_ffi::tbl_maint_load::{sift_rs_f1_load_groups, sift_rs_f1_load_share_units};
use crate::r3_tbl2_ffi::tbl_leaf::{Q_REL_NAME, Q_REL_OID, syscat, syscat_ptr, tbl_q, tbl_q_cstr};
use crate::r3_tbl2_ffi::tbl_opts_leaf::{f1_opt_bool_rs, f1_opt_int_rs};
use crate::r3_tbl2_ffi::{R3_ERR_PROGRAM_LIMIT_EXCEEDED, cstr_str, raise_pg_err, tbl_pg_void};

const LOAD_ROOM_TRIES: c_int = 8;
const SHARE_LOCK: i64 = 5;
const EXCL_LOCK: i64 = 7;
const ROW_EXCL_LOCK: i64 = 3;
const SIZEOF_HEAP_TUPLE_HEADER: usize = 23;
const MIN_TUP_BITS_OFF: usize = 12;

static LOAD_CBS_REG: AtomicBool = AtomicBool::new(false);

struct LoadState {
    relid: u32,
    cxt: *mut c_void,
    rowcx: *mut c_void,
    desc: *mut c_void,
    natts: usize,
    refused: bool,
    stream: bool,
    ring_ok: bool,
    noring: bool,
    open: bool,
    unit_kb: c_int,
    maxunits: c_int,
    n: u64,
    bytes: usize,
    seg_next: u64,
    run: CLoadRun,
    rows: Vec<u8>,
    ring_buf: *mut u8,
    ring_cap: usize,
    ring_len: usize,
    flat: Vec<u64>,
    sw: Option<CSealWriter>,
    segs: Vec<CSiftSegEntry>,
    rl: Option<LoadRingLeader>,
}

impl LoadState {
    #[inline]
    fn unit_bytes(&self) -> usize {
        (self.unit_kb as usize) * 1024
    }
    #[inline]
    fn rows_len(&self) -> usize {
        if self.rl.is_some() {
            self.ring_len
        } else {
            self.rows.len()
        }
    }
    fn end_unit(&mut self) {
        let u = self.run.units as usize;
        self.run.urows[u] = self.n as u32;
        self.run.units += 1;
        self.run.uoff[self.run.units as usize] = self.rows_len();
        self.n = 0;
        self.bytes = 0;
    }
}

#[inline]
fn st_opts(st: *const c_void) -> *const crate::r3_tbl2_ffi::tbl_opts_leaf::SiftTblOptsRs {
    unsafe { rd_at(st, rel_off::OPTS) }
}

pub(crate) fn load_refused_c_rs(ld: *mut c_void) -> bool {
    unsafe { (*ld.cast::<LoadState>()).refused }
}

fn drop_load_rs(ld: *mut c_void) -> Result<(), SiftError> {
    let (relid, cxt) = unsafe {
        let s = &*ld.cast::<LoadState>();
        (s.relid, s.cxt)
    };
    sift_rs_f1_load_reg_del(relid);
    mcxt_delete(cxt)
}

fn load_groups_rs(rel: *mut c_void, st: *mut c_void) -> c_int {
    let info = tbl_q(Q_F1_LOAD_FIELDS, rel, ptr::null(), 3);
    let can = (info & 1) != 0;
    let max_workers = ((info >> 1) & 0x7FFF) as c_int;
    let maint_mem = unsafe { sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) as u64 };
    let wbuf_kb = f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
    sift_rs_f1_load_groups(can, max_workers, maint_mem, wbuf_kb)
}

fn load_publish_all_rs(
    rel: *mut c_void,
    st: *mut c_void,
    segs: &[CSiftSegEntry],
) -> Result<(), SiftError> {
    let n = segs.len() as c_int;
    let mut done = 0;
    while done < n {
        let want = n - done;
        let mut room = 0;
        for tries in 0..=LOAD_ROOM_TRIES {
            refresh_rs(rel, st)?;
            let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
            let nsegs = tbl_q(Q_F1_DIR_FIELDS, dir, ptr::null(), 0) as c_int;
            let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
            if nsegs >= max_segs - 2 || dir_backpressure_rs(st) {
                let oldest = f1_xact(10, &[rel], &[], 0)?.u[0] as u32;
                let steps = if f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_BACKPRESSURE) != 0 {
                    SIFT_TBL_ROOM_STEPS
                } else {
                    SIFT_TBL_SETTLE_STEPS
                };
                let _ = settle_rs(rel, st, oldest, true, steps)?;
            }
            let _ = f1_xact(0, &[rel], &[SIFT_ACTIVE_LOCK_BLKNO], EXCL_LOCK)?;
            let st_cxt: *mut c_void = unsafe { rd_at(st, rel_off::CXT) };
            let dir_slot = unsafe { ptr_at(st, rel_off::DIR) };
            unsafe { sift_dir_reload(rel, dir_slot.cast(), st_cxt.cast()) };
            let dir2: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
            let nsegs2 = tbl_q(Q_F1_DIR_FIELDS, dir2, ptr::null(), 0) as c_int;
            room = max_segs - 2 - nsegs2;
            if room >= want || tries == LOAD_ROOM_TRIES {
                break;
            }
            let _ = f1_xact(1, &[rel], &[SIFT_ACTIVE_LOCK_BLKNO], EXCL_LOCK)?;
        }
        if room < 1 {
            let dir2: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
            let nsegs2 = tbl_q(Q_F1_DIR_FIELDS, dir2, ptr::null(), 0) as c_int;
            let _ = f1_xact(1, &[rel], &[SIFT_ACTIVE_LOCK_BLKNO], EXCL_LOCK);
            let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
            return Err(raise_pg_err(
                R3_ERR_PROGRAM_LIMIT_EXCEEDED,
                &format!("sift_table \"{rname}\" has {nsegs2} segments"),
                Some(
                    "The groups of a load cannot be merged as fast as it writes them: rows of running transactions are in the way.",
                ),
                Some("Run VACUUM on the table, or end the transaction that wrote them."),
            ));
        }
        let take = want.min(room);
        let mut pb = CPublished {
            segs: unsafe { segs.as_ptr().add(done as usize) },
            n: take,
        };
        let ch = CDirChange::new(load_pub_cb, (&raw mut pb).cast(), take);
        let upd = f1_stor_a(2, &[rel, (&raw const ch).cast_mut().cast()], &[], 0);
        let _ = f1_xact(1, &[rel], &[SIFT_ACTIVE_LOCK_BLKNO], EXCL_LOCK);
        upd?;
        done += take;
        refresh_rs(rel, st)?;
        if f1_opt_bool_rs(st_opts(st), SIFT_TBL_OPT_INLINE_PROMOTE) {
            let oldest = f1_xact(10, &[rel], &[], 0)?.u[0] as u32;
            let _ = settle_rs(rel, st, oldest, false, SIFT_TBL_SETTLE_STEPS)?;
        }
    }
    Ok(())
}

fn load_ring_hand_over_rs(
    ld: &mut LoadState,
    rel: *mut c_void,
    st: *mut c_void,
    last: bool,
) -> Result<Option<(Vec<CSiftSegEntry>, bool)>, SiftError> {
    let rl = ld.rl.as_mut().unwrap();
    let rg = rl.rg;
    let nslots = unsafe { (*rg).nslots as u64 };
    let sl = unsafe { ring_slot(rg, (rl.head % nslots) as usize) };
    let mut run = ld.run;
    run.xid = if run.vers {
        f1_xact(9, &[], &[], 0)?.u[0] as u32
    } else {
        0
    };
    run.per = LOAD_RING_UNITS;
    let ng = if last {
        unsafe {
            sift_rs_f1_load_share_units(
                run.units,
                ld.ring_len,
                load_parallel_bytes_rs(),
                rl.participants,
                &mut run.per,
            )
        }
    } else {
        1
    };
    unsafe {
        (*sl).run = run;
        (*sl).done.store(0, Ordering::Release);
    }
    fence(Ordering::Release);
    rl.seq = rl.seq.wrapping_add(1);
    unsafe {
        (*sl).claim.store(
            ((u64::from(rl.seq)) << 16) | ((ng as u64) << 8),
            Ordering::Release,
        );
    }
    rl.head += 1;
    ld.open = false;
    let cv = unsafe { (&raw mut (*rg).cv).cast::<c_void>() };
    let _ = f1_xact(21, &[cv], &[], 4)?;
    if last {
        return Ok(None);
    }
    let keep_ring = ring_publish_inline_rs(rl, rel, st)?;
    if !keep_ring {
        ld.noring = true;
        return Ok(Some(load_ring_stop_rs(ld, rel, st)?));
    }
    Ok(None)
}

fn load_ring_stop_rs(
    ld: &mut LoadState,
    rel: *mut c_void,
    st: *mut c_void,
) -> Result<(Vec<CSiftSegEntry>, bool), SiftError> {
    if ld.open && (ld.n > 0 || ld.run.units > 0) {
        if ld.n > 0 {
            ld.end_unit();
        }
        if ld.run.units > 0 {
            let _ = load_ring_hand_over_rs(ld, rel, st, true)?;
        }
    }
    ld.open = false;
    let mut rl = ld.rl.take().unwrap();
    let segs = ring_stop_drain_rs(&mut rl, rel)?;
    ld.rows.clear();
    ld.ring_buf = ptr::null_mut();
    ld.ring_cap = 0;
    ld.ring_len = 0;
    Ok((segs, true))
}

fn load_end_run_rs(
    ld: &mut LoadState,
    rel: *mut c_void,
    st: *mut c_void,
    par: bool,
    more: bool,
    lg: c_int,
) -> Result<Option<(Vec<CSiftSegEntry>, bool)>, SiftError> {
    if ld.rl.is_some() {
        return load_ring_hand_over_rs(ld, rel, st, false);
    }
    ld.open = false;
    if ld.run.units == 0 {
        return Ok(None);
    }
    let parts = if par { lg } else { 1 };
    if more
        && par
        && ld.ring_ok
        && !ld.noring
        && lg > 1
        && ring_room_rs(st, 0)
        && parts > 1
        && ld.run.units == LOAD_RING_UNITS
        && ld.rows.len()
            >= load_parallel_bytes_rs() * (LOAD_RING_UNITS as usize) / (LOAD_SBS as usize)
    {
        if let Some((rl, dst, cap)) = ring_start_rs(rel, st, ld.cxt, ld.unit_kb, &ld.rows)? {
            ld.ring_len = ld.rows.len();
            ld.rows.clear();
            ld.ring_buf = dst;
            ld.ring_cap = cap;
            ld.rl = Some(rl);
            ld.open = true;
            return load_ring_hand_over_rs(ld, rel, st, false);
        }
        ld.noring = true;
    }
    let segs = par_run_groups_rs(&mut ld.run, &ld.rows, rel, parts)?;
    Ok(Some((segs, true)))
}

fn load_reserve_run_rs(
    ld: &mut LoadState,
    rel: *mut c_void,
    st: *mut c_void,
    lg: c_int,
) -> Result<(), SiftError> {
    ld.maxunits = if ld.rl.is_some() || (ld.ring_ok && !ld.noring && lg > 1 && ring_room_rs(st, 0))
    {
        LOAD_RING_UNITS
    } else {
        LOAD_SBS * lg
    };
    if let Some(rl) = ld.rl.as_mut() {
        let rg = rl.rg;
        let nslots = unsafe { (*rg).nslots as u64 };
        while rl.head - rl.tail >= nslots {
            let _ = ring_reap_rs(rl, rel, true)?;
        }
        ld.ring_buf = unsafe { ring_slot_rows(rg, (rl.head % nslots) as usize) };
        ld.ring_cap = unsafe { (*rg).cap }.min(i32::MAX as usize);
        ld.ring_len = 0;
    }
    let _ = f1_xact(0, &[rel], &[SIFT_ACTIVE_LOCK_BLKNO], EXCL_LOCK)?;
    let st_cxt: *mut c_void = unsafe { rd_at(st, rel_off::CXT) };
    let dir_slot = unsafe { ptr_at(st, rel_off::DIR) };
    unsafe { sift_dir_reload(rel, dir_slot.cast(), st_cxt.cast()) };
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let next_vb = tbl_q(Q_F1_DIR_FIELDS, dir, ptr::null(), 1);
    #[cfg(feature = "testing")]
    let floor = unsafe { crate::f1_tbl_dml_ffi::f1_load_ring::sift_tbl_vblock_floor as u64 };
    #[cfg(not(feature = "testing"))]
    let floor = 0u64;
    let align = u64::from(SIFT_TBL_VBLOCKS_SB);
    let base = next_vb.max(floor);
    ld.run.first = (base + align - 1) & !(align - 1);
    let mut end = ld.run.first + (ld.maxunits as u64) * align;
    let max_vb = unsafe {
        crate::c_host::sift_host_limit_get(c"table_vblocks".as_ptr(), i64::from(u32::MAX - 1))
    } as u64;
    if end > max_vb {
        let _ = f1_xact(1, &[rel], &[SIFT_ACTIVE_LOCK_BLKNO], EXCL_LOCK);
        let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
        return Err(raise_pg_err(
            R3_ERR_PROGRAM_LIMIT_EXCEEDED,
            &format!("sift_table \"{rname}\" exhausted its TIDs"),
            None,
            Some("Run VACUUM FULL on the table."),
        ));
    }
    let ch = CDirChange::new(reserve_vb_cb, (&raw mut end).cast(), 0);
    let upd = f1_stor_a(2, &[rel, (&raw const ch).cast_mut().cast()], &[], 0);
    let _ = f1_xact(1, &[rel], &[SIFT_ACTIVE_LOCK_BLKNO], EXCL_LOCK);
    upd?;
    ld.open = true;
    ld.run.units = 0;
    ld.run.uoff[0] = 0;
    ld.n = 0;
    ld.bytes = 0;
    if ld.rl.is_none() {
        ld.rows.clear();
    }
    Ok(())
}

fn load_put_row_rs(
    ld: &mut LoadState,
    values: *const u64,
    isnull: *const bool,
    cid: u32,
    mut datasize: usize,
) -> Result<bool, SiftError> {
    let mut hasnull = false;
    let mut used_flat = false;
    for a in 0..ld.natts {
        if unsafe { *isnull.add(a) } {
            hasnull = true;
            continue;
        }
        let d = unsafe { *values.add(a) };
        let is_ext = crate::r3_tbl2_ffi::tbl_leaf::tbl_call(
            crate::r3_tbl2_ffi::tbl_leaf::OP_SLOT_TUP,
            &[ld.desc],
            &[d],
            &[2, a as i64],
        )?
        .u[0]
            != 0;
        if is_ext {
            if !used_flat {
                unsafe { ptr::copy_nonoverlapping(values, ld.flat.as_mut_ptr(), ld.natts) };
                used_flat = true;
            }
            ld.flat[a] = f1_tup(14, &[], &[d], 0, 0)?.u[0];
        }
    }
    let vals_p = if used_flat { ld.flat.as_ptr() } else { values };
    let bmap_len = if hasnull { (ld.natts + 7) / 8 } else { 0 };
    let hoff = maxalign(SIZEOF_HEAP_TUPLE_HEADER + bmap_len);
    if used_flat {
        datasize = f1_tup(
            17,
            &[ld.desc, vals_p.cast_mut().cast(), isnull.cast_mut().cast()],
            &[],
            0,
            0,
        )?
        .u[0] as usize;
    }
    let len = size_of::<CLoadRec>() + hoff + datasize;
    let alen = maxalign(len);
    let dst = if ld.rl.is_some() {
        if ld.ring_cap.saturating_sub(ld.ring_len) <= alen {
            return Ok(false);
        }
        let p = unsafe { ld.ring_buf.add(ld.ring_len) };
        ld.ring_len += alen;
        p
    } else {
        let off = ld.rows.len();
        ld.rows.resize(off + alen, 0);
        unsafe { ld.rows.as_mut_ptr().add(off) }
    };
    unsafe {
        ptr::write(
            dst.cast::<CLoadRec>(),
            CLoadRec {
                len: len as u32,
                cid,
            },
        );
        let th = dst.add(size_of::<CLoadRec>());
        ptr::write_bytes(th, 0, len - size_of::<CLoadRec>());
        let _ = f1_tup(
            18,
            &[
                ld.desc,
                vals_p.cast_mut().cast(),
                isnull.cast_mut().cast(),
                th.cast(),
            ],
            &[hoff as u64, (len - size_of::<CLoadRec>() - hoff) as u64],
            i64::from(hasnull),
            0,
        )?;
    }
    Ok(true)
}

fn finish_stream_writer(ld: &mut LoadState) -> Result<(), SiftError> {
    if let Some(sw) = ld.sw.as_mut() {
        if !sw.w.is_null() {
            let old = unsafe { MemoryContextSwitchTo(sw.cxt) };
            let mut seg = CSiftSegEntry::default();
            let r1 = f1_stor_b(5, &[sw.w, (&raw mut seg).cast()], &[], 0);
            let r2 = if r1.is_ok() {
                f1_stor_b(9, &[sw.wt], &[], 0)
            } else {
                Ok(Default::default())
            };
            sw.w = ptr::null_mut();
            unsafe { MemoryContextSwitchTo(old) };
            r1?;
            r2?;
            ld.segs.push(seg);
        }
    }
    Ok(())
}

fn finish_pub_batch(
    rel: *mut c_void,
    st: *mut c_void,
    pub_batch: Option<(Vec<CSiftSegEntry>, bool)>,
) -> Result<(), SiftError> {
    if let Some((segs, need_unlock)) = pub_batch {
        let res = if !segs.is_empty() {
            load_publish_all_rs(rel, st, &segs)
        } else {
            Ok(())
        };
        if need_unlock {
            let _ = f1_xact(1, &[rel], &[SIFT_LOAD_LOCK_BLKNO], SHARE_LOCK);
        }
        res?;
    }
    Ok(())
}

fn flush_load_rs(ld_p: *mut c_void, rel: *mut c_void, parallel: bool) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let ld = unsafe { &mut *ld_p.cast::<LoadState>() };
    let pub_out: Option<(Vec<CSiftSegEntry>, bool)> = if ld.stream {
        if let Some(sw) = ld.sw.as_mut() {
            sw.rel = rel;
            if ld.n > 0 {
                seal_flush_rs(sw)?;
                ld.run.units += 1;
                ld.n = 0;
                ld.bytes = 0;
                ld.seg_next = ld.run.first + (ld.run.units as u64) * u64::from(SIFT_TBL_VBLOCKS_SB);
                if ld.run.units == ld.maxunits {
                    ld.open = false;
                }
            }
        }
        finish_stream_writer(ld)?;
        ld.open = false;
        Some((core::mem::take(&mut ld.segs), true))
    } else if ld.rl.is_some() {
        Some(load_ring_stop_rs(ld, rel, st)?)
    } else if !ld.open {
        None
    } else {
        if ld.n > 0 {
            ld.end_unit();
        }
        let lg = load_groups_rs(rel, st);
        load_end_run_rs(ld, rel, st, parallel, false, lg)?
    };
    finish_pub_batch(rel, st, pub_out)
}

pub(crate) fn load_publish_c_rs(ld: *mut c_void) -> Result<(), SiftError> {
    if !load_refused_c_rs(ld) {
        flush_and_drop_rs(ld)?;
    }
    Ok(())
}

fn flush_and_drop_rs(ld: *mut c_void) -> Result<(), SiftError> {
    let relid = unsafe { (*ld.cast::<LoadState>()).relid };
    let rel = syscat_ptr(38, &[], &[u64::from(relid)], ROW_EXCL_LOCK)?;
    let res = if !rel.is_null() {
        let r = if !load_refused_c_rs(ld) {
            flush_load_rs(ld, rel, false)
        } else {
            Ok(())
        };
        let _ = syscat(41, &[rel], &[], 0, 0);
        r
    } else {
        Ok(())
    };
    let _ = drop_load_rs(ld);
    res
}

pub(crate) unsafe extern "C" fn sift_rs_f1_load_xact_event(ev: c_int, _arg: *mut c_void) {
    let _ = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 100);
    if !matches!(ev, 0 | 2 | 4 | 5 | 6) {
        return;
    }
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let mut snap = [ptr::null_mut::<c_void>(); 64];
            loop {
                let n = sift_rs_f1_load_reg_snap(false, 0, snap.as_mut_ptr(), 64) as usize;
                if n == 0 {
                    break;
                }
                for &ld in &snap[..n] {
                    if ev == 5 || ev == 6 {
                        flush_and_drop_rs(ld)?;
                    } else {
                        drop_load_rs(ld)?;
                    }
                }
            }
            Ok(())
        });
    }
}

pub(crate) unsafe extern "C" fn sift_rs_f1_load_subxact_event(
    ev: c_int,
    my: u32,
    _par: u32,
    _arg: *mut c_void,
) {
    if ev != 3 && ev != 2 {
        return;
    }
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let mut snap = [ptr::null_mut::<c_void>(); 64];
            loop {
                let n = sift_rs_f1_load_reg_snap(true, my, snap.as_mut_ptr(), 64) as usize;
                if n == 0 {
                    break;
                }
                for &ld in &snap[..n] {
                    if ev == 3 {
                        flush_and_drop_rs(ld)?;
                    } else {
                        drop_load_rs(ld)?;
                    }
                }
            }
            Ok(())
        });
    }
}

pub(crate) fn load_wanted_rs(
    rel: *mut c_void,
    st: *mut c_void,
    frozen: bool,
) -> Result<bool, SiftError> {
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
    let existing = sift_rs_f1_load_reg_find(relid);
    if !existing.is_null() {
        return Ok(!load_refused_c_rs(existing));
    }
    let reg = !LOAD_CBS_REG.swap(true, Ordering::Relaxed);
    let in_rec = tbl_q(Q_F1_LOAD_FIELDS, ptr::null(), ptr::null(), 5) != 0;
    let refused = in_rec || !bulk_refusal_rs(rel)?.is_null();
    let ring_ok = if !refused {
        tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 2) != 0
            && !load_row_work_unsafe_in_parallel_mode_rs(rel)?
    } else {
        false
    };
    let l = if !refused {
        layout_of_rs(rel, st)?.cast_mut()
    } else {
        ptr::null_mut()
    };
    let unit_kb = if !refused {
        f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT)
    } else {
        0
    };
    let lg = if !refused { load_groups_rs(rel, st) } else { 0 };
    unsafe {
        sift_xact_touch();
        if reg {
            sift_xact_callback(Some(sift_rs_f1_load_xact_event), ptr::null_mut());
            sift_subxact_callback(Some(sift_rs_f1_load_subxact_event), ptr::null_mut());
        }
    }
    let top_cx = tbl_q(Q_F1_LOAD_FIELDS, ptr::null(), ptr::null(), 7) as usize as *mut c_void;
    let cxt = f1_xact(22, &[top_cx], &[], 1)?.u[0] as usize as *mut c_void;
    let subid = f1_xact(30, &[], &[], 0)?.u[0] as u32;
    let desc = f1_tup(19, &[rel], &[], 0, 0)?.u[0] as usize as *mut c_void;
    let natts = f1_tup(20, &[desc], &[], 0, 0)?.u[0] as usize;
    let (mut stream, mut rowcx, mut sw) = (false, ptr::null_mut(), None);
    let old = unsafe { MemoryContextSwitchTo(cxt) };
    let init_res = (|| -> Result<(), SiftError> {
        if !refused && lg <= 1 && f1_xact(2, &[rel], &[SIFT_LOAD_LOCK_BLKNO], SHARE_LOCK)?.u[0] != 0
        {
            let cx = f1_xact(22, &[cxt], &[], 1)?.u[0] as usize as *mut c_void;
            let schema: *const c_void = unsafe { rd_at(l.cast(), 0) };
            let pol = layout_policy_rs(rel, l.cast())?;
            let batch = unsafe { sift_cbatch_create(cx.cast(), schema.cast()) };
            let budget = unsafe { sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) };
            rowcx = mcxt_create_small(cx, c"sift_table load row")?;
            stream = true;
            sw = Some(CSealWriter {
                rel,
                l: l.cast(),
                policy: pol,
                cxt: cx,
                batch: batch.cast(),
                wt: ptr::null_mut(),
                w: ptr::null_mut(),
                expect: 0,
                format: tbl_col_format_rs(!frozen),
                _pad: 0,
                budget,
            });
        }
        Ok(())
    })();
    unsafe { MemoryContextSwitchTo(old) };
    init_res?;
    let mut run = CLoadRun::default();
    run.limit_kb = unit_kb;
    run.vers = !frozen;
    let state = LoadState {
        relid,
        cxt,
        rowcx,
        desc,
        natts,
        refused,
        stream,
        ring_ok,
        noring: false,
        open: false,
        unit_kb,
        maxunits: 0,
        n: 0,
        bytes: 0,
        seg_next: 0,
        run,
        rows: Vec::new(),
        ring_buf: ptr::null_mut(),
        ring_cap: 0,
        ring_len: 0,
        flat: vec![0; natts.max(1)],
        sw,
        segs: Vec::new(),
        rl: None,
    };
    let ld = box_in_mcxt(cxt, state)?;
    sift_rs_f1_load_reg_put(relid, ld.cast(), subid);
    Ok(!refused)
}

pub(crate) fn load_row_rs(
    rel: *mut c_void,
    st: *mut c_void,
    values: *mut c_void,
    isnull: *mut c_void,
    cid: u32,
    tid_out: &mut CItemPointerData,
) -> Result<(), SiftError> {
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
    let ld = unsafe { &mut *sift_rs_f1_load_reg_find(relid).cast::<LoadState>() };
    let lg = load_groups_rs(rel, st);
    let datasize = f1_tup(17, &[ld.desc, values, isnull], &[], 0, 0)?.u[0] as usize;
    let mut pub_batch: Option<(Vec<CSiftSegEntry>, bool)> = None;
    if ld.stream {
        if ld.open && (ld.n >= LOAD_SB_ROWS || ld.bytes >= ld.unit_bytes()) {
            if let Some(sw) = ld.sw.as_mut() {
                seal_flush_rs(sw)?;
            }
            ld.run.units += 1;
            ld.n = 0;
            ld.bytes = 0;
            ld.seg_next = ld.run.first + (ld.run.units as u64) * u64::from(SIFT_TBL_VBLOCKS_SB);
            if ld.run.units == ld.maxunits {
                ld.open = false;
            }
            if ld
                .sw
                .as_ref()
                .is_some_and(|s| !s.w.is_null() && unsafe { sift_colw_full(s.w.cast()) })
            {
                finish_stream_writer(ld)?;
            }
        }
        if !ld.open {
            load_reserve_run_rs(ld, rel, st, lg)?;
            if ld.sw.as_ref().is_some_and(|s| !s.w.is_null()) && ld.run.first != ld.seg_next {
                finish_stream_writer(ld)?;
            }
        }
        let vb = ld.run.first
            + (ld.run.units as u64) * u64::from(SIFT_TBL_VBLOCKS_SB)
            + ld.n / u64::from(SIFT_TBL_MAX_OFF);
        let mut tid =
            CItemPointerData::new(vb as u32, (ld.n % u64::from(SIFT_TBL_MAX_OFF) + 1) as u16);
        let sw = ld.sw.as_mut().unwrap();
        sw.rel = rel;
        if ld.n == 0 {
            unsafe { sift_cbatch_reset(sw.batch.cast(), (vb / u64::from(SIFT_SB_PAGES)) as u32) };
        }
        let old = unsafe { MemoryContextSwitchTo(ld.rowcx) };
        let mut col_row = [0u8; 32];
        let step = (|| -> Result<(), SiftError> {
            crate::f1_tbl_dml_ffi::f1_datum_io::row_in_rs(
                sw.l.cast(),
                ld.desc,
                tid,
                values.cast(),
                isnull.cast(),
                col_row.as_mut_ptr().cast(),
            )?;
            if ld.run.vers {
                let xid = f1_xact(9, &[], &[], 0)?.u[0];
                let _ = f1_stor_b(
                    2,
                    &[sw.batch, col_row.as_mut_ptr().cast()],
                    &[xid, u64::from(cid)],
                    0,
                )?;
            } else {
                let _ = f1_stor_b(1, &[sw.batch, col_row.as_mut_ptr().cast()], &[], 0)?;
            }
            Ok(())
        })();
        unsafe { MemoryContextSwitchTo(old) };
        let _ = mcxt_reset(ld.rowcx);
        step?;
    } else {
        loop {
            if !ld.open {
                load_reserve_run_rs(ld, rel, st, lg)?;
            } else if ld.n >= LOAD_SB_ROWS || ld.bytes >= ld.unit_bytes() {
                ld.end_unit();
                if ld.run.units == ld.maxunits {
                    pub_batch = load_end_run_rs(ld, rel, st, true, true, lg)?;
                    load_reserve_run_rs(ld, rel, st, lg)?;
                }
            }
            if load_put_row_rs(ld, values.cast(), isnull.cast(), cid, datasize)? {
                break;
            }
            if ld.n == 0 && ld.run.units == 0 {
                ld.noring = true;
                pub_batch = Some(load_ring_stop_rs(ld, rel, st)?);
            } else {
                if ld.n > 0 {
                    ld.end_unit();
                }
                pub_batch = load_end_run_rs(ld, rel, st, true, true, lg)?;
            }
        }
    }
    let (first_vb, unit_idx, row_idx) = (ld.run.first, ld.run.units as u32, ld.n);
    ld.n += 1;
    let mut hoff = MIN_TUP_BITS_OFF;
    for k in 0..ld.natts {
        if unsafe { *isnull.cast::<bool>().add(k) } {
            hoff += (ld.natts + 7) / 8;
            break;
        }
    }
    ld.bytes += maxalign(hoff) + datasize;
    finish_pub_batch(rel, st, pub_batch)?;
    let (mut vb, mut off) = (0u32, 0u16);
    unsafe { sift_rs_f1_load_row_tid(first_vb, unit_idx, row_idx as u32, &mut vb, &mut off) };
    *tid_out = CItemPointerData::new(vb, off);
    Ok(())
}

pub(crate) fn load_finish_rs(rel: *mut c_void) -> Result<(), SiftError> {
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
    let ld = sift_rs_f1_load_reg_find(relid);
    if ld.is_null() {
        return Ok(());
    }
    let active_snap = tbl_q(Q_F1_LOAD_FIELDS, ptr::null(), ptr::null(), 6) != 0;
    let res = if !load_refused_c_rs(ld) {
        flush_load_rs(ld, rel, active_snap)
    } else {
        Ok(())
    };
    let _ = drop_load_rs(ld);
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_load_worker_rs(_seg: *mut c_void, toc: *mut c_void) {
    unsafe { tbl_pg_void(ptr::null_mut(), || worker_main_rs(toc, false)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_load_ring_worker_rs(_seg: *mut c_void, toc: *mut c_void) {
    unsafe { tbl_pg_void(ptr::null_mut(), || worker_main_rs(toc, true)) };
}

#[allow(dead_code)]
fn _keep_w() {
    let _ = unsafe { max_parallel_maintenance_workers };
}
