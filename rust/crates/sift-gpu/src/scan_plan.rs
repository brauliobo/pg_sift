//! Pure-Rust GPU scan planning, batching, accumulator decoding, and Top-N candidate selection
//! (`#![forbid(unsafe_code)]`).
//!
//! Replaces stateful/algorithmic planning and folding logic in `src/agg/gpu/scan.c`.

use core::cmp::Ordering;

use crate::vk_types::{
    SIFT_VK_CACHE_MIN, SIFT_VK_COUNT_BITS, SIFT_VK_HOST_MAX_BYTES, SIFT_VK_HOST_MIN_BYTES,
    SIFT_VK_SLAB_BYTES,
};

/// Default assumed group count when the planner provides no estimate.
pub(crate) const ROUTER_UNKNOWN_GROUPS: f64 = 100_000.0;
/// Hash table group estimate inflation factor.
pub(crate) const HASH_EST_FACTOR: f64 = 1.5;

/// GPU accumulator kind constants matching `SiftVkAggKind` (`src/agg/vk/vk.h`).
pub const VK_AK_COUNT_STAR: u32 = 0;
pub(crate) const VK_AK_COUNT: u32 = 1;
pub const VK_AK_SUM_I: u32 = 2;
pub const VK_AK_MIN_F: u32 = 6;
pub(crate) const VK_AK_MAX_F: u32 = 7;

/// GPU job mode constants matching `SiftVkMode` (`src/agg/vk/vk.h`).
pub const VK_MODE_UNGROUPED: u32 = 0;
pub const VK_MODE_DENSE: u32 = 1;
pub const VK_MODE_HASH: u32 = 2;

/// Computes the clamped host memory budget from PostgreSQL `work_mem` (in KiB).
#[inline]
#[must_use]
pub const fn gpu_host_budget(work_mem_kb: i32) -> u64 {
    let kb = if work_mem_kb < 1 {
        1u64
    } else {
        work_mem_kb as u64
    };
    let bytes = kb.saturating_mul(1024);
    if bytes < SIFT_VK_HOST_MIN_BYTES {
        SIFT_VK_HOST_MIN_BYTES
    } else if bytes > SIFT_VK_HOST_MAX_BYTES {
        SIFT_VK_HOST_MAX_BYTES
    } else {
        bytes
    }
}

/// Finds the end granule index `g1` in `[g0, ghi]` whose decoded chunks fit within
/// `cache_limit` and `granules_per_job`.
#[must_use]
pub fn job_end(
    est_chunk: &[u32],
    g0: u32,
    ghi: u32,
    granules_per_job: u32,
    cache_limit: u64,
) -> u32 {
    let end = ghi
        .min(est_chunk.len() as u32)
        .min(g0.saturating_add(granules_per_job));
    let mut bytes = 0u64;
    let mut g = g0;
    for cur in g0..end {
        bytes = bytes.saturating_add(u64::from(est_chunk[cur as usize]));
        if cur > g0 && bytes > cache_limit {
            break;
        }
        g = cur + 1;
    }
    g
}

/// Result of dense-group span planning for 1 or 2 integer keys.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DenseGroupPlan {
    pub total: u32,
    pub kmin: [i64; 2],
    pub span: [u32; 2],
}

/// Computes the dense group span for 1 or 2 group keys from per-column zone min/max ranges.
/// Returns `None` when keys cannot form a dense table within `max_groups`.
#[must_use]
pub fn plan_dense_groups(
    nkeys: u32,
    key_slots: &[i32],
    zrange: &[bool],
    zmin: &[i64],
    zmax: &[i64],
    max_groups: u32,
) -> Option<DenseGroupPlan> {
    if !(1..=2).contains(&nkeys) || max_groups == 0 {
        return None;
    }
    let mut total = 1u32;
    let mut kmin = [0i64; 2];
    let mut span = [0u32; 2];
    for i in 0..(nkeys as usize) {
        let c = *key_slots.get(i)?;
        if c < 0 {
            return None;
        }
        let cu = c as usize;
        if !*zrange.get(cu)? {
            return None;
        }
        let lo = *zmin.get(cu)?;
        let hi = *zmax.get(cu)?;
        let width = (hi as u64).wrapping_sub(lo as u64);
        if width >= u64::from(max_groups) || width + 2 > u64::from(max_groups / total) {
            return None;
        }
        kmin[i] = lo;
        span[i] = (width as u32) + 2;
        total = total.checked_mul(span[i])?;
    }
    Some(DenseGroupPlan { total, kmin, span })
}

