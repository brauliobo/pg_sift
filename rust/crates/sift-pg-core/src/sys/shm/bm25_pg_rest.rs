//! PostgreSQL-only Rust C-ABI cutover for `src/bm25/{hitspill,semi_cache,docdir,segcache}.c` (deleted).

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use std::collections::{HashMap, VecDeque};

use sift_shm::RelFileLocator;

// ============================================================================
// 1. HitSpill big-endian sort-key encoding (`src/bm25/hitspill.c`)
// ============================================================================

#[inline]
fn score_order(score: f32) -> u32 {
    let mut bits = score.to_bits();
    bits = if (bits & 0x8000_0000) != 0 {
        !bits
    } else {
        bits | 0x8000_0000
    };
    !bits
}

#[inline]
fn order_to_score(order: u32) -> f32 {
    let inverted = !order;
    let bits = if (inverted & 0x8000_0000) != 0 {
        inverted & 0x7FFF_FFFF
    } else {
        !inverted
    };
    f32::from_bits(bits)
}

/// Encodes `(score, key, root)` into 20 big-endian bytes matching `hitspill.c`.
///
/// # Safety
/// `dst` must point to at least 20 writable bytes.
pub unsafe extern "C" fn sift_rs_hitspill_encode(key: u64, root: u64, score: f32, dst: *mut u8) {
    let o = score_order(score).to_be_bytes();
    let k = key.to_be_bytes();
    let r = root.to_be_bytes();
    // SAFETY: `dst` has 20 writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(o.as_ptr(), dst, 4);
        ptr::copy_nonoverlapping(k.as_ptr(), dst.add(4), 8);
        ptr::copy_nonoverlapping(r.as_ptr(), dst.add(12), 8);
    }
}

/// Decodes 20 big-endian bytes into `(key, root, score)`.
///
/// # Safety
/// `src` must point to 20 readable bytes; `score` must be valid; `key` and `root` may be null.
pub unsafe extern "C" fn sift_rs_hitspill_decode(
    src: *const u8,
    key: *mut u64,
    root: *mut u64,
    score: *mut f32,
) {
    // SAFETY: `src` has 20 readable bytes.
    unsafe {
        let mut o = [0u8; 4];
        let mut k = [0u8; 8];
        let mut r = [0u8; 8];
        ptr::copy_nonoverlapping(src, o.as_mut_ptr(), 4);
        ptr::copy_nonoverlapping(src.add(4), k.as_mut_ptr(), 8);
        ptr::copy_nonoverlapping(src.add(12), r.as_mut_ptr(), 8);
        *score = order_to_score(u32::from_be_bytes(o));
        if !key.is_null() {
            *key = u64::from_be_bytes(k);
        }
        if !root.is_null() {
            *root = u64::from_be_bytes(r);
        }
    }
}

// ============================================================================
// 2. Semi-join cache slot table (`src/bm25/semi_cache.c`)
// ============================================================================

const SEMI_ENTRIES: usize = 16;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSemiSlot {
    pub cx: *mut c_void,
    pub dim: u32,
    pub attno: i16,
    pub _pad: u16,
    pub quals: *const c_char,
    pub xmax: u64,
    pub vis: *mut c_void,
    pub nset: i32,
    pub _pad2: u32,
    pub set: *const i64,
    pub used: u64,
}

impl Default for CSemiSlot {
    fn default() -> Self {
        Self {
            cx: ptr::null_mut(),
            dim: 0,
            attno: 0,
            _pad: 0,
            quals: ptr::null(),
            xmax: 0,
            vis: ptr::null_mut(),
            nset: 0,
            _pad2: 0,
            set: ptr::null(),
            used: 0,
        }
    }
}

thread_local! {
    static SEMI_ENTS: RefCell<[CSemiSlot; SEMI_ENTRIES]> = RefCell::new([CSemiSlot::default(); SEMI_ENTRIES]);
}

