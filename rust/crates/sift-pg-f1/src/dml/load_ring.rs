pub(crate) use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::abi::consts::{EXCLUSIVE_LOCK, SHARE_LOCK};
use crate::dml::core_orch::{F1TblRel, tbl_rel};
use crate::dml::heap_tuple::TupleRef;
use crate::dml::leaf::{
    LOAD_MAX_GROUPS, LOAD_MAX_UNITS, LOAD_PARALLEL_BYTES, LOAD_PUBLISH, LOAD_RING_ROOM, LOAD_RING_UNITS, LOAD_SBS,
    Q_F1_GUC_VAL, SIFT_SB_PAGES, SIFT_TBL_MAX_OFF, SIFT_TBL_VBLOCKS_SB,
};
use crate::dml::maint_load::{sift_rs_f1_load_ring_nslots, sift_rs_f1_load_share_units};
use crate::dml::seal::{RowSource, SealSpec, Sealer};
use crate::host::{sift_mem_budget_bytes, sift_wait_event};
use crate::store::dir_edit::update_dir;
use crate::store::types::CSiftSegEntry;
use crate::table::f2::leaf::{Q_REL_OID, tbl_q};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{HeapTupleData, ParallelContext};
use std::rc::Rc;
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
/// C-ABI `SiftParLeader` (`postgres/include/core/scan_types.h`).
#[repr(C)]
struct F1ParLeader {
    pcxt: *mut ParallelContext,
    aux_workers: c_int,
    paced: bool,
    snapshot: *mut HostSnap,
    shared: *mut c_void,
    parts: *mut c_void,
    walusage: *mut c_void,
    bufferusage: *mut c_void,
}
/// C-ABI `SiftParWorker` (`postgres/include/core/scan_types.h`).
#[repr(C)]
struct F1ParWorker {
    toc: *mut c_void,
    shared: *mut c_void,
    parts: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
    snapshot: *mut HostSnap,
    heaplock: c_int,
    indexlock: c_int,
    restored: bool,
}
sift_pg_base::from_zeros!(F1ParWorker);
const _: () = {
    assert!(offset_of!(F1ParLeader, shared) == 24 && offset_of!(F1ParLeader, parts) == 32);
    assert!(offset_of!(F1ParWorker, shared) == 8 && offset_of!(F1ParWorker, parts) == 16);
    assert!(offset_of!(F1ParWorker, heap) == 24 && size_of::<F1ParWorker>() == 72);
};
pub(crate) fn load_budget() -> usize {
    #[cfg(feature = "testing")]
    {
        let kb = crate::dml::maint_load::sift_test_load_segment_kb.load(Ordering::Relaxed);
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
        let v = crate::dml::maint_load::sift_test_load_unit_bytes.load(Ordering::Relaxed);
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
        // SAFETY: `sift_test_load_publish` is a plain `c_int` GUC.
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
    segs: [CSiftSegEntry; LOAD_MAX_GROUPS],
}
#[repr(C)]
pub(crate) struct CLoadRing {
    pub common: [u8; 44],
    cv: core::cell::UnsafeCell<[u8; 12]>,
    pub closed: AtomicU32,
    pub nslots: c_int,
    pub cap: usize,
    pub data_off: usize,
}
impl CLoadRing {
    #[inline]
    pub(crate) fn cv_ptr(&self) -> *mut sift_pg_base::sys::pg::ConditionVariable {
        self.cv.get().cast()
    }
    #[inline]
    pub(crate) fn slot_ptr(&self, idx: usize) -> *mut CLoadSlot {
        assert!(idx < self.nslots.max(0) as usize);
        // SAFETY: `nslots` `CLoadSlot` items immediately follow `CLoadRing` in DSM.
        unsafe { ptr::from_ref(self).add(1).cast::<CLoadSlot>().add(idx).cast_mut() }
    }
    #[inline]
    pub(crate) fn slot_rows_ptr(&self, idx: usize) -> *mut u8 {
        assert!(idx < self.nslots.max(0) as usize);
        // SAFETY: slot `idx` row buffer sits at `data_off + idx * cap` in DSM.
        unsafe { ptr::from_ref(self).cast::<u8>().add(self.data_off + idx * self.cap).cast_mut() }
    }
    #[inline]
    pub(crate) fn slot_rows(&self, idx: usize) -> &[u8] {
        // SAFETY: slot `idx` row buffer holds `self.cap` initialized bytes in DSM.
        unsafe { opt_slice(self.slot_rows_ptr(idx), self.cap) }
    }
}
struct LoadMapping<H, P> {
    leader: NonNull<F1ParLeader>,
    header: NonNull<H>,
    parts: NonNull<[P]>,
}
impl<H, P> LoadMapping<H, P> {
    /// # Safety
    /// The worker must use this layout, with at least one H in bytes. H must accept zeroes and both types fit MAXALIGN.
    unsafe fn setup(
        worker: &core::ffi::CStr,
        bytes: usize,
        count: usize,
        nw: c_int,
    ) -> Result<Option<Self>, SiftError> {
        crate::table::f2::pg::current_xid()?;
        let ldr = crate::table::f2::pg::parallel_enter(false)?;
        if !crate::table::f2::pg::parallel_setup(ldr, worker.as_ptr().cast_mut(), bytes, count * size_of::<P>(), nw)? {
            return Ok(None);
        }
        // SAFETY: successful setup owns both DSM allocations until parallel_end.
        unsafe {
            let leader =
                NonNull::new(ldr.cast::<F1ParLeader>()).ok_or_else(|| SiftError::invariant("missing leader"))?;
            let header = NonNull::new(leader.as_ref().shared.cast::<H>())
                .ok_or_else(|| SiftError::invariant("missing shared header"))?;
            let parts = NonNull::new(leader.as_ref().parts.cast())
                .ok_or_else(|| SiftError::invariant("missing shared results"))?;
            header.as_ptr().write_bytes(0, 1);
            Ok(Some(Self { leader, header, parts: NonNull::slice_from_raw_parts(parts, count) }))
        }
    }
    fn header(&self) -> &H {
        // SAFETY: setup initialized this header and finish consumes the mapping.
        unsafe { self.header.as_ref() }
    }
    fn finish(self) -> Result<(), SiftError> {
        crate::table::f2::pg::parallel_wait(self.leader.as_ptr().cast())?;
        crate::table::f2::pg::parallel_end(self.leader.as_ptr().cast())
    }
}
pub(crate) struct LoadRingLeader {
    mapping: LoadMapping<CLoadRing, u64>,
    _context: Rc<PgMemCtx<'static>>,
    pub participants: c_int,
    head: u64,
    tail: u64,
    seq: u32,
    segs: Vec<CSiftSegEntry>,
}
impl LoadRingLeader {
    pub(crate) fn reserve(&mut self, rel: &HostRel) -> Result<(), SiftError> {
        let slots = self.mapping.header().nslots as u64;
        while self.head - self.tail >= slots {
            ring_reap(self, rel, true)?;
        }
        Ok(())
    }
    pub(crate) fn publish(&mut self, run: CLoadRun, groups: c_int) -> Result<(), SiftError> {
        let ring = self.mapping.header();
        let slots = ring.nslots as u64;
        if !(1..=LOAD_MAX_GROUPS as c_int).contains(&groups) || self.head - self.tail >= slots {
            return Err(SiftError::invariant("no free load slot"));
        }
        let slot = ring.slot_ptr((self.head % slots) as usize);
        self.seq = self.seq.wrapping_add(1);
        let claim = (u64::from(self.seq) << 16) | ((groups as u64) << 8);
        // SAFETY: the head slot is exclusively ours until the release store to claim.
        unsafe {
            (*slot).run = run;
            (*slot).done.store(0, Ordering::Release);
            fence(Ordering::Release);
            (*slot).claim.store(claim, Ordering::Release);
        }
        self.head += 1;
        crate::table::f2::pg::cv_broadcast(ring.cv_ptr().cast())?;
        Ok(())
    }
    pub(crate) fn row_space(&mut self, offset: usize, len: usize) -> Option<&mut [u8]> {
        let ring = self.mapping.header();
        let slots = ring.nslots as u64;
        if self.head - self.tail >= slots || ring.cap.min(i32::MAX as usize).saturating_sub(offset) <= len {
            return None;
        }
        let rows = ring.slot_rows_ptr((self.head % slots) as usize);
        // SAFETY: the leader has exclusive use of the free head slot until publication.
        Some(unsafe { opt_slice_mut(rows.add(offset), len) })
    }
}
/// Adds the written groups of a load to the directory.
pub(crate) fn publish_groups(rel: &HostRel, segs: &[CSiftSegEntry]) -> Result<(), SiftError> {
    update_dir(rel, segs.len(), |dir| {
        dir.publish(segs);
        dir.meta.sum_dl += segs.iter().map(|s| s.sum_dl).sum::<u64>();
    })
}
pub(crate) fn ring_room(st: &F1TblRel, pending: c_int) -> bool {
    let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
    !st.dir_backpressure() && st.dir_nsegs() + pending + LOAD_RING_ROOM <= max_segs
}
/// Writes group `g` of the rows of a load into a segment.
pub(crate) fn load_write_group(r: &CLoadRun, rows: &[u8], rel: &HostRel, g: c_int) -> Result<CSiftSegEntry, SiftError> {
    let st = tbl_rel(rel)?;
    let spec = SealSpec { vers: r.vers, expect: (LOAD_SBS as u64) * (r.limit_kb as u64) * 1024, budget: load_budget() };
    let mut out = Sealer::new(rel, st, spec)?;
    #[cfg(feature = "testing")]
    crate::table::f2::pg::phase_wait(SIFT_TEST_PHASE_TBL_LOAD as i32)?;
    let (first, end) = ((g * r.per) as usize, r.units.min((g + 1) * r.per) as usize);
    for u in first..end {
        let vblock = r.first + (u as u64) * u64::from(SIFT_TBL_VBLOCKS_SB);
        crate::table::f2::leaf_fast::check_interrupts()?;
        out.begin_superblock(rel, (vblock / u64::from(SIFT_SB_PAGES)) as u32)?;
        let mut off = r.uoff[u];
        for n in 0..r.urows[u] {
            let rec_bytes = &rows[off..off + size_of::<CLoadRec>()];
            let rec_len = u32::from_ne_bytes([rec_bytes[0], rec_bytes[1], rec_bytes[2], rec_bytes[3]]);
            let rec_cid = u32::from_ne_bytes([rec_bytes[4], rec_bytes[5], rec_bytes[6], rec_bytes[7]]);
            let data = &rows[off + size_of::<CLoadRec>()..off + rec_len as usize];
            let tuple = HeapTupleData {
                t_len: rec_len - size_of::<CLoadRec>() as u32,
                t_data: data.as_ptr().cast_mut().cast(),
                ..HeapTupleData::new_zeroed()
            };
            let tid = CItemPointerData::new(
                (vblock + u64::from(n / SIFT_TBL_MAX_OFF)) as u32,
                (n % SIFT_TBL_MAX_OFF + 1) as u16,
            );
            let row = RowSource::Tuple(TupleRef::from_ref(&tuple));
            out.add(rel, tid, row, r.vers.then_some((r.xid, rec_cid)))?;
            off += maxalign(rec_len as usize);
        }
    }
    out.finish(rel)?.ok_or_else(|| SiftError::invariant("a group of a load has rows"))
}
pub(crate) fn ring_claim(rg: &CLoadRing) -> Option<(usize, c_int)> {
    let nslots = rg.nslots.max(0) as usize;
    for i in 0..nslots {
        // SAFETY: slot `i < nslots` is live in DSM; only its atomic `claim` is touched here.
        let claim = unsafe { &(*rg.slot_ptr(i)).claim };
        let mut c = claim.load(Ordering::Acquire);
        while (c & 0xff) < ((c >> 8) & 0xff) {
            match claim.compare_exchange_weak(c, c + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some((i, (c & 0xff) as c_int)),
                Err(cur) => c = cur,
            }
        }
    }
    None
}
pub(crate) fn ring_write(rg: &CLoadRing, idx: usize, g: c_int, rel: &HostRel) -> Result<(), SiftError> {
    let rows = rg.slot_rows(idx);
    let sl_ptr = rg.slot_ptr(idx);
    // SAFETY: `sl.run` was published before the claim was acquired; `segs[g]` is exclusively owned by claim `g`.
    let run = unsafe { (*sl_ptr).run };
    let seg = load_write_group(&run, rows, rel, g)?;
    // SAFETY: `segs[g]` is exclusively owned by this worker until `done` is incremented.
    let (done, need) = unsafe {
        (*sl_ptr).segs[g as usize] = seg;
        (
            (*sl_ptr).done.fetch_add(1, Ordering::AcqRel) + 1,
            ((*sl_ptr).claim.load(Ordering::Acquire) >> 8 & 0xff) as u32,
        )
    };
    if done == need {
        crate::table::f2::pg::cv_broadcast(rg.cv_ptr().cast())?;
    }
    Ok(())
}
fn ring_reap(rl: &mut LoadRingLeader, rel: &HostRel, wait: bool) -> Result<bool, SiftError> {
    let rg = rl.mapping.header();
    let nslots = rg.nslots as u64;
    let sl_ptr = rg.slot_ptr((rl.tail % nslots) as usize);
    let is_ready = || -> bool {
        // SAFETY: only atomic loads of `done` and `claim` occur before all workers finish.
        unsafe {
            (*sl_ptr).done.load(Ordering::Acquire) == ((*sl_ptr).claim.load(Ordering::Acquire) >> 8 & 0xff) as u32
        }
    };
    if rl.tail == rl.head || (!wait && !is_ready()) {
        return Ok(false);
    }
    let cv = rg.cv_ptr();
    let we = sift_wait_event(SIFT_WAIT_LOAD_RING as u32);
    crate::table::f2::pg::cv_prepare(cv.cast())?;
    while !is_ready() {
        if let Some((other_idx, g)) = ring_claim(rg) {
            crate::table::f2::pg::cv_cancel()?;
            ring_write(rg, other_idx, g, rel)?;
            crate::table::f2::pg::cv_prepare(cv.cast())?;
            continue;
        }
        crate::table::f2::pg::cv_sleep(cv, we)?;
    }
    crate::table::f2::pg::cv_cancel()?;
    fence(Ordering::Acquire);
    // SAFETY: `done == need` with Acquire fence guarantees all `ng` entries in `sl.segs` are initialized.
    let (sl, ng) = unsafe {
        let sl = &*sl_ptr;
        (sl, ((sl.claim.load(Ordering::Acquire) >> 8) & 0xff) as usize)
    };
    rl.segs.extend_from_slice(&sl.segs[..ng]);
    rl.tail += 1;
    Ok(true)
}
pub(crate) fn ring_publish_inline(rl: &mut LoadRingLeader, rel: &HostRel, st: &F1TblRel) -> Result<bool, SiftError> {
    let rel_ptr = ptr::from_ref(rel).cast_mut();
    #[cfg(feature = "testing")]
    // SAFETY: `sift_test_load_reap_late` is a plain `bool` GUC.
    if unsafe { sift_test_load_reap_late } {
        let rg = rl.mapping.header();
        let nslots = rg.nslots as u64;
        let cv = rg.cv_ptr();
        let we = sift_wait_event(SIFT_WAIT_LOAD_RING as u32);
        for t in rl.tail..rl.head {
            // SAFETY: slot `(t % nslots)` is live in DSM; only atomic fields are read.
            let late = rg.slot_ptr((t % nslots) as usize);
            let (done, claim) = unsafe { (&(*late).done, &(*late).claim) };
            crate::table::f2::pg::cv_prepare(cv.cast())?;
            while done.load(Ordering::Acquire) != ((claim.load(Ordering::Acquire) >> 8) & 0xff) as u32 {
                crate::table::f2::pg::cv_sleep(cv, we)?;
            }
            crate::table::f2::pg::cv_cancel()?;
        }
    }
    while ring_reap(rl, rel, false)? {}
    st.reload_dir(rel);
    let mut pub_ok = true;
    if rl.segs.len() >= load_publish_threshold() {
        #[cfg(feature = "testing")]
        crate::table::f2::pg::phase_wait(SIFT_TEST_PHASE_TBL_PUBLISH as i32)?;
        crate::table::f2::pg::lock_page(rel_ptr, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK)?;
        st.reload_dir(rel);
        let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
        if st.dir_nsegs() + rl.segs.len() as c_int > max_segs - 2 || st.dir_backpressure() {
            let _ = crate::table::f2::pg::unlock_page(rel_ptr, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK);
            pub_ok = false;
        } else {
            let upd = publish_groups(rel, &rl.segs);
            let _ = crate::table::f2::pg::unlock_page(rel_ptr, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK);
            upd?;
            rl.segs.clear();
        }
    }
    Ok(pub_ok && ring_room(st, rl.segs.len() as c_int + (rl.head - rl.tail) as c_int))
}
pub(crate) fn ring_start(
    rel: &HostRel,
    st: &F1TblRel,
    cxt: &Rc<PgMemCtx<'static>>,
    unit_kb: c_int,
    rows_buf: &[u8],
) -> Result<Option<LoadRingLeader>, SiftError> {
    let rel_ptr = rel.as_ptr();
    // SAFETY: `max_parallel_maintenance_workers` is a plain `c_int` GUC.
    let nw = unsafe { max_parallel_maintenance_workers }.min((LOAD_MAX_GROUPS - 1) as c_int);
    let cap = (LOAD_RING_UNITS as usize) * (unit_kb as usize) * 1024 / 4 * 5;
    let maint_mem = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) as u64;
    let ns = sift_rs_f1_load_ring_nslots(nw, maint_mem, cap);
    if ns <= 0 {
        return Ok(None);
    }
    let head = maxalign(size_of::<CLoadRing>() + (ns as usize) * size_of::<CLoadSlot>());
    st.reload_dir(rel);
    if rows_buf.len() > cap
        || !ring_room(st, 0)
        || !crate::table::f2::pg::try_lock_page(rel_ptr, SIFT_LOAD_LOCK_BLKNO as u32, SHARE_LOCK)?
    {
        return Ok(None);
    }
    // SAFETY: `cxt` is the owning load memory context.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cxt.mcxt().as_ptr()) };
    let start_res = (|| -> Result<Option<LoadRingLeader>, SiftError> {
        // SAFETY: the ring worker expects a zeroed header, ns slots and ns row buffers.
        let mapping = unsafe {
            LoadMapping::<CLoadRing, u64>::setup(c"sift_tbl_load_ring_worker", head + ns as usize * cap, 1, nw)?
        };
        if let Some(mut mapping) = mapping {
            let ldr = mapping.leader.as_ptr().cast();
            // SAFETY: only this leader can access the header and slots before launch.
            let rg = unsafe {
                mapping.header.as_ptr().add(1).cast::<CLoadSlot>().write_bytes(0, ns as usize);
                mapping.header.as_mut()
            };
            let relid = tbl_q(Q_REL_OID, rel_ptr.cast(), ptr::null(), 0) as u32;
            rg.common.fill(0);
            rg.common[..4].copy_from_slice(&relid.to_ne_bytes());
            crate::table::f2::pg::cv_init(rg.cv.get().cast())?;
            rg.closed.store(0, Ordering::Release);
            rg.nslots = ns;
            rg.cap = cap;
            rg.data_off = head;
            let launched = crate::table::f2::pg::launch_workers(ldr)?;
            if launched > 0 {
                // SAFETY: workers cannot claim slot zero until publication.
                unsafe { sift_pg_base::guard::write_slice(mapping.header().slot_rows_ptr(0), rows_buf) };
                let rl = LoadRingLeader {
                    mapping,
                    _context: Rc::clone(cxt),
                    participants: 1 + launched,
                    head: 0,
                    tail: 0,
                    seq: 0,
                    segs: Vec::with_capacity(16),
                };
                return Ok(Some(rl));
            }
            let _ = crate::table::f2::pg::parallel_end(ldr);
        }
        Ok(None)
    })();
    drop(_old_mcxt);
    match start_res {
        Ok(Some(v)) => Ok(Some(v)),
        other => {
            let _ = crate::table::f2::pg::unlock_page(rel_ptr, SIFT_LOAD_LOCK_BLKNO as u32, SHARE_LOCK);
            other
        }
    }
}
fn take_shared_groups(
    sh: &CLoadShared,
    rows: &[u8],
    parts: &[Cell<CSiftSegEntry>],
    rel: &HostRel,
) -> Result<(), SiftError> {
    let ng = sh.ngroups;
    loop {
        let g = sh.next.fetch_add(1, Ordering::AcqRel) as c_int;
        if g >= ng {
            break;
        }
        // Each fetch reserves a distinct result until the leader waits for all workers.
        parts[g as usize].set(load_write_group(&sh.run, rows, rel, g)?);
    }
    Ok(())
}
pub(crate) fn par_run_groups(
    r: &mut CLoadRun,
    rows: &[u8],
    rel: &HostRel,
    parts: c_int,
) -> Result<Vec<CSiftSegEntry>, SiftError> {
    let rel_ptr = ptr::from_ref(rel).cast_mut();
    let ng = sift_rs_f1_load_share_units(r.units, rows.len(), load_parallel_bytes_rs(), parts, &mut r.per);
    r.xid = if r.vers { crate::table::f2::pg::current_xid()? } else { 0 };
    let mut segs = vec![CSiftSegEntry::default(); ng as usize];
    crate::table::f2::pg::lock_page(rel_ptr, SIFT_LOAD_LOCK_BLKNO as u32, SHARE_LOCK)?;
    let mut ran_par = false;
    if parts > 1 && ng > 1 {
        // SAFETY: `max_parallel_maintenance_workers` is a plain `c_int` GUC.
        let nw = (ng - 1).min(unsafe { max_parallel_maintenance_workers });
        let rowsz = r.uoff[r.units as usize];
        // SAFETY: the group worker reads the run followed by rows and writes one entry per group.
        let mapping = unsafe {
            LoadMapping::<CLoadShared, Cell<CSiftSegEntry>>::setup(
                c"sift_tbl_load_worker",
                size_of::<CLoadShared>() + rowsz,
                segs.len(),
                nw,
            )?
        };
        if let Some(mapping) = mapping {
            let ldr = mapping.leader.as_ptr().cast();
            let sh_ptr = mapping.header.as_ptr();
            // SAFETY: before `parallel_launch`, the leader has exclusive access to `sh_ptr`.
            let sh_rows = unsafe {
                sift_pg_base::guard::write_slice(mapping.parts.as_ptr().cast::<CSiftSegEntry>(), &segs);
                let sh = &mut *sh_ptr;
                let relid = tbl_q(Q_REL_OID, rel_ptr.cast(), ptr::null(), 0) as u32;
                sh.run = *r;
                sh.run.common.fill(0);
                sh.run.common[..4].copy_from_slice(&relid.to_ne_bytes());
                let dst: *mut u8 = sh_ptr.add(1).cast();
                let dst_sl = opt_slice_mut(dst, rowsz);
                dst_sl.copy_from_slice(&rows[..rowsz]);
                sh.ngroups = ng;
                sh.next.store(0, Ordering::Release);
                opt_slice(dst.cast_const(), rowsz)
            };
            if crate::table::f2::pg::parallel_launch(ldr, c"sift_table".as_ptr().cast_mut(), rel_ptr, nw)? {
                // SAFETY: setup allocated one initialized cell per group. Only its claimant writes it.
                let outputs = unsafe { mapping.parts.as_ref() };
                take_shared_groups(mapping.header(), sh_rows, outputs, rel)?;
                crate::table::f2::pg::parallel_wait(ldr)?;
                for (entry, result) in segs.iter_mut().zip(outputs) {
                    *entry = result.get();
                }
                crate::table::f2::pg::parallel_end(ldr)?;
                ran_par = true;
            }
        }
    }
    if !ran_par {
        for g in 0..ng {
            segs[g as usize] = load_write_group(r, rows, rel, g)?;
        }
    }
    Ok(segs)
}
pub(crate) fn ring_stop_drain(mut rl: LoadRingLeader, rel: &HostRel) -> Result<Vec<CSiftSegEntry>, SiftError> {
    let rg = rl.mapping.header();
    rg.closed.store(1, Ordering::Release);
    crate::table::f2::pg::cv_broadcast(rg.cv_ptr().cast())?;
    while let Some((idx, g)) = ring_claim(rg) {
        ring_write(rg, idx, g, rel)?;
    }
    while rl.tail < rl.head {
        let _ = ring_reap(&mut rl, rel, true)?;
    }
    rl.mapping.finish()?;
    #[cfg(feature = "testing")]
    crate::table::f2::pg::phase_wait(SIFT_TEST_PHASE_TBL_STOP as i32)?;
    Ok(rl.segs)
}
#[repr(C)]
pub(crate) struct F1WorkerToc {
    _changed_by_host: core::cell::UnsafeCell<[u8; 0]>,
    _backend_thread: core::marker::PhantomData<*mut ()>,
}
pub(crate) fn worker_main_rs(toc: &F1WorkerToc, is_ring: bool) -> Result<(), SiftError> {
    let mut w = F1ParWorker::new_zeroed();
    crate::table::f2::pg::worker_begin((&raw mut w).cast(), ptr::from_ref(toc).cast_mut().cast())?;
    let res = (|| -> Result<(), SiftError> {
        // SAFETY: `worker_begin` opened `w.heap` and attached `w.shared` and `w.parts` in DSM.
        let rel = unsafe { &*w.heap };
        if !is_ring {
            let sh_ptr = w.shared.cast::<CLoadShared>();
            // SAFETY: `sh_ptr` holds `CLoadShared` followed by `sh.run.uoff[units]` row bytes; `parts` holds `ngroups` entries.
            let (sh, rows, parts) = unsafe {
                let sh = &*sh_ptr;
                let rowsz = sh.run.uoff[sh.run.units.max(0) as usize];
                let rows_p: *const u8 = sh_ptr.add(1).cast();
                let parts_p: *const Cell<CSiftSegEntry> = w.parts.cast();
                (sh, opt_slice(rows_p, rowsz), opt_slice(parts_p, sh.ngroups.max(0) as usize))
            };
            take_shared_groups(sh, rows, parts, rel)?;
        } else {
            // SAFETY: `w.shared` is a live `CLoadRing` in DSM.
            let rg = unsafe { &*w.shared.cast::<CLoadRing>() };
            let cv = rg.cv_ptr();
            let we = sift_wait_event(SIFT_WAIT_LOAD_RING as u32);
            loop {
                crate::table::f2::pg::cv_prepare(cv.cast())?;
                let claimed = loop {
                    if let Some(hit) = ring_claim(rg) {
                        break Some(hit);
                    }
                    if rg.closed.load(Ordering::Acquire) != 0 {
                        break None;
                    }
                    crate::table::f2::pg::cv_sleep(cv, we)?;
                };
                crate::table::f2::pg::cv_cancel()?;
                let Some((idx, g)) = claimed else {
                    break;
                };
                ring_write(rg, idx, g, rel)?;
            }
        }
        Ok(())
    })();
    let _ = crate::table::f2::pg::worker_end((&raw mut w).cast());
    res
}
