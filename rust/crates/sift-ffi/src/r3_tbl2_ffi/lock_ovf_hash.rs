//! Live C-ABI cutover for `src/table/f2/lock/ovf.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_table_am::lock_ovf` and `sift_table_f2::lock`.

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_table_am::lock_ovf::{
    OVF_DIR_CAP, OVF_HPAGE_CAP, OVF_HPAGE_MASK, OVF_HPAGE_SHIFT, OVF_ROOT_DIR_PAGES,
    OVF_ROOT_HASH_PAGES, OVF_ROOT_INLINE_CHUNKS, OVF_ROOT_MAGIC, OVF_SLOT_EMPTY, OVF_SLOT_TOMB,
    SIFT_ROWLOCK_BUCKETS as AM_BUCKETS, SIFT_ROWLOCK_CHUNK_ENTRIES as AM_CHUNK_ENTRIES,
    find_tagged_index, ovf_hash as am_ovf_hash, root_dir_coords, rowlock_tag as am_rowlock_tag,
    slot_pack, slot_unpack,
};
use sift_table_f2::lock::{RowLockEntry, RowLockKey};

pub const SIFT_ROWLOCK_BUCKETS: usize = AM_BUCKETS;
pub const SIFT_ROWLOCK_CHUNK_ENTRIES: usize = AM_CHUNK_ENTRIES;

#[repr(C, align(128))]
#[derive(Debug)]
pub struct CSiftRowLockChunk {
    pub next: u64,
    pub n: u32,
    pub tags: [u8; SIFT_ROWLOCK_CHUNK_ENTRIES + 1],
    pub _pad: [u8; 52],
    pub entries: [RowLockEntry; SIFT_ROWLOCK_CHUNK_ENTRIES],
}

const _: () = assert!(offset_of!(CSiftRowLockChunk, entries) == 128);
const _: () = assert!(size_of::<CSiftRowLockChunk>() == 8192);

#[repr(C)]
#[derive(Debug)]
pub(crate) struct COvfHashPage {
    pub(crate) slots: [u32; OVF_HPAGE_CAP as usize],
}

#[repr(C)]
#[derive(Debug)]
pub(crate) struct COvfChunkDirPage {
    pub(crate) chunks: [u64; OVF_DIR_CAP as usize],
}

#[repr(C)]
#[derive(Debug)]
pub(crate) struct COvfRoot {
    pub(crate) free_next: u64,
    pub(crate) magic: u32,
    pub(crate) nchunks: u32,
    pub(crate) nentries: u32,
    pub(crate) nhash_pages: u32,
    pub(crate) nalloc_hash: u32,
    pub(crate) nused: u32,
    pub(crate) ntomb: u32,
    pub(crate) ndir_pages: u32,
    pub(crate) hash_full: u32,
    pub(crate) _pad: [u32; 5],
    pub(crate) hash_pages: [u64; OVF_ROOT_HASH_PAGES],
    pub(crate) chunks: [u64; OVF_ROOT_INLINE_CHUNKS],
    pub(crate) chunk_dirs: [u64; OVF_ROOT_DIR_PAGES],
}

