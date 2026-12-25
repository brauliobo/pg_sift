//! Safe Rust algorithms for unnest dictionary 2-key pair caching, slot-need
//! dependency analysis, and WHERE OR-arm intersection (`pg_dict_spine.c`,
//! `pg_dict_map.c`, `pg_where.c`).

/// `UDM_PAIR_HT_CAP` (`4096`) and `UDM_PAIR_HT_MAXLOAD` (`3072`) from `dict_int.h`.
pub const UDM_PAIR_HT_CAP: usize = 4096;
pub const UDM_PAIR_HT_MASK: usize = UDM_PAIR_HT_CAP - 1;
pub const UDM_PAIR_HT_MAXLOAD: u32 = 3072;

/// `SVEC_BOOL` (`0`) and `SVEC_I32` (`1`) from `src/agg/vec.h`.
pub use sift_abi::agg::{SVEC_BOOL, SVEC_I32};

/// SplitMix64 finalizer (`pg_dict_spine.c:mix64`).
#[inline]
pub const fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Safe mirror of `UnDictPairSlot` (`dict_int.h`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct DictPairSlot {
    pub attr_val: u64,
    pub dict_code: u32,
    pub dim_row: u32,
    pub multi: u8,
    pub used: u8,
}

/// Result of the cache-probe phase of `resolve_2key_matches`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct DictPairLookupResult {
    pub nuniq: u32,
    pub nmiss: u32,
    pub has_multi: bool,
}

/// Performs the open-addressing + overflow HT deduplication for a batch of `(attr, dict_code)`
/// pairs (`pg_dict_spine.c:resolve_2key_matches` phase 1).
#[allow(clippy::too_many_arguments)]
pub fn dict_pair_lookup_batch(
    pidx: &[u32],
    codes_out: &[u32],
    m: usize,
    dict_n: u32,
    has_kexpr: bool,
    kexpr_valid: &[u64],
    attr_all_valid: bool,
    attr_valid: &[u64],
    attr_vals: &[i64],
    pair_ht: &mut [DictPairSlot],
    pair_used: &mut u32,
    match_out: &mut [u32],
    uniq_attr: &mut [i64],
    uniq_code: &mut [u32],
    uniq_slot: &mut [u32],
    miss_row: &mut [u16],
    miss_uid: &mut [u16],
) -> DictPairLookupResult {
    let mut ovf_ht = [0u16; 4096];
    let mut ovf_init = false;
    let mut nmiss = 0usize;
    let mut nuniq = 0usize;
    let mut has_multi = false;
    let ovf_mask = ovf_ht.len() - 1;
    let ht_mask = pair_ht.len().saturating_sub(1);

    let limit = m.min(pidx.len()).min(codes_out.len()).min(match_out.len());
    for i in 0..limit {
        let pr = pidx[i] as usize;
        let code = codes_out[i];
        let a_ok = attr_all_valid
            || attr_valid
                .get(pr >> 6)
                .is_some_and(|&w| ((w >> (pr & 63)) & 1) != 0);
        let e_ok = if has_kexpr {
            let cu = code as usize;
            kexpr_valid
                .get(cu >> 6)
                .is_some_and(|&w| ((w >> (cu & 63)) & 1) != 0)
        } else {
            code < dict_n
        };
        if !a_ok || !e_ok {
            match_out[i] = 0;
            continue;
        }
        let aval = attr_vals[pr];
        let hash = (mix64(aval as u64) ^ mix64(u64::from(code))) as u32;
        let mut slot = (hash as usize) & ht_mask;
        loop {
            let ent = &mut pair_ht[slot];
            if ent.used == 0 {
                if *pair_used < UDM_PAIR_HT_MAXLOAD {
                    let uid = nuniq;
                    nuniq += 1;
                    *ent = DictPairSlot {
                        attr_val: aval as u64,
                        dict_code: code,
                        dim_row: uid as u32,
                        multi: 0,
                        used: 2,
                    };
                    *pair_used += 1;
                    uniq_attr[uid] = aval;
                    uniq_code[uid] = code;
                    uniq_slot[uid] = slot as u32;
                    miss_row[nmiss] = i as u16;
                    miss_uid[nmiss] = uid as u16;
                    nmiss += 1;
                } else {
                    if !ovf_init {
                        ovf_ht.fill(0);
                        ovf_init = true;
                    }
                    let mut os = (hash as usize) & ovf_mask;
                    while ovf_ht[os] != 0 {
                        let prev = (ovf_ht[os] - 1) as usize;
                        if uniq_attr[prev] == aval && uniq_code[prev] == code {
                            break;
                        }
                        os = (os + 1) & ovf_mask;
                    }
                    if ovf_ht[os] == 0 {
                        let uid = nuniq;
                        nuniq += 1;
                        uniq_attr[uid] = aval;
                        uniq_code[uid] = code;
                        uniq_slot[uid] = UDM_PAIR_HT_CAP as u32;
                        ovf_ht[os] = (uid + 1) as u16;
                    }
                    miss_row[nmiss] = i as u16;
                    miss_uid[nmiss] = ovf_ht[os] - 1;
                    nmiss += 1;
                }
                break;
            }
            if ent.attr_val == (aval as u64) && ent.dict_code == code {
                if ent.used == 2 {
                    miss_row[nmiss] = i as u16;
                    miss_uid[nmiss] = ent.dim_row as u16;
                    nmiss += 1;
                } else {
                    match_out[i] = ent.dim_row;
                    has_multi |= ent.multi != 0;
                }
                break;
            }
            slot = (slot + 1) & ht_mask;
        }
    }
    DictPairLookupResult {
        nuniq: nuniq as u32,
        nmiss: nmiss as u32,
        has_multi,
    }
}

