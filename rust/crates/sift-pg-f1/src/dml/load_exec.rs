use crate::abi::consts::{EXCLUSIVE_LOCK, SHARE_LOCK};
use crate::dml::c_prims::{box_in_mcxt, mcxt_delete};
use crate::dml::common::{active_lock_reload, active_unlock};
use crate::dml::core::refresh;
use crate::dml::core_gscan::{
    sift_rs_f1_load_reg_del, sift_rs_f1_load_reg_find, sift_rs_f1_load_reg_put, sift_rs_f1_load_reg_snap,
    sift_rs_f1_load_row_tid,
};
use crate::dml::core_orch::{F1TblRel, tbl_rel};
use crate::dml::leaf::{
    LOAD_RING_UNITS, LOAD_SB_ROWS, LOAD_SBS, Q_F1_GUC_VAL, Q_F1_LOAD_FIELDS, SIFT_SB_PAGES, SIFT_TBL_MAX_OFF,
    SIFT_TBL_OPT_BACKPRESSURE, SIFT_TBL_OPT_INLINE_PROMOTE, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT, SIFT_TBL_ROOM_STEPS,
    SIFT_TBL_SETTLE_STEPS, SIFT_TBL_VBLOCKS_SB,
};
use crate::dml::load_ring::{
    CLoadRec, CLoadRun, LoadRingLeader, SIFT_ACTIVE_LOCK_BLKNO, SIFT_BUDGET_MAINT_MEM, SIFT_LOAD_LOCK_BLKNO,
    load_budget, load_parallel_bytes_rs, maxalign, par_run_groups, publish_groups, ring_publish_inline, ring_reap,
    ring_room, ring_start, ring_stop_drain, worker_main_rs,
};
use crate::dml::maint_load::{sift_rs_f1_load_groups, sift_rs_f1_load_share_units};
use crate::dml::maint_orch::settle_rs;
use crate::dml::seal::{RowDatums, RowSource, SealSpec, Sealer};
use crate::dml::seg_layout::{bulk_refusal_rs, layout_of_rs, load_row_work_unsafe_in_parallel_mode_rs};
use crate::host::{sift_mem_budget_bytes, sift_subxact_callback, sift_xact_callback, sift_xact_touch};
use crate::store::dir_edit::update_dir;
use crate::store::types::CSiftSegEntry;
use crate::table::am::opts::{ROW_EXCL_LOCK, f1_opt_bool_rs, f1_opt_int_rs};
use crate::table::common::{TABLE_ERR_PROGRAM_LIMIT_EXCEEDED, cstr_str, raise_pg_err, tbl_pg_void};
use crate::table::f2::leaf::{Q_REL_NAME, Q_REL_OID, tbl_q, tbl_q_cstr};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, Ordering, fence};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
const LOAD_ROOM_TRIES: c_int = 8;
const SIZEOF_HEAP_TUPLE_HEADER: usize = 23;
const MIN_TUP_BITS_OFF: usize = 12;
static LOAD_CBS_REG: AtomicBool = AtomicBool::new(false);
pub(crate) struct LoadState {
    relid: u32,
    cxt: *mut HostMemCtx,
    desc: *mut PgTupleDesc,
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
    out: Option<Sealer>,
    segs: Vec<CSiftSegEntry>,
    rl: Option<LoadRingLeader>,
}
impl LoadState {
    #[inline]
    fn unit_bytes(&self) -> usize {
        #[cfg(feature = "testing")]
        {
            let kb = crate::dml::maint_load::sift_test_load_unit_bytes.load(Ordering::Relaxed);
            if kb > 0 {
                return kb as usize * 1024;
            }
        }
        (self.unit_kb as usize) * 1024
    }
    #[inline]
    fn rows_len(&self) -> usize {
        if self.rl.is_some() { self.ring_len } else { self.rows.len() }
    }
    fn end_unit(&mut self) {
        let u = self.run.units as usize;
        self.run.urows[u] = self.n as u32;
        self.run.units += 1;
        self.run.uoff[self.run.units as usize] = self.rows_len();
        self.n = 0;
        self.bytes = 0;
    }
    /// Writes the superblock that a load without workers has filled.
    fn end_stream_unit(&mut self) -> Result<(), SiftError> {
        if let Some(out) = self.out.as_mut() {
            out.flush()?;
        }
        self.run.units += 1;
        self.n = 0;
        self.bytes = 0;
        self.seg_next = self.run.first + (self.run.units as u64) * u64::from(SIFT_TBL_VBLOCKS_SB);
        self.open &= self.run.units != self.maxunits;
        Ok(())
    }
    fn end_stream_segment(&mut self) -> Result<(), SiftError> {
        if let Some(out) = self.out.as_mut() {
            self.segs.extend(out.finish()?);
        }
        Ok(())
    }
}
pub(crate) fn load_refused_c_rs(ld: &LoadState) -> bool {
    ld.refused
}
unsafe fn drop_load_rs(ld: NonNull<LoadState>) -> Result<(), SiftError> {
    // SAFETY: `ld` is live until its owning context `cxt` is deleted below.
    let (relid, cxt) = unsafe { (ld.as_ref().relid, ld.as_ref().cxt) };
    sift_rs_f1_load_reg_del(relid);
    unsafe { mcxt_delete(cxt) }
}
fn load_groups_rs(rel: &HostRel, st: &F1TblRel) -> c_int {
    let info = tbl_q(Q_F1_LOAD_FIELDS, rel.as_ptr().cast(), ptr::null(), 3);
    let can = (info & 1) != 0;
    let max_workers = ((info >> 1) & 0x7FFF) as c_int;
    let maint_mem = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) as u64;
    let wbuf_kb = f1_opt_int_rs(st.opts.get(), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
    sift_rs_f1_load_groups(can, max_workers, maint_mem, wbuf_kb)
}
fn load_publish_all_rs(rel: &HostRel, st: &F1TblRel, segs: &[CSiftSegEntry]) -> Result<(), SiftError> {
    let rel_ptr = rel.as_ptr();
    let mut left = segs;
    while !left.is_empty() {
        let want = left.len() as c_int;
        let mut room = 0;
        for tries in 0..=LOAD_ROOM_TRIES {
            refresh(rel, st)?;
            let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
            if st.dir_nsegs() >= max_segs - 2 || st.dir_backpressure() {
                let oldest = crate::table::f2::pg::oldest_xid(rel_ptr)?;
                let steps = if f1_opt_int_rs(st.opts.get(), SIFT_TBL_OPT_BACKPRESSURE) != 0 {
                    SIFT_TBL_ROOM_STEPS
                } else {
                    SIFT_TBL_SETTLE_STEPS
                };
                let _ = settle_rs(rel, st, oldest, true, steps)?;
            }
            active_lock_reload(rel, st)?;
            room = max_segs - 2 - st.dir_nsegs();
            if room >= want || tries == LOAD_ROOM_TRIES {
                break;
            }
            active_unlock(rel)?;
        }
        if room < 1 {
            let nsegs2 = st.dir_nsegs();
            let _ = active_unlock(rel);
            // SAFETY: `rel` is open.
            let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel_ptr.cast(), ptr::null(), 0)) };
            return Err(raise_pg_err(
                TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
                &format!("sift_table \"{rname}\" has {nsegs2} segments"),
                Some(
                    "The groups of a load cannot be merged as fast as it writes them: rows of running transactions are in the way.",
                ),
                Some("Run VACUUM on the table, or end the transaction that wrote them."),
            ));
        }
        let (now, later) = left.split_at(want.min(room) as usize);
        let upd = publish_groups(rel, now);
        let _ = crate::table::f2::pg::unlock_page(rel_ptr, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK);
        upd?;
        left = later;
        refresh(rel, st)?;
        if f1_opt_bool_rs(st.opts.get(), SIFT_TBL_OPT_INLINE_PROMOTE) {
            let oldest = crate::table::f2::pg::oldest_xid(rel_ptr)?;
            let _ = settle_rs(rel, st, oldest, false, SIFT_TBL_SETTLE_STEPS)?;
        }
    }
    Ok(())
}
fn load_ring_hand_over_rs(
    ld: &mut LoadState,
    rel: &HostRel,
    st: &F1TblRel,
    last: bool,
) -> Result<Option<(Vec<CSiftSegEntry>, bool)>, SiftError> {
    let rl = ld.rl.as_mut().ok_or_else(|| SiftError::invariant("ring loader not initialized"))?;
    // SAFETY: `rl.rg` is live in DSM for the lifetime of the leader.
    let rg = unsafe { &*rl.rg };
    let nslots = rg.nslots as u64;
    let sl_ptr = rg.slot_ptr((rl.head % nslots) as usize);
    let mut run = ld.run;
    run.xid = if run.vers { crate::table::f2::pg::current_xid()? } else { 0 };
    run.per = LOAD_RING_UNITS;
    let ng = if last {
        sift_rs_f1_load_share_units(run.units, ld.ring_len, load_parallel_bytes_rs(), rl.participants, &mut run.per)
    } else {
        1
    };
    // SAFETY: `rl.head % nslots` is free (not claimed by workers) until `sl.claim` is stored with Release.
    unsafe {
        (*sl_ptr).run = run;
        (*sl_ptr).done.store(0, Ordering::Release);
        fence(Ordering::Release);
        rl.seq = rl.seq.wrapping_add(1);
        (*sl_ptr).claim.store(((u64::from(rl.seq)) << 16) | ((ng as u64) << 8), Ordering::Release);
    }
    rl.head += 1;
    ld.open = false;
    crate::table::f2::pg::cv_broadcast(rg.cv_ptr().cast())?;
    if last {
        return Ok(None);
    }
    if !ring_publish_inline(rl, rel, st)? {
        ld.noring = true;
        return Ok(Some(load_ring_stop_rs(ld, rel, st)?));
    }
    Ok(None)
}
fn load_ring_stop_rs(
    ld: &mut LoadState,
    rel: &HostRel,
    st: &F1TblRel,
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
    let mut rl = ld.rl.take().ok_or_else(|| SiftError::invariant("ring loader not initialized"))?;
    let segs = ring_stop_drain(&mut rl, rel)?;
    ld.rows.clear();
    ld.ring_buf = ptr::null_mut();
    ld.ring_cap = 0;
    ld.ring_len = 0;
    Ok((segs, true))
}
fn load_end_run_rs(
    ld: &mut LoadState,
    rel: &HostRel,
    st: &F1TblRel,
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
        && ring_room(st, 0)
        && parts > 1
        && ld.run.units == LOAD_RING_UNITS
        && ld.rows.len() >= load_parallel_bytes_rs() * (LOAD_RING_UNITS as usize) / (LOAD_SBS as usize)
    {
        // SAFETY: `ld.cxt` is the live load memory context.
        if let Some((rl, dst, cap)) = ring_start(rel, st, unsafe { &*ld.cxt }, ld.unit_kb, &ld.rows)? {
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
    let segs = par_run_groups(&mut ld.run, &ld.rows, rel, parts)?;
    Ok(Some((segs, true)))
}
fn load_reserve_run_rs(ld: &mut LoadState, rel: &HostRel, st: &F1TblRel, lg: c_int) -> Result<(), SiftError> {
    let rel_ptr = ptr::from_ref(rel).cast_mut();
    ld.maxunits = if ld.rl.is_some() || (ld.ring_ok && !ld.noring && lg > 1 && ring_room(st, 0)) {
        LOAD_RING_UNITS
    } else {
        LOAD_SBS * lg
    };
    if let Some(rl) = ld.rl.as_mut() {
        // SAFETY: `rl.rg` is live in DSM.
        let rg = unsafe { &*rl.rg };
        let nslots = rg.nslots as u64;
        while rl.head - rl.tail >= nslots {
            let _ = ring_reap(rl, rel, true)?;
        }
        ld.ring_buf = rg.slot_rows_ptr((rl.head % nslots) as usize);
        ld.ring_cap = rg.cap.min(i32::MAX as usize);
        ld.ring_len = 0;
    }
    active_lock_reload(rel, st)?;
    let next_vb = st.dir_next_vb();
    #[cfg(feature = "testing")]
    // SAFETY: `sift_tbl_vblock_floor` is a plain `c_int` GUC.
    let floor = unsafe { crate::dml::load_ring::sift_tbl_vblock_floor as u64 };
    #[cfg(not(feature = "testing"))]
    let floor = 0u64;
    let align = u64::from(SIFT_TBL_VBLOCKS_SB);
    let base = next_vb.max(floor);
    ld.run.first = (base + align - 1) & !(align - 1);
    let end = ld.run.first + (ld.maxunits as u64) * align;
    // SAFETY: C string literal.
    let max_vb = unsafe { crate::c::sift_host_limit_get(c"table_vblocks".as_ptr(), i64::from(u32::MAX - 1)) } as u64;
    if end > max_vb {
        let _ = active_unlock(rel);
        return Err(crate::dml::core::tid_exhausted(rel));
    }
    let upd = update_dir(rel_ptr, 0, |dir| dir.meta.sum_dl = dir.meta.sum_dl.max(end));
    let _ = active_unlock(rel);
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
    values: &[u64],
    isnull: &[bool],
    cid: u32,
    mut datasize: usize,
) -> Result<bool, SiftError> {
    let mut hasnull = false;
    let mut used_flat = false;
    for (a, (&is_null, &d)) in isnull.iter().zip(values).enumerate() {
        if is_null {
            hasnull = true;
            continue;
        }
        let is_ext = crate::table::f2::leaf_fast::external_attr(a as i64, ld.desc, d)? != 0;
        if is_ext {
            if !used_flat {
                ld.flat[..ld.natts].copy_from_slice(&values[..ld.natts]);
                used_flat = true;
            }
            ld.flat[a] = crate::table::f2::pg::detoast(d as usize)? as u64;
        }
    }
    let vals_p = if used_flat { ld.flat.as_ptr() } else { values.as_ptr() };
    let bmap_len = if hasnull { (ld.natts + 7) / 8 } else { 0 };
    let hoff = maxalign(SIZEOF_HEAP_TUPLE_HEADER + bmap_len);
    if used_flat {
        datasize = crate::table::f2::pg::data_size(ld.desc.cast(), vals_p.cast_mut(), isnull.as_ptr().cast_mut())?;
    }
    let len = size_of::<CLoadRec>() + hoff + datasize;
    let alen = maxalign(len);
    let dst: &mut [u8] = if ld.rl.is_some() {
        if ld.ring_cap.saturating_sub(ld.ring_len) <= alen {
            return Ok(false);
        }
        let off = ld.ring_len;
        ld.ring_len += alen;
        // SAFETY: `off + alen <= ld.ring_cap`, and the leader exclusively writes its open slot buffer.
        unsafe { opt_slice_mut(ld.ring_buf.add(off), alen) }
    } else {
        let off = ld.rows.len();
        ld.rows.resize(off + alen, 0);
        &mut ld.rows[off..off + alen]
    };
    dst[..4].copy_from_slice(&(len as u32).to_ne_bytes());
    dst[4..8].copy_from_slice(&cid.to_ne_bytes());
    let body = &mut dst[size_of::<CLoadRec>()..len];
    body.fill(0);
    crate::table::f2::pg::fill_tuple(
        ld.desc.cast(),
        vals_p.cast_mut(),
        isnull.as_ptr().cast_mut(),
        body.as_mut_ptr().cast(),
        hoff as u8,
        len - size_of::<CLoadRec>() - hoff,
        hasnull,
    )?;
    Ok(true)
}
fn finish_pub_batch(
    rel: &HostRel,
    st: &F1TblRel,
    pub_batch: Option<(Vec<CSiftSegEntry>, bool)>,
) -> Result<(), SiftError> {
    if let Some((segs, need_unlock)) = pub_batch {
        let res = if !segs.is_empty() { load_publish_all_rs(rel, st, &segs) } else { Ok(()) };
        if need_unlock {
            let _ = crate::table::f2::pg::unlock_page(rel.as_ptr(), SIFT_LOAD_LOCK_BLKNO as u32, SHARE_LOCK);
        }
        res?;
    }
    Ok(())
}
fn flush_load_rs(ld: &mut LoadState, rel: &HostRel, parallel: bool) -> Result<(), SiftError> {
    let st = tbl_rel(rel)?;
    let pub_out: Option<(Vec<CSiftSegEntry>, bool)> = if ld.stream {
        if let Some(out) = ld.out.as_mut() {
            out.reopened(rel);
        }
        if ld.n > 0 {
            ld.end_stream_unit()?;
        }
        ld.end_stream_segment()?;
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
pub(crate) unsafe fn load_publish_c_rs(ld: NonNull<LoadState>) -> Result<(), SiftError> {
    // SAFETY: caller passes a live `LoadState` from the backend load registry.
    if !load_refused_c_rs(unsafe { ld.as_ref() }) {
        unsafe { flush_and_drop_rs(ld)? };
    }
    Ok(())
}
unsafe fn flush_and_drop_rs(mut ld: NonNull<LoadState>) -> Result<(), SiftError> {
    // SAFETY: `ld` is a live `LoadState` from the per-backend load registry.
    let relid = unsafe { ld.as_ref().relid };
    let rel = crate::table::f2::pg::try_open_table(relid, ROW_EXCL_LOCK as i32)?;
    let res = if !rel.is_null() {
        // SAFETY: `rel` is open and `ld` is live until `drop_load_rs`.
        let r = unsafe {
            let ld_ref = ld.as_mut();
            if !load_refused_c_rs(ld_ref) { flush_load_rs(ld_ref, &*rel, false) } else { Ok(()) }
        };
        let _ = crate::table::f2::pg::close_table(rel, 0);
        r
    } else {
        Ok(())
    };
    // SAFETY: `ld` is being removed from the registry and its context freed.
    let _ = unsafe { drop_load_rs(ld) };
    res
}
pub(crate) unsafe extern "C" fn sift_rs_f1_load_xact_event(ev: c_int, _arg: *mut c_void) {
    sift_pg_base::ffi_catch_or!((), {
        let _ = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 100);
        if !matches!(ev, 0 | 2 | 4 | 5 | 6) {
            return;
        }
        // SAFETY: PostgreSQL transaction callback.
        unsafe {
            tbl_pg_void(ptr::null_mut(), || {
                loop {
                    let snap = sift_rs_f1_load_reg_snap(false, 0);
                    if snap.is_empty() {
                        break;
                    }
                    for ld in snap {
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
    })
}
pub(crate) unsafe extern "C" fn sift_rs_f1_load_subxact_event(ev: c_int, my: u32, _par: u32, _arg: *mut c_void) {
    sift_pg_base::ffi_catch_or!((), {
        if ev != 3 && ev != 2 {
            return;
        }
        // SAFETY: PostgreSQL subtransaction callback.
        unsafe {
            tbl_pg_void(ptr::null_mut(), || {
                loop {
                    let snap = sift_rs_f1_load_reg_snap(true, my);
                    if snap.is_empty() {
                        break;
                    }
                    for ld in snap {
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
    })
}
pub(crate) fn load_wanted_rs(rel: &HostRel, st: &F1TblRel, frozen: bool) -> Result<bool, SiftError> {
    let rel_ptr = rel.as_ptr();
    let relid = tbl_q(Q_REL_OID, rel_ptr.cast(), ptr::null(), 0) as u32;
    if let Some(existing) = sift_rs_f1_load_reg_find(relid) {
        // SAFETY: `existing` is a live `LoadState` in the backend registry.
        return Ok(!load_refused_c_rs(unsafe { existing.as_ref() }));
    }
    let reg = !LOAD_CBS_REG.swap(true, Ordering::Relaxed);
    let in_rec = tbl_q(Q_F1_LOAD_FIELDS, ptr::null(), ptr::null(), 5) != 0;
    let refused = in_rec || !bulk_refusal_rs(rel)?.is_null();
    let ring_ok = if !refused {
        tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 2) != 0 && !load_row_work_unsafe_in_parallel_mode_rs(rel)?
    } else {
        false
    };
    if !refused {
        layout_of_rs(rel, st)?;
    }
    let unit_kb = if !refused { f1_opt_int_rs(st.opts.get(), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT) } else { 0 };
    let lg = if !refused { load_groups_rs(rel, st) } else { 0 };
    sift_xact_touch();
    if reg {
        sift_xact_callback(Some(sift_rs_f1_load_xact_event), ptr::null_mut());
        sift_subxact_callback(Some(sift_rs_f1_load_subxact_event), ptr::null_mut());
    }
    // SAFETY: reads PostgreSQL's `TopTransactionContext` global.
    let top_cx = unsafe { sift_pg_sys::pg::TopTransactionContext };
    let cxt = crate::table::f2::pg::alloc_context(top_cx.cast(), true)?;
    let subid = crate::table::f2::leaf_fast::subtransaction()? as u32;
    let desc = crate::table::f2::leaf_fast::relation_desc(rel_ptr.cast());
    let natts = crate::table::f2::leaf_fast::natts(desc.cast())? as usize;
    let mut out = None;
    if !refused && lg <= 1 && crate::table::f2::pg::try_lock_page(rel_ptr, SIFT_LOAD_LOCK_BLKNO as u32, SHARE_LOCK)? {
        let spec = SealSpec { vers: !frozen, expect: 0, budget: load_budget() };
        // SAFETY: `cxt` was just allocated above.
        out = Some(Sealer::within(rel, st, unsafe { &*cxt.cast() }, spec)?);
    }
    let mut run = CLoadRun::default();
    run.limit_kb = unit_kb;
    run.vers = !frozen;
    let state = LoadState {
        relid,
        cxt: cxt.cast(),
        desc: desc.cast(),
        natts,
        refused,
        stream: out.is_some(),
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
        out,
        segs: Vec::new(),
        rl: None,
    };
    // SAFETY: `cxt` was just allocated above.
    let ld = box_in_mcxt(unsafe { cxt.cast::<HostMemCtx>().as_ref() }, state)?;
    let ld_nn = NonNull::new(ld).ok_or_else(|| SiftError::invariant("box_in_mcxt returned null"))?;
    sift_rs_f1_load_reg_put(relid, ld_nn, subid);
    Ok(!refused)
}
pub(crate) fn load_row_rs(
    rel: &HostRel,
    st: &F1TblRel,
    vals_usize: &[usize],
    isnull_sl: &[bool],
    cid: u32,
    tid_out: &mut CItemPointerData,
) -> Result<(), SiftError> {
    let rel_ptr = rel.as_ptr();
    let relid = tbl_q(Q_REL_OID, rel_ptr.cast(), ptr::null(), 0) as u32;
    let mut ld_nn =
        sift_rs_f1_load_reg_find(relid).ok_or_else(|| SiftError::invariant("missing load state for relation"))?;
    // SAFETY: `load_wanted_rs` registered a live `LoadState` for `relid`.
    let ld = unsafe { ld_nn.as_mut() };
    let lg = load_groups_rs(rel, st);
    let datasize = crate::table::f2::pg::data_size(
        ld.desc.cast(),
        vals_usize.as_ptr().cast_mut().cast(),
        isnull_sl.as_ptr().cast_mut().cast(),
    )?;
    // SAFETY: on 64-bit PostgreSQL targets, `usize` and `u64` have identical size and alignment.
    let vals_p: *const u64 = vals_usize.as_ptr().cast();
    let vals_u64 = unsafe { opt_slice(vals_p, vals_usize.len()) };
    let mut pub_batch: Option<(Vec<CSiftSegEntry>, bool)> = None;
    if ld.stream {
        if ld.open && (ld.n >= LOAD_SB_ROWS || ld.bytes >= ld.unit_bytes()) {
            ld.end_stream_unit()?;
            if ld.out.as_ref().is_some_and(Sealer::is_full) {
                ld.end_stream_segment()?;
            }
        }
        if !ld.open {
            load_reserve_run_rs(ld, rel, st, lg)?;
            if ld.out.as_ref().is_some_and(Sealer::is_open) && ld.run.first != ld.seg_next {
                ld.end_stream_segment()?;
            }
        }
        let vb =
            ld.run.first + (ld.run.units as u64) * u64::from(SIFT_TBL_VBLOCKS_SB) + ld.n / u64::from(SIFT_TBL_MAX_OFF);
        let tid = CItemPointerData::new(vb as u32, (ld.n % u64::from(SIFT_TBL_MAX_OFF) + 1) as u16);
        let version = if ld.run.vers { Some((crate::table::f2::pg::current_xid()? as u32, cid)) } else { None };
        let out = ld.out.as_mut().ok_or_else(|| SiftError::invariant("segment writer not initialized"))?;
        out.reopened(rel);
        // SAFETY: caller gives valid datums for one row of `rel`.
        let row = unsafe { RowDatums::new(vals_usize, isnull_sl) };
        if ld.n == 0 {
            out.begin_superblock((vb / u64::from(SIFT_SB_PAGES)) as u32)?;
        }
        out.add(tid, RowSource::Values(row), version)?;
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
            if load_put_row_rs(ld, vals_u64, isnull_sl, cid, datasize)? {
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
    let hoff = MIN_TUP_BITS_OFF + if isnull_sl.iter().any(|&n| n) { (ld.natts + 7) / 8 } else { 0 };
    ld.bytes += maxalign(hoff) + datasize;
    finish_pub_batch(rel, st, pub_batch)?;
    let (mut vb, mut off) = (0u32, 0u16);
    sift_rs_f1_load_row_tid(first_vb, unit_idx, row_idx as u32, &mut vb, &mut off);
    *tid_out = CItemPointerData::new(vb, off);
    Ok(())
}
pub(crate) fn load_finish_rs(rel: &HostRel) -> Result<(), SiftError> {
    let relid = tbl_q(Q_REL_OID, rel.as_ptr().cast(), ptr::null(), 0) as u32;
    let Some(mut ld) = sift_rs_f1_load_reg_find(relid) else {
        return Ok(());
    };
    let active_snap = tbl_q(Q_F1_LOAD_FIELDS, ptr::null(), ptr::null(), 6) != 0;
    // SAFETY: `ld` is live until `drop_load_rs` and `rel` is open.
    let res = unsafe {
        let ld_ref = ld.as_mut();
        if !load_refused_c_rs(ld_ref) { flush_load_rs(ld_ref, rel, active_snap) } else { Ok(()) }
    };
    // SAFETY: `ld` is being removed from the registry and its context freed.
    let _ = unsafe { drop_load_rs(ld) };
    res
}
pub unsafe extern "C" fn sift_tbl_load_worker_rs(_seg: *mut sift_abi::handles::DsmSegment, toc: *mut c_void) {
    // SAFETY: PostgreSQL parallel worker entry point passes a live `shm_toc`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let toc = toc
                .cast::<crate::dml::load_ring::ShmToc>()
                .as_ref()
                .ok_or_else(|| SiftError::invariant("null parallel load toc"))?;
            worker_main_rs(toc, false)
        });
    }
}
pub unsafe extern "C" fn sift_tbl_load_ring_worker_rs(_seg: *mut sift_abi::handles::DsmSegment, toc: *mut c_void) {
    // SAFETY: PostgreSQL parallel worker entry point passes a live `shm_toc`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let toc = toc
                .cast::<crate::dml::load_ring::ShmToc>()
                .as_ref()
                .ok_or_else(|| SiftError::invariant("null parallel load ring toc"))?;
            worker_main_rs(toc, true)
        });
    }
}
