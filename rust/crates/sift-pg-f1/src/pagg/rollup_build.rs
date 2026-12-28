use crate::core::{bit_test, f1_limit};
use crate::pagg::build::{MeasureIntGroupsArgs, group_rows, measure_int_groups};
use crate::pagg::types::{
    PAGG_MEASLEN, SIFT_PAGG_MAX_MEAS, SIFT_PAGG_MAX_RDIMS, SIFT_PAGG_ROLLUP_MIN,
    SIFT_PAGG_ROLLUP_TUPLES, SIFT_PAGG_ROWS_CELLS, SIFT_PAGG_ROWS_RATIO, SiftCPaggRollupC,
    col_usable, has_ovf, put_zz, put_zz128,
};
use crate::table::col::api::SiftColSchema;
use crate::table::col::runs::SiftCPaggColC;
use core::slice;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8};
use sift_abi::hash::SIFT_FIB64;
use sift_abi::varint::put_varint;
use sift_codec::f8_from_key;
fn ru_distinct(c: &SiftCPaggColC, n: usize, limit: u32) -> u32 {
    unsafe {
        let mut hsize = 16usize;
        while hsize < 2 * ((limit as usize) + 2) {
            hsize *= 2;
        }
        let mask = hsize - 1;
        let mut hk = vec![0i64; hsize];
        let mut hu = vec![0u8; hsize];
        let (mut nd, mut nullseen) = (0u32, false);
        let keys = slice::from_raw_parts(c.key, n);
        for (i, &k) in keys.iter().enumerate() {
            if bit_test(c.nulls, i as u32) {
                if !nullseen {
                    nd += 1;
                    if nd > limit {
                        return limit + 1;
                    }
                    nullseen = true;
                }
                continue;
            }
            let mut h = ((k as u64).wrapping_mul(SIFT_FIB64) >> 40) as usize & mask;
            while hu[h] != 0 && hk[h] != k {
                h = (h + 1) & mask;
            }
            if hu[h] == 0 {
                nd += 1;
                if nd > limit {
                    return limit + 1;
                }
                hu[h] = 1;
                hk[h] = k;
            }
        }
        nd
    }
}
pub(crate) struct BuildRollupVecArgs<'a0, 'a1, 'a2> {
    pub(crate) s: &'a0 SiftColSchema,
    pub(crate) ru: &'a1 SiftCPaggRollupC,
    pub(crate) cols: &'a2 [SiftCPaggColC],
    pub(crate) nrows: u32,
    pub(crate) fixed: bool,
    pub(crate) limited: bool,
    pub(crate) measlen: bool,
    pub(crate) room: usize,
}
pub(crate) fn build_rollup_vec(
    BuildRollupVecArgs {
        s,
        ru,
        cols,
        nrows,
        fixed,
        limited,
        measlen,
        room,
    }: BuildRollupVecArgs<'_, '_, '_>,
) -> Option<Vec<u8>> {
    unsafe {
        let rows = ru.list < 0;
        if (!rows && !col_usable(&cols[ru.list as usize], nrows)) || (limited && room == 0) {
            return None;
        }
        let max_tuples =
            f1_limit(c"rollup_tuples", i64::from(SIFT_PAGG_ROLLUP_TUPLES)).max(1) as u32;
        let max_meas = f1_limit(c"cube_measures", SIFT_PAGG_MAX_MEAS as i64)
            .clamp(0, SIFT_PAGG_MAX_MEAS as i64) as usize;
        let mut cand = Vec::with_capacity(ru.ndims as usize);
        let mut n = 0u32;
        for j in 0..(ru.ndims as usize) {
            let c = &cols[ru.dim[j] as usize];
            if !c.ready || has_ovf(c) || (!cand.is_empty() && c.n != n) || (rows && c.n != nrows) {
                continue;
            }
            n = c.n;
            cand.push(j);
        }
        if n == 0 || cand.is_empty() {
            return None;
        }
        let cap = if rows {
            SIFT_PAGG_ROWS_CELLS.min(SIFT_PAGG_ROLLUP_MIN.max(nrows / SIFT_PAGG_ROWS_RATIO))
        } else if fixed {
            max_tuples
        } else {
            max_tuples.min(SIFT_PAGG_ROLLUP_MIN.max(n / 32))
        };
        let mut dist: Vec<u32> = cand
            .iter()
            .map(|&ci| ru_distinct(&cols[ru.dim[ci] as usize], n as usize, cap))
            .collect();
        let (mut mleaf, mut mfl) = (Vec::new(), Vec::new());
        for m in 0..(ru.nmeas as usize) {
            if mleaf.len() >= max_meas {
                break;
            }
            let ml = ru.meas[m];
            let c = &cols[ml as usize];
            if c.ready && !has_ovf(c) && c.n == n {
                mleaf.push(ml);
                let store = (*s.cols.add(ml as usize)).store;
                mfl.push(store == SIFT_COLS_F4 || store == SIFT_COLS_F8);
            }
        }
        for i in 1..cand.len() {
            let mut j = i;
            while j > 0 && dist[j] < dist[j - 1] {
                dist.swap(j, j - 1);
                cand.swap(j, j - 1);
                j -= 1;
            }
        }
        let mut k = if fixed {
            cand.len()
        } else {
            let (mut prod, mut kk) = (1u64, 0usize);
            while kk < cand.len()
                && dist[kk] <= cap
                && prod * u64::from(dist[kk]) <= u64::from(cap) * 8
            {
                prod *= u64::from(dist[kk]);
                kk += 1;
            }
            kk.max(1)
        };
        let mut hs = 16usize;
        while hs < 2 * ((cap as usize) + 1) {
            hs *= 2;
        }
        let mask = hs - 1;
        let mut hslot = vec![-1i32; hs];
        let mut gid = vec![0u32; n as usize];
        while k >= 1 {
            if !fixed && dist[k - 1] > cap {
                k -= 1;
                continue;
            }
            let mut dleaf: Vec<i16> = (0..k).map(|i| ru.dim[cand[i]]).collect();
            dleaf.sort_unstable();
            hslot.fill(-1);
            let mut tkey: Vec<[i64; SIFT_PAGG_MAX_RDIMS]> = Vec::new();
            let mut tnull: Vec<u8> = Vec::new();
            let mut cnt: Vec<u32> = Vec::new();
            let mut fit = true;
            for (i, gid_slot) in gid.iter_mut().enumerate().take(n as usize) {
                let mut kv = [0i64; SIFT_PAGG_MAX_RDIMS];
                let (mut nm, mut h) = (0u8, 0u64);
                for (j, &dl) in dleaf.iter().enumerate() {
                    let dc = &cols[dl as usize];
                    if bit_test(dc.nulls, i as u32) {
                        nm |= 1u8 << j;
                    } else {
                        kv[j] = *dc.key.add(i);
                    }
                    h = (h ^ (kv[j] as u64)).wrapping_mul(SIFT_FIB64);
                    h ^= h >> 31;
                }
                h = (h ^ u64::from(nm)).wrapping_mul(SIFT_FIB64);
                let mut pos = ((h >> 24) as usize) & mask;
                let t = loop {
                    let sl = hslot[pos];
                    if sl < 0 {
                        if tkey.len() == (cap as usize) {
                            fit = false;
                            break 0u32;
                        }
                        let idx = tkey.len() as u32;
                        tkey.push(kv);
                        tnull.push(nm);
                        cnt.push(0);
                        hslot[pos] = idx as i32;
                        break idx;
                    }
                    let slu = sl as usize;
                    if tnull[slu] == nm && tkey[slu][..k] == kv[..k] {
                        break slu as u32;
                    }
                    pos = (pos + 1) & mask;
                };
                if !fit {
                    break;
                }
                *gid_slot = t;
                cnt[t as usize] += 1;
            }
            if fit {
                let nt = tkey.len();
                let mut perm = vec![0u32; n as usize];
                let mut gstart = vec![0u32; nt + 1];
                group_rows(&gid, &cnt, nt, &mut perm, &mut gstart);
                let mut ord: Vec<usize> = (0..nt).collect();
                sift_host::sort::sort_unstable_by(&mut ord[..], &mut |&a, &b| {
                    for (j, (&ka, &kb)) in tkey[a][..k].iter().zip(&tkey[b][..k]).enumerate() {
                        let na = ((tnull[a] >> j) & 1) != 0;
                        let nb = ((tnull[b] >> j) & 1) != 0;
                        if na != nb {
                            return na.cmp(&nb);
                        }
                        if ka != kb {
                            return ka.cmp(&kb);
                        }
                    }
                    a.cmp(&b)
                });
                let mut out = Vec::new();
                out.push(k as u8);
                out.push((mleaf.len() as u8) | if measlen { PAGG_MEASLEN } else { 0 });
                put_varint(&mut out, nt as u64);
                for &dl in &dleaf {
                    put_varint(&mut out, dl as u64);
                }
                for &ml in &mleaf {
                    put_varint(&mut out, ml as u64);
                }
                for (j, _) in dleaf.iter().enumerate().take(k) {
                    let any = tnull.iter().any(|&nm| ((nm >> j) & 1) != 0);
                    out.push(u8::from(any));
                    if any {
                        let nb = nt.div_ceil(8);
                        let at = out.len();
                        out.resize(at + nb, 0);
                        for (i, &t) in ord.iter().enumerate() {
                            if ((tnull[t] >> j) & 1) != 0 {
                                out[at + i / 8] |= 1u8 << (i % 8);
                            }
                        }
                    }
                    let mut prev = 0i64;
                    for &t in &ord {
                        if ((tnull[t] >> j) & 1) != 0 {
                            continue;
                        }
                        let kv = tkey[t][j];
                        put_zz(&mut out, (kv as u64).wrapping_sub(prev as u64) as i64);
                        prev = kv;
                    }
                }
                for &t in &ord {
                    put_varint(&mut out, u64::from(cnt[t]));
                }
                let mut nn = vec![0u32; nt];
                let mut si = vec![0i128; nt];
                let mut mn = vec![0i64; nt];
                let mut mx = vec![0i64; nt];
                let mut sf = vec![0f64; nt];
                let mut fmn = vec![0f64; nt];
                let mut fmx = vec![0f64; nt];
                let mut ms = Vec::new();
                for (m, &ml) in mleaf.iter().enumerate() {
                    ms.clear();
                    nn.fill(0);
                    let mc = &cols[ml as usize];
                    if mfl[m] {
                        let mkeys = slice::from_raw_parts(mc.key, n as usize);
                        for (i, &gid_val) in gid.iter().enumerate().take(n as usize) {
                            if bit_test(mc.nulls, i as u32) {
                                continue;
                            }
                            let g = gid_val as usize;
                            let v = f8_from_key(mkeys[i]);
                            if nn[g] == 0 {
                                sf[g] = v;
                                fmn[g] = v;
                                fmx[g] = v;
                            } else {
                                sf[g] += v;
                                if v < fmn[g] {
                                    fmn[g] = v;
                                }
                                if v > fmx[g] {
                                    fmx[g] = v;
                                }
                            }
                            nn[g] += 1;
                        }
                    } else if !measure_int_groups(MeasureIntGroupsArgs {
                        mc,
                        perm: &perm,
                        gstart: &gstart,
                        ng: nt,
                        nrows: n,
                        si: &mut si,
                        nn: &mut nn,
                        mn: &mut mn,
                        mx: &mut mx,
                        minmax: true,
                    }) {
                        nn.copy_from_slice(&cnt);
                    }
                    for &t in &ord {
                        put_varint(&mut ms, u64::from(nn[t]));
                    }
                    for &t in &ord {
                        if mfl[m] {
                            let v = if nn[t] != 0 { sf[t] } else { 0.0 };
                            ms.extend_from_slice(&v.to_le_bytes());
                        } else {
                            put_zz128(&mut ms, if nn[t] != 0 { si[t] } else { 0 });
                        }
                    }
                    for pass in 0..2 {
                        for &t in &ord {
                            if nn[t] == 0 {
                                continue;
                            }
                            if mfl[m] {
                                let v = if pass != 0 { fmx[t] } else { fmn[t] };
                                ms.extend_from_slice(&v.to_le_bytes());
                            } else {
                                put_zz(&mut ms, if pass != 0 { mx[t] } else { mn[t] });
                            }
                        }
                    }
                    if measlen {
                        put_varint(&mut out, ms.len() as u64);
                    }
                    out.extend_from_slice(&ms);
                }
                if !limited || out.len() <= room {
                    return Some(out);
                }
            }
            if fixed {
                break;
            }
            k -= 1;
        }
        None
    }
}
