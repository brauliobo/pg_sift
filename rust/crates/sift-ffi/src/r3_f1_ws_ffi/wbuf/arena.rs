//! Live C-ABI cutover for `src/col/f1/wbuf/arena.c`.

use crate::guard::host_try;
use core::cell::RefCell;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::ffi::CRelFileLocator;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_stringinfo_append;
use crate::ffi_guard;
use crate::r3_f1_ws_ffi::abi::r3_a_rel_oid;
use crate::r3_f1_ws_ffi::err_from_buf;
use crate::r3_f1_ws_ffi::wbuf::{
    ARENA_FULL, ARENA_GONE, ARENA_NOT_STORED, ARENA_REBUILD_NO_SLOT, ARENA_REBUILD_OWN,
    ARENA_REBUILD_WAITED, ARENA_STORED, RefRowC, StringInfoDataC, r3_b_arena_cv_broadcast,
    r3_b_arena_cv_cancel, r3_b_arena_cv_prepare, r3_b_arena_cv_sleep_try, r3_b_arena_gc_seal_try,
    r3_b_arena_get_try, r3_b_arena_register_exit, r3_b_arena_seg_map_try, r3_b_arena_seg_unmap,
    r3_b_arena_slot_alive_try, r3_b_arena_spin_acquire, r3_b_arena_spin_release,
    r3_b_db_exists_try, r3_b_dsm_why, r3_b_my_database_id, r3_b_my_proc_number, r3_b_now_ts,
    r3_b_rel_locator, r3_b_rel_uses_local_bufs, r3_b_shm_log_grow_refused, r3_b_stmt_start_ts,
    r3_b_ts_diff_exceeds,
};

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

#[repr(C)]
#[derive(Copy, Clone)]
struct ArenaRowC {
    tid: CItemPointerData,
    pad: u16,
    xmin: u32,
    len: u32,
}

struct ArenaLocal {
    arena: *mut ArenaC,
    segmem: [*mut u8; ARENA_SEGS],
    nmapped: c_int,
    slot_hint: usize,
    grow_refused_at: i64,
    registered: bool,
    gc_statement: i64,
}

impl Default for ArenaLocal {
    fn default() -> Self {
        Self {
            arena: ptr::null_mut(),
            segmem: [ptr::null_mut(); ARENA_SEGS],
            nmapped: 0,
            slot_hint: 0,
            grow_refused_at: 0,
            registered: false,
            gc_statement: 0,
        }
    }
}

thread_local! {
    static ALOCAL: RefCell<ArenaLocal> = RefCell::new(ArenaLocal::default());
}

#[inline]
fn limit_err(msg: impl Into<String>) -> SiftError {
    SiftError::Limit {
        msg: msg.into(),
        detail: String::new(),
        hint: String::new(),
    }
}

unsafe fn arena_get() -> Result<*mut ArenaC, SiftError> {
    let cached = ALOCAL.with(|c| c.borrow().arena);
    if !cached.is_null() {
        return Ok(cached);
    }
    let mut ptr_out: *mut c_void = ptr::null_mut();
    // SAFETY: attaches/initializes shared arena DSM via `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { r3_b_arena_get_try(&mut ptr_out, eb) })?;
    let a = ptr_out as *mut ArenaC;
    if !a.is_null() {
        ALOCAL.with(|c| c.borrow_mut().arena = a);
    }
    Ok(a)
}

unsafe fn seg_map(idx: c_int) -> Result<*mut u8, SiftError> {
    let cur = ALOCAL.with(|c| c.borrow().segmem[idx as usize]);
    if !cur.is_null() {
        return Ok(cur);
    }
    let mut ptr_out: *mut u8 = ptr::null_mut();
    // SAFETY: maps shared DSM segment via `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { r3_b_arena_seg_map_try(idx, &mut ptr_out, eb) })?;
    if !ptr_out.is_null() {
        ALOCAL.with(|c| c.borrow_mut().segmem[idx as usize] = ptr_out);
    }
    Ok(ptr_out)
}

unsafe fn seg_unmap(idx: c_int) {
    // SAFETY: unmaps DSM segment.
    unsafe { r3_b_arena_seg_unmap(idx) };
    ALOCAL.with(|c| c.borrow_mut().segmem[idx as usize] = ptr::null_mut());
}