/// Computes device hash-table byte size matching `agg/vk/job.c`.
#[must_use]
pub const fn hash_table_bytes(est_groups: u64, nkeys: u32, naggs: u32) -> u64 {
    let need = est_groups.saturating_mul(2);
    let slots = if need <= 4096 {
        4096
    } else if let Some(p) = need.checked_next_power_of_two() {
        p
    } else {
        return u64::MAX;
    };
    slots
        .saturating_mul((nkeys as u64) + 3 + 3 * (naggs as u64))
        .saturating_mul(8)
}

/// Computes the slab-aligned cache budget available to a GPU job alongside its largest table.
#[inline]
#[must_use]
pub const fn job_cache_bytes(cache_bytes: u64, tables: u64, table_room: u64) -> u64 {
    let used = if tables < table_room {
        tables
    } else {
        table_room
    };
    let room = SIFT_VK_CACHE_MIN.saturating_add(table_room - used);
    let aligned = (room / SIFT_VK_SLAB_BYTES) * SIFT_VK_SLAB_BYTES;
    if cache_bytes < aligned {
        cache_bytes
    } else {
        aligned
    }
}

/// Computes the fraction of chunks already resident on the device.
#[must_use]
pub fn resident_share(resident: &[u8]) -> f64 {
    if resident.is_empty() {
        return 0.0;
    }
    let hits: u64 = resident.iter().map(|&b| u64::from(b)).sum();
    (hits as f64) / (resident.len() as f64)
}

/// Computes `COUNT(DISTINCT)` pair estimate bounded by the distinct column's zone width.
#[must_use]
pub fn estimate_distinct_pairs(
    plan_rows: u64,
    dgroups: u32,
    has_zrange: bool,
    zmin: i64,
    zmax: i64,
) -> (u64, u64) {
    let mut pairs = plan_rows;
    let dg = u64::from(dgroups);
    if has_zrange && dg > 0 && pairs / dg >= 2 {
        let width = (zmax as u64).wrapping_sub(zmin as u64);
        if width <= pairs / dg - 2 {
            pairs = (width + 2).saturating_mul(dg);
        }
    }
    let est_groups = (pairs / 3)
        .saturating_mul(2)
        .saturating_add((pairs % 3) * 2 / 3)
        .saturating_add(1024);
    (pairs, est_groups)
}

/// Decoded GPU accumulator triple ready to fold into `SiftAggAccIn`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecodedGpuAcc {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
}

/// Decodes one 3-word Vulkan accumulator slot into `(n, v0, v1)` for `SiftAggAccIn`.
#[inline]
#[must_use]
pub const fn decode_gpu_acc(kind: u32, w: [i64; 3]) -> DecodedGpuAcc {
    if kind == VK_AK_COUNT_STAR || kind == VK_AK_COUNT {
        return DecodedGpuAcc {
            n: w[0],
            v0: 0,
            v1: 0,
        };
    }
    let n = w[2];
    if kind == VK_AK_SUM_I {
        let sum = (w[1] as i128) * 4_294_967_296i128 + ((w[0] as u64) as i128);
        return DecodedGpuAcc {
            n,
            v0: sum as u64,
            v1: (sum >> 64) as i64,
        };
    }
    if n > 0 {
        let v0 = if kind == VK_AK_MIN_F || kind == VK_AK_MAX_F {
            (w[0] as u64) ^ (((w[0] >> 63) as u64) >> 1)
        } else {
            w[0] as u64
        };
        return DecodedGpuAcc { n, v0, v1: 0 };
    }
    DecodedGpuAcc { n, v0: 0, v1: 0 }
}

/// Extracts and decrements the low `SIFT_VK_COUNT_BITS` count from a `dcount` slot.
#[inline]
pub fn take_distinct_count(slot: &mut i64) -> i64 {
    let mask = (1i64 << SIFT_VK_COUNT_BITS) - 1;
    let n = *slot & mask;
    *slot -= n;
    n
}

/// Candidate row descriptor matching `SiftGpuCand` (`src/agg/ext.h`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GpuTopnCand {
    pub key: i64,
    pub isnull: bool,
    pub part_id: u32,
    pub part_gen: u64,
    pub granule: u32,
    pub row: u32,
}

