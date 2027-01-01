use crate::leaf::pg;
use crate::pg::externs::{ConditionVariableBroadcast, ConditionVariablePrepareToSleep};
use crate::wbuf::{
    ARENA_FULL, ARENA_GONE, ARENA_NOT_STORED, ARENA_REBUILD_NO_SLOT, ARENA_REBUILD_OWN, ARENA_REBUILD_WAITED,
    ARENA_STORED, RefRowC, StringInfoDataC, arena_gc_seal_try, arena_register_exit, arena_seg_map_try, arena_seg_unmap,
    arena_slot_alive_try, db_exists_try, my_database_id, my_proc_number, rel_uses_local_bufs, shm_log_grow_refused,
    ts_diff_exceeds,
};
use core::cell::UnsafeCell;
use core::ffi::c_int;
use core::ops::{Deref, DerefMut};
use core::ptr::{self, NonNull};
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::backend_cell::StateCell;
use sift_pg_base::pg::RelFields;
pub const ARENA_SLOTS: usize = 256;
pub const ARENA_PAGE_SHIFT: usize = 14;
pub const ARENA_PAGE: usize = 1 << ARENA_PAGE_SHIFT;
pub const ARENA_SEG_PAGES: usize = 64;
pub const ARENA_SEGS: usize = 128;
pub const ARENA_PAGES: usize = ARENA_SEGS * ARENA_SEG_PAGES;
pub const ARENA_DIR_PER_PAGE: usize = ARENA_PAGE / size_of::<u32>();
pub const ARENA_DIR_PAGES: usize = 32;
pub const ARENA_ROWS: u32 = ((ARENA_DIR_PAGES * ARENA_DIR_PER_PAGE) / 2) as u32;
pub const ARENA_DATA: usize = 6 << 20;
pub const ARENA_DATA_PAGES: usize = ARENA_DATA >> ARENA_PAGE_SHIFT;
pub const ARENA_SLOT_PAGES: usize = ARENA_DIR_PAGES + ARENA_DATA_PAGES;
pub const ARENA_HEADROOM: usize = 256 << 10;
const ARENA_GROW_RETRY_MS: i64 = 1000;
/// Exact C-ABI mirror of `ArenaSlot` (64 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ArenaSlotC {
    pub used: bool,
    pub seal_wanted: bool,
    pub db: u32,
    pub indexoid: u32,
    pub rel: u32,
    pub seg_gen: u64,
    pub epoch: u64,
    pub tick: u64,
    pub bytes: usize,
    pub rows: u32,
    pub ndir: u32,
    pub ndata: u32,
    pub rebuilder: c_int,
}
/// Exact C-ABI mirror of `Arena` in shared memory (475,224 bytes, align 8).
#[repr(C)]
pub(crate) struct ArenaC {
    pub mutex: u8,
    pub pad_1: [u8; 3],
    pub rebuilt: [u32; 3],
    pub(crate) data: ArenaData,
}
const _: () = {
    assert!(core::mem::offset_of!(ArenaC, rebuilt) == 4);
    assert!(core::mem::offset_of!(ArenaC, data) == 16);
    assert!(size_of::<ArenaC>() == 475224);
};
#[repr(C)]
pub(crate) struct ArenaData {
    pub gc_wanted: bool,
    pub squeezed: bool,
    pub want_grow: bool,
    pub slots_max: c_int,
    pub nsegs: c_int,
    pub freehead: i32,
    pub pages_free: u32,
    pub tick: u64,
    pub epoch: u64,
    pub rows_stored: u64,
    pub rows_not_stored: u64,
    pub rows_rebuilt: u64,
    pub seals_forced: u64,
    pub slot: [ArenaSlotC; ARENA_SLOTS],
    pub pages: [[u32; ARENA_SLOT_PAGES]; ARENA_SLOTS],
    pub freenext: [u32; ARENA_PAGES],
}
sift_pg_base::from_zeros!(ArenaC);
#[repr(C)]
#[derive(Copy, Clone)]
struct ArenaRowC {
    tid: CItemPointerData,
    pad: u16,
    xmin: u32,
    len: u32,
}
/// Non-null shared-memory arena handle with RAII spinlock acquisition.
#[derive(Copy, Clone)]
struct ArenaHandle(NonNull<ArenaC>);
struct ArenaLock(NonNull<ArenaC>);
impl ArenaHandle {
    fn broadcast(self) {
        unsafe { ConditionVariableBroadcast((&raw mut (*self.0.as_ptr()).rebuilt).cast()) };
    }
    fn prepare(self) -> ArenaWait {
        unsafe { ConditionVariablePrepareToSleep((&raw mut (*self.0.as_ptr()).rebuilt).cast()) };
        ArenaWait(self)
    }