pub extern "C" fn sift_rs_semi_oldest() -> u64 {
    SEMI_ENTS.with(|cell| {
        let ents = cell.borrow();
        let mut oldest = u64::MAX;
        for e in ents.iter() {
            if !e.cx.is_null() && e.used < oldest {
                oldest = e.used;
            }
        }
        oldest
    })
}

/// Evicts the oldest entry, returning its `MemoryContext` pointer (or NULL if empty) so C frees it.
pub extern "C" fn sift_rs_semi_evict_one() -> *mut c_void {
    SEMI_ENTS.with(|cell| {
        let mut ents = cell.borrow_mut();
        let mut victim: Option<usize> = None;
        for (i, e) in ents.iter().enumerate() {
            if !e.cx.is_null() && victim.is_none_or(|v| e.used < ents[v].used) {
                victim = Some(i);
            }
        }
        if let Some(v) = victim {
            let cx = ents[v].cx;
            ents[v] = CSemiSlot::default();
            cx
        } else {
            ptr::null_mut()
        }
    })
}

/// Finds a matching slot; `vis_eq` checks snapshot visibility equality without throwing.
///
/// # Safety
/// `quals` must be a valid C string and `vis_eq` must be non-throwing.
pub unsafe extern "C" fn sift_rs_semi_find(
    dim: u32,
    attno: i16,
    quals: *const c_char,
    xmax: u64,
    snap: *mut sift_abi::HostSnap,
    vis_eq: unsafe extern "C" fn(*const c_void, *mut sift_abi::HostSnap) -> bool,
    tick: u64,
    out_set: *mut *const i64,
    out_nset: *mut i32,
) -> bool {
    // SAFETY: `quals` is a valid C string; `vis_eq` is non-throwing.
    unsafe {
        let target_q = CStr::from_ptr(quals);
        SEMI_ENTS.with(|cell| {
            let mut ents = cell.borrow_mut();
            for e in ents.iter_mut() {
                if !e.cx.is_null()
                    && e.dim == dim
                    && e.attno == attno
                    && e.xmax == xmax
                    && vis_eq(e.vis, snap)
                    && CStr::from_ptr(e.quals) == target_q
                {
                    if tick != 0 {
                        e.used = tick;
                    }
                    if !out_set.is_null() {
                        *out_set = e.set;
                    }
                    if !out_nset.is_null() {
                        *out_nset = e.nset;
                    }
                    return true;
                }
            }
            false
        })
    }
}

/// Inserts a prepared slot into a free entry, returning the slot index (`0..15`) or `-1`.
///
/// # Safety
/// `slot` must point to a valid `CSemiSlot`.
pub unsafe extern "C" fn sift_rs_semi_insert(slot: *const CSemiSlot) -> i32 {
    // SAFETY: caller passes a valid `CSemiSlot`.
    let fresh = unsafe { *slot };
    SEMI_ENTS.with(|cell| {
        let mut ents = cell.borrow_mut();
        for (i, e) in ents.iter_mut().enumerate() {
            if e.cx.is_null() {
                *e = fresh;
                return i as i32;
            }
        }
        -1
    })
}

pub extern "C" fn sift_rs_semi_clear_slot(idx: i32) {
    if (0..SEMI_ENTRIES as i32).contains(&idx) {
        SEMI_ENTS.with(|cell| {
            cell.borrow_mut()[idx as usize] = CSemiSlot::default();
        });
    }
}

// ============================================================================
// 3. Segment Byte Cache LRU + Pin Registry (`src/bm25/segcache.c`)
// ============================================================================

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct SegKey {
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    generation: u64,
    id: u64,
    size: usize,
    kind: i32,
}

struct SegEnt {
    id_handle: u64,
    key: SegKey,
    obj: *mut c_void,
    pins: i32,
    ready: bool,
    stale: bool,
    used: u64,
}

