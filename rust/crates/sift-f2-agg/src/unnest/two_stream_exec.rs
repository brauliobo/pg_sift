//! Pure safe Rust kernels for `unnest/{dict_emit,two_stream_spine,two_stream_par_fold,two_stream_outer}.c`.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero `mul_add`, zero PG callbacks.

use sift_vec::{VEC_LEN, VEC_WORDS};

/// PostgreSQL built-in OIDs (`catalog/pg_type_d.h`).
pub use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

use sift_abi::hash::SIFT_FIB64;

#[inline]
pub(crate) const fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(SIFT_FIB64);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

pub use sift_abi::hash::fmix64;

#[inline]
pub(crate) const fn fold64(a: u64, b: u64) -> u64 {
    a.rotate_left(5).wrapping_mul(SIFT_FIB64) ^ b
}

#[inline]
pub const fn is_outer_int_type(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}

#[inline]
pub const fn is_outer_fixed_type(t: u32) -> bool {
    is_outer_int_type(t) || t == DATEOID || t == BOOLOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID
}

/// Computes `spine_key_hash` matching `two_stream_spine.c`.
pub(crate) fn spine_key_hash(vals: &[i64], valid: u32) -> u64 {
    let mut h = mix64(u64::from(valid));
    for (s, &v) in vals.iter().enumerate() {
        let word = if ((valid >> s) & 1) != 0 {
            v as u64
        } else {
            SIFT_FIB64
        };
        h = fold64(h, word);
    }
    fmix64(h)
}

/// Probes open-addressed spine hash table (`ht`, `ht_mask`, `join_keys`, `join_valid`) for `svals`/`svalid`.
/// Returns matched row index or `-1`.
pub fn spine_ht_probe(
    ht: &[u32],
    ht_mask: u32,
    join_keys: &[i64],
    join_valid: &[u32],
    nskeys: usize,
    svals: &[i64],
    svalid: u32,
) -> i64 {
    if ht.is_empty() || nskeys == 0 {
        return -1;
    }
    let mut at = (spine_key_hash(&svals[..nskeys], svalid) as u32) & ht_mask;
    loop {
        let entry = ht[at as usize];
        if entry == 0 {
            return -1;
        }
        let r = (entry - 1) as usize;
        if join_valid[r] == svalid {
            let base = r * nskeys;
            let mut eq = true;
            for s in 0..nskeys {
                if ((svalid >> s) & 1) != 0 && join_keys[base + s] != svals[s] {
                    eq = false;
                    break;
                }
            }
            if eq {
                return r as i64;
            }
        }
        at = (at + 1) & ht_mask;
    }
}

/// Inserts row `r` with key `(jk[0..nskeys], jv)` into open-addressed spine hash table `ht`.
pub fn spine_ht_insert(ht: &mut [u32], ht_mask: u32, jk: &[i64], jv: u32, r: u32) {
    let mut at = (spine_key_hash(jk, jv) as u32) & ht_mask;
    while ht[at as usize] != 0 {
        at = (at + 1) & ht_mask;
    }
    ht[at as usize] = r + 1;
}

/// Output of building the two-stream rollup DAG (`sift_two_stream_build_rollup_dag`).
#[derive(Clone, Debug, Default)]
pub struct RollupDagOut {
    pub rollup_parent: [i8; 32],
    pub roots: [u8; 32],
    pub children: [u8; 32],
    pub nroots: usize,
    pub nchildren: usize,
}

