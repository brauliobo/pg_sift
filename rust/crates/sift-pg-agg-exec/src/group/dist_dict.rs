//! Live C-ABI exports for `src/agg/group/int.h`, replacing `src/agg/group/dist_dict.c` (112 LOC).
//!
//! Manages the per-(set, slot) epoch-tagged `(group_ext_idx, dict_code)` dedup cache
//! in Rust and returns only the unseen `(row, slot)` misses to the thin C shell so
//! `group_dist_row_to_dist` never runs across a Rust frame.

use crate::filter::pivot::sift_fmasks_bits;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_ht::hash::hash1;
use sift_vec::VEC_LEN;

use crate::abi::vec::CSiftAggSlot64;
use crate::c_host::sift_host_free;
use crate::shared::exec_abi_vec::CSiftVec;

use crate::abi::agg::CSiftKeyDict;
use crate::abi::agg::{CAggSet, CSiftAggGroup};
use crate::common::{alloc_pg_bytes, vec_is_valid};

const DICT_PAIRS_CAP: usize = 4 * VEC_LEN;
const DICT_PAIRS_PROBE: usize = 8;

#[repr(C)]
struct AggDictPairs {
    pair: [u64; DICT_PAIRS_CAP],
    epoch: [u32; DICT_PAIRS_CAP],
    cur: u32,
    gen_id: u64,
    n: u32,
    bytes: u32,
    ht_gen: u32,
}

impl AggDictPairs {
    #[inline]
    fn next_epoch(&mut self) {
        self.cur = self.cur.wrapping_add(1);
        if self.cur == 0 {
            self.epoch.fill(0);
            self.cur = 1;
        }
    }

    #[inline]
    fn seen(&mut self, pair: u64) -> bool {
        let mask = DICT_PAIRS_CAP - 1;
        let home = (hash1(pair) as usize) & mask;
        for d in 0..DICT_PAIRS_PROBE {
            let i = (home + d) & mask;
            if self.epoch[i] != self.cur {
                self.epoch[i] = self.cur;
                self.pair[i] = pair;
                return false;
            }
            if self.pair[i] == pair {
                return true;
            }
        }
        self.pair[home] = pair;
        false
    }
}

