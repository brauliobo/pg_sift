use crate::abi::agg::{CAggSet, CSiftAggGroup};
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT, CSiftTwoLevelHT, SIFT_TWOLEVEL_BUCKETS};
use crate::common::{budget_update, ht_bytes};
use crate::consts::{SIFT_AMEM_DIST, SIFT_AMEM_GROUP};
use crate::group::compact_emit::group_compact_bytes;
use crate::group::rec::group_bulk_bytes;
use crate::hash::twolevel::sift_tlht_bytes;
use crate::host::{sift_gspill_bytes, sift_gspill_nparts, sift_gspill_puts};
use crate::leaf::sift_distinct_stats;
use crate::shared::exec::CSiftAggBudget;
use crate::spill::group::sift_rs_group_dist_bytes as group_dist_bytes;
use crate::spill::group::sift_rs_group_dist_live_bytes as group_dist_live_bytes;
use crate::spill::rows::sift_rs_group_rows_stats as group_rows_stats;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_agg_group::filter::next_occupied_ctrl;
#[inline]
fn set_bytes(set: &CAggSet) -> u64 {
    let tlht: *const CSiftTwoLevelHT = set.tlht.cast::<CSiftTwoLevelHT>();
    if !tlht.is_null() {
        unsafe { sift_tlht_bytes(tlht) }
    } else {
        ht_bytes(&set.ht)
    }
}
pub unsafe fn sift_agg_group_bytes(g_raw: *const CSiftAggGroup) -> u64 {
    unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        let mut bytes = group_bulk_bytes(g_raw.cast()) + group_dist_bytes(g_raw);
        let nsets = g.nsets as usize;
        for set in sift_pg_base::guard::opt_slice(g.set, nsets) {
            if set.nk > 0 {
                bytes += set_bytes(set) + group_compact_bytes(ptr::from_ref(set).cast());
            }
        }
        g.peak_bytes.max(bytes)
    }
}
pub unsafe fn sift_agg_group_budget(g_raw: *const CSiftAggGroup) -> u64 {
    let b = unsafe { (*g_raw.cast::<CSiftAggGroup>()).budget };
    if b == u64::MAX { 0 } else { b }
}
pub unsafe fn sift_agg_group_set_budget(
    g_raw: *mut CSiftAggGroup,
    exec_budget: *mut CSiftAggBudget,
) {
    unsafe {
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        let cur = g.exec_budget;
        if exec_budget.is_null() || cur == exec_budget {
            return;
        }
        budget_update(cur, SIFT_AMEM_GROUP, &mut g.tracked_group, 0);
        budget_update(cur, SIFT_AMEM_DIST, &mut g.tracked_dist, 0);
        g.exec_budget = exec_budget;
        group_note_peak(g_raw.cast());
    }
}
pub unsafe fn sift_agg_group_exec_budget(g_raw: *mut CSiftAggGroup) -> *mut CSiftAggBudget {
    if g_raw.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*g_raw.cast::<CSiftAggGroup>()).exec_budget }
    }
}
pub unsafe fn group_note_peak(g_raw: *mut c_void) {
    unsafe {
        let mut grp = group_bulk_bytes(g_raw);
        let dist = group_dist_live_bytes(g_raw.cast());
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        let nsets = g.nsets as usize;
        for set in sift_pg_base::guard::opt_slice(g.set, nsets) {
            if set.nk > 0 {
                grp += set_bytes(set) + group_compact_bytes(ptr::from_ref(set).cast());
            }
        }
        if dist > g.dist_peak_bytes {
            g.dist_peak_bytes = dist;
        }
        let cur = grp + g.dist_peak_bytes.max(dist);
        if cur > g.peak_bytes {
            g.peak_bytes = cur;
        }
        let eb = g.exec_budget;
        budget_update(eb, SIFT_AMEM_GROUP, &mut g.tracked_group, grp);
        budget_update(eb, SIFT_AMEM_DIST, &mut g.tracked_dist, dist);
    }
}
pub unsafe fn group_dist_note_peak(g_raw: *mut c_void) {
    unsafe {
        let cur = group_dist_live_bytes(g_raw.cast());
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        if cur > g.dist_peak_bytes {
            g.dist_peak_bytes = cur;
        }
        let eb = g.exec_budget;
        budget_update(eb, SIFT_AMEM_DIST, &mut g.tracked_dist, cur);
    }
}
pub unsafe fn sift_agg_group_spill_stats(
    g_raw: *const CSiftAggGroup,
    puts: *mut u64,
    bytes: *mut u64,
) {
    unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        let (mut p, mut b, nsets) = (g.dist_spill_puts, g.dist_spill_bytes, g.nsets as usize);
        for set in sift_pg_base::guard::opt_slice(g.set, nsets) {
            let dist = set.dstate.dist.cast_const();
            if !dist.is_null() {
                let st = &*sift_distinct_stats(dist.cast());
                p += st.spilled_records;
                b += st.spilled_bytes;
            }
            let sp = set.spill.cast_const();
            if !sp.is_null() {
                p += u64::from(sift_gspill_puts(sp.cast()));
                b += sift_gspill_bytes(sp.cast());
            }
        }
        *puts = p;
        *bytes = b;
        group_rows_stats(g_raw, puts, bytes);
    }
}
pub unsafe fn sift_agg_group_spill_parts(g_raw: *const CSiftAggGroup) -> u64 {
    unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        let (mut parts, nsets) = (g.dist_spill_parts, g.nsets as usize);
        for set in sift_pg_base::guard::opt_slice(g.set, nsets) {
            let dist = set.dstate.dist.cast_const();
            if !dist.is_null() {
                parts += u64::from((*sift_distinct_stats(dist.cast())).passes);
            }
            let sp = set.spill.cast_const();
            if !sp.is_null() && sift_gspill_puts(sp.cast()) > 0 {
                parts += u64::from(sift_gspill_nparts(sp.cast()));
            }
        }
        parts
    }
}
pub unsafe fn sift_agg_group_mode(g_raw: *const CSiftAggGroup) -> *const c_char {
    let (g, spec) = unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        (g, &*g.spec)
    };
    if spec.nkeys == 0 {
        c"Global accumulator".as_ptr()
    } else if g.used_twolevel {
        c"Two-level hash table".as_ptr()
    } else {
        c"Hash table".as_ptr()
    }
}
pub unsafe fn sift_rs_group_tlht_next_slot(
    set_raw: *mut CAggSet,
    bht_out: *mut *const CSiftSaltedHT,
    slot_out: *mut *const CSiftAggSlot64,
) -> bool {
    unsafe {
        let Some(set) = set_raw.as_mut() else {
            return false;
        };
        let Some(tlht) = set.tlht.cast::<CSiftTwoLevelHT>().as_ref() else {
            return false;
        };
        let (mut bucket, mut emit_at) = (set.tlht_bucket, set.emit_at);
        let mut bht: *const CSiftSaltedHT = ptr::null();
        while (bucket as usize) < SIFT_TWOLEVEL_BUCKETS {
            if tlht.bucket_init[bucket as usize] {
                let cand: *const CSiftSaltedHT = &tlht.buckets[bucket as usize];
                let found = {
                    let cand = &*cand;
                    let ctrl = crate::guard::opt_slice(cand.ctrl, cand.capacity as usize);
                    next_occupied_ctrl(ctrl, emit_at as usize)
                };
                if let Some(next) = found {
                    emit_at = next as u64;
                    bht = cand;
                    break;
                }
            }
            bucket += 1;
            emit_at = 0;
        }
        set.tlht_bucket = bucket;
        set.emit_at = emit_at;
        if bht.is_null() {
            return false;
        }
        set.emit_at = emit_at + 1;
        {
            let slot = (*bht).slots.add(emit_at as usize);
            *bht_out = bht;
            *slot_out = slot;
        }
        true
    }
}