struct SegCacheState {
    next_id: u64,
    bytes: usize,
    by_id: HashMap<u64, SegEnt>,
    by_key: HashMap<SegKey, u64>,
    lru: VecDeque<u64>,
}

impl SegCacheState {
    fn new() -> Self {
        Self {
            next_id: 1,
            bytes: 0,
            by_id: HashMap::new(),
            by_key: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    fn remove_lru(&mut self, id: u64) {
        if let Some(pos) = self.lru.iter().position(|&x| x == id) {
            self.lru.remove(pos);
        }
    }

    fn drop_ent(&mut self, id: u64) -> *mut c_void {
        self.remove_lru(id);
        let Some(e) = self.by_id.remove(&id) else {
            return ptr::null_mut();
        };
        if !e.stale {
            self.by_key.remove(&e.key);
        }
        self.bytes = self.bytes.saturating_sub(e.key.size);
        e.obj
    }
}

thread_local! {
    static SEG_CACHE: RefCell<SegCacheState> = RefCell::new(SegCacheState::new());
}

#[inline]
fn make_seg_key(loc: RelFileLocator, generation: u64, id: u64, size: usize, kind: i32) -> SegKey {
    SegKey {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
        generation,
        id,
        size,
        kind,
    }
}

/// Looks up and pins an existing entry; returns handle (>0) if found, 0 if missing.
///
/// # Safety
/// `loc`, `out_obj`, and `out_ready` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_segcache_lookup_pin(
    loc: *const RelFileLocator,
    generation: u64,
    id: u64,
    size: usize,
    kind: i32,
    tick: u64,
    out_obj: *mut *mut c_void,
    out_ready: *mut bool,
) -> u64 {
    // SAFETY: caller passes valid pointers.
    let key = make_seg_key(unsafe { *loc }, generation, id, size, kind);
    SEG_CACHE.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(&hid) = st.by_key.get(&key) else {
            return 0;
        };
        let was_zero = st.by_id.get(&hid).is_some_and(|e| e.pins == 0);
        if was_zero {
            st.remove_lru(hid);
        }
        if let Some(e) = st.by_id.get_mut(&hid) {
            e.used = tick;
            e.pins += 1;
            // SAFETY: caller passes valid output pointers.
            unsafe {
                *out_obj = e.obj;
                *out_ready = e.ready;
            }
            return e.id_handle;
        }
        0
    })
}

/// Inserts a newly allocated cached object (pinned with `pins = 1`) and returns its handle.
///
/// # Safety
/// `loc` must be valid; `obj` must be a cache-allocated buffer.
pub unsafe extern "C" fn sift_rs_segcache_insert_pin(
    loc: *const RelFileLocator,
    generation: u64,
    id: u64,
    size: usize,
    kind: i32,
    obj: *mut c_void,
    tick: u64,
) -> u64 {
    // SAFETY: caller passes valid `loc`.
    let key = make_seg_key(unsafe { *loc }, generation, id, size, kind);
    SEG_CACHE.with(|cell| {
        let mut st = cell.borrow_mut();
        let hid = st.next_id;
        st.next_id += 1;
        st.bytes = st.bytes.saturating_add(size);
        st.by_key.insert(key, hid);
        st.by_id.insert(
            hid,
            SegEnt {
                id_handle: hid,
                key,
                obj,
                pins: 1,
                ready: false,
                stale: false,
                used: tick,
            },
        );
        hid
    })
}

/// Marks a handle ready.
pub extern "C" fn sift_rs_segcache_ready(handle: u64) {
    if handle == 0 {
        return;
    }
    SEG_CACHE.with(|cell| {
        if let Some(e) = cell.borrow_mut().by_id.get_mut(&handle) {
            e.ready = true;
        }
    });
}