unsafe fn arena_unmap_surplus(a: *mut ArenaC) {
    // SAFETY: acquires/releases arena spinlock around reading `a->nsegs`.
    let n = unsafe {
        r3_b_arena_spin_acquire(a.cast());
        let n = (*a).nsegs;
        r3_b_arena_spin_release(a.cast());
        n
    };
    loop {
        let drop_idx = ALOCAL.with(|c| {
            let mut st = c.borrow_mut();
            if st.nmapped > n {
                st.nmapped -= 1;
                Some(st.nmapped)
            } else {
                None
            }
        });
        let Some(idx) = drop_idx else {
            break;
        };
        // SAFETY: unmaps surplus segment `idx`.
        unsafe { seg_unmap(idx) };
    }
}

fn last_segment_idle(a: &ArenaC) -> bool {
    let target = a.nsegs - 1;
    let mut idle = 0usize;
    let mut p = a.freehead;
    while p >= 0 {
        if (p as usize) / ARENA_SEG_PAGES == target as usize {
            idle += 1;
        }
        p = a.freenext[p as usize] as i32;
    }
    idle == ARENA_SEG_PAGES
}

fn drop_last_segment(a: &mut ArenaC) {
    let target = (a.nsegs - 1) as usize;
    let mut kept_head: i32 = -1;
    let mut kept_tail: Option<usize> = None;
    let mut p = a.freehead;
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

unsafe fn arena_trim(a: *mut ArenaC) {
    // SAFETY: acquires/releases spinlock while trimming idle trailing segments.
    unsafe {
        r3_b_arena_spin_acquire(a.cast());
        let aref = &mut *a;
        while aref.nsegs > 0 && last_segment_idle(aref) {
            drop_last_segment(aref);
        }
        r3_b_arena_spin_release(a.cast());
        arena_unmap_surplus(a);
    }
}

unsafe fn arena_sync(a: *mut ArenaC) -> Result<bool, SiftError> {
    // SAFETY: unmaps surplus segments first.
    unsafe { arena_unmap_surplus(a) };
    let (mapped, refused_at) = ALOCAL.with(|c| {
        let st = c.borrow();
        (st.nmapped, st.grow_refused_at)
    });
    // SAFETY: queries current timestamp.
    let now = unsafe { r3_b_now_ts() };
    // SAFETY: checks timestamp difference.
    let retry_ok =
        refused_at == 0 || unsafe { r3_b_ts_diff_exceeds(refused_at, now, ARENA_GROW_RETRY_MS) };
    // SAFETY: acquires/releases spinlock.
    let (n, grow) = unsafe {
        r3_b_arena_spin_acquire(a.cast());
        let aref = &mut *a;
        let n = aref.nsegs;
        let g = aref.want_grow && (n as usize) < ARENA_SEGS && retry_ok;
        if !g {
            aref.want_grow = false;
        }
        r3_b_arena_spin_release(a.cast());
        (n, g)
    };
    let mut cur_mapped = mapped;
    while cur_mapped < n {
        // SAFETY: maps existing segment `cur_mapped`.
        if unsafe { seg_map(cur_mapped)? }.is_null() {
            // SAFETY: reads `sift_dsm_why()`.
            let why = unsafe { CStr::from_ptr(r3_b_dsm_why()).to_string_lossy() };
            return Err(limit_err(format!("sift: {why}")));
        }
        cur_mapped += 1;
        ALOCAL.with(|c| c.borrow_mut().nmapped = cur_mapped);
    }
    if !grow {
        return Ok(cur_mapped > mapped);
    }
    // SAFETY: attempts to create new segment `n`.
    if unsafe { seg_map(n)? }.is_null() {
        if refused_at == 0 {
            // SAFETY: logs once per backend.
            unsafe { r3_b_shm_log_grow_refused() };
        }
        // SAFETY: records refusal timestamp and clears `want_grow`.
        unsafe {
            let ts = r3_b_now_ts();
            ALOCAL.with(|c| c.borrow_mut().grow_refused_at = ts);
            r3_b_arena_spin_acquire(a.cast());
            (*a).want_grow = false;
            r3_b_arena_spin_release(a.cast());
        }
        return Ok(cur_mapped > mapped);
    }
    ALOCAL.with(|c| {
        let mut st = c.borrow_mut();
        st.nmapped = st.nmapped.max(n + 1);
    });
    // SAFETY: publishes newly created segment under spinlock.
    let release = unsafe {
        r3_b_arena_spin_acquire(a.cast());
        let aref = &mut *a;
        let rel = aref.nsegs != n;
        if !rel {
            let start = (n as usize) * ARENA_SEG_PAGES;
            let end = ((n + 1) as usize) * ARENA_SEG_PAGES;
            for p in (start..end).rev() {
                aref.freenext[p] = aref.freehead as u32;
                aref.freehead = p as i32;
            }
            aref.pages_free += ARENA_SEG_PAGES as u32;
            aref.nsegs += 1;
        }
        aref.want_grow = false;
        r3_b_arena_spin_release(a.cast());
        rel
    };
    if release {
        // SAFETY: unmaps raced segment.
        unsafe { arena_unmap_surplus(a) };
    }
    Ok(true)
}

#[inline]
unsafe fn page_ptr(id: u32) -> *mut u8 {
    let seg = (id as usize) / ARENA_SEG_PAGES;
    let pg = (id as usize) % ARENA_SEG_PAGES;
    let base = ALOCAL.with(|c| c.borrow().segmem[seg]);
    // SAFETY: `seg` is mapped and `pg < ARENA_SEG_PAGES`.
    unsafe { base.add(pg * ARENA_PAGE) }
}

fn page_alloc(a: &mut ArenaC) -> Option<u32> {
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

fn page_free(a: &mut ArenaC, id: u32) {
    a.freenext[id as usize] = a.freehead as u32;
    a.freehead = id as i32;
    a.pages_free += 1;
}

fn slot_release(a: &mut ArenaC, i: usize) {
    let s = a.slot[i];
    if s.used {
        for p in 0..(s.ndir as usize) {
            let id = a.pages[i][p];
            page_free(a, id);
        }
        for p in 0..(s.ndata as usize) {
            let id = a.pages[i][ARENA_DIR_PAGES + p];
            page_free(a, id);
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
unsafe fn dir_at(a: &ArenaC, si: usize, h: u32) -> *mut u32 {
    let pid = a.pages[si][(h as usize) / ARENA_DIR_PER_PAGE];
    // SAFETY: `pid` is a valid directory page in mapped segment.
    unsafe { (page_ptr(pid) as *mut u32).add((h as usize) % ARENA_DIR_PER_PAGE) }
}

#[inline]
unsafe fn row_at(a: &ArenaC, si: usize, off: usize) -> *mut ArenaRowC {
    let pid = a.pages[si][ARENA_DIR_PAGES + (off >> ARENA_PAGE_SHIFT)];
    // SAFETY: `pid` is a valid data page and offset fits within `ARENA_PAGE`.
    unsafe { page_ptr(pid).add(off & (ARENA_PAGE - 1)) as *mut ArenaRowC }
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

unsafe fn slot_find(
    a: &mut ArenaC,
    indexoid: u32,
    loc: CRelFileLocator,
    seg_gen: u64,
    create: bool,
) -> Option<usize> {
    let hint = ALOCAL.with(|c| c.borrow().slot_hint);
    if slot_is(&a.slot[hint], loc, seg_gen) {
        return Some(hint);
    }
    let mut free_idx: Option<usize> = None;
    let mut used: c_int = 0;
    for i in 0..ARENA_SLOTS {
        if slot_is(&a.slot[i], loc, seg_gen) {
            ALOCAL.with(|c| c.borrow_mut().slot_hint = i);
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
    let Some(fi) = free_idx else {
        a.gc_wanted = true;
        a.squeezed = true;
        return None;
    };
    if used >= a.slots_max {
        a.gc_wanted = true;
        a.squeezed = true;
        return None;
    }
    let pg = page_alloc(a)?;
    ALOCAL.with(|c| c.borrow_mut().slot_hint = fi);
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
    // SAFETY: zeroes newly allocated directory page.
    unsafe { ptr::write_bytes(page_ptr(pg), 0, ARENA_PAGE) };
    Some(fi)
}

unsafe fn slot_enter(
    a: *mut ArenaC,
    indexoid: u32,
    loc: CRelFileLocator,
    seg_gen: u64,
    create: bool,
) -> Result<Option<usize>, SiftError> {
    loop {
        let nmapped = ALOCAL.with(|c| c.borrow().nmapped);
        // SAFETY: acquires spinlock; returns holding spinlock when `Some(si)`.
        unsafe {
            r3_b_arena_spin_acquire(a.cast());
            let aref = &mut *a;
            if aref.nsegs <= nmapped {
                if let Some(si) = slot_find(aref, indexoid, loc, seg_gen, create) {
                    return Ok(Some(si));
                }
                if !aref.want_grow {
                    r3_b_arena_spin_release(a.cast());
                    return Ok(None);
                }
            }
            r3_b_arena_spin_release(a.cast());
        }
        // SAFETY: syncs/grows segments outside spinlock.
        if !unsafe { arena_sync(a)? } {
            return Ok(None);
        }
    }
}

unsafe fn slot_probe(
    a: &ArenaC,
    si: usize,
    tid: CItemPointerData,
    xmin: u32,
) -> (*mut u32, Option<*const ArenaRowC>) {
    let mask = a.slot[si].ndir * (ARENA_DIR_PER_PAGE as u32) - 1;
    let mut h = row_hash(tid, xmin) & mask;
    loop {
        // SAFETY: `h <= mask` indexes slot directory.
        let at = unsafe { dir_at(a, si, h) };
        // SAFETY: `at` is a valid directory entry.
        let e = unsafe { *at };
        if e == 0 {
            return (at, None);
        }
        // SAFETY: `e - 1` is a valid row offset.
        let r = unsafe { row_at(a, si, (e - 1) as usize) };
        // SAFETY: `r` is valid.
        let rr = unsafe { &*r };
        if rr.tid.bi_hi == tid.bi_hi
            && rr.tid.bi_lo == tid.bi_lo
            && rr.tid.ip_posid == tid.ip_posid
            && rr.xmin == xmin
        {
            return (at, Some(r));
        }
        h = (h + 1) & mask;
    }
}

unsafe fn dir_grow(a: &mut ArenaC, si: usize) -> bool {
    let ndir = a.slot[si].ndir as usize;
    let next_ndir = 2 * ndir;
    if next_ndir > ARENA_DIR_PAGES {
        return false;
    }
    let mut now = [0u32; ARENA_DIR_PAGES];
    let mut n = 0usize;
    while n < next_ndir {
        let Some(pg) = page_alloc(a) else {
            break;
        };
        now[n] = pg;
        n += 1;
    }
    if n < next_ndir {
        while n > 0 {
            n -= 1;
            page_free(a, now[n]);
        }
        return false;
    }
    let mut old = [0u32; ARENA_DIR_PAGES];
    old[..ndir].copy_from_slice(&a.pages[si][..ndir]);
    for &pg in &now[..n] {
        // SAFETY: zeroes newly allocated directory page.
        unsafe { ptr::write_bytes(page_ptr(pg), 0, ARENA_PAGE) };
    }
    let mask = (next_ndir * ARENA_DIR_PER_PAGE - 1) as u32;
    for h in 0..(ndir * ARENA_DIR_PER_PAGE) {
        // SAFETY: reads entry from old directory page.
        let e = unsafe {
            *(page_ptr(old[h / ARENA_DIR_PER_PAGE]) as *const u32).add(h % ARENA_DIR_PER_PAGE)
        };
        if e != 0 {
            // SAFETY: reads row header at offset `e - 1`.
            let r = unsafe { &*row_at(a, si, (e - 1) as usize) };
            let mut g = row_hash(r.tid, r.xmin) & mask;
            loop {
                // SAFETY: indexes new directory page.
                let at = unsafe {
                    (page_ptr(now[(g as usize) / ARENA_DIR_PER_PAGE]) as *mut u32)
                        .add((g as usize) % ARENA_DIR_PER_PAGE)
                };
                // SAFETY: `at` is valid.
                if unsafe { *at } == 0 {
                    // SAFETY: writes relocated offset.
                    unsafe { *at = e };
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

unsafe fn slot_room(a: &mut ArenaC, si: usize, need: usize) -> Option<usize> {
    if a.slot[si].rows >= ARENA_ROWS {
        return None;
    }
    if (a.slot[si].rows as usize) * 2 >= (a.slot[si].ndir as usize) * ARENA_DIR_PER_PAGE {
        // SAFETY: grows directory under spinlock.
        if !unsafe { dir_grow(a, si) } {
            return None;
        }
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

unsafe fn not_stored(a: *mut ArenaC) -> c_int {
    // SAFETY: increments `rows_not_stored` under spinlock.
    unsafe {
        r3_b_arena_spin_acquire(a.cast());
        (*a).rows_not_stored += 1;
        r3_b_arena_spin_release(a.cast());
    }
    ARENA_NOT_STORED
}

pub(crate) mod ops;
pub use ops::*;