    #[inline]
    fn lock(self) -> ArenaLock {
        unsafe { pg::spin_acquire(&raw mut (*self.0.as_ptr()).mutex) };
        ArenaLock(self.0)
    }
}
impl Deref for ArenaLock {
    type Target = ArenaData;
    fn deref(&self) -> &ArenaData {
        unsafe { &(*self.0.as_ptr()).data }
    }
}
impl DerefMut for ArenaLock {
    fn deref_mut(&mut self) -> &mut ArenaData {
        unsafe { &mut (*self.0.as_ptr()).data }
    }
}
impl Drop for ArenaLock {
    fn drop(&mut self) {
        unsafe { pg::spin_release(&raw mut (*self.0.as_ptr()).mutex) };
    }
}
struct ArenaWait(ArenaHandle);
impl ArenaWait {
    fn sleep(&self) -> Result<(), SiftError> {
        unsafe { pg::arena_sleep(self.0.0.as_ptr().cast()) }
    }
}
impl Drop for ArenaWait {
    fn drop(&mut self) {
        unsafe { sift_pg_sys::pg::ConditionVariableCancelSleep() };
    }
}
struct ArenaLocal {
    arena: Option<ArenaHandle>,
    segmem: Vec<NonNull<[u8; ARENA_PAGE]>>,
    slot_hint: usize,
    grow_refused_at: i64,
    registered: bool,
    gc_statement: i64,
}
impl Default for ArenaLocal {
    fn default() -> Self {
        Self { arena: None, segmem: Vec::new(), slot_hint: 0, grow_refused_at: 0, registered: false, gc_statement: 0 }
    }
}
sift_pg_base::pg_backend_local! {
    static ALOCAL: StateCell<ArenaLocal> = StateCell::new(ArenaLocal::default());
}
#[inline]
fn limit_err(msg: impl Into<String>) -> SiftError {
    SiftError::limit(msg, "Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm).")
}
fn arena_get() -> Result<Option<ArenaHandle>, SiftError> {
    if let Some(a) = ALOCAL.with_data(|s| s.arena) {
        return Ok(Some(a));
    }
    let raw = unsafe { pg::arena_open(size_of::<ArenaC>() as u64)? };
    let handle = NonNull::new(raw.cast()).map(ArenaHandle);
    if let Some(a) = handle {
        ALOCAL.with_data(|s| s.arena = Some(a));
    }
    Ok(handle)
}
fn seg_map(idx: c_int) -> Result<bool, SiftError> {
    if ALOCAL.with_data(|s| s.segmem.len()) > idx as usize {
        return Ok(true);
    }
    let Some(mapped) = arena_seg_map_try(idx)? else { return Ok(false) };
    ALOCAL.with_data(|s| s.segmem.push(mapped.cast()));
    Ok(true)
}
fn arena_unmap_surplus(a: ArenaHandle) {
    let n = a.lock().nsegs as usize;
    while let Some(idx) = ALOCAL.with_data(|s| {
        if s.segmem.len() <= n {
            return None;
        }
        s.segmem.pop();
        Some(s.segmem.len() as c_int)
    }) {
        arena_seg_unmap(idx);
    }
}
fn last_segment_idle(a: &ArenaData) -> bool {
    let target = (a.nsegs - 1) as usize;
    let (mut idle, mut p) = (0usize, a.freehead);
    while p >= 0 {
        if (p as usize) / ARENA_SEG_PAGES == target {
            idle += 1;
        }
        p = a.freenext[p as usize] as i32;
    }
    idle == ARENA_SEG_PAGES
}
fn drop_last_segment(a: &mut ArenaData) {
    let target = (a.nsegs - 1) as usize;
    let (mut kept_head, mut kept_tail, mut p) = (-1i32, None::<usize>, a.freehead);
    while p >= 0 {
        let pu = p as usize;
        let next = a.freenext[pu] as i32;
        if pu / ARENA_SEG_PAGES != target {
            if let Some(t) = kept_tail {
                a.freenext[t] = p as u32;
            } else {
                kept_head = p;
            }
            kept_tail = Some(pu);
        }
        p = next;
    }
    if let Some(t) = kept_tail {
        a.freenext[t] = u32::MAX;
    }
    a.freehead = kept_head;
    a.pages_free -= ARENA_SEG_PAGES as u32;
    a.nsegs -= 1;
}
fn arena_trim(a: ArenaHandle) {
    {
        let mut guard = a.lock();
        while guard.nsegs > 0 && last_segment_idle(&guard) {
            drop_last_segment(&mut guard);
        }
    }
    arena_unmap_surplus(a);
}
fn arena_sync(a: ArenaHandle) -> Result<bool, SiftError> {
    arena_unmap_surplus(a);
    let (mapped, refused_at) = ALOCAL.with_data(|st| (st.segmem.len() as c_int, st.grow_refused_at));
    let now = sift_pg_sys::pg::GetCurrentTimestamp();
    let retry_ok = refused_at == 0 || ts_diff_exceeds(refused_at, now, ARENA_GROW_RETRY_MS);
    let (n, grow) = {
        let mut guard = a.lock();
        let n = guard.nsegs;
        let g = guard.want_grow && (n as usize) < ARENA_SEGS && retry_ok;
        if !g {
            guard.want_grow = false;
        }
        (n, g)
    };
    for cur_mapped in mapped..n {
        if !seg_map(cur_mapped)? {
            let why = crate::host::sift_dsm_why();
            return Err(limit_err(format!("sift: {why}")));
        }
    }
    if !grow {
        return Ok(n > mapped);
    }
    if !seg_map(n)? {
        if refused_at == 0 {
            shm_log_grow_refused();
        }
        let ts = sift_pg_sys::pg::GetCurrentTimestamp();
        ALOCAL.with_data(|s| s.grow_refused_at = ts);
        a.lock().want_grow = false;
        return Ok(n > mapped);
    }
    let release = {
        let mut guard = a.lock();
        let rel = guard.nsegs != n;
        if !rel {
            let start = (n as usize) * ARENA_SEG_PAGES;
            let end = ((n + 1) as usize) * ARENA_SEG_PAGES;
            for p in (start..end).rev() {
                guard.freenext[p] = guard.freehead as u32;
                guard.freehead = p as i32;
            }
            guard.pages_free += ARENA_SEG_PAGES as u32;
            guard.nsegs += 1;
        }
        guard.want_grow = false;
        rel
    };
    if release {
        arena_unmap_surplus(a);
    }
    Ok(true)
}
#[inline]
fn page_bytes(_arena: &ArenaData, id: u32) -> &UnsafeCell<[u8; ARENA_PAGE]> {
    let (seg, pg) = ((id as usize) / ARENA_SEG_PAGES, (id as usize) % ARENA_SEG_PAGES);
    let base = ALOCAL.with_data(|s| s.segmem[seg]);
    unsafe { base.add(pg).cast().as_ref() }
}
fn page_alloc(a: &mut ArenaData) -> Option<u32> {
    if a.freehead < 0 {
        a.want_grow = (a.nsegs as usize) < ARENA_SEGS;
        a.gc_wanted = true;
        a.squeezed |= !a.want_grow;
        return None;
    }
    let id = a.freehead as u32;
    a.freehead = a.freenext[id as usize] as i32;
    a.pages_free -= 1;
    Some(id)
}
fn page_free(a: &mut ArenaData, id: u32) {
    a.freenext[id as usize] = a.freehead as u32;
    a.freehead = id as i32;
    a.pages_free += 1;
}
fn slot_release(a: &mut ArenaData, i: usize) {
    let s = a.slot[i];
    if s.used {
        for p in 0..(s.ndir as usize) {
            page_free(a, a.pages[i][p]);
        }
        for p in 0..(s.ndata as usize) {
            page_free(a, a.pages[i][ARENA_DIR_PAGES + p]);
        }
    }
    a.slot[i] = ArenaSlotC {
        used: false,
        seal_wanted: false,
        db: 0,
        indexoid: 0,
        rel: 0,
        seg_gen: 0,
        epoch: 0,
        tick: 0,
        bytes: 0,
        rows: 0,
        ndir: 0,
        ndata: 0,
        rebuilder: -1,
    };
}
#[inline]
fn dir_at<'a>(a: &'a ArenaData, pages: &[u32], h: usize) -> &'a core::cell::Cell<u32> {
    let page = page_bytes(a, pages[h / ARENA_DIR_PER_PAGE]);
    unsafe { &*page.get().cast::<core::cell::Cell<u32>>().add(h % ARENA_DIR_PER_PAGE) }
}
#[inline]
fn row_space(a: &ArenaData, si: usize, off: usize) -> &[UnsafeCell<u8>] {
    let pid = a.pages[si][ARENA_DIR_PAGES + (off >> ARENA_PAGE_SHIFT)];
    let page = page_bytes(a, pid);
    let bytes = unsafe { &*page.get().cast::<[UnsafeCell<u8>; ARENA_PAGE]>() };
    &bytes[off & (ARENA_PAGE - 1)..]
}
#[inline]
fn row_at(a: &ArenaData, si: usize, off: usize) -> ArenaRowC {
    unsafe { row_space(a, si, off).as_ptr().cast::<ArenaRowC>().read_unaligned() }
}
#[inline]
const fn row_hash(tid: CItemPointerData, xmin: u32) -> u32 {
    let blk = ((tid.bi_hi as u64) << 16) | (tid.bi_lo as u64);
    let k = (blk << 32) ^ ((tid.ip_posid as u64) << 16) ^ (xmin as u64);
    (k.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as u32
}
#[inline]
fn slot_full(s: &ArenaSlotC, limit: usize) -> bool {
    s.bytes >= limit.min(ARENA_DATA - ARENA_HEADROOM) || s.rows >= ARENA_ROWS || s.seal_wanted
}
#[inline]
fn slot_is(s: &ArenaSlotC, loc: CRelFileLocator, seg_gen: u64) -> bool {
    s.used && s.seg_gen == seg_gen && s.rel == loc.rel_number && s.db == loc.db_oid
}
fn slot_find(a: &mut ArenaData, indexoid: u32, loc: CRelFileLocator, seg_gen: u64, create: bool) -> Option<usize> {
    let hint = ALOCAL.with_data(|s| s.slot_hint);
    if slot_is(&a.slot[hint], loc, seg_gen) {
        return Some(hint);
    }
    let (mut free_idx, mut used) = (None::<usize>, 0 as c_int);
    for i in 0..ARENA_SLOTS {
        if slot_is(&a.slot[i], loc, seg_gen) {
            ALOCAL.with_data(|s| s.slot_hint = i);
            return Some(i);
        }
        if a.slot[i].used {
            used += 1;
        } else if free_idx.is_none() {
            free_idx = Some(i);
        }
    }
    if !create {
        return None;
    }
    let fi = free_idx.filter(|_| used < a.slots_max).or_else(|| {
        a.gc_wanted = true;
        a.squeezed = true;
        None
    })?;
    let pg = page_alloc(a)?;
    ALOCAL.with_data(|s| s.slot_hint = fi);
    a.epoch += 1;
    a.slot[fi] = ArenaSlotC {
        used: true,
        seal_wanted: false,
        db: loc.db_oid,
        indexoid,
        rel: loc.rel_number,
        seg_gen,
        epoch: a.epoch,
        tick: 0,
        bytes: 0,
        rows: 0,
        ndir: 1,
        ndata: 0,
        rebuilder: -1,
    };
    a.pages[fi][0] = pg;
    unsafe { (*page_bytes(a, pg).get()).fill(0) };
    Some(fi)
}
fn slot_enter(
    a: ArenaHandle,
    indexoid: u32,
    loc: CRelFileLocator,
    seg_gen: u64,
    create: bool,
) -> Result<Option<(ArenaLock, usize)>, SiftError> {
    loop {
        let nmapped = ALOCAL.with_data(|s| s.segmem.len() as c_int);
        {
            let mut guard = a.lock();
            if guard.nsegs <= nmapped {
                if let Some(si) = slot_find(&mut guard, indexoid, loc, seg_gen, create) {
                    return Ok(Some((guard, si)));
                }
                if !guard.want_grow {
                    return Ok(None);
                }
            }
        }
        if !arena_sync(a)? {
            return Ok(None);
        }
    }
}
fn slot_probe(a: &ArenaData, si: usize, tid: CItemPointerData, xmin: u32) -> (&core::cell::Cell<u32>, Option<usize>) {
    {
        let mask = a.slot[si].ndir * (ARENA_DIR_PER_PAGE as u32) - 1;
        let mut h = row_hash(tid, xmin) & mask;
        loop {
            let at = dir_at(a, &a.pages[si], h as usize);
            let e = at.get();
            if e == 0 {
                return (at, None);
            }
            let rr = row_at(a, si, (e - 1) as usize);
            if rr.tid.bi_hi == tid.bi_hi
                && rr.tid.bi_lo == tid.bi_lo
                && rr.tid.ip_posid == tid.ip_posid
                && rr.xmin == xmin
            {
                return (at, Some((e - 1) as usize));
            }
            h = (h + 1) & mask;
        }
    }
}
fn dir_grow(a: &mut ArenaData, si: usize) -> bool {
    unsafe {
        let ndir = a.slot[si].ndir as usize;
        let next_ndir = 2 * ndir;
        if next_ndir > ARENA_DIR_PAGES {
            return false;
        }
        let mut now = [0u32; ARENA_DIR_PAGES];
        let mut n = 0usize;
        for slot in &mut now[..next_ndir] {
            let Some(pg) = page_alloc(a) else { break };
            *slot = pg;
            n += 1;
        }
        if n < next_ndir {
            for &pg in now[..n].iter().rev() {
                page_free(a, pg);
            }
            return false;
        }
        let mut old = [0u32; ARENA_DIR_PAGES];
        old[..ndir].copy_from_slice(&a.pages[si][..ndir]);
        for &pg in &now[..n] {
            (*page_bytes(a, pg).get()).fill(0);
        }
        let mask = (next_ndir * ARENA_DIR_PER_PAGE - 1) as u32;
        for h in 0..(ndir * ARENA_DIR_PER_PAGE) {
            let e = dir_at(a, &old, h).get();
            if e != 0 {
                let r = row_at(a, si, (e - 1) as usize);
                let mut g = row_hash(r.tid, r.xmin) & mask;
                loop {
                    let at = dir_at(a, &now, g as usize);
                    if at.get() == 0 {
                        at.set(e);
                        break;
                    }
                    g = (g + 1) & mask;
                }
            }
        }
        for &pg in &old[..ndir] {
            page_free(a, pg);
        }
        a.pages[si][..n].copy_from_slice(&now[..n]);
        a.slot[si].ndir = n as u32;
        true
    }
}
fn slot_room(a: &mut ArenaData, si: usize, need: usize) -> Option<usize> {
    if a.slot[si].rows >= ARENA_ROWS {
        return None;
    }
    if (a.slot[si].rows as usize) * 2 >= (a.slot[si].ndir as usize) * ARENA_DIR_PER_PAGE && !dir_grow(a, si) {
        return None;
    }
    let mut off = a.slot[si].bytes;
    if (off & (ARENA_PAGE - 1)) + need > ARENA_PAGE {
        off = (off | (ARENA_PAGE - 1)) + 1;
    }
    if off + need > ARENA_DATA {
        return None;
    }
    if (off >> ARENA_PAGE_SHIFT) >= a.slot[si].ndata as usize {
        let pg = page_alloc(a)?;
        let nd = a.slot[si].ndata as usize;
        a.pages[si][ARENA_DIR_PAGES + nd] = pg;
        a.slot[si].ndata += 1;
    }
    Some(off)
}
fn not_stored(a: ArenaHandle) -> c_int {
    a.lock().rows_not_stored += 1;
    ARENA_NOT_STORED
}
fn rel_loc_and_oid(index: &HostRel) -> (CRelFileLocator, u32) {
    (index.locator(), index.oid())
}
pub mod ops;
pub use ops::*;
