//! Pure-Rust keystore run ordering, contiguity validation, and open-addressed
//! word-code hash-table builders/probers (`r3_f1_ct_ffi/ks_run.rs`).

use sift_f1_store::dir_substrate::wire::SiftSegKind;

use crate::{VRUN_MAGIC, VRunHead};

/// Trait abstracting `SiftSegEntry` fields inspected by keystore run views.
pub trait KsSegMeta: Copy {
    fn ks_kind(&self) -> u8;
    fn ks_epoch(&self) -> u64;
    fn ks_base(&self) -> u64;
    fn ks_ndocs(&self) -> u64;
}

/// Filters `segs` for non-empty `ValRun` segments belonging to `epoch`, sorts by base code,
/// and verifies contiguous code ranges `[0, total)`.
pub fn collect_epoch_runs<T: KsSegMeta>(segs: &[T], epoch: u64) -> Result<Vec<T>, &'static str> {
    let mut runs: Vec<T> = segs
        .iter()
        .copied()
        .filter(|e| {
            e.ks_kind() == SiftSegKind::ValRun as u8 && e.ks_epoch() == epoch && e.ks_ndocs() > 0
        })
        .collect();
    runs.sort_by_key(T::ks_base);
    for i in 0..runs.len() {
        let expected = if i == 0 {
            0
        } else {
            runs[i - 1].ks_base() + runs[i - 1].ks_ndocs()
        };
        if runs[i].ks_base() != expected {
            return Err("the runs are not contiguous in the codes");
        }
    }
    Ok(runs)
}

/// Binary searches sorted contiguous `runs` for the run containing `code`.
pub fn find_run_for_code<T: KsSegMeta>(runs: &[T], code: u64) -> usize {
    let mut lo = 0usize;
    let mut hi = runs.len().saturating_sub(1);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if runs[mid].ks_base() <= code {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// Validates a decoded `VRunHead` against `(epoch, seg_base, seg_ndocs)`.
#[inline]
pub const fn vrun_head_matches(head: &VRunHead, epoch: u64, seg_base: u64, seg_ndocs: u64) -> bool {
    head.magic == VRUN_MAGIC
        && head.epoch == epoch
        && head.base == seg_base
        && (head.n as u64) == seg_ndocs
}

/// Computes open-addressed word-hash table slot count for `n` dictionary entries.
#[inline]
pub fn word_slot_capacity(n: u32) -> usize {
    ((n as usize).saturating_mul(2)).max(1).next_power_of_two()
}

/// Inserts `n` entries into zeroed open-addressed `slots` using `hash_fn(code) -> u64`.
pub fn build_word_slots(slots: &mut [u32], n: u32, mut hash_fn: impl FnMut(u32) -> u64) {
    let mask = (slots.len() - 1) as u32;
    for c in 0..n {
        let mut slot = (hash_fn(c) as u32) & mask;
        while slots[slot as usize] != 0 {
            slot = (slot + 1) & mask;
        }
        slots[slot as usize] = c + 1;
    }
}

/// Probes `words` against open-addressed `slots`, calling `hash_fn(code)` to verify exact hash match
/// and `emit_fn(word_idx, global_code)` to record hits. Returns `false` if `emit_fn` stopped early (limit hit).
pub fn probe_word_slots<E>(
    slots: &[u32],
    base_code: u64,
    words: &[i64],
    matched: &mut [bool],
    hits: &mut u32,
    mut hash_fn: impl FnMut(u32) -> u64,
    mut emit_fn: impl FnMut(i64) -> Result<bool, E>,
) -> Result<bool, E> {
    let mask = (slots.len() - 1) as u32;
    for (j, &w_i64) in words.iter().enumerate() {
        let word = w_i64 as u64;
        let mut slot = (word as u32) & mask;
        loop {
            let val = slots[slot as usize];
            if val == 0 {
                break;
            }
            let c = val - 1;
            if hash_fn(c) == word {
                if !emit_fn((base_code + u64::from(c)) as i64)? {
                    return Ok(false);
                }
                if !matched[j] {
                    matched[j] = true;
                    *hits += 1;
                }
            }
            slot = (slot + 1) & mask;
        }
    }
    Ok(true)
}

/// Estimates cache admission footprint in bytes for a parsed `SiftCDict` run.
#[inline]
pub const fn run_cache_estimate_bytes(
    cdict_struct_bytes: usize,
    n_codes: u32,
    str_bytes: u32,
) -> usize {
    cdict_struct_bytes
        .saturating_add(
            (2usize.saturating_mul(n_codes as usize).saturating_add(1)).saturating_mul(4),
        )
        .saturating_add(str_bytes as usize)
}

/// Checks whether a `pg_class` row describes a `sift_values` scope key store.
#[inline]
pub const fn is_keystore_rel(relkind: u8, relam: u32, ks_am_oid: u32) -> bool {
    relkind == b'm' && relam != 0 && relam == ks_am_oid
}

/// Decides whether a key store already has its desired name in the target namespace.
#[inline]
pub fn store_name_already_matches(
    was_nsp: u32,
    target_nsp: u32,
    cand: &str,
    cur_name: &str,
) -> bool {
    was_nsp == target_nsp && cand == cur_name
}

impl KsSegMeta for sift_abi::engine::CSiftSegEntry {
    #[inline]
    fn ks_kind(&self) -> u8 {
        self.kind
    }
    #[inline]
    fn ks_epoch(&self) -> u64 {
        u64::from(self.reserved)
    }
    #[inline]
    fn ks_base(&self) -> u64 {
        self.sum_dl
    }
    #[inline]
    fn ks_ndocs(&self) -> u64 {
        self.ndocs
    }
}