/// Filters a batch of `(group, dict_code)` pairs through the epoch cache and writes
/// unseen `(row, slot)` misses to `miss_rows` / `miss_slots` (`sift_rs_group_dist_dict_filter`).
///
/// # Safety
/// All pointers must be valid for their respective counts.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_group_dist_dict_filter(
    g_raw: *mut c_void,
    set_raw: *mut c_void,
    j: c_int,
    argvec: *const *mut CSiftVec,
    n: u16,
    miss_rows: *mut u16,
    miss_slots: *mut *mut CSiftAggSlot64,
    n_miss_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `g_raw`, `set_raw`, and `g->spec` are valid.
    let (g, set, spec) = unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        (g, &mut *set_raw.cast::<CAggSet>(), &*g.spec)
    };
    // SAFETY: `spec.agg` covers `j`.
    let fclause = unsafe { (*spec.agg.add(j as usize)).fclause };
    let fbits = if fclause > 0 && g.filters_active {
        // SAFETY: fetches clause bitmap from `g->fmasks`.
        unsafe { sift_fmasks_bits(g.fmasks.cast(), fclause - 1) }
    } else {
        ptr::null()
    };

    // SAFETY: reads `argvec[j]` and its dictionary.
    let v = unsafe { &*(*argvec.add(j as usize)) };
    let codes = v.data.cast::<u32>();
    // SAFETY: `v.dict` is a valid `CSiftKeyDict`.
    let kd = unsafe { &*v.dict.cast::<CSiftKeyDict>() };
    // SAFETY: reads `kd.d.off[kd.d.n]`.
    let src_bytes = unsafe { *kd.d.off.add(kd.d.n as usize) };

    // SAFETY: `g.dslot` covers `j`.
    let slot_idx = unsafe { *g.dslot.add(j as usize) } as usize;
    let ndist = g.ndist as usize;
    let cx = g.cx;
    let ht_gen = set.ht.gen_id;

    let mut dpairs = set.dstate.dpairs.cast::<*mut AggDictPairs>();
    if dpairs.is_null() {
        // SAFETY: allocates pointer array inside `cx`.
        let p = unsafe { alloc_pg_bytes(cx, ndist * size_of::<*mut AggDictPairs>(), 8, true, err) };
        if p.is_null() {
            return SiftStatus::ErrOom;
        }
        dpairs = p.cast();
        set.dstate.dpairs = dpairs.cast();
    }
    // SAFETY: reads `dpairs[slot_idx]`.
    let mut p_ptr = unsafe { *dpairs.add(slot_idx) };
    if p_ptr.is_null() {
        // SAFETY: allocates zeroed `AggDictPairs` inside `cx`.
        let p = unsafe { alloc_pg_bytes(cx, size_of::<AggDictPairs>(), 8, true, err) };
        if p.is_null() {
            return SiftStatus::ErrOom;
        }
        p_ptr = p.cast();
        // SAFETY: stores `dpairs[slot_idx]`.
        unsafe { *dpairs.add(slot_idx) = p_ptr };
    }
    // SAFETY: `p_ptr` is valid.
    let pairs = unsafe { &mut *p_ptr };
    if kd.gen_id == 0
        || pairs.cur == 0
        || pairs.gen_id != kd.gen_id
        || pairs.n != kd.d.n
        || pairs.bytes != src_bytes
        || pairs.ht_gen != ht_gen
    {
        pairs.next_epoch();
        pairs.gen_id = kd.gen_id;
        pairs.n = kd.d.n;
        pairs.bytes = src_bytes;
        pairs.ht_gen = ht_gen;
    }

    let sel = g.sel.as_ptr();
    let gslots = g.slots.as_ptr();
    let mut nm = 0usize;
    // SAFETY: `sel` covers the input range.
    for (k, &r) in unsafe { sift_pg_base::guard::opt_slice(sel, usize::from(n)) }
        .iter()
        .enumerate()
    {
        let ru = usize::from(r);
        if !fbits.is_null()
            // SAFETY: `fbits` covers word `ru >> 6`.
            && ((unsafe { *fbits.add(ru >> 6) } >> (ru & 63)) & 1) == 0
        {
            continue;
        }
        // SAFETY: `v` covers row `ru`.
        if !unsafe { vec_is_valid(v, ru) } {
            continue;
        }
        // SAFETY: `gslots[k]` is a valid `CSiftAggSlot64 *`, `codes[ru]` is valid.
        let slot = unsafe { *gslots.add(k) };
        // SAFETY: reads `slot->ext_idx` and `codes[ru]`.
        let pair =
            (u64::from(unsafe { (*slot).ext_idx }) << 32) | u64::from(unsafe { *codes.add(ru) });
        if pairs.seen(pair) {
            continue;
        }
        // SAFETY: `miss_rows` and `miss_slots` cover `n` entries.
        unsafe {
            *miss_rows.add(nm) = r;
            *miss_slots.add(nm) = slot;
        }
        nm += 1;
    }
    // SAFETY: `n_miss_out` is writable.
    unsafe { *n_miss_out = nm as u16 };
    SiftStatus::Ok
}

/// Frees the per-slot dictionary pair caches (`group_dist_dict_pairs_free`).
///
/// # Safety
/// `g_raw` and `set_raw` must be valid pointers.
pub unsafe extern "C" fn group_dist_dict_pairs_free(g_raw: *mut c_void, set_raw: *mut c_void) {
    // SAFETY: caller guarantees `g_raw` and `set_raw` are valid.
    let (g, set) = unsafe {
        (
            &*g_raw.cast::<CSiftAggGroup>(),
            &mut *set_raw.cast::<CAggSet>(),
        )
    };
    let dpairs = set.dstate.dpairs.cast::<*mut AggDictPairs>();
    if dpairs.is_null() {
        return;
    }
    let ndist = g.ndist as usize;
    for k in 0..ndist {
        // SAFETY: `dpairs` covers `ndist` pointers.
        let p = unsafe { *dpairs.add(k) };
        if !p.is_null() {
            // SAFETY: `p` is a PG allocation owned by `set`.
            unsafe { sift_host_free(p.cast()) };
        }
    }
    // SAFETY: `dpairs` is a PG allocation owned by `set`.
    unsafe { sift_host_free(dpairs.cast()) };
    set.dstate.dpairs = ptr::null_mut();
}
