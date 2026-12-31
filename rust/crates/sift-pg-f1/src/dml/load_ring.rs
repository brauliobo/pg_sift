pub(crate) use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::abi::consts::{EXCLUSIVE_LOCK, SHARE_LOCK};
use crate::dml::c_prims::{ptr_at, rd_at, rel_off, wr_at};
use crate::dml::core::dir_backpressure_rs;
use crate::dml::core_orch::tbl_rel_impl;
use crate::dml::heap_tuple::TupleRef;
use crate::dml::leaf::{
    LOAD_MAX_GROUPS, LOAD_MAX_UNITS, LOAD_PARALLEL_BYTES, LOAD_PUBLISH, LOAD_RING_ROOM, LOAD_RING_UNITS, LOAD_SBS,
    Q_F1_GUC_VAL, SIFT_SB_PAGES, SIFT_TBL_MAX_OFF, SIFT_TBL_VBLOCKS_SB,
};
use crate::dml::maint_load::{sift_rs_f1_load_ring_nslots, sift_rs_f1_load_share_units};
use crate::dml::seal::{RowSource, SealSpec, Sealer};
use crate::host::{sift_mem_budget_bytes, sift_wait_event};
use crate::store::dir_edit::update_dir;
use crate::store::entry::sift_dir_reload;
use crate::store::types::CSiftSegEntry;
use crate::table::f2::leaf::{Q_REL_OID, tbl_q};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::HeapTupleData;
pub const SIFT_LOAD_LOCK_BLKNO: u64 = 5;
pub const SIFT_ACTIVE_LOCK_BLKNO: u64 = 2;
const SIFT_WAIT_LOAD_RING: c_int = 3;
#[cfg(feature = "testing")]
const SIFT_TEST_PHASE_TBL_LOAD: i64 = 68;
#[cfg(feature = "testing")]
const SIFT_TEST_PHASE_TBL_PUBLISH: i64 = 69;
#[cfg(feature = "testing")]
const SIFT_TEST_PHASE_TBL_STOP: i64 = 70;
unsafe extern "C" {
    pub(crate) static max_parallel_maintenance_workers: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static sift_test_load_publish: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static sift_test_load_reap_late: bool;
    #[cfg(feature = "testing")]
    pub(crate) static sift_tbl_vblock_floor: c_int;
}
pub(crate) use crate::common::align8 as maxalign;
pub(crate) fn load_budget() -> usize {
    #[cfg(feature = "testing")]
    {
        let kb = crate::dml::maint_load::sift_test_load_segment_kb.load(core::sync::atomic::Ordering::Relaxed);
        if kb > 0 {
            return kb as usize * 1024;
        }
    }
    sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2)
}
#[inline]
pub(crate) fn load_parallel_bytes_rs() -> usize {
    #[cfg(feature = "testing")]
    {
        let v = crate::dml::maint_load::sift_test_load_unit_bytes.load(core::sync::atomic::Ordering::Relaxed);
        if v > 0 {
            return (v as usize) * 1024 * (LOAD_SBS as usize);
        }
    }
    LOAD_PARALLEL_BYTES
}
#[inline]
fn load_publish_threshold() -> usize {
    #[cfg(feature = "testing")]
    {
        let v = unsafe { sift_test_load_publish };
        if v > 0 {
            return v as usize;
        }
    }
    LOAD_PUBLISH as usize
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CLoadRun {
    pub common: [u8; 44],
    pub _pad0: u32,
    pub first: u64,
    pub xid: u32,
    pub limit_kb: c_int,
    pub vers: bool,
    pub _pad1: [u8; 3],
    pub units: c_int,
    pub per: c_int,
    pub urows: [u32; LOAD_MAX_UNITS],
    pub uoff: [usize; LOAD_MAX_UNITS + 1],
}
impl Default for CLoadRun {
    fn default() -> Self {
        Self {
            common: [0; 44],
            _pad0: 0,
            first: 0,
            xid: 0,
            limit_kb: 0,
            vers: false,
            _pad1: [0; 3],
            units: 0,
            per: 0,
            urows: [0; LOAD_MAX_UNITS],
            uoff: [0; LOAD_MAX_UNITS + 1],
        }
    }
}
#[repr(C)]
pub(crate) struct CLoadRec {
    pub len: u32,
    pub cid: u32,
}
#[repr(C)]
pub(crate) struct CLoadShared {
    pub run: CLoadRun,
    pub ngroups: c_int,
    pub next: AtomicU32,
}
#[repr(C)]
pub(crate) struct CLoadSlot {
    pub claim: AtomicU64,
    pub done: AtomicU32,
    pub _pad: u32,
    pub run: CLoadRun,
    pub segs: [CSiftSegEntry; LOAD_MAX_GROUPS],
}
#[repr(C)]
pub(crate) struct CLoadRing {
    pub common: [u8; 44],
    pub cv: [u8; 12],
    pub closed: AtomicU32,
    pub nslots: c_int,
    pub cap: usize,
    pub data_off: usize,
}
pub(crate) struct LoadRingLeader {
    pub ldr: *mut c_void,
    pub rg: *mut CLoadRing,
    pub participants: c_int,
    pub head: u64,
    pub tail: u64,
    pub seq: u32,
    pub segs: Vec<CSiftSegEntry>,
}
/// Adds the written groups of a load to the directory.
pub(crate) fn publish_groups(rel: *mut sift_abi::HostRel, segs: &[CSiftSegEntry]) -> Result<(), SiftError> {
    update_dir(rel, segs.len(), |dir| {
        dir.publish(segs);
        dir.meta.sum_dl += segs.iter().map(|s| s.sum_dl).sum::<u64>();
    })
}
#[inline]
pub(crate) unsafe fn ring_slot(rg: *mut CLoadRing, idx: usize) -> *mut CLoadSlot {
    unsafe { rg.add(1).cast::<CLoadSlot>().add(idx) }
}
#[inline]
pub(crate) unsafe fn ring_slot_rows(rg: *mut CLoadRing, idx: usize) -> *mut u8 {
    unsafe {
        let rgr = &*rg;
        rg.cast::<u8>().add(rgr.data_off + idx * rgr.cap)
    }
}
#[inline]
pub(crate) unsafe fn ring_cv_ptr(rg: *mut CLoadRing) -> *mut sift_pg_base::sys::pg::ConditionVariable {
    unsafe { rg.cast::<u8>().add(core::mem::offset_of!(CLoadRing, cv)).cast() }
}
pub(crate) fn ring_room_rs(st: *mut sift_abi::HostTableState, pending: c_int) -> bool {
    unsafe {
        let dir: *const c_void = rd_at(st, rel_off::DIR);
        let nsegs: c_int = rd_at(dir, crate::dml::c_prims::dir_off::NSEGS);
        let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
        !dir_backpressure_rs(st) && nsegs + pending + LOAD_RING_ROOM <= max_segs
    }
}
/// Writes group `g` of the rows of a load into a segment.
///
/// # Safety
/// `rel` is open, and `rows` holds the rows that `r` describes.
pub(crate) unsafe fn load_write_group_rs(
    r: &CLoadRun,
    rows: *const u8,
    rel: *mut sift_abi::HostRel,
    g: c_int,
) -> Result<CSiftSegEntry, SiftError> {
    let st = tbl_rel_impl(rel)?;
    let spec = SealSpec { vers: r.vers, expect: (LOAD_SBS as u64) * (r.limit_kb as u64) * 1024, budget: load_budget() };
    // SAFETY: the caller keeps `rel` open.
    let mut out = unsafe { Sealer::new(rel, st.cast(), spec) }?;
    #[cfg(feature = "testing")]
    crate::table::f2::pg::phase_wait(SIFT_TEST_PHASE_TBL_LOAD as i32)?;
    let (first, end) = ((g * r.per) as usize, r.units.min((g + 1) * r.per) as usize);
    for u in first..end {
        let vblock = r.first + (u as u64) * u64::from(SIFT_TBL_VBLOCKS_SB);
        crate::table::f2::leaf_fast::check_interrupts()?;
        out.begin_superblock((vblock / u64::from(SIFT_SB_PAGES)) as u32)?;
        // SAFETY: the unit starts here, and every row says where the next one is.
        let mut at = unsafe { rows.add(r.uoff[u]) };
        for n in 0..r.urows[u] {
            // SAFETY: `at` is at a row of the unit: its header and then the tuple.
            let (rec, data) = unsafe { (&*at.cast::<CLoadRec>(), at.add(size_of::<CLoadRec>())) };
            let mut tuple = HeapTupleData {
                t_len: rec.len - size_of::<CLoadRec>() as u32,
                t_data: data.cast_mut().cast(),
                ..HeapTupleData::new_zeroed()
            };
            let tid = CItemPointerData::new(
                (vblock + u64::from(n / SIFT_TBL_MAX_OFF)) as u32,
                (n % SIFT_TBL_MAX_OFF + 1) as u16,
            );
            // SAFETY: the tuple lives until the row was added.
            let row = RowSource::Tuple(unsafe { TupleRef::new(&raw mut tuple) }?);
            out.add(tid, row, r.vers.then_some((r.xid, rec.cid)))?;
            // SAFETY: as above.
            at = unsafe { at.add(maxalign(rec.len as usize)) };
        }
    }
    out.finish()?.ok_or_else(|| SiftError::invariant("a group of a load has rows"))
}
pub(crate) fn ring_claim_rs(rg: *mut CLoadRing) -> Option<(*mut CLoadSlot, c_int)> {
    unsafe {
        let nslots = (&*rg).nslots.max(0) as usize;
        for i in 0..nslots {
            let sl_ptr = ring_slot(rg, i);
            let sl = &*sl_ptr;
            let mut c = sl.claim.load(Ordering::Acquire);
            while (c & 0xff) < ((c >> 8) & 0xff) {
                match sl.claim.compare_exchange_weak(c, c + 1, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => return Some((sl_ptr, (c & 0xff) as c_int)),
                    Err(cur) => c = cur,
                }
            }
        }
        None
    }
}
pub(crate) fn ring_write_rs(
    rg: *mut CLoadRing,
    sl_ptr: *mut CLoadSlot,
    g: c_int,
    rel: *mut sift_abi::HostRel,
) -> Result<(), SiftError> {
    let idx = unsafe { sl_ptr.offset_from(ring_slot(rg, 0)) } as usize;
    let rows = unsafe { ring_slot_rows(rg, idx) };
    let sl = unsafe { &mut *sl_ptr };
    let run = sl.run;
    // SAFETY: the slot was filled before the claim, and the load keeps `rel` open.
    sl.segs[g as usize] = unsafe { load_write_group_rs(&run, rows, rel, g) }?;
    let done = sl.done.fetch_add(1, Ordering::AcqRel) + 1;
    let need = ((sl.claim.load(Ordering::Acquire) >> 8) & 0xff) as u32;
    if done == need {
        crate::table::f2::pg::cv_broadcast(unsafe { ring_cv_ptr(rg) }.cast())?;
    }
    Ok(())
}
pub(crate) fn ring_reap_rs(
    rl: &mut LoadRingLeader,
    rel: *mut sift_abi::HostRel,
    wait: bool,
) -> Result<bool, SiftError> {
    let rg = rl.rg;
    let nslots = unsafe { (&*rg).nslots as u64 };
    let sl = unsafe { &*ring_slot(rg, (rl.tail % nslots) as usize) };
    let is_ready = || -> bool {
        let done = sl.done.load(Ordering::Acquire);
        let need = ((sl.claim.load(Ordering::Acquire) >> 8) & 0xff) as u32;
        done == need
    };
    if rl.tail == rl.head || (!wait && !is_ready()) {
        return Ok(false);
    }
    let cv = unsafe { ring_cv_ptr(rg) };
    let we = sift_wait_event(SIFT_WAIT_LOAD_RING as u32);
    crate::table::f2::pg::cv_prepare(cv.cast())?;
    while !is_ready() {
        if let Some((other, g)) = ring_claim_rs(rg) {
            crate::table::f2::pg::cv_cancel()?;
            ring_write_rs(rg, other, g, rel)?;
            crate::table::f2::pg::cv_prepare(cv.cast())?;
            continue;
        }
        crate::table::f2::pg::cv_sleep(cv, we)?;
    }
    crate::table::f2::pg::cv_cancel()?;
    fence(Ordering::Acquire);
    let ng = ((sl.claim.load(Ordering::Acquire) >> 8) & 0xff) as usize;
    rl.segs.extend_from_slice(&sl.segs[..ng]);
    rl.tail += 1;
    Ok(true)
}
pub(crate) fn ring_publish_inline_rs(
    rl: &mut LoadRingLeader,
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
) -> Result<bool, SiftError> {
    #[cfg(feature = "testing")]
    if unsafe { sift_test_load_reap_late } {
        let rg = rl.rg;
        let nslots = unsafe { (&*rg).nslots as u64 };
        let cv = unsafe { ring_cv_ptr(rg) };
        let we = sift_wait_event(SIFT_WAIT_LOAD_RING as u32);
        for t in rl.tail..rl.head {
            let late = unsafe { &*ring_slot(rg, (t % nslots) as usize) };
            crate::table::f2::pg::cv_prepare(cv.cast())?;
            while late.done.load(Ordering::Acquire) != ((late.claim.load(Ordering::Acquire) >> 8) & 0xff) as u32 {
                crate::table::f2::pg::cv_sleep(cv, we)?;
            }
            crate::table::f2::pg::cv_cancel()?;
        }
    }
    while ring_reap_rs(rl, rel, false)? {}
    let st_cxt: *mut sift_abi::HostMemCtx = unsafe { rd_at(st, rel_off::CXT) };
    let dir_slot = unsafe { ptr_at(st.cast(), rel_off::DIR) };
    unsafe { sift_dir_reload(rel, dir_slot.cast(), st_cxt) };
    let mut pub_ok = true;
    if rl.segs.len() >= load_publish_threshold() {
        #[cfg(feature = "testing")]
        crate::table::f2::pg::phase_wait(SIFT_TEST_PHASE_TBL_PUBLISH as i32)?;
        crate::table::f2::pg::lock_page(rel, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK)?;
        unsafe { sift_dir_reload(rel, dir_slot.cast(), st_cxt) };
        let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
        let nsegs: c_int = unsafe { rd_at(dir, crate::dml::c_prims::dir_off::NSEGS) };
        let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
        if nsegs + rl.segs.len() as c_int > max_segs - 2 || dir_backpressure_rs(st) {
            let _ = crate::table::f2::pg::unlock_page(rel, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK);
            pub_ok = false;
        } else {
            let upd = publish_groups(rel, &rl.segs);
            let _ = crate::table::f2::pg::unlock_page(rel, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK);
            upd?;
            rl.segs.clear();
        }
    }
    Ok(pub_ok && ring_room_rs(st, rl.segs.len() as c_int + (rl.head - rl.tail) as c_int))
}
pub(crate) fn ring_start_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    cxt: *mut sift_abi::HostMemCtx,
    unit_kb: c_int,
    rows_buf: &[u8],
) -> Result<Option<(LoadRingLeader, *mut u8, usize)>, SiftError> {
    let nw = unsafe { max_parallel_maintenance_workers }.min((LOAD_MAX_GROUPS - 1) as c_int);
    let cap = (LOAD_RING_UNITS as usize) * (unit_kb as usize) * 1024 / 4 * 5;
    let maint_mem = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) as u64;
    let ns = sift_rs_f1_load_ring_nslots(nw, maint_mem, cap);
    let head = maxalign(size_of::<CLoadRing>() + (ns as usize) * size_of::<CLoadSlot>());
    let st_cxt: *mut sift_abi::HostMemCtx = unsafe { rd_at(st, rel_off::CXT) };
    let dir_slot = unsafe { ptr_at(st.cast(), rel_off::DIR) };
    unsafe { sift_dir_reload(rel, dir_slot.cast(), st_cxt) };
    if !ring_room_rs(st, 0) || !crate::table::f2::pg::try_lock_page(rel, SIFT_LOAD_LOCK_BLKNO as u32, SHARE_LOCK)? {
        return Ok(None);
    }
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cxt) };
    let start_res = (|| -> Result<Option<(LoadRingLeader, *mut u8, usize)>, SiftError> {
        crate::table::f2::pg::current_xid()?;
        let ldr = crate::table::f2::pg::parallel_enter(false)?;
        let setup_ok = crate::table::f2::pg::parallel_setup(
            ldr,
            c"sift_tbl_load_ring_worker".as_ptr().cast_mut(),
            head + (ns as usize) * cap,
            size_of::<u64>(),
            nw,
        )?;
        if setup_ok {
            let rg_ptr: *mut CLoadRing = unsafe { rd_at(ldr, 24) };
            let rg = unsafe { &mut *rg_ptr };
            let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
            rg.common.fill(0);
            unsafe { wr_at((&raw mut rg.common), 0, relid) };
            crate::table::f2::pg::cv_init((&raw mut rg.cv).cast())?;
            rg.closed.store(0, Ordering::Release);
            rg.nslots = ns;
            rg.cap = cap;
            rg.data_off = head;
            for i in 0..(ns as usize) {
                let sl = unsafe { &*ring_slot(rg_ptr, i) };
                sl.claim.store(0, Ordering::Release);
                sl.done.store(0, Ordering::Release);
            }
            if (crate::table::f2::pg::launch_workers(ldr)? as u64) > 0 {
                let pcxt: *const c_void = unsafe { rd_at(ldr, 0) };
                let launched: c_int = unsafe { rd_at(pcxt, 28) };
                let dst = unsafe { ring_slot_rows(rg_ptr, 0) };
                unsafe { sift_pg_base::guard::write_slice(dst, rows_buf.as_ref()) };
                let rl = LoadRingLeader {
                    ldr: ldr.cast(),
                    rg: rg_ptr,
                    participants: 1 + launched,
                    head: 0,
                    tail: 0,
                    seq: 0,
                    segs: Vec::with_capacity(16),
                };
                return Ok(Some((rl, dst, cap.min(i32::MAX as usize))));
            }
            let _ = crate::table::f2::pg::parallel_end(ldr);
        }
        Ok(None)
    })();
    drop(_old_mcxt);
    match start_res {
        Ok(Some(v)) => Ok(Some(v)),
        other => {
            let _ = crate::table::f2::pg::unlock_page(rel, SIFT_LOAD_LOCK_BLKNO as u32, SHARE_LOCK);
            other
        }
    }
}
fn take_shared_groups(
    sh_ptr: *mut CLoadShared,
    parts_p: *mut CSiftSegEntry,
    rel: *mut sift_abi::HostRel,
) -> Result<(), SiftError> {
    unsafe {
        let sh = &*sh_ptr;
        let ng = sh.ngroups;
        let parts = opt_slice_mut(parts_p, ng.max(0) as usize);
        loop {
            let g = sh.next.fetch_add(1, Ordering::AcqRel) as c_int;
            if g >= ng {
                break;
            }
            parts[g as usize] = load_write_group_rs(&sh.run, sh_ptr.add(1).cast(), rel, g)?;
        }
        Ok(())
    }
}
pub(crate) fn par_run_groups_rs(
    r: &mut CLoadRun,
    rows: &[u8],
    rel: *mut sift_abi::HostRel,
    parts: c_int,
) -> Result<Vec<CSiftSegEntry>, SiftError> {
    unsafe {
        let ng = sift_rs_f1_load_share_units(r.units, rows.len(), load_parallel_bytes_rs(), parts, &mut r.per);
        r.xid = if r.vers { crate::table::f2::pg::current_xid()? } else { 0 };
        let mut segs = vec![CSiftSegEntry::default(); ng as usize];
        crate::table::f2::pg::lock_page(rel, SIFT_LOAD_LOCK_BLKNO as u32, SHARE_LOCK)?;
        let mut ran_par = false;
        if parts > 1 && ng > 1 {
            let nw = (ng - 1).min(max_parallel_maintenance_workers);
            let rowsz = r.uoff[r.units as usize];
            crate::table::f2::pg::current_xid()?;
            let ldr = crate::table::f2::pg::parallel_enter(false)?;
            let setup_ok = crate::table::f2::pg::parallel_setup(
                ldr,
                c"sift_tbl_load_worker".as_ptr().cast_mut(),
                size_of::<CLoadShared>() + rowsz,
                ng as usize * size_of::<CSiftSegEntry>(),
                nw,
            )?;
            if setup_ok {
                let sh_ptr: *mut CLoadShared = rd_at(ldr, 24);
                let sh = &mut *sh_ptr;
                let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
                sh.run = *r;
                sh.run.common.fill(0);
                wr_at((&raw mut sh.run.common), 0, relid);
                sift_pg_base::guard::copy_opt(rows.as_ptr(), sh_ptr.add(1).cast::<u8>(), rowsz);
                sh.ngroups = ng;
                sh.next.store(0, Ordering::Release);
                if crate::table::f2::pg::parallel_launch(ldr, c"sift_table".as_ptr().cast_mut(), rel, nw)? {
                    let parts_p: *mut CSiftSegEntry = rd_at(ldr, 32);
                    take_shared_groups(sh_ptr, parts_p, rel)?;
                    crate::table::f2::pg::parallel_wait(ldr)?;
                    sift_pg_base::guard::copy_opt(parts_p, segs.as_mut_ptr(), ng.max(0) as usize);
                    crate::table::f2::pg::parallel_end(ldr)?;
                    ran_par = true;
                }
            }
        }
        if !ran_par {
            for g in 0..ng {
                segs[g as usize] = load_write_group_rs(r, rows.as_ptr(), rel, g)?;
            }
        }
        Ok(segs)
    }
}
pub(crate) fn ring_stop_drain_rs(
    rl: &mut LoadRingLeader,
    rel: *mut sift_abi::HostRel,
) -> Result<Vec<CSiftSegEntry>, SiftError> {
    let rg = rl.rg;
    unsafe { (&*rg).closed.store(1, Ordering::Release) };
    let cv = unsafe { ring_cv_ptr(rg) };
    crate::table::f2::pg::cv_broadcast(cv.cast())?;
    while let Some((sl, g)) = ring_claim_rs(rg) {
        ring_write_rs(rg, sl, g, rel)?;
    }
    while rl.tail < rl.head {
        let _ = ring_reap_rs(rl, rel, true)?;
    }
    crate::table::f2::pg::parallel_wait(rl.ldr.cast())?;
    crate::table::f2::pg::parallel_end(rl.ldr.cast())?;
    #[cfg(feature = "testing")]
    crate::table::f2::pg::phase_wait(SIFT_TEST_PHASE_TBL_STOP as i32)?;
    Ok(core::mem::take(&mut rl.segs))
}
pub(crate) fn worker_main_rs(toc: *mut c_void, is_ring: bool) -> Result<(), SiftError> {
    let mut w = [0u8; 72];
    crate::table::f2::pg::worker_begin(w.as_mut_ptr().cast(), toc)?;
    let heap: *mut sift_abi::HostRel = unsafe { rd_at(w.as_ptr(), 24) };
    let shared: *mut c_void = unsafe { rd_at(w.as_ptr(), 8) };
    let parts: *mut CSiftSegEntry = unsafe { rd_at(w.as_ptr(), 16) };
    let res = (|| -> Result<(), SiftError> {
        if !is_ring {
            take_shared_groups(shared.cast::<CLoadShared>(), parts, heap)?;
        } else {
            let rg = shared.cast::<CLoadRing>();
            let cv = unsafe { ring_cv_ptr(rg) };
            let we = sift_wait_event(SIFT_WAIT_LOAD_RING as u32);
            loop {
                crate::table::f2::pg::cv_prepare(cv.cast())?;
                let claimed = loop {
                    if let Some(hit) = ring_claim_rs(rg) {
                        break Some(hit);
                    }
                    if unsafe { (&*rg).closed.load(Ordering::Acquire) } != 0 {
                        break None;
                    }
                    crate::table::f2::pg::cv_sleep(cv, we)?;
                };
                crate::table::f2::pg::cv_cancel()?;
                let Some((sl, g)) = claimed else {
                    break;
                };
                ring_write_rs(rg, sl, g, heap)?;
            }
        }
        Ok(())
    })();
    let _ = crate::table::f2::pg::worker_end(w.as_mut_ptr().cast());
    res
}
