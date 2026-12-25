//! Sub-frame dset and sparse dim/rollup wire codecs (`opt_stream.c`).

use sift_f2_wire::meas_mask::{SiftMeasMask, put_varint_vec, unzigzag, zigzag};
use sift_host::SiftError;

use crate::shape::{
    SIFT_SCOPE_DSET_CAP, SIFT_SCOPE_RDIMS_CAP, SiftScopeCubeAcc, SiftScopeDim, SiftScopeGroupRec,
    ext_pack_cnt,
};
use crate::wire::{
    SIFT_EXT_WIRE_COUNTS, SIFT_EXT_WIRE_TOP2, WireCur, ext_top2_min_rows, get_top2_pack,
    put_top2_pack, put_var128, unzig128, zig128,
};

// ---------------------------------------------------------------------------
// Sub-frame dset & sparse dim/rollup codecs (`opt_stream.c`)
// ---------------------------------------------------------------------------

pub fn dset_present_mask(a: &SiftScopeCubeAcc) -> u8 {
    let mut mask = 0u8;
    for (d, ds) in a.dsets.iter().enumerate().take(usize::from(a.shape.ndsets)) {
        if ds.overflow || !ds.ids.is_empty() {
            mask |= 1u8 << d;
        }
    }
    mask
}

pub fn group_present_mask(a: &SiftScopeCubeAcc) -> u16 {
    let mut mask = 0u16;
    let ndims = usize::from(a.shape.ndims);
    let total = ndims + usize::from(a.shape.nrollups);
    for i in 0..total {
        let d = if i < ndims {
            &a.dims[i]
        } else {
            &a.rollups[i - ndims]
        };
        if d.overflow || !d.groups.is_empty() {
            mask |= 1u16 << i;
        }
    }
    mask
}

pub fn encode_one_dset(out: &mut Vec<u8>, a: &SiftScopeCubeAcc, d: usize) {
    let ds = &a.dsets[d];
    if ds.overflow {
        put_varint_vec(out, u64::MAX);
        return;
    }
    let mut ids = ds.ids.clone();
    ids.sort_unstable();
    ids.dedup();
    put_varint_vec(out, ids.len() as u64);
    for (i, &id) in ids.iter().enumerate() {
        let v = if i == 0 {
            zigzag(id)
        } else {
            (id as u64).wrapping_sub(ids[i - 1] as u64)
        };
        put_varint_vec(out, v);
    }
}

pub fn decode_one_dset(
    c: &mut WireCur<'_>,
    a: &mut SiftScopeCubeAcc,
    d: usize,
    signed64: bool,
) -> Result<(), SiftError> {
    let n = c.get_var();
    if c.is_bad() {
        return Err(SiftError::corrupt_data("truncated dset length"));
    }
    if n == u64::MAX {
        a.dsets[d].mark_overflow();
        return Ok(());
    }
    if n as usize > SIFT_SCOPE_DSET_CAP || n as usize > c.remaining() {
        return Err(SiftError::corrupt_data(
            "dset count exceeds cap or remaining bytes",
        ));
    }
    let mut ids = Vec::with_capacity(n as usize);
    let mut prev = 0i64;
    for i in 0..n as usize {
        let v = c.get_var();
        if c.is_bad() || (i > 0 && v == 0) {
            return Err(SiftError::corrupt_data("invalid dset delta"));
        }
        let next = if signed64 {
            let nxt = if i == 0 {
                unzigzag(v)
            } else {
                (prev as u64).wrapping_add(v) as i64
            };
            if i > 0 && nxt <= prev {
                return Err(SiftError::corrupt_data("non-ascending signed64 dset"));
            }
            nxt
        } else {
            let nxt = if i == 0 {
                v
            } else {
                (prev as u64).wrapping_add(v)
            };
            if nxt > u64::from(u32::MAX) {
                return Err(SiftError::corrupt_data("legacy unsigned32 dset overflow"));
            }
            nxt as i64
        };
        ids.push(next);
        prev = next;
    }
    a.dsets[d].append_ids(&ids);
    Ok(())
}