/// Builds the topological parent-child rollup DAG over `narms` arms (`two_stream_spine.c`).
pub fn build_rollup_dag(key_masks: &[u32], notnulls: &[u32]) -> RollupDagOut {
    let narms = key_masks.len().min(notnulls.len()).min(32);
    let mut out = RollupDagOut::default();
    let mut placed = [false; 32];

    for a in 0..narms {
        let ma = key_masks[a];
        let na = notnulls[a];
        let ba = ma.count_ones();
        let mut best: i32 = -1;
        let mut best_bits: u32 = 64;

        for p in 0..narms {
            let mp = key_masks[p];
            let np = notnulls[p];
            let extra_nn = na & !np;
            let bp = mp.count_ones();
            if p == a || (ma & mp) != ma || (np & na) != np || (extra_nn & mp) != extra_nn {
                continue;
            }
            if bp < ba || (bp == ba && p > a) {
                continue;
            }
            if bp < best_bits {
                best = p as i32;
                best_bits = bp;
            }
        }
        out.rollup_parent[a] = best as i8;
        if best < 0 {
            out.roots[out.nroots] = a as u8;
            out.nroots += 1;
            placed[a] = true;
        }
    }
    while out.nroots + out.nchildren < narms {
        let mut progressed = false;
        for a in 0..narms {
            let par = out.rollup_parent[a];
            if !placed[a] && par >= 0 && placed[par as usize] {
                out.children[out.nchildren] = a as u8;
                out.nchildren += 1;
                placed[a] = true;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    out
}

/// Scatters per-dictionary `dict_keep` bits into per-element `batch_keep` for `[elem_lo..elem_hi)`.
pub fn dict_scatter_keep(
    codes: &[u32],
    valid0: Option<&[u64]>,
    dict_n: u32,
    dict_keep: &[u64],
    elem_lo: usize,
    elem_hi: usize,
    batch_keep: &mut [u64],
) {
    if elem_lo >= elem_hi {
        return;
    }
    let w0 = elem_lo / 64;
    let w1 = elem_hi.div_ceil(64);
    batch_keep[w0..w1].fill(0);
    for e in elem_lo..elem_hi {
        let is_valid = valid0.is_none_or(|v| ((v[e >> 6] >> (e & 63)) & 1) != 0);
        let code = if is_valid { codes[e] } else { dict_n } as usize;
        if ((dict_keep[code >> 6] >> (code & 63)) & 1) != 0 {
            batch_keep[e >> 6] |= 1u64 << (e & 63);
        }
    }
}

#[derive(Debug)]
pub struct DictResolveTodoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub eidx: &'a0 [u32],
    pub codes: &'a1 [u32],
    pub valid0: Option<&'a2 [u64]>,
    pub dict_n: u32,
    pub codes_out: &'a3 mut [u32],
    pub e0_valid: Option<&'a4 mut [u64]>,
    pub seen: &'a5 mut [u8],
    pub todo: &'a6 mut [u32],
}
/// Resolves `codes_out[0..m]`, optional `e0_valid`, and unique unseen `todo` dict codes (`dict_emit.c`).
/// Returns `(ntodo, elem0_all_valid)`.
pub fn dict_resolve_todo(
    DictResolveTodoArgs {
        eidx,
        codes,
        valid0,
        dict_n,
        codes_out,
        e0_valid,
        seen,
        todo,
    }: DictResolveTodoArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> (usize, bool) {
    let m = eidx.len();
    let mut e0v = e0_valid;
    if let Some(ref mut v) = e0v {
        v[..VEC_WORDS].fill(0);
    }
    let mut all_valid = true;
    let mut ntodo = 0usize;
    for i in 0..m {
        let e = eidx[i];
        let code = if e != u32::MAX
            && valid0.is_none_or(|v| ((v[(e as usize) >> 6] >> ((e as usize) & 63)) & 1) != 0)
        {
            codes[e as usize]
        } else {
            dict_n
        };
        codes_out[i] = code;
        if code < dict_n {
            if let Some(ref mut v) = e0v {
                v[i >> 6] |= 1u64 << (i & 63);
            }
        } else {
            all_valid = false;
        }
        let cu = code as usize;
        if seen[cu] == 0 {
            seen[cu] = 1;
            todo[ntodo] = code;
            ntodo += 1;
        }
    }
    (ntodo, all_valid)
}

/// Computes `par_arm_cap` for two-stream parallel worker/continuation cell tables (`two_stream_par_fold.c`).
pub const fn par_arm_cap(budget: u64, narms: i32, cell_sz: usize, max_cap: u32) -> u32 {
    let n = if narms > 1 { narms as u64 } else { 1 };
    let per_arm = budget / n;
    let unit = (cell_sz as u64) + 8;
    let mut cap = 16u32; // STREAM_INIT_CELLS
    while cap * 2 <= max_cap && (cap as u64 * 2).saturating_mul(unit) <= per_arm {
        cap *= 2;
    }
    cap
}

/// Initializes a dense all-active `VEC_WORDS` selection mask for `m <= VEC_LEN` rows.
#[inline]
pub fn fill_dense_mask(mask: &mut [u64; VEC_WORDS], m: usize) {
    let clamped = m.min(VEC_LEN);
    mask.fill(0);
    let full = clamped / 64;
    for slot in mask.iter_mut().take(full) {
        *slot = !0u64;
    }
    let rem = clamped % 64;
    if rem != 0 && full < VEC_WORDS {
        mask[full] = (1u64 << rem) - 1;
    }
}

/// Gathers `m` fixed-width (`width` bytes) cells indexed by `codes_out[0..m]` from `dict_data`
/// into `out_data`, populating `out_valid` (`dict_emit.c::gather_dict_vec`).
/// Returns `all_valid`.
pub fn gather_dict_fixed(
    dict_data: &[u8],
    dict_valid: Option<&[u64]>,
    codes_out: &[u32],
    width: usize,
    out_data: &mut [u8],
    out_valid: &mut [u64; VEC_WORDS],
) -> bool {
    out_valid.fill(0);
    let mut all_valid = true;
    for (i, &code) in codes_out.iter().enumerate() {
        let cu = code as usize;
        let ok = dict_valid.is_none_or(|dv| ((dv[cu >> 6] >> (cu & 63)) & 1) != 0);
        let dst_off = i * width;
        if ok {
            let src_off = cu * width;
            out_data[dst_off..(dst_off + width)]
                .copy_from_slice(&dict_data[src_off..(src_off + width)]);
            out_valid[i >> 6] |= 1u64 << (i & 63);
        } else {
            out_data[dst_off..(dst_off + width)].fill(0);
            all_valid = false;
        }
    }
    all_valid
}
