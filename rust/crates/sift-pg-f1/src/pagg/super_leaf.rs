//! C-ABI FFI exports for Format 1 superunit summaries (`src/col/f1/portable.h`),
//! replacing `src/col/f1/preagg/super.c`.

use crate::guard::opt_slice;
use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::varint::put_varint;

use crate::core::{SIFT_COLZ_CONST, SIFT_COLZ_INLINE, SIFT_COLZ_OVERFLOW};
use crate::pagg::read::decode_cube_owned;
use crate::pagg::types::{
    PAGG_MINMAX, PAGG_NULLGROUP, SIFT_CAGG_SUMSQ_OVF, SIFT_PAGG_CAL, SIFT_PAGG_CUBE_GROUPS,
    SIFT_PAGG_MAX_MEAS, SIFT_SUPER_LEAF_OK, SiftCAggC, SiftCSuperLeafC, put_zz, put_zz128,
};
use crate::table::col::api::SiftColSchema;
use crate::table::host_helpers::si_append;

/// Merges `n` unit `SiftCAgg` summaries into one `SiftCSuperLeaf` (`sift_cpagg_super_leaf`).
///
/// # Safety
/// `u` must hold `n` readable entries; `out` must be writable.
pub unsafe extern "C" fn sift_cpagg_super_leaf(
    u: *const SiftCAggC,
    n: u32,
    sums: bool,
    out: *mut SiftCSuperLeafC,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if out.is_null() {
            return false;
        }
        ptr::write_bytes(out, 0, 1);
        let units = opt_slice(u, n as usize);
        let mut sum = 0i128;
        let mut sumsq = 0i128;
        let mut nvals = 0u64;
        let mut nnull = 0u64;
        let mut mn = 0i64;
        let mut mx = 0i64;
        let mut any = false;
        let mut cst = true;
        let mut sq_ovf = false;

        for a in units {
            if (sums && !a.has_sums) || (a.zflags & (SIFT_COLZ_OVERFLOW | SIFT_COLZ_INLINE)) != 0 {
                return false;
            }
            nvals += u64::from(a.nvals);
            nnull += u64::from(a.nnull);
            if sums {
                sum = sum.wrapping_add(a.sum.to_i128());
                if (a.flags & SIFT_CAGG_SUMSQ_OVF) != 0 {
                    sq_ovf = true;
                } else {
                    match sumsq.checked_add(a.sumsq.to_i128()) {
                        Some(v) => sumsq = v,
                        None => sq_ovf = true,
                    }
                }
            }
            if a.nnull == a.nvals {
                continue;
            }
            if !any {
                mn = a.min;
                mx = a.max;
                cst = (a.zflags & SIFT_COLZ_CONST) != 0;
                any = true;
            } else {
                cst = cst && (a.zflags & SIFT_COLZ_CONST) != 0 && a.min == mn && a.max == mx;
                mn = mn.min(a.min);
                mx = mx.max(a.max);
            }
        }
        if nvals > u64::from(u32::MAX) {
            return false;
        }
        let o = &mut *out;
        o.min = mn;
        o.max = mx;
        o.nvals = nvals as u32;
        o.nnull = nnull as u32;
        o.sum_lo = sum as u64;
        o.sum_hi = (sum >> 64) as u64;
        if !sq_ovf {
            o.sumsq_lo = sumsq as u64;
            o.sumsq_hi = (sumsq >> 64) as u64;
        }
        o.flags = SIFT_SUPER_LEAF_OK | if sq_ovf { SIFT_CAGG_SUMSQ_OVF } else { 0 };
        o.zflags = if any && cst { SIFT_COLZ_CONST } else { 0 };
        true
    }
}