const _: () = assert!(size_of::<COvfHashPage>() == size_of::<CSiftRowLockChunk>());
const _: () = assert!(size_of::<COvfChunkDirPage>() == size_of::<CSiftRowLockChunk>());
const _: () = assert!(size_of::<COvfRoot>() == size_of::<CSiftRowLockChunk>());
const _: () = assert!(offset_of!(COvfRoot, magic) == offset_of!(CSiftRowLockChunk, n));

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftRowLockCount {
    pub in_table: u64,
    pub in_chunks: u64,
    pub chunks: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CStripeView {
    pub(crate) entries: *mut RowLockEntry,
    pub(crate) tags: *mut u8,
    pub(crate) table_n: *mut u16,
    pub(crate) overflow: *mut u64,
}

impl Default for CStripeView {
    fn default() -> Self {
        Self {
            entries: ptr::null_mut(),
            tags: ptr::null_mut(),
            table_n: ptr::null_mut(),
            overflow: ptr::null_mut(),
        }
    }
}

thread_local! {
    pub(crate) static OVF_AREA: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    pub(crate) static OVF_EMPTIED: Cell<u64> = const { Cell::new(0) };
    pub(crate) static OVF_SPARE: Cell<u64> = const { Cell::new(0) };
    pub(crate) static OVF_OWNER: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
}

pub(crate) use crate::r3_tbl2_ffi::pg_leaf::lock::{
    ovf_area_of as sift_r3_ovf_area_of, ovf_chunks_out_add as sift_r3_ovf_chunks_out_add,
    ovf_chunks_out_read as sift_r3_ovf_chunks_out_read,
    ovf_dsa_alloc_chunk as sift_r3_ovf_dsa_alloc_chunk, ovf_handle_of as sift_r3_ovf_handle_of,
    ovf_kept_read as sift_r3_ovf_kept_read, ovf_kept_write as sift_r3_ovf_kept_write,
    ovf_point_spare_taken as sift_r3_ovf_point_spare_taken,
    ovf_stripe_lwlock as sift_r3_ovf_stripe_lwlock, ovf_stripe_view as sift_r3_ovf_stripe_view,
    ovf_total_n_add as sift_r3_ovf_total_n_add,
};

unsafe extern "C" {
    pub(crate) fn dsa_get_address(area: *mut c_void, dp: u64) -> *mut c_void;
    pub(crate) fn dsa_free(area: *mut c_void, dp: u64);
    pub(crate) fn IsTransactionState() -> bool;
    pub(crate) fn sift_pg_xid_precedes_or_equals(a: u32, b: u32) -> bool;
}

#[inline]
pub(crate) const fn rowlock_tag(k: &RowLockKey) -> u8 {
    am_rowlock_tag(k.locator.rel_number, k.tid)
}

#[inline]
pub(crate) const fn key_eq(a: &RowLockKey, b: &RowLockKey) -> bool {
    a.locator.spc_oid == b.locator.spc_oid
        && a.locator.db_oid == b.locator.db_oid
        && a.locator.rel_number == b.locator.rel_number
        && a.tid == b.tid
}

#[inline]
pub(crate) const fn ovf_hash(k: &RowLockKey) -> u32 {
    am_ovf_hash(k.locator.db_oid, k.locator.rel_number, k.tid)
}

#[inline]
pub(crate) const fn is_root(p: *const c_void) -> bool {
    // SAFETY: both `CSiftRowLockChunk` and `COvfRoot` have `n`/`magic` at offset 8.
    unsafe { (*p.cast::<COvfRoot>()).magic == OVF_ROOT_MAGIC }
}

#[inline]
pub(crate) unsafe fn read_stripe_view(t: *mut c_void, si: c_int) -> CStripeView {
    let mut v = CStripeView::default();
    // SAFETY: caller holds stripe lock for `si` and `t` is valid.
    unsafe { sift_r3_ovf_stripe_view(t, si, &mut v) };
    v
}

#[inline]
pub(crate) unsafe fn dsa_addr<T>(area: *mut c_void, dp: u64) -> *mut T {
    // SAFETY: caller ensures `area` is mapped and `dp` is a valid DSA pointer.
    unsafe { dsa_get_address(area, dp) }.cast::<T>()
}

#[inline]
pub(crate) unsafe fn root_chunk_dp(area: *mut c_void, r: &COvfRoot, cid: u32) -> u64 {
    match root_dir_coords(cid) {
        None => r.chunks[cid as usize],
        Some((dir_idx, slot)) => {
            // SAFETY: `chunk_dirs[dir_idx]` is a valid `COvfChunkDirPage` DSA pointer.
            unsafe { (*dsa_addr::<COvfChunkDirPage>(area, r.chunk_dirs[dir_idx])).chunks[slot] }
        }
    }
}

#[inline]
pub(crate) unsafe fn root_chunk_set(area: *mut c_void, r: &mut COvfRoot, cid: u32, val: u64) {
    match root_dir_coords(cid) {
        None => r.chunks[cid as usize] = val,
        Some((dir_idx, slot)) => {
            // SAFETY: `chunk_dirs[dir_idx]` is a valid `COvfChunkDirPage` DSA pointer.
            unsafe {
                (*dsa_addr::<COvfChunkDirPage>(area, r.chunk_dirs[dir_idx])).chunks[slot] = val;
            }
        }
    }
}

#[inline]
pub(crate) unsafe fn root_chunk(
    area: *mut c_void,
    r: &COvfRoot,
    cid: u32,
) -> *mut CSiftRowLockChunk {
    // SAFETY: `root_chunk_dp` yields a valid `CSiftRowLockChunk` DSA pointer.
    unsafe { dsa_addr::<CSiftRowLockChunk>(area, root_chunk_dp(area, r, cid)) }
}

pub(crate) unsafe fn find_tagged_slice(
    tags: *mut u8,
    n: u32,
    entries: *mut RowLockEntry,
    k: &RowLockKey,
    tag_out: *mut *mut u8,
) -> *mut RowLockEntry {
    let n_usize = n as usize;
    if n_usize == 0 || tags.is_null() || entries.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `tags` is 64-byte padded (`SIFT_ROWLOCK_BUCKETS == 64` or `CHUNK_ENTRIES + 1 == 64`),
    // and `entries` holds at least `n` valid entries under the stripe lock.
    let (tag_slice, entry_slice) = unsafe {
        (
            slice::from_raw_parts(tags, SIFT_ROWLOCK_BUCKETS),
            slice::from_raw_parts(entries, n_usize),
        )
    };
    let Some(i) = find_tagged_index(tag_slice, n_usize, rowlock_tag(k), |idx| {
        key_eq(&entry_slice[idx].key, k)
    }) else {
        return ptr::null_mut();
    };
    // SAFETY: `i < n_usize`, within both `tags` and `entries`.
    unsafe {
        if !tag_out.is_null() {
            *tag_out = tags.add(i);
        }
        entries.add(i)
    }
}

pub(crate) unsafe fn ovf_hash_insert(
    area: *mut c_void,
    r: &mut COvfRoot,
    k: &RowLockKey,
    cid: u32,
    idx: u32,
    tg: u8,
) {
    let cap = r.nhash_pages << OVF_HPAGE_SHIFT;
    let mask = cap - 1;
    let pos = ovf_hash(k) & mask;
    let packed = slot_pack(cid, tg, idx);
    let mut first_tomb = u32::MAX;
    let mut cur_pg = u32::MAX;
    let mut hp: *mut COvfHashPage = ptr::null_mut();

    // SAFETY: all `hash_pages[0..r.nhash_pages]` are valid mapped `COvfHashPage`s under exclusive stripe lock.
    unsafe {
        for step in 0..cap {
            let mut p = (pos + step) & mask;
            let mut pg = p >> OVF_HPAGE_SHIFT;
            if pg != cur_pg {
                cur_pg = pg;
                hp = dsa_addr::<COvfHashPage>(area, r.hash_pages[pg as usize]);
            }
            let slot = (*hp).slots[(p & OVF_HPAGE_MASK) as usize];
            if slot == OVF_SLOT_EMPTY {
                if first_tomb != u32::MAX {
                    p = first_tomb;
                    pg = p >> OVF_HPAGE_SHIFT;
                    if pg != cur_pg {
                        hp = dsa_addr::<COvfHashPage>(area, r.hash_pages[pg as usize]);
                    }
                    r.ntomb -= 1;
                }
                (*hp).slots[(p & OVF_HPAGE_MASK) as usize] = packed;
                r.nused += 1;
                return;
            }
            if slot == OVF_SLOT_TOMB && first_tomb == u32::MAX {
                first_tomb = p;
            }
        }
        if first_tomb != u32::MAX {
            hp = dsa_addr::<COvfHashPage>(
                area,
                r.hash_pages[(first_tomb >> OVF_HPAGE_SHIFT) as usize],
            );
            (*hp).slots[(first_tomb & OVF_HPAGE_MASK) as usize] = packed;
            r.ntomb -= 1;
            r.nused += 1;
        }
    }
}

pub(crate) unsafe fn ovf_hash_rebuild(area: *mut c_void, r: &mut COvfRoot, new_pages: u32) {
    r.nhash_pages = new_pages;
    r.nused = 0;
    r.ntomb = 0;
    r.hash_full = 0;
    // SAFETY: zeroes `new_pages` hash pages and re-inserts all live entries across `0..r.nchunks` under exclusive lock.
    unsafe {
        for p in 0..new_pages {
            ptr::write_bytes(
                dsa_addr::<COvfHashPage>(area, r.hash_pages[p as usize]),
                0,
                1,
            );
        }
        for cid in 0..r.nchunks {
            let c = root_chunk(area, r, cid);
            let cn = (*c).n;
            for i in 0..cn {
                let k = (*c).entries[i as usize].key;
                let tg = (*c).tags[i as usize];
                ovf_hash_insert(area, r, &k, cid, i, tg);
            }
        }
    }
}

pub(crate) unsafe fn ovf_hash_find(
    area: *mut c_void,
    r: &COvfRoot,
    k: &RowLockKey,
    out_pos: Option<&mut u32>,
    out_cid: Option<&mut u32>,
    out_idx: Option<&mut u32>,
    tag_out: *mut *mut u8,
) -> *mut RowLockEntry {
    let cap = r.nhash_pages << OVF_HPAGE_SHIFT;
    let mask = cap - 1;
    let pos = ovf_hash(k) & mask;
    let want_tg = rowlock_tag(k);
    let mut cur_pg = u32::MAX;
    let mut hp: *mut COvfHashPage = ptr::null_mut();

    // SAFETY: probes valid mapped hash pages and live chunk slots under stripe lock.
    unsafe {
        for step in 0..cap {
            let p = (pos + step) & mask;
            let pg = p >> OVF_HPAGE_SHIFT;
            if pg != cur_pg {
                cur_pg = pg;
                hp = dsa_addr::<COvfHashPage>(area, r.hash_pages[pg as usize]);
            }
            let slot = (*hp).slots[(p & OVF_HPAGE_MASK) as usize];
            if slot == OVF_SLOT_EMPTY {
                return ptr::null_mut();
            }
            if slot == OVF_SLOT_TOMB {
                continue;
            }
            let (cid, tg, idx) = slot_unpack(slot);
            if tg != want_tg {
                continue;
            }
            let c = root_chunk(area, r, cid);
            if key_eq(&(*c).entries[idx as usize].key, k) {
                if let Some(op) = out_pos {
                    *op = p;
                }
                if let Some(oc) = out_cid {
                    *oc = cid;
                }
                if let Some(oi) = out_idx {
                    *oi = idx;
                }
                if !tag_out.is_null() {
                    *tag_out = (*c).tags.as_mut_ptr().add(idx as usize);
                }
                return (*c).entries.as_mut_ptr().add(idx as usize);
            }
        }
    }
    ptr::null_mut()
}

pub(crate) unsafe fn ovf_hash_delete_key(
    area: *mut c_void,
    r: &mut COvfRoot,
    k: &RowLockKey,
    out_cid: Option<&mut u32>,
    out_idx: Option<&mut u32>,
) -> bool {
    let mut pos = 0u32;
    // SAFETY: probes hash table and marks found slot as tombstone under exclusive stripe lock.
    unsafe {
        if ovf_hash_find(
            area,
            r,
            k,
            Some(&mut pos),
            out_cid,
            out_idx,
            ptr::null_mut(),
        )
        .is_null()
        {
            return false;
        }
        let hp = dsa_addr::<COvfHashPage>(area, r.hash_pages[(pos >> OVF_HPAGE_SHIFT) as usize]);
        (*hp).slots[(pos & OVF_HPAGE_MASK) as usize] = OVF_SLOT_TOMB;
    }
    r.nused -= 1;
    r.ntomb += 1;
    true
}

#[inline]
pub(crate) unsafe fn push_emptied(area: *mut c_void, dp: u64) {
    let prev = OVF_EMPTIED.get();
    // SAFETY: links freed block at offset 0.
    unsafe { *dsa_addr::<u64>(area, dp) = prev };
    OVF_EMPTIED.set(dp);
}

#[inline]
pub(crate) fn take_spare() -> u64 {
    let p = OVF_SPARE.get();
    debug_assert!(p != 0);
    OVF_SPARE.set(0);
    p
}

#[inline]
pub(crate) fn in_table_ptr(v: &CStripeView, e: *const RowLockEntry) -> bool {
    let base = v.entries as usize;
    let ptr = e as usize;
    ptr >= base && ptr < base + SIFT_ROWLOCK_BUCKETS * size_of::<RowLockEntry>()
}

#[inline]
pub(crate) unsafe fn reset_tagged(e: *mut RowLockEntry, tag: *mut u8, k: &RowLockKey) {
    // SAFETY: zeroes `e`, writes `key` and tag byte.
    unsafe {
        ptr::write_bytes(e, 0, 1);
        (*e).key = *k;
        *tag = rowlock_tag(k);
    }
}

pub(crate) fn ensure_area(t: *mut c_void, create: bool) -> *mut c_void {
    OVF_OWNER.set(t);
    let cur = OVF_AREA.get();
    if !cur.is_null() {
        return cur;
    }
    // SAFETY: invokes C DSA attach/create helper.
    let a = unsafe { sift_r3_ovf_area_of(t, create) };
    if !a.is_null() {
        OVF_AREA.set(a);
    }
    a
}
