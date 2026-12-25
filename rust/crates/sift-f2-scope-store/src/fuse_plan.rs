//! Safe fused-build layout sizing and granule-clustering heuristics replacing
//! stateful C logic in `src/col/f2/scope/build_fused.c`.

/// Aligns `v` up to an 8-byte boundary (matching PostgreSQL `MAXALIGN` on 64-bit).
#[inline]
pub const fn maxalign(v: usize) -> Option<usize> {
    match v.checked_add(7) {
        Some(x) => Some(x & !7usize),
        None => None,
    }
}

/// Checked aligned accumulation `acc += MAXALIGN(count * elem) <= max_alloc`.
#[inline]
pub fn fuse_add_aligned_bytes(
    acc: &mut usize,
    count: usize,
    elem: usize,
    max_alloc: usize,
) -> bool {
    let Some(bytes) = count.checked_mul(elem) else {
        return false;
    };
    let Some(aligned) = maxalign(bytes) else {
        return false;
    };
    let Some(next) = acc.checked_add(aligned) else {
        return false;
    };
    if next > max_alloc {
        return false;
    }
    *acc = next;
    true
}

/// Computes fused-build shared header layout: per-scope pair offsets, lens offset,
/// and total byte size for `n` scopes and `max_p` participants.
pub fn fuse_header_layout(
    hdr_base_off: usize,
    scope_elem_size: usize,
    n: usize,
    max_p: usize,
    pair_bytes: &[usize],
    max_alloc: usize,
) -> Option<(Vec<usize>, usize, usize)> {
    let hdr_bytes = scope_elem_size.checked_mul(n)?.checked_add(hdr_base_off)?;
    let mut size = maxalign(hdr_bytes)?;
    if size > max_alloc {
        return None;
    }
    let mut pairs_offs = Vec::with_capacity(pair_bytes.len());
    for &pb in pair_bytes {
        pairs_offs.push(size);
        if !fuse_add_aligned_bytes(&mut size, pb, 1, max_alloc) {
            return None;
        }
    }
    let lens_off = size;
    let slots = n.checked_mul(max_p)?;
    if !fuse_add_aligned_bytes(&mut size, slots, 8, max_alloc) {
        return None;
    }
    Some((pairs_offs, lens_off, size))
}

/// Computes total fused-build shared header byte size for `n` scopes and `max_p` participants.
pub fn fuse_header_total_bytes(
    hdr_base_off: usize,
    scope_elem_size: usize,
    n: usize,
    max_p: usize,
    pair_bytes: &[usize],
    max_alloc: usize,
) -> Option<usize> {
    fuse_header_layout(
        hdr_base_off,
        scope_elem_size,
        n,
        max_p,
        pair_bytes,
        max_alloc,
    )
    .map(|(_, _, size)| size)
}

/// Plans aligned `(dict_lens_off, dict_data_off)` layout for packing per-scope
/// dimension dictionaries after `cur_size` (`pack_dim_plans` in `build_fused.c`).
pub fn plan_dim_pack_layout(
    cur_size: usize,
    ndicts: &[u32],
    plan_bytes: &[usize],
    max_alloc: usize,
) -> Option<(usize, Vec<(usize, usize)>)> {
    let n = ndicts.len().min(plan_bytes.len());
    let mut total = cur_size;
    let mut offs = Vec::with_capacity(n);
    for i in 0..n {
        if ndicts[i] == 0 {
            offs.push((0, 0));
            continue;
        }
        let lens_off = total;
        if !fuse_add_aligned_bytes(&mut total, ndicts[i] as usize, 4, max_alloc) {
            return None;
        }
        let data_off = total;
        if !fuse_add_aligned_bytes(&mut total, plan_bytes[i], 1, max_alloc) {
            return None;
        }
        offs.push((lens_off, data_off));
    }
    Some((total, offs))
}

/// Computes the per-builder memory budget for a fused build (`fuse_builder_budget`).
#[inline]
pub const fn fuse_builder_budget(
    total: u64,
    header: usize,
    nparticipants: i32,
    nscopes: i32,
    blcksz: u64,
) -> u64 {
    let np = if nparticipants > 0 {
        nparticipants as u64
    } else {
        0
    };
    let cap_parts = np.saturating_mul(128u64 << 20);
    let quarter = total / 4;
    let parts = (if quarter < cap_parts {
        quarter
    } else {
        cap_parts
    })
    .saturating_add(header as u64);
    let rem = total.saturating_sub(parts);
    let prod = nparticipants.saturating_mul(nscopes);
    let denom = if prod > 1 { prod as u64 } else { 1 };
    let share = rem / denom;
    let floor = blcksz.saturating_mul(16);
    if share > floor { share } else { floor }
}

/// Orders scope indices `0..nkeys.len()` by ascending `nkeys` (`flush_order_cmp`).
pub fn compute_flush_order(nkeys: &[u32]) -> Vec<i32> {
    let mut order: Vec<i32> = (0..nkeys.len() as i32).collect();
    order.sort_by(|&a, &b| {
        nkeys[a as usize]
            .cmp(&nkeys[b as usize])
            .then_with(|| a.cmp(&b))
    });
    order
}

/// Decides whether a fused part aligns its granules to partition boundaries (`fuse_feed`).
#[inline]
pub const fn fuse_part_align(
    ngranules: u32,
    part_align_grans: u32,
    legacy_f2: bool,
    nranges: i32,
) -> bool {
    ngranules >= part_align_grans || (!legacy_f2 && nranges <= 8)
}