/// Commits probed `mmatch` results into `pair_ht` and scatters matches into `match_out`
/// (`pg_dict_spine.c:resolve_2key_matches` phase 2).
#[allow(clippy::too_many_arguments)]
pub fn dict_pair_finish_batch(
    mmatch: &[u32],
    unique_keys: bool,
    dim_next: &[u32],
    uniq_slot: &[u32],
    miss_row: &[u16],
    miss_uid: &[u16],
    pair_ht: &mut [DictPairSlot],
    match_out: &mut [u32],
) -> bool {
    let mut has_multi = false;
    let nuniq = mmatch.len().min(uniq_slot.len());
    for j in 0..nuniq {
        let row = mmatch[j];
        let multi = if !unique_keys
            && row != 0
            && dim_next.get((row - 1) as usize).copied().unwrap_or(0) != 0
        {
            1u8
        } else {
            0u8
        };
        has_multi |= multi != 0;
        let sl = uniq_slot[j] as usize;
        if sl < pair_ht.len() {
            pair_ht[sl].dim_row = row;
            pair_ht[sl].multi = multi;
            pair_ht[sl].used = 1;
        }
    }
    let nmiss = miss_row.len().min(miss_uid.len());
    for j in 0..nmiss {
        let r = miss_row[j] as usize;
        let uid = miss_uid[j] as usize;
        if r < match_out.len() && uid < mmatch.len() {
            match_out[r] = mmatch[uid];
        }
    }
    has_multi
}

/// Gathers `src[pidx[i]]` into `dst[i]` (`pg_dict_spine.c:sift_f2_unnest_dict_emit_pairs`).
#[inline]
pub fn gather_u32_indexed(src: &[u32], pidx: &[u32], dst: &mut [u32]) {
    let m = pidx.len().min(dst.len());
    for i in 0..m {
        let p = pidx[i] as usize;
        dst[i] = src.get(p).copied().unwrap_or(0);
    }
}

/// Gathers 1-key dictionary matches and reports whether any matched code is multi-valued.
#[inline]
pub fn gather_1key_dim_matches(
    dim_row: &[u32],
    dim_multi: &[u8],
    codes_out: &[u32],
    match_out: &mut [u32],
) -> bool {
    let mut has_multi = false;
    let m = codes_out.len().min(match_out.len());
    for i in 0..m {
        let c = codes_out[i] as usize;
        match_out[i] = dim_row.get(c).copied().unwrap_or(0);
        if dim_multi.get(c).copied().unwrap_or(0) != 0 {
            has_multi = true;
        }
    }
    has_multi
}

/// Computes `need_elem0_sv` and `fact_need[0..ncols]` from flattened slot references
/// (`pg_dict_map.c:r3_pg_dm_open_impl`).
#[allow(clippy::too_many_arguments)]
pub fn compute_dict_map_needs(
    ncols: usize,
    eused0: bool,
    force_all_fact: bool,
    has_rslot_elem_use: bool,
    nan_refused: &[bool],
    direct_slots: &[i32],
    non_dict_dim_fslots: &[i32],
    on_dim_rslots: &[i32],
    all_rslots: &[i32],
    fact_need: &mut [bool],
) -> bool {
    let n = ncols.min(fact_need.len());
    let slot0 = ncols as i32;
    fact_need[..n].fill(false);

    let mut need_elem0_sv = false;
    if eused0 {
        need_elem0_sv = direct_slots.contains(&slot0)
            || non_dict_dim_fslots.contains(&slot0)
            || on_dim_rslots.contains(&slot0)
            || (has_rslot_elem_use && all_rslots.contains(&slot0));
    }

    for (i, &nr) in nan_refused.iter().take(n).enumerate() {
        if nr {
            fact_need[i] = true;
        }
    }
    for &sl in direct_slots
        .iter()
        .chain(non_dict_dim_fslots.iter())
        .chain(on_dim_rslots.iter())
    {
        if sl >= 0 && (sl as usize) < n {
            fact_need[sl as usize] = true;
        }
    }
    if force_all_fact {
        fact_need[..n].fill(true);
    }
    need_elem0_sv
}

/// Computes the byte budget required for one granule dictionary in `r3_pg_dm_use_dict_impl`.
pub fn compute_dict_use_budget(
    dict_n: u32,
    strview_sz: u64,
    vec_pad: u64,
    pair_slot_sz: u64,
    drv_widths: &[u64],
    dim_kexpr_widths: &[u64],
    dim_1key_flags: &[bool],
) -> u64 {
    let cap = u64::from(dict_n) + 1;
    let words = cap.div_ceil(64) + 1;
    let mut need = u64::from(dict_n.max(1)) * strview_sz + vec_pad + cap;
    for &w in drv_widths {
        need += cap * w + vec_pad + words * 8;
    }
    for (&kw, &is_1key) in dim_kexpr_widths.iter().zip(dim_1key_flags.iter()) {
        if kw > 0 {
            need += cap * kw + vec_pad + words * 8;
        }
        need += if is_1key {
            cap * (4 + 1)
        } else {
            (UDM_PAIR_HT_CAP as u64) * pair_slot_sz
        };
    }
    need
}