/// Unpins a handle; returns non-null `obj` to free via `sift_cache_free` if dropped.
pub extern "C" fn sift_rs_segcache_unpin(handle: u64, tick: u64) -> *mut c_void {
    SEG_CACHE.with(|cell| {
        let mut st = cell.borrow_mut();
        let drop_now = {
            let Some(e) = st.by_id.get_mut(&handle) else {
                return ptr::null_mut();
            };
            e.pins -= 1;
            if e.pins > 0 {
                return ptr::null_mut();
            }
            if e.stale || !e.ready {
                true
            } else {
                e.used = tick;
                false
            }
        };
        if drop_now {
            st.drop_ent(handle)
        } else {
            st.lru.push_back(handle);
            ptr::null_mut()
        }
    })
}

/// Immediately drops an unpinned or freshly-inserted entry (used on failed `sift_cache_commit`).
pub extern "C" fn sift_rs_segcache_abort_new(handle: u64) -> *mut c_void {
    SEG_CACHE.with(|cell| cell.borrow_mut().drop_ent(handle))
}

pub extern "C" fn sift_rs_segcache_oldest() -> u64 {
    SEG_CACHE.with(|cell| {
        let st = cell.borrow();
        st.lru
            .front()
            .and_then(|id| st.by_id.get(id))
            .map_or(u64::MAX, |e| e.used)
    })
}

/// Evicts the least-recently-released entry, returning its `obj` pointer to free (or NULL).
pub extern "C" fn sift_rs_segcache_evict_one() -> *mut c_void {
    SEG_CACHE.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(&hid) = st.lru.front() else {
            return ptr::null_mut();
        };
        st.drop_ent(hid)
    })
}

/// # Safety
/// `loc` must point to a valid `RelFileLocator`.
pub unsafe extern "C" fn sift_rs_segcache_has(
    loc: *const RelFileLocator,
    generation: u64,
    id: u64,
    size: usize,
    kind: i32,
) -> bool {
    // SAFETY: caller passes valid `loc`.
    let key = make_seg_key(unsafe { *loc }, generation, id, size, kind);
    SEG_CACHE.with(|cell| {
        let st = cell.borrow();
        st.by_key
            .get(&key)
            .and_then(|hid| st.by_id.get(hid))
            .is_some_and(|e| e.ready)
    })
}

/// Drops/stales all entries for `loc`, invoking `free_obj` on each unpinned buffer.
///
/// # Safety
/// `loc` must be valid and `free_obj` must be non-throwing.
pub unsafe extern "C" fn sift_rs_segcache_drop_file(
    loc: *const RelFileLocator,
    free_obj: unsafe extern "C" fn(*mut c_void),
) {
    // SAFETY: caller passes valid `loc` and non-throwing `free_obj`.
    let target = unsafe { *loc };
    let to_free: Vec<*mut c_void> = SEG_CACHE.with(|cell| {
        let mut st = cell.borrow_mut();
        let matching: Vec<u64> = st
            .by_id
            .values()
            .filter(|e| {
                !e.stale
                    && e.key.spc_oid == target.spc_oid
                    && e.key.db_oid == target.db_oid
                    && e.key.rel_number == target.rel_number
            })
            .map(|e| e.id_handle)
            .collect();
        let mut freed = Vec::new();
        for hid in matching {
            let pinned = st.by_id.get(&hid).is_some_and(|e| e.pins > 0);
            if pinned {
                if let Some(e) = st.by_id.get_mut(&hid) {
                    e.stale = true;
                    let k = e.key;
                    st.by_key.remove(&k);
                }
            } else {
                let obj = st.drop_ent(hid);
                if !obj.is_null() {
                    freed.push(obj);
                }
            }
        }
        freed
    });
    for obj in to_free {
        // SAFETY: `free_obj` is `sift_cache_free` (non-throwing).
        unsafe { free_obj(obj) };
    }
}

pub extern "C" fn sift_rs_segcache_bytes() -> usize {
    SEG_CACHE.with(|cell| cell.borrow().bytes)
}