/// Orders two Top-N candidates according to `(desc, nulls_first)`.
#[inline]
#[must_use]
pub(crate) fn cmp_topn_cand(
    a: &GpuTopnCand,
    b: &GpuTopnCand,
    desc: bool,
    nulls_first: bool,
) -> Ordering {
    if a.isnull != b.isnull {
        return if a.isnull == nulls_first {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if a.key == b.key {
        return Ordering::Equal;
    }
    if (a.key < b.key) == !desc {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

/// Partitions `cands` in place so the best `k` candidates occupy `cands[..k]`.
pub fn select_top_k_cands(cands: &mut [GpuTopnCand], k: usize, desc: bool, nulls_first: bool) {
    if k == 0 || k >= cands.len() {
        return;
    }
    cands.select_nth_unstable_by(k - 1, |a, b| cmp_topn_cand(a, b, desc, nulls_first));
}

/// Sorts `cands` in place according to `(desc, nulls_first)`.
pub fn sort_topn_cands(cands: &mut [GpuTopnCand], desc: bool, nulls_first: bool) {
    sift_host::sort::sort_unstable_by(&mut cands[..], &mut |a, b| {
        cmp_topn_cand(a, b, desc, nulls_first)
    });
}

/// Returns the human-readable kernel label for `EXPLAIN`.
#[inline]
#[must_use]
pub const fn kernel_label(mode: u32) -> &'static str {
    match mode {
        VK_MODE_UNGROUPED => "ungrouped",
        VK_MODE_DENSE => "dense",
        VK_MODE_HASH => "hash",
        _ => "top-N",
    }
}

/// Returns the static fallback reason for a `SiftVkStatus` code, if built-in.
#[inline]
#[must_use]
pub const fn status_reason(st: u32) -> Option<&'static str> {
    match st {
        1 => Some("the device was lost"),
        2 => Some("the device did not answer in time"),
        5 => Some("the table of groups or candidates of the device was too small"),
        _ => None,
    }
}

/// Checks whether a `SiftVkJob`'s hash/dense/topn mode & count fits the dense/hash kernel choice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KernelChoice {
    pub mode: u32,
    pub groups: f64,
    pub est_groups: u64,
    pub dense_kmin: [i64; 2],
    pub dense_span: [u32; 2],
}

#[derive(Debug)]
pub struct ChooseAggKernelArgs<'a0, 'a1, 'a2, 'a3> {
    pub nkeys: u32,
    pub key_slots: &'a0 [i32],
    pub zrange: &'a1 [bool],
    pub zmin: &'a2 [i64],
    pub zmax: &'a3 [i64],
    pub plan_rows: u64,
    pub q_est_groups: f64,
    pub max_dense_groups: u32,
}
/// Selects between `UNGROUPED`, `DENSE`, and `HASH` kernel modes for a GPU aggregate job.
#[must_use]
pub fn choose_agg_kernel(
    ChooseAggKernelArgs {
        nkeys,
        key_slots,
        zrange,
        zmin,
        zmax,
        plan_rows,
        q_est_groups,
        max_dense_groups,
    }: ChooseAggKernelArgs<'_, '_, '_, '_>,
) -> KernelChoice {
    if let Some(d) = plan_dense_groups(nkeys, key_slots, zrange, zmin, zmax, max_dense_groups) {
        return KernelChoice {
            mode: VK_MODE_DENSE,
            groups: f64::from(d.total),
            est_groups: 0,
            dense_kmin: d.kmin,
            dense_span: d.span,
        };
    }
    if nkeys == 0 {
        return KernelChoice {
            mode: VK_MODE_UNGROUPED,
            groups: 1.0,
            est_groups: 0,
            dense_kmin: [0; 2],
            dense_span: [0; 2],
        };
    }
    let groups = if q_est_groups > 0.0 {
        q_est_groups
    } else {
        ROUTER_UNKNOWN_GROUPS
    };
    let est_raw = if q_est_groups > 0.0 {
        (q_est_groups * HASH_EST_FACTOR) as u64
    } else {
        1u64 << 20
    };
    KernelChoice {
        mode: VK_MODE_HASH,
        groups,
        est_groups: plan_rows.min(est_raw),
        dense_kmin: [0; 2],
        dense_span: [0; 2],
    }
}

/// Validates binned timestamps and affine-offset keys against column zone min/max ranges
/// (`keys_out_of_range` in `src/agg/gpu/scan.c`).
#[must_use]
pub(crate) fn check_keys_out_of_range(
    bin_slots: &[i32],
    affine: bool,
    aff_slot: i32,
    aff_lo: i64,
    aff_hi: i64,
    zrange: &[bool],
    zmin: &[i64],
    zmax: &[i64],
) -> Option<&'static str> {
    for &c in bin_slots {
        if c < 0 {
            return Some("a binned timestamp may be infinite");
        }
        let cu = c as usize;
        if !zrange.get(cu).copied().unwrap_or(false) || zmin[cu] == i64::MIN || zmax[cu] == i64::MAX
        {
            return Some("a binned timestamp may be infinite");
        }
    }
    if affine {
        if aff_slot < 0 {
            return Some("a key whose offsets may overflow");
        }
        let cu = aff_slot as usize;
        if !zrange.get(cu).copied().unwrap_or(false) || zmin[cu] < aff_lo || zmax[cu] > aff_hi {
            return Some("a key whose offsets may overflow");
        }
    }
    None
}

/// Returns whether every byte in `resident` is non-zero (`all_resident`).
#[inline]
#[must_use]
pub(crate) fn all_chunks_resident(resident: &[u8]) -> bool {
    resident.iter().all(|&b| b != 0)
}