/// Verifies that participant `SEC_SCOPE_PARTMAP` entries `(part_gen, ngranules)`
/// cover every manifest part `(manifest_gens[i], manifest_ngs[i])` 1-to-1
/// (`parts_covered` in `build_fused.c`).
pub fn verify_fuse_parts_covered(
    manifest_gens: &[u64],
    manifest_ngs: &[u32],
    seen_parts: &[(u64, u32)],
) -> bool {
    let n = manifest_gens.len().min(manifest_ngs.len());
    let mut by_gen = std::collections::HashMap::with_capacity(n);
    for i in 0..n {
        if manifest_gens[i] != 0 {
            by_gen.insert(manifest_gens[i], (i, manifest_ngs[i]));
        }
    }
    let mut seen = vec![false; n];
    let mut nseen = 0usize;
    for &(part_gen, ng) in seen_parts {
        if part_gen == 0 {
            return false;
        }
        let Some(&(idx, exp_ng)) = by_gen.get(&part_gen) else {
            return false;
        };
        if exp_ng != ng || seen[idx] {
            return false;
        }
        seen[idx] = true;
        nseen += 1;
    }
    nseen == n
}

/// Decision parity inputs for `holds()` in `build_fused.c`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FuseSpecHoldCheck {
    pub excl: i16,
    pub fs_excl: i16,
    pub spec_flags: u32,
    pub fs_flags: u32,
    pub spec_ntopk_rings: u8,
    pub fs_ntopk_rings: u8,
    pub spec_ndsets: u8,
    pub fs_ndsets: u8,
    pub spec_dset_filter_meas: i16,
    pub fs_dset_filter_meas: i16,
    pub spec_extra_leaf: [i16; 3],
    pub fs_extra_leaf: [i16; 3],
    pub parts_rows: u64,
    pub fs_nrows: u64,
    pub dims_hold: bool,
}

/// Checks whether the decisions computed on written manifest parts match the
/// upfront Phase-1 fused decisions (`holds` in `build_fused.c`).
#[inline]
pub fn fuse_spec_holds(c: &FuseSpecHoldCheck) -> bool {
    c.excl == c.fs_excl
        && c.spec_flags == c.fs_flags
        && c.spec_ntopk_rings == c.fs_ntopk_rings
        && c.spec_ndsets == c.fs_ndsets
        && c.spec_dset_filter_meas == c.fs_dset_filter_meas
        && c.spec_extra_leaf == c.fs_extra_leaf
        && c.parts_rows == c.fs_nrows
        && c.dims_hold
}

/// Checks whether Phase 3 parallel scope-merge shards match the manifest parts
/// (`merge_objects` in `build_fused.c`).
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn fuse_can_use_phase3_shards(
    has_sfs: bool,
    has_dsa: bool,
    phase3_ready: bool,
    merge_active: bool,
    merge_parts_valid: bool,
    merge_nparts: u32,
    nparts: u32,
    nsrc: i32,
    plan_nsrc: u32,
    parts_bytes: &[u8],
    merge_parts_bytes: &[u8],
) -> bool {
    has_sfs
        && has_dsa
        && phase3_ready
        && merge_active
        && merge_parts_valid
        && merge_nparts == nparts
        && nsrc >= 0
        && (nsrc as u32) == plan_nsrc
        && parts_bytes == merge_parts_bytes
}

/// Evaluates `STOR[STOR-SCOPE-03]` granule clustering on member-ordered inputs
/// before parts are written (`fuse_clustering` in `build_fused.c`).
#[allow(clippy::too_many_arguments)]
pub fn fuse_clustering_decide<E>(
    want_flags: u32,
    member_leads_key: bool,
    nmembers: u32,
    nkeys: u32,
    total_rows: u64,
    gran_rows: u64,
    mut first_key_ord_of_member: impl FnMut(u32) -> Result<Option<u32>, E>,
) -> Result<u32, E> {
    if want_flags == 0 || !member_leads_key || nmembers == 0 || total_rows == 0 {
        return Ok(0);
    }
    let eff_gran = ((gran_rows * 3) / 4).max(1);
    let ng = total_rows.div_ceil(eff_gran).max(1);
    let m_per_g = (u64::from(nmembers) / ng).max(1);
    let step = (ng / 16).max(1);
    let mut seen = vec![0u32; (nkeys as usize).max(1)];
    let mut homes = 0u64;
    let mut sampled = 0u32;
    let mut epoch = 0u32;

    let mut g = 0u64;
    while g < ng {
        let lo = ((g * u64::from(nmembers)) / ng).min(u64::from(nmembers - 1)) as u32;
        let hi = (u64::from(lo) + m_per_g).min(u64::from(nmembers)) as u32;
        let mut u = 0u32;
        let mut has_unassigned = false;
        epoch += 1;
        for i in lo..hi {
            if let Some(ko) = first_key_ord_of_member(i)? {
                let ku = ko as usize;
                if ku < seen.len() && seen[ku] != epoch {
                    seen[ku] = epoch;
                    u += 1;
                }
            } else if !has_unassigned {
                has_unassigned = true;
                u += 1;
            }
        }
        homes += u64::from(u);
        sampled += 1;
        g += step;
    }

    let limit = u64::from(sampled) * u64::from((nkeys / 8).max(2));
    Ok(if homes <= limit { want_flags } else { 0 })
}
