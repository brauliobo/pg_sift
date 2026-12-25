//! Format 1 build path chooser, disk cost probing, and btree LRU cache simulator
//! (`src/col/f1/build/{choose,btree_probe,btree_pick,btree,btree_par,from_index}.c` cutover).

use core::ffi::{c_char, c_int, c_void};
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_f1_bm_ffi::build::{
    BtCostsC, COLB_BTREE, COLB_BTREE_ROW_US, COLB_HEAP, COLB_HEAP_ROW_US, COLB_OLD, COLB_OLD_ROW_US,
};

const SIM_MAX_BLOCKS: u32 = 65536;
const SEQ_GAP: u32 = 16;
const TEMP_MB_US: f64 = 1000.0;
const COST_MIN_US: f64 = 0.5;
const COST_MAX_US: f64 = 20000.0;

const MUTANT_DEARER: c_int = 1;
const MUTANT_ROOM_IGNORED: c_int = 2;

use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;

/// Pure-Rust intrusive-free LRU simulator for `btree_pick.c`.
#[derive(Debug)]
pub struct PickSimRs {
    cap: u32,
    mask: u32,
    entries: u64,
    blocks: u64,
    seq_miss: u64,
    rand_miss: u64,
    prev: u32,
    have_prev: bool,
    // Hash-indexed doubly-linked list in a Vec arena for O(1) touch + eviction.
    map: HashMap<u32, usize>,
    nodes: Vec<LruNode>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
}

#[derive(Debug)]
struct LruNode {
    blk: u32,
    prev: Option<usize>,
    next: Option<usize>,
}

#[inline]
fn hash_u32_simple(mut x: u32) -> u32 {
    // Matches PG hash_bytes_uint32 distribution for power-of-2 bitmask sampling.
    x = x.wrapping_mul(0x9e37_79b9);
    x ^= x >> 16;
    x = x.wrapping_mul(0x85eb_ca6b);
    x ^= x >> 13;
    x
}

impl PickSimRs {
    fn new(cache_blocks: u32) -> Self {
        let mut mask = 0u32;
        while cache_blocks / (mask + 1) > SIM_MAX_BLOCKS {
            mask = mask * 2 + 1;
        }
        let cap = cache_blocks / (mask + 1);
        Self {
            cap,
            mask,
            entries: 0,
            blocks: 0,
            seq_miss: 0,
            rand_miss: 0,
            prev: 0,
            have_prev: false,
            map: HashMap::with_capacity((cap as usize).min(4096)),
            nodes: Vec::with_capacity((cap as usize).min(4096)),
            free: Vec::new(),
            head: None,
            tail: None,
        }
    }

    fn unlink(&mut self, idx: usize) {
        let prev = self.nodes[idx].prev;
        let next = self.nodes[idx].next;
        match prev {
            Some(p) => self.nodes[p].next = next,
            None => self.head = next,
        }
        match next {
            Some(n) => self.nodes[n].prev = prev,
            None => self.tail = prev,
        }
        self.nodes[idx].prev = None;
        self.nodes[idx].next = None;
    }

    fn push_front(&mut self, idx: usize) {
        self.nodes[idx].prev = None;
        self.nodes[idx].next = self.head;
        if let Some(h) = self.head {
            self.nodes[h].prev = Some(idx);
        }
        self.head = Some(idx);
        if self.tail.is_none() {
            self.tail = Some(idx);
        }
    }

    fn lru_touch(&mut self, blk: u32) -> bool {
        if self.cap == 0 {
            return true;
        }
        if let Some(&idx) = self.map.get(&blk) {
            self.unlink(idx);
            self.push_front(idx);
            return false;
        }
        let idx = if let Some(f) = self.free.pop() {
            self.nodes[f] = LruNode {
                blk,
                prev: None,
                next: None,
            };
            f
        } else {
            let i = self.nodes.len();
            self.nodes.push(LruNode {
                blk,
                prev: None,
                next: None,
            });
            i
        };
        self.map.insert(blk, idx);
        self.push_front(idx);
        if self.map.len() as u32 > self.cap
            && let Some(t) = self.tail
        {
            let gone = self.nodes[t].blk;
            self.unlink(t);
            self.map.remove(&gone);
            self.free.push(t);
        }
        true
    }