/// Checks whether a retry bitmap slice for one granule has any set bit.
#[inline]
#[must_use]
pub(crate) fn retry_mask_nonzero(mask: &[u64]) -> bool {
    mask.iter().any(|&w| w != 0)
}

/// Unpacks one raw `(key, meta)` candidate pair from Vulkan Top-N readback.
/// Returns `(key, isnull, gran_idx, row)`.
#[inline]
#[must_use]
pub(crate) const fn unpack_vk_cand_meta(key: i64, meta: i64) -> (i64, bool, u32, u32) {
    let isnull = (((meta as u64) >> 62) & 1) != 0;
    let row = (meta as u32) & 0x3FFF_FFFF;
    let gran = (((meta as u64) >> 32) as u32) & 0x3FFF_FFFF;
    (key, isnull, gran, row)
}

/// Iterates dense 1D/2D group slots `[gid0 .. gid0 + ngid)`, invoking `emit(gid, key, nulls, w_off, distinct)`
/// for every occupied group (`fold_dense` in `src/agg/gpu/scan.c`).
pub(crate) fn fold_dense_groups<E, F>(
    nkeys: u32,
    naggs: u32,
    dense_kmin: [i64; 2],
    dense_span: [u32; 2],
    main_job: bool,
    gid0: u32,
    ngid: u32,
    acc: Option<&[i64]>,
    mut dcount: Option<&mut [i64]>,
    mut emit: F,
) -> Result<(), E>
where
    F: FnMut(u32, [i64; 2], u64, Option<usize>, i64) -> Result<(), E>,
{
    let stride = (1 + 3 * naggs) as usize;
    let mut digit = [
        if nkeys == 1 {
            gid0
        } else if nkeys == 2 && dense_span[1] > 0 {
            gid0 / dense_span[1]
        } else {
            0
        },
        if nkeys == 2 && dense_span[1] > 0 {
            gid0 % dense_span[1]
        } else {
            0
        },
    ];
    for k in 0..ngid {
        let gid = gid0 + k;
        let w_base = (k as usize) * stride;
        let active = if main_job {
            acc.is_some_and(|a| a[w_base] != 0)
        } else {
            dcount.as_ref().is_some_and(|dc| dc[gid as usize] != 0)
        };
        if active {
            let mut key = [0i64; 2];
            let mut nulls = 0u64;
            for i in 0..(nkeys as usize) {
                let null_slot = digit[i] == dense_span[i] - 1;
                key[i] = if null_slot {
                    0
                } else {
                    dense_kmin[i].wrapping_add(i64::from(digit[i]))
                };
                nulls |= u64::from(null_slot) << i;
            }
            let distinct = match dcount {
                Some(ref mut dc) => take_distinct_count(&mut dc[gid as usize]),
                None => 0,
            };
            emit(gid, key, nulls, main_job.then_some(w_base + 1), distinct)?;
        }
        let mut i = nkeys as i32 - 1;
        while i >= 0 {
            let iu = i as usize;
            digit[iu] += 1;
            if digit[iu] == dense_span[iu] {
                digit[iu] = 0;
                i -= 1;
            } else {
                break;
            }
        }
    }
    Ok(())
}

/// Safe Top-N candidate accumulator that caps memory at `2 * k` via `select_top_k_cands`.
#[derive(Debug)]
pub(crate) struct GpuCandBuffer {
    pub cands: Vec<GpuTopnCand>,
    pub k: usize,
    pub desc: bool,
    pub nulls_first: bool,
}

impl GpuCandBuffer {
    /// Creates a new Top-N candidate accumulator for `LIMIT k`.
    #[must_use]
    pub fn new(k: u32, desc: bool, nulls_first: bool) -> Self {
        Self {
            cands: Vec::with_capacity(1024),
            k: k as usize,
            desc,
            nulls_first,
        }
    }

    /// Appends one candidate and compacts to `k` whenever length reaches `max(2*k, 1024)`.
    pub fn push(&mut self, cand: GpuTopnCand) {
        let prune_at = (self.k.saturating_mul(2)).max(1024);
        if self.k > 0 && self.cands.len() >= prune_at {
            select_top_k_cands(&mut self.cands, self.k, self.desc, self.nulls_first);
            self.cands.truncate(self.k);
        }
        self.cands.push(cand);
    }

    /// Finalizes to at most `k` sorted candidates.
    pub fn finish(&mut self) {
        if self.cands.len() > self.k {
            select_top_k_cands(&mut self.cands, self.k, self.desc, self.nulls_first);
            self.cands.truncate(self.k);
        }
        sort_topn_cands(&mut self.cands, self.desc, self.nulls_first);
    }
}