pub fn encode_masked_subframes(
    out: &mut Vec<u8>,
    count: usize,
    present_mask: u64,
    mut encode_one: impl FnMut(&mut Vec<u8>, usize),
) {
    let mut subs: Vec<Vec<u8>> = Vec::with_capacity(count);
    for idx in 0..count {
        if ((present_mask >> idx) & 1) == 0 {
            continue;
        }
        let mut s = Vec::new();
        encode_one(&mut s, idx);
        subs.push(s);
    }
    for s in &subs {
        put_varint_vec(out, s.len() as u64);
    }
    for s in &subs {
        out.extend_from_slice(s);
    }
}

pub fn encode_dset_frame(out: &mut Vec<u8>, a: &SiftScopeCubeAcc, present_mask: u8) {
    out.push(present_mask);
    encode_masked_subframes(
        out,
        usize::from(a.shape.ndsets),
        u64::from(present_mask),
        |s, d| {
            encode_one_dset(s, a, d);
        },
    );
}

pub fn decode_dset_frame(
    bytes: &[u8],
    a: &mut SiftScopeCubeAcc,
    expect_mask: u8,
    want_mask: u8,
) -> Result<(), SiftError> {
    let mut c = WireCur::new(bytes);
    let mask = c.get_u8();
    if c.is_bad() || mask != expect_mask || (mask >> a.shape.ndsets) != 0 {
        return Err(SiftError::corrupt_data("invalid dset frame mask"));
    }
    let mut sub_lens = Vec::new();
    for d in 0..usize::from(a.shape.ndsets) {
        if ((mask >> d) & 1) != 0 {
            sub_lens.push(c.get_var() as usize);
        }
    }
    if c.is_bad() {
        return Err(SiftError::corrupt_data("truncated dset frame sub-lengths"));
    }
    let mut si = 0usize;
    for d in 0..usize::from(a.shape.ndsets) {
        if ((mask >> d) & 1) == 0 {
            continue;
        }
        let mut sub = c
            .sub_slice(sub_lens[si])
            .ok_or_else(|| SiftError::corrupt_data("truncated dset sub-frame"))?;
        si += 1;
        if ((want_mask >> d) & 1) != 0 {
            decode_one_dset(&mut sub, a, d, true)?;
            if sub.is_bad() || !sub.at_end() {
                return Err(SiftError::corrupt_data("trailing bytes in dset sub-frame"));
            }
        }
    }
    if c.is_bad() || !c.at_end() {
        return Err(SiftError::corrupt_data("trailing bytes in dset frame"));
    }
    Ok(())
}