    fn entry(&mut self, blk: u32) {
        self.entries += 1;
        if self.have_prev && blk == self.prev {
            return;
        }
        let seq = self.have_prev && blk > self.prev && blk - self.prev <= SEQ_GAP;
        self.prev = blk;
        self.have_prev = true;
        self.blocks += 1;
        if (hash_u32_simple(blk) & self.mask) == 0 && self.lru_touch(blk) {
            if seq {
                self.seq_miss += 1;
            } else {
                self.rand_miss += 1;
            }
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct PickSimResultC {
    pub entries: u64,
    pub blocks: u64,
    pub random_reads: f64,
    pub reads: f64,
    pub seq_blocks: f64,
    pub btree_us: f64,
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pick_sim_new(cache_blocks: u32) -> *mut PickSimRs {
    Box::into_raw(Box::new(PickSimRs::new(cache_blocks)))
}

/// # Safety
/// `sim` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pick_sim_entry(sim: *mut PickSimRs, blk: u32) {
    // SAFETY: `sim` was created by `sift_rs_pick_sim_new`.
    unsafe { (*sim).entry(blk) };
}

/// # Safety
/// `sim` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pick_sim_entries(sim: *const PickSimRs) -> u64 {
    // SAFETY: `sim` is valid.
    unsafe { (*sim).entries }
}

/// # Safety
/// `sim` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pick_sim_bytes(sim: *const PickSimRs) -> usize {
    // SAFETY: `sim` is valid.
    let s = unsafe { &*sim };
    core::mem::size_of::<PickSimRs>()
        + s.nodes.capacity() * core::mem::size_of::<LruNode>()
        + s.map.capacity() * (core::mem::size_of::<u32>() + core::mem::size_of::<usize>() + 1)
        + s.free.capacity() * core::mem::size_of::<usize>()
}

/// # Safety
/// `sim`, `cost`, `out` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pick_sim_finish(
    sim: *mut PickSimRs,
    bt_blocks: u32,
    degree: f64,
    cost: *const BtCostsC,
    out: *mut PickSimResultC,
) {
    // SAFETY: `sim` was created by `sift_rs_pick_sim_new` and is consumed here.
    let s = unsafe { Box::from_raw(sim) };
    // SAFETY: `cost` and `out` are valid non-null pointers.
    let c = unsafe { &*cost };
    let scale = f64::from(s.mask) + 1.0;
    let random_reads = (s.rand_miss as f64) * scale;
    let reads = random_reads + (s.seq_miss as f64) * scale;
    let seq_blocks = reads - random_reads + f64::from(bt_blocks);
    let btree_us = (random_reads * c.random_us
        + seq_blocks * c.seq_us
        + (s.entries as f64) * COLB_BTREE_ROW_US)
        / degree;
    // SAFETY: `out` is valid.
    unsafe {
        *out = PickSimResultC {
            entries: s.entries,
            blocks: s.blocks,
            random_reads,
            reads,
            seq_blocks,
            btree_us,
        };
    }
}