/// Merges `n` unit cube blobs into one superunit cube appended to `out` (`sift_cpagg_super_cube`).
///
/// # Safety
/// `s`, `blob[0..n]`, `len[0..n]`, and `out` (`StringInfo`) must be valid.
pub unsafe extern "C" fn sift_cpagg_super_cube(
    s: *const SiftColSchema,
    blob: *const *const u8,
    len: *const u32,
    n: u32,
    out: *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.is_null() || blob.is_null() || len.is_null() || out.is_null() || n == 0 {
            return false;
        }
        let (sr, blobs, lens) = (
            &*s,
            slice::from_raw_parts(blob, n as usize),
            slice::from_raw_parts(len, n as usize),
        );

        let mut units = Vec::with_capacity(n as usize);
        for i in 0..(n as usize) {
            if lens[i] == 0 {
                return true;
            }
            let bytes = slice::from_raw_parts(blobs[i], lens[i] as usize);
            let Some(h) = decode_cube_owned(sr, bytes) else {
                return false;
            };
            units.push(h);
        }

        let mut kept_leaves = Vec::new();
        let mut kept_bodies: Vec<Vec<u8>> = Vec::new();

        for first in &units[0] {
            if first.leaf >= SIFT_PAGG_CAL {
                continue;
            }
            let mut dd = Vec::with_capacity(units.len());
            let mut ok = true;
            let mut total = 0u64;
            for u in &units {
                let Some(d) = u.iter().find(|x| x.leaf == first.leaf) else {
                    ok = false;
                    break;
                };
                if d.meas.len() != first.meas.len() || d.minmax != first.minmax {
                    ok = false;
                    break;
                }
                for m in 0..first.meas.len() {
                    if d.meas[m].leaf != first.meas[m].leaf
                        || d.meas[m].is_float != first.meas[m].is_float
                    {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
                total += d.key.len() as u64;
                dd.push(d);
            }
            if !ok || total == 0 || total > u64::from(n) * u64::from(SIFT_PAGG_CUBE_GROUPS) {
                continue;
            }
            let mslots: Vec<usize> = first
                .meas
                .iter()
                .enumerate()
                .filter_map(|(idx, m)| (!m.is_float).then_some(idx))
                .collect();
            let nm = mslots.len();

            let mut all: Vec<(bool, i64, usize, usize)> = Vec::with_capacity(total as usize);
            for (ui, d) in dd.iter().enumerate() {
                let ng = d.key.len();
                for g in 0..ng {
                    let is_null = d.has_null && g == ng - 1;
                    all.push((is_null, d.key[g], ui, g));
                }
            }
            all.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            let mut keys = Vec::new();
            let mut cnts = Vec::new();
            let mut nns: [Vec<u32>; SIFT_PAGG_MAX_MEAS] = core::array::from_fn(|_| Vec::new());
            let mut sums: [Vec<i128>; SIFT_PAGG_MAX_MEAS] = core::array::from_fn(|_| Vec::new());
            let mut mins: [Vec<i64>; SIFT_PAGG_MAX_MEAS] = core::array::from_fn(|_| Vec::new());
            let mut maxs: [Vec<i64>; SIFT_PAGG_MAX_MEAS] = core::array::from_fn(|_| Vec::new());
            let mut has_null = false;

            for (idx, &(is_null, k, ui, g)) in all.iter().enumerate() {
                let same = idx > 0 && is_null == all[idx - 1].0 && (is_null || k == all[idx - 1].1);
                if !same {
                    keys.push(if is_null { 0 } else { k });
                    cnts.push(0u32);
                    has_null |= is_null;
                    for j in 0..nm {
                        nns[j].push(0);
                        sums[j].push(0);
                        mins[j].push(0);
                        maxs[j].push(0);
                    }
                }
                let o = keys.len() - 1;
                let d = dd[ui];
                let c = u64::from(cnts[o]) + u64::from(d.count[g]);
                if c > u64::from(u32::MAX) {
                    ok = false;
                    break;
                }
                cnts[o] = c as u32;
                for (j, &ms) in mslots.iter().enumerate() {
                    let m = &d.meas[ms];
                    let kc = m.nn[g];
                    if u64::from(nns[j][o]) + u64::from(kc) > u64::from(u32::MAX) {
                        ok = false;
                        break;
                    }
                    sums[j][o] = sums[j][o].wrapping_add(m.sum_i[g]);
                    if kc > 0 && !m.min_i.is_empty() {
                        if nns[j][o] == 0 {
                            mins[j][o] = m.min_i[g];
                            maxs[j][o] = m.max_i[g];
                        } else {
                            mins[j][o] = mins[j][o].min(m.min_i[g]);
                            maxs[j][o] = maxs[j][o].max(m.max_i[g]);
                        }
                    }
                    nns[j][o] += kc;
                }
                if !ok {
                    break;
                }
            }
            let ng = keys.len();
            if !ok || ng > (SIFT_PAGG_CUBE_GROUPS as usize) {
                continue;
            }
            let mut body = Vec::new();
            body.push(nm as u8);
            put_varint(&mut body, ng as u64);
            body.push(
                (if has_null { PAGG_NULLGROUP } else { 0 })
                    | (if first.minmax { PAGG_MINMAX } else { 0 }),
            );
            for &ms in &mslots {
                put_varint(&mut body, first.meas[ms].leaf as u64);
            }
            let nk = ng - usize::from(has_null);
            let mut prev = 0i64;
            for (i, &kv) in keys[..nk].iter().enumerate() {
                if i == 0 {
                    put_zz(&mut body, kv);
                } else {
                    put_varint(&mut body, (kv as u64).wrapping_sub(prev as u64));
                }
                prev = kv;
            }
            for &c in &cnts {
                put_varint(&mut body, u64::from(c));
            }
            for j in 0..nm {
                for &nv in &nns[j] {
                    put_varint(&mut body, u64::from(nv));
                }
                for &sv in &sums[j] {
                    put_zz128(&mut body, sv);
                }
                if first.minmax {
                    for pass in 0..2 {
                        for i in 0..ng {
                            if nns[j][i] > 0 {
                                put_zz(&mut body, if pass != 0 { maxs[j][i] } else { mins[j][i] });
                            }
                        }
                    }
                }
            }
            kept_leaves.push(first.leaf);
            kept_bodies.push(body);
        }

        if !kept_leaves.is_empty() {
            let mut encoded = Vec::new();
            encoded.push(kept_leaves.len() as u8);
            for (&lf, b) in kept_leaves.iter().zip(kept_bodies.iter()) {
                put_varint(&mut encoded, lf as u64);
                put_varint(&mut encoded, b.len() as u64);
            }
            for b in &kept_bodies {
                encoded.extend_from_slice(b);
            }
            let _ = si_append(out, &encoded);
        }
        true
    }
}