pub fn encode_dim_sparse(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAcc,
    i: usize,
    wire_bin_meas: SiftMeasMask,
    float_bits: bool,
    ext_mode: u8,
) {
    let ndims = usize::from(a.shape.ndims);
    let dim_ref = if i < ndims {
        &a.dims[i]
    } else {
        &a.rollups[i - ndims]
    };
    let mut sorted = dim_ref.clone();
    sorted.sort();
    let nk = usize::from(sorted.nk.max(1));
    if i >= ndims {
        let def = &a.shape.rollup[i - ndims];
        out.push(def.nd);
        out.extend_from_slice(&def.dim[..usize::from(def.nd)]);
    }
    let ng = sorted.groups.len();
    put_varint_vec(out, ng as u64);
    out.push(u8::from(sorted.overflow));
    for g in 0..ng {
        let k = &sorted.groups[g].keys;
        let prev = if g == 0 {
            None
        } else {
            Some(&sorted.groups[g - 1].keys)
        };
        for j in 0..nk {
            let v = if nk == 1 {
                match prev {
                    None => zigzag(k[j]),
                    Some(p) => (k[j] as u64).wrapping_sub(p[j] as u64),
                }
            } else {
                let base = prev.map_or(0u64, |p| p[j] as u64);
                zigzag((k[j] as u64).wrapping_sub(base) as i64)
            };
            put_varint_vec(out, v);
        }
    }
    for g in &sorted.groups {
        put_varint_vec(out, g.cnt);
    }
    let mask_bytes = ng.div_ceil(8);
    let mut nn_bits = vec![0u8; mask_bytes];
    for m in 0..usize::from(a.shape.nmeas) {
        nn_bits.fill(0);
        let mut nn_cnt = 0usize;
        for (g, rec) in sorted.groups.iter().enumerate() {
            if rec.m[m].nn > 0 {
                nn_bits[g >> 3] |= 1u8 << (g & 7);
                nn_cnt += 1;
            }
        }
        if nn_cnt == 0 {
            out.push(0);
            continue;
        }
        if nn_cnt == ng {
            out.push(1);
        } else {
            out.push(2);
            out.extend_from_slice(&nn_bits);
        }
        for rec in &sorted.groups {
            if rec.m[m].nn > 0 {
                put_varint_vec(out, rec.m[m].nn - 1);
            }
        }
        let is_flt = a.shape.float_meas.test(m as u32);
        for rec in &sorted.groups {
            if rec.m[m].nn == 0 {
                continue;
            }
            if is_flt {
                out.extend_from_slice(&rec.m[m].sum_f.to_le_bytes());
            } else {
                put_var128(out, zig128(rec.m[m].sum));
            }
        }
        if a.shape.minmax {
            for rec in &sorted.groups {
                if rec.m[m].nn == 0 {
                    continue;
                }
                if float_bits && is_flt {
                    out.extend_from_slice(&rec.ext[m].min.to_le_bytes());
                    out.extend_from_slice(&rec.ext[m].max.to_le_bytes());
                } else {
                    put_varint_vec(out, zigzag(rec.ext[m].min));
                    put_varint_vec(out, zigzag(rec.ext[m].max));
                }
            }
            if (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0 {
                put_dim_ext_counts(out, a, &sorted, m);
            }
            if (ext_mode & SIFT_EXT_WIRE_TOP2) != 0 {
                put_dim_ext_top2(out, a, &sorted, m, ext_top2_min_rows(ext_mode));
            }
        }
        if wire_bin_meas.test(m as u32) {
            let ord = a.shape.bin_ord(m as u32);
            for b in 0..5 {
                for rec in &sorted.groups {
                    if rec.m[m].nn > 0 {
                        put_varint_vec(out, rec.bins[ord].bin_n[b]);
                    }
                }
            }
        }
    }
}

pub fn decode_dim_sparse(
    c: &mut WireCur<'_>,
    a: &mut SiftScopeCubeAcc,
    i: usize,
    wire_dim_bins: bool,
    float_bits: bool,
    ext_mode: u8,
) {
    let ndims = usize::from(a.shape.ndims);
    let nk: usize = if i >= ndims {
        let r = i - ndims;
        let nd = c.get_u8();
        if c.is_bad() || nd == 0 || usize::from(nd) > SIFT_SCOPE_RDIMS_CAP {
            c.mark_bad();
            return;
        }
        let dbytes = c.get_bytes(usize::from(nd));
        if c.is_bad() {
            return;
        }
        a.shape.rollup[r].nd = nd;
        for (j, &dj) in dbytes.iter().enumerate() {
            if u16::from(dj) >= a.shape.ndims {
                c.mark_bad();
                return;
            }
            a.shape.rollup[r].dim[j] = dj;
        }
        a.rollups[r].nk = nd;
        usize::from(nd)
    } else {
        a.dims[i].nk = 1;
        1
    };

    let ng = c.get_var() as usize;
    let overflow = c.get_u8() != 0;
    let limit = if nk <= 1 {
        crate::shape::SIFT_SCOPE_DIM_GROUPS
    } else {
        crate::shape::SIFT_SCOPE_ROLLUP_TUPLES
    };
    if c.is_bad() || ng > limit {
        c.mark_bad();
        return;
    }
    let mut groups = Vec::with_capacity(ng);
    let mut prev_keys = [0i64; SIFT_SCOPE_RDIMS_CAP];
    for g in 0..ng {
        let mut keys = [0i64; SIFT_SCOPE_RDIMS_CAP];
        for j in 0..nk {
            let v = c.get_var();
            keys[j] = if nk == 1 {
                if g == 0 {
                    unzigzag(v)
                } else {
                    (prev_keys[j] as u64).wrapping_add(v) as i64
                }
            } else {
                let base = if g == 0 { 0u64 } else { prev_keys[j] as u64 };
                base.wrapping_add(unzigzag(v) as u64) as i64
            };
        }
        prev_keys = keys;
        groups.push(SiftScopeGroupRec::new_zeroed(&a.shape, &keys[..nk]));
    }
    for rec in &mut groups {
        rec.cnt = c.get_var();
    }
    let mask_bytes = ng.div_ceil(8);
    let shape = a.shape;
    for m in 0..usize::from(shape.nmeas) {
        if c.is_bad() {
            break;
        }
        let mode = c.get_u8();
        if c.is_bad() || mode > 2 {
            c.mark_bad();
            return;
        }
        if mode == 0 {
            continue;
        }
        let nn_bits = if mode == 2 {
            c.get_bytes(mask_bytes)
        } else {
            &[]
        };
        if c.is_bad() {
            return;
        }
        for (g, rec) in groups.iter_mut().enumerate() {
            let has = mode == 1 || ((nn_bits[g >> 3] >> (g & 7)) & 1) != 0;
            if !has {
                continue;
            }
            let nn = c.get_var().wrapping_add(1);
            if nn == 0 || nn > rec.cnt {
                c.mark_bad();
            }
            rec.m[m].nn = nn;
        }
        let is_flt = shape.float_meas.test(m as u32);
        for rec in &mut groups {
            if rec.m[m].nn == 0 || c.is_bad() {
                continue;
            }
            if is_flt {
                rec.m[m].sum_f = c.get_f64_le();
            } else {
                rec.m[m].sum = unzig128(c.get_var128());
            }
        }
        if shape.minmax {
            for rec in &mut groups {
                if rec.m[m].nn == 0 || c.is_bad() {
                    continue;
                }
                if float_bits && is_flt {
                    rec.ext[m].min = c.get_i64_le();
                    rec.ext[m].max = c.get_i64_le();
                } else {
                    rec.ext[m].min = unzigzag(c.get_var());
                    rec.ext[m].max = unzigzag(c.get_var());
                }
            }
            if (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0 && !c.is_bad() {
                get_dim_ext_counts(c, &shape, &mut groups, m);
            }
            if (ext_mode & SIFT_EXT_WIRE_TOP2) != 0 && !c.is_bad() {
                get_dim_ext_top2(c, &mut groups, m);
            }
        }
        if wire_dim_bins && shape.bin_meas.test(m as u32) {
            let ord = shape.bin_ord(m as u32);
            for b in 0..5 {
                for rec in &mut groups {
                    if rec.m[m].nn == 0 || c.is_bad() {
                        continue;
                    }
                    let v = c.get_var();
                    if v > rec.m[m].nn {
                        c.mark_bad();
                    }
                    if shape.dim_bins {
                        rec.bins[ord].bin_n[b] = v;
                    }
                }
            }
        }
    }
    let dst = if i < ndims {
        &mut a.dims[i]
    } else {
        &mut a.rollups[i - ndims]
    };
    dst.overflow = overflow;
    dst.groups = groups;
}

pub fn encode_group_frame(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAcc,
    present_mask: u16,
    wire_bin_meas: SiftMeasMask,
    ext_mode: u8,
) {
    let n = usize::from(a.shape.ndims) + usize::from(a.shape.nrollups);
    out.extend_from_slice(&present_mask.to_le_bytes());
    wire_bin_meas.encode_wire(u32::from(a.shape.nmeas), out);
    encode_masked_subframes(out, n, u64::from(present_mask), |s, i| {
        encode_dim_sparse(s, a, i, wire_bin_meas, true, ext_mode);
    });
}

pub fn decode_group_frame(
    bytes: &[u8],
    a: &mut SiftScopeCubeAcc,
    expect_mask: u16,
    want_mask: u16,
    want_dim_bins: bool,
    ext_mode: u8,
) -> Result<(), SiftError> {
    let n = usize::from(a.shape.ndims) + usize::from(a.shape.nrollups);
    let mut c = WireCur::new(bytes);
    let mask = c.get_u16_le();
    let wire_bin_meas = c.get_mm(u32::from(a.shape.nmeas));
    if c.is_bad() || mask != expect_mask || (n < 16 && (mask >> n) != 0) {
        return Err(SiftError::corrupt_data("invalid group frame mask"));
    }
    if wire_bin_meas.andnot(a.shape.bin_meas).any() {
        return Err(SiftError::corrupt_data(
            "group frame wire_bin_meas exceeds cube bin_meas",
        ));
    }
    a.shape.dim_bins = wire_bin_meas.any() && want_dim_bins && a.shape.bin_meas.any();
    let mut sub_lens = Vec::new();
    for i in 0..n {
        if ((mask >> i) & 1) != 0 {
            sub_lens.push(c.get_var() as usize);
        }
    }
    if c.is_bad() {
        return Err(SiftError::corrupt_data("truncated group frame sub-lengths"));
    }
    let mut si = 0usize;
    for i in 0..n {
        if ((mask >> i) & 1) == 0 {
            continue;
        }
        let mut sub = c
            .sub_slice(sub_lens[si])
            .ok_or_else(|| SiftError::corrupt_data("truncated group sub-frame"))?;
        si += 1;
        if ((want_mask >> i) & 1) != 0 {
            decode_dim_sparse(&mut sub, a, i, wire_bin_meas.any(), true, ext_mode);
            if sub.is_bad() || !sub.at_end() {
                return Err(SiftError::corrupt_data("malformed group sub-frame"));
            }
        }
    }
    if c.is_bad() || !c.at_end() {
        return Err(SiftError::corrupt_data("trailing bytes in group frame"));
    }
    Ok(())
}

fn put_dim_ext_counts(out: &mut Vec<u8>, a: &SiftScopeCubeAcc, d: &SiftScopeDim, m: usize) {
    let nnc = d
        .groups
        .iter()
        .filter(|r| {
            r.m[m].nn > 0
                && !a
                    .shape
                    .meas_cmp(m as u32, r.ext[m].min, r.ext[m].max)
                    .is_eq()
        })
        .count();
    if nnc == 0 {
        return;
    }
    let mut bits = vec![0u8; (nnc * 2).div_ceil(8)];
    let mut k = 0usize;
    for r in &d.groups {
        if r.m[m].nn == 0
            || a.shape
                .meas_cmp(m as u32, r.ext[m].min, r.ext[m].max)
                .is_eq()
        {
            continue;
        }
        if r.ext[m].min_cnt >= 2 {
            bits[(k * 2) >> 3] |= 1u8 << ((k * 2) & 7);
        }
        if r.ext[m].max_cnt >= 2 {
            bits[(k * 2 + 1) >> 3] |= 1u8 << ((k * 2 + 1) & 7);
        }
        k += 1;
    }
    out.extend_from_slice(&bits);
    for r in &d.groups {
        if r.m[m].nn == 0
            || a.shape
                .meas_cmp(m as u32, r.ext[m].min, r.ext[m].max)
                .is_eq()
        {
            continue;
        }
        if r.ext[m].min_cnt >= 2 {
            put_varint_vec(out, u64::from(r.ext[m].min_cnt - 2));
        }
        if r.ext[m].max_cnt >= 2 {
            put_varint_vec(out, u64::from(r.ext[m].max_cnt - 2));
        }
    }
}

fn get_dim_ext_counts(
    c: &mut WireCur<'_>,
    shape: &crate::shape::SiftScopeShape,
    groups: &mut [SiftScopeGroupRec],
    m: usize,
) {
    let mut nnc = 0usize;
    for r in groups.iter_mut() {
        let nn = r.m[m].nn;
        if nn == 0 {
            continue;
        }
        if shape.meas_cmp(m as u32, r.ext[m].min, r.ext[m].max).is_eq() {
            let v = if nn <= u64::from(u32::MAX) {
                nn as u32
            } else {
                0
            };
            r.ext[m].min_cnt = v;
            r.ext[m].max_cnt = v;
        } else {
            nnc += 1;
        }
    }
    if nnc == 0 {
        return;
    }
    let bits = c.get_bytes((nnc * 2).div_ceil(8));
    if c.is_bad() {
        return;
    }
    let mut k = 0usize;
    for r in groups.iter_mut() {
        if c.is_bad() {
            break;
        }
        let nn = r.m[m].nn;
        if nn == 0 || shape.meas_cmp(m as u32, r.ext[m].min, r.ext[m].max).is_eq() {
            continue;
        }
        let lo = if ((bits[(k * 2) >> 3] >> ((k * 2) & 7)) & 1) != 0 {
            c.get_var().saturating_add(2)
        } else {
            1
        };
        let hi = if ((bits[(k * 2 + 1) >> 3] >> ((k * 2 + 1) & 7)) & 1) != 0 {
            c.get_var().saturating_add(2)
        } else {
            1
        };
        if !c.is_bad()
            && (lo > u64::from(u32::MAX) || hi > u64::from(u32::MAX) || lo > nn || hi > nn - lo)
        {
            c.mark_bad();
        }
        r.ext[m].min_cnt = lo as u32;
        r.ext[m].max_cnt = hi as u32;
        k += 1;
    }
}

fn put_dim_ext_top2(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAcc,
    d: &SiftScopeDim,
    m: usize,
    top2_min: u32,
) {
    if a.shape.float_meas.test(m as u32) {
        put_varint_vec(out, 0);
        return;
    }
    let mut entries = Vec::new();
    for (g, r) in d.groups.iter().enumerate() {
        if r.m[m].nn < u64::from(top2_min)
            || a.shape
                .meas_cmp(m as u32, r.ext[m].min, r.ext[m].max)
                .is_eq()
        {
            continue;
        }
        let b0 = r.ext[m].min_cnt == 1 && ext_pack_cnt(r.ext[m].min2_pack) > 0;
        let b1 = r.ext[m].max_cnt == 1 && ext_pack_cnt(r.ext[m].max2_pack) > 0;
        let sb = u8::from(b0) | (u8::from(b1) << 1);
        if sb != 0 {
            entries.push((g, sb, r.ext[m].min2_pack, r.ext[m].max2_pack));
        }
    }
    put_varint_vec(out, entries.len() as u64);
    let mut prev_g = 0usize;
    for (g, sb, min2, max2) in entries {
        put_varint_vec(out, (g - prev_g) as u64);
        prev_g = g;
        out.push(sb);
        if (sb & 1) != 0 {
            put_top2_pack(out, min2);
        }
        if (sb & 2) != 0 {
            put_top2_pack(out, max2);
        }
    }
}

fn get_dim_ext_top2(c: &mut WireCur<'_>, groups: &mut [SiftScopeGroupRec], m: usize) {
    let n = c.get_var();
    if c.is_bad() || n > groups.len() as u64 {
        c.mark_bad();
        return;
    }
    let mut g = 0u64;
    for _ in 0..n {
        let dg = c.get_var();
        let sb = c.get_u8();
        g = g.saturating_add(dg);
        if c.is_bad() || g >= groups.len() as u64 || (sb & !3u8) != 0 || sb == 0 {
            c.mark_bad();
            return;
        }
        let rec = &mut groups[g as usize];
        let nn = rec.m[m].nn;
        if (sb & 1) != 0 {
            rec.ext[m].min2_pack =
                get_top2_pack(c, nn.saturating_sub(u64::from(rec.ext[m].min_cnt)));
        }
        if (sb & 2) != 0 {
            rec.ext[m].max2_pack =
                get_top2_pack(c, nn.saturating_sub(u64::from(rec.ext[m].max_cnt)));
        }
    }
}