/// # Safety
/// `out_spool_mb`, `out_spool_us`, `out_break_even_us` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bld_price_files(
    entries: u64,
    row_bytes: f64,
    heap_blocks: f64,
    seq_blocks: f64,
    random_reads: f64,
    degree: f64,
    seq_us: f64,
    out_spool_mb: *mut f64,
    out_spool_us: *mut f64,
    out_break_even_us: *mut f64,
) {
    let spool_mb = (entries as f64) * row_bytes / 1_048_576.0;
    let spool_us =
        heap_blocks * seq_us + 2.0 * spool_mb * TEMP_MB_US + (entries as f64) * COLB_HEAP_ROW_US;
    let break_even = if random_reads > 0.0 {
        ((spool_us * degree - seq_blocks * seq_us - (entries as f64) * COLB_BTREE_ROW_US)
            / random_reads)
            .min(1e6)
    } else {
        1e6
    };
    // SAFETY: out pointers are non-null.
    unsafe {
        *out_spool_mb = spool_mb;
        *out_spool_us = spool_us;
        *out_break_even_us = break_even;
    }
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bld_clamp_us(us: f64) -> f64 {
    us.clamp(COST_MIN_US, COST_MAX_US)
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bld_key_type_ordered(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID
            | INT4OID
            | INT8OID
            | DATEOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | NUMERICOID
            | FLOAT4OID
            | FLOAT8OID
    )
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bld_choose_source(
    old_serves: bool,
    old_us_in: f64,
    has_btree: bool,
    btree_us_in: f64,
    heap_us_in: f64,
    no_room: bool,
) -> c_int {
    #[cfg(feature = "testing")]
    let (old_f, bt_f, mut_id) = {
        use core::sync::atomic::Ordering;
        (
            crate::r3_f1_bm_ffi::build::sift_test_col_from_index_forced.load(Ordering::Relaxed),
            crate::r3_f1_bm_ffi::build::sift_test_col_build_btree.load(Ordering::Relaxed) > 0,
            crate::r3_f1_bm_ffi::build::sift_test_col_choose_mutant.load(Ordering::Relaxed),
        )
    };
    #[cfg(not(feature = "testing"))]
    let (old_f, bt_f, mut_id) = (false, false, 0);

    if old_serves && old_f {
        return COLB_OLD;
    }
    if has_btree && bt_f {
        return COLB_BTREE;
    }
    let mut heap_us = if no_room && mut_id != MUTANT_ROOM_IGNORED {
        f64::MAX
    } else {
        heap_us_in
    };
    let mut btree_us = if has_btree { btree_us_in } else { f64::MAX };
    let mut old_us = if old_serves { old_us_in } else { f64::MAX };

    if mut_id == MUTANT_DEARER {
        if heap_us != f64::MAX {
            heap_us = -heap_us;
        }
        if btree_us != f64::MAX {
            btree_us = -btree_us;
        }
        if old_us != f64::MAX {
            old_us = -old_us;
        }
    }
    if old_us <= btree_us && old_us <= heap_us {
        COLB_OLD
    } else if btree_us <= heap_us {
        COLB_BTREE
    } else {
        COLB_HEAP
    }
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bld_old_us(blocks: u32, seq_us: f64, rows: u64) -> f64 {
    f64::from(blocks) * seq_us + (rows as f64) * COLB_OLD_ROW_US
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bld_heap_floor_us(blocks: u32, seq_us: f64, rows: u64) -> f64 {
    f64::from(blocks) * seq_us + (rows as f64) * COLB_HEAP_ROW_US
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bld_new_layout_refusal(
    format_minor: c_int,
    nscope: c_int,
    nconn: c_int,
) -> *const c_char {
    if format_minor != crate::r3_f1_bm_ffi::root::am::SIFT_COL_FORMAT_MINOR {
        return c"another column format minor is asked for".as_ptr();
    }
    if nscope > 0 {
        return c"the index has a scope".as_ptr();
    }
    if nconn > 0 {
        return c"the index has connections".as_ptr();
    }
    core::ptr::null()
}

unsafe extern "C" {
    fn sift_r3_bld_btree_worker_exec(
        seg: *mut c_void,
        toc: *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// # Safety
/// `seg`, `toc`, `eb` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_col_btree_worker(
    seg: *mut c_void,
    toc: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: runs parallel btree worker participant loop.
        crate::guard::host_try(|heb| unsafe { sift_r3_bld_btree_worker_exec(seg, toc, heb) })
    })
}
