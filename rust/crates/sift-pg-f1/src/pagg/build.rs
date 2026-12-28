use crate::core::wide::SiftW128C;
use crate::core::{bit_test, f1_limit};
use crate::guard::opt_slice;
use crate::pagg::read::mirror_inner;
use crate::pagg::rollup_build::{BuildRollupVecArgs, build_rollup_vec};
use crate::pagg::rollup_read::leaves_inner;
use crate::pagg::types::{
    PAGG_MINMAX, PAGG_NULLGROUP, SIFT_CAGG_SUMSQ_OVF, SIFT_CAL_DAY, SIFT_CAL_YEAR, SIFT_PAGG_CAL,
    SIFT_PAGG_CAL_GROUPS, SIFT_PAGG_CAL_PERMILLE, SIFT_PAGG_CAL_ROWS, SIFT_PAGG_CUBE_GROUPS,
    SIFT_PAGG_CUBE_MIN_BUDGET, SIFT_PAGG_EXC_DIV, SIFT_PAGG_EXC_ROWS, SIFT_PAGG_EXC_SHARE,
    SIFT_PAGG_MIN_BUDGET, SIFT_PAGG_ROLLUP_PERMILLE, SiftCLeafAggC, SiftCPaggDimC, SiftCPaggSpecC,
    cal_cells_inner, cal_days_inner, col_usable, has_ovf, put_zz, put_zz128,
};
use crate::table::col::api::SiftColSchema;
use crate::table::col::runs::SiftCPaggColC;
use crate::table::host_helpers::si_append;
use core::ffi::c_int;
use core::{ptr, slice};
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLT_DATE};
use sift_abi::hash::SIFT_FIB64;
use sift_abi::varint::put_varint;
use sift_codec::f8_from_key;
pub unsafe fn sift_cpagg_leaf_in(
    c: *const SiftCPaggColC,
    _lo: i64,
    _hi: i64,
    a: *mut SiftCLeafAggC,
) {
    unsafe {
        if c.is_null() || a.is_null() {
            return;
        }
        let cr = &*c;
        let (mut sum, mut sumsq, mut flags) = (0i128, 0i128, 0u32);
        let n = cr.n as usize;
        if n > 0 && !cr.key.is_null() {
            let keys = slice::from_raw_parts(cr.key, n);
            for (i, &kv) in keys.iter().enumerate() {
                if bit_test(cr.nulls, i as u32) {
                    continue;
                }
                let k = i128::from(kv);
                sum += k;
                let (v, ovf) = sumsq.overflowing_add(k * k);
                sumsq = v;
                if ovf {
                    flags |= SIFT_CAGG_SUMSQ_OVF;
                }
            }
        }
        *a = SiftCLeafAggC {
            sum: SiftW128C::from_i128(sum),
            sumsq: SiftW128C::from_i128(sumsq),
            flags,
            _pad: 0,
        };
    }
}
pub unsafe fn sift_cpagg_leaf(c: *const SiftCPaggColC, a: *mut SiftCLeafAggC) {
    unsafe { sift_cpagg_leaf_in(c, i64::MIN, i64::MAX, a) };
}
pub unsafe fn sift_cpagg_spec_keep(
    spec: *mut SiftCPaggSpecC,
    s: *const SiftColSchema,
    kept: *const bool,
) {
    unsafe {
        if spec.is_null() || s.is_null() || kept.is_null() {
            return;
        }
        let (sp, sr) = (&mut *spec, &*s);
        let ncols = sr.ncols.max(0) as usize;
        let ks = slice::from_raw_parts(kept, ncols);
        for (c, &k) in ks.iter().enumerate() {
            if !k {
                sp.absent[c] = true;
                sp.set[c] = false;
                sp.pres[c] = false;
                sp.run[c] = false;
                sp.hll[c] = false;
                sp.gorder[c] = false;
                sp.gorder_only[c] = false;
                sp.gorder_with[c] = false;
                sp.count[c] = false;
                sp.point_tid[c] = false;
            }
        }
        if sp.gorder_group > 0 && !ks[(sp.gorder_group - 1) as usize] {
            sp.gorder_group = 0;
        }
        let retain_leaves = |arr: &mut [i16], len: u8| -> u8 {
            let mut out = 0usize;
            for i in 0..(len as usize) {
                if ks[arr[i] as usize] {
                    arr[out] = arr[i];
                    out += 1;
                }
            }
            out as u8
        };
        let mut nd = 0usize;
        for d in 0..(sp.ndims as usize) {
            let mut dim = sp.dim[d];
            if !ks[dim.leaf as usize] {
                continue;
            }
            dim.nmeas = retain_leaves(&mut dim.meas, dim.nmeas);
            sp.dim[nd] = dim;
            nd += 1;
        }
        sp.ndims = nd as c_int;
        let mut nr = 0usize;
        for r in 0..(sp.nrollups as usize) {
            let mut ru = sp.rollup[r];
            if ru.list >= 0 && !ks[ru.list as usize] {
                continue;
            }
            ru.ndims = retain_leaves(&mut ru.dim, ru.ndims);
            ru.nmeas = retain_leaves(&mut ru.meas, ru.nmeas);
            if ru.ndims > 0 {
                sp.rollup[nr] = ru;
                nr += 1;
            }
        }
        sp.nrollups = nr as c_int;
    }
}
pub(crate) fn group_rows(
    gid: &[u32],
    cnt: &[u32],
    ng: usize,
    perm: &mut [u32],
    gstart: &mut [u32],
) {
    gstart[0] = 0;
    for g in 0..ng {
        gstart[g + 1] = gstart[g] + cnt[g];
    }
    let mut pos = gstart[..ng].to_vec();
    for (i, &g) in gid.iter().enumerate() {
        let gu = g as usize;
        perm[pos[gu] as usize] = i as u32;
        pos[gu] += 1;
    }
}
pub(crate) struct MeasureIntGroupsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) mc: &'a0 SiftCPaggColC,
    pub(crate) perm: &'a1 [u32],
    pub(crate) gstart: &'a2 [u32],
    pub(crate) ng: usize,
    pub(crate) nrows: u32,
    pub(crate) si: &'a3 mut [i128],
    pub(crate) nn: &'a4 mut [u32],
    pub(crate) mn: &'a5 mut [i64],
    pub(crate) mx: &'a6 mut [i64],
    pub(crate) minmax: bool,
}
pub(crate) fn measure_int_groups(
    MeasureIntGroupsArgs {
        mc,
        perm,
        gstart,
        ng,
        nrows,
        si,
        nn,
        mn,
        mx,
        minmax,
    }: MeasureIntGroupsArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let has_nulls = if mc.nulls.is_null() {
            false
        } else {
            let nw = (nrows as usize).div_ceil(64);
            slice::from_raw_parts(mc.nulls, nw).iter().any(|&w| w != 0)
        };
        let keys = opt_slice(mc.key, nrows as usize);
        for g in 0..ng {
            let first = gstart[g] as usize;
            let end = gstart[g + 1] as usize;
            let mut sum = 0i128;
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            let mut cnt = 0u32;
            for &i in &perm[first..end] {
                if has_nulls {
                    if bit_test(mc.nulls, i) {
                        continue;
                    }
                }
                let v = keys[i as usize];
                sum += i128::from(v);
                cnt += 1;
                if minmax {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
            si[g] = sum;
            if has_nulls {
                nn[g] = cnt;
            }
            mn[g] = lo;
            mx[g] = hi;
        }
        has_nulls
    }
}
struct DimBuild {
    spec_idx: usize,
    blob: Vec<u8>,
    ok: bool,
    keep: bool,
    grain: i32,
    ngroups: u32,
}
fn build_dim_vec(
    s: &SiftColSchema,
    sd: &SiftCPaggDimC,
    dc: &SiftCPaggColC,
    cols: &[SiftCPaggColC],
    nrows: u32,
    maxg: u32,
    minmax: bool,
) -> Option<(Vec<u8>, u32)> {
    unsafe {
        if !col_usable(dc, nrows) || nrows == 0 {
            return None;
        }
        let (nr, mut hsize) = (nrows as usize, 16usize);
        while hsize < 2 * ((maxg as usize) + 1) {
            hsize *= 2;
        }
        let mask = hsize - 1;
        let direct = dc.ranged && (dc.hi as u64).wrapping_sub(dc.lo as u64) < (hsize as u64);
        let mut hg = vec![-1i32; hsize];
        let mut hk = vec![0i64; hsize];
        let mut gkey = Vec::with_capacity((maxg as usize).min(256));
        let mut cnt = Vec::with_capacity((maxg as usize).min(256));
        let mut gid = vec![0u32; nr];
        let mut nullg: Option<u32> = None;
        let dkeys = slice::from_raw_parts(dc.key, nr);
        for i in 0..nr {
            let g = if bit_test(dc.nulls, i as u32) {
                match nullg {
                    Some(ng) => ng,
                    None => {
                        if gkey.len() == (maxg as usize) {
                            return None;
                        }
                        let ng = gkey.len() as u32;
                        nullg = Some(ng);
                        gkey.push(0);
                        cnt.push(0u32);
                        ng
                    }
                }
            } else {
                let k = dkeys[i];
                let slot = if direct {
                    (k - dc.lo) as usize
                } else {
                    let mut h = ((k as u64).wrapping_mul(SIFT_FIB64) >> 40) as usize & mask;
                    while hg[h] >= 0 && hk[h] != k {
                        h = (h + 1) & mask;
                    }
                    h
                };
                if hg[slot] < 0 {
                    if gkey.len() == (maxg as usize) {
                        return None;
                    }
                    let ng = gkey.len() as u32;
                    hk[slot] = k;
                    hg[slot] = ng as i32;
                    gkey.push(k);
                    cnt.push(0u32);
                    ng
                } else {
                    hg[slot] as u32
                }
            };
            gid[i] = g;
            cnt[g as usize] += 1;
        }
        let ng = gkey.len();
        let mut ord: Vec<(bool, i64, usize)> = (0..ng)
            .map(|g| (nullg == Some(g as u32), gkey[g], g))
            .collect();
        sift_host::sort::sort_unstable_by(&mut ord[..], &mut |a, b| {
            a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1))
        });
        let mut mm = Vec::with_capacity(sd.nmeas as usize);
        for i in 0..(sd.nmeas as usize) {
            let ml = sd.meas[i];
            if ml != sd.leaf && col_usable(&cols[ml as usize], nrows) {
                mm.push(ml);
            }
        }
        let mut out = Vec::new();
        out.push(mm.len() as u8);
        put_varint(&mut out, ng as u64);
        out.push(
            (if nullg.is_some() { PAGG_NULLGROUP } else { 0 })
                | (if minmax { PAGG_MINMAX } else { 0 }),
        );
        for &ml in &mm {
            put_varint(&mut out, ml as u64);
        }
        let nk = ng - usize::from(nullg.is_some());
        let mut prev = 0i64;
        for (i, &(_, key, _)) in ord[..nk].iter().enumerate() {
            if i == 0 {
                put_zz(&mut out, key);
            } else {
                put_varint(&mut out, (key as u64).wrapping_sub(prev as u64));
            }
            prev = key;
        }
        for &(_, _, g) in &ord {
            put_varint(&mut out, u64::from(cnt[g]));
        }
        let mut perm = vec![0u32; nr];
        let mut gstart = vec![0u32; ng + 1];
        group_rows(&gid, &cnt, ng, &mut perm, &mut gstart);
        let mut nn = vec![0u32; ng];
        let mut sf = vec![0f64; ng];
        let mut si = vec![0i128; ng];
        let mut mn = vec![0i64; ng];
        let mut mx = vec![0i64; ng];
        for &ml in &mm {
            let mc = &cols[ml as usize];
            let store = (*s.cols.add(ml as usize)).store;
            let fl = store == SIFT_COLS_F4 || store == SIFT_COLS_F8;
            nn.fill(0);
            if fl {
                let mkeys = slice::from_raw_parts(mc.key, nr);
                for i in 0..nr {
                    if bit_test(mc.nulls, i as u32) {
                        continue;
                    }
                    let v = f8_from_key(mkeys[i]);
                    let g = gid[i] as usize;
                    sf[g] = if nn[g] == 0 { v } else { sf[g] + v };
                    nn[g] += 1;
                }
                for &(_, _, g) in &ord {
                    put_varint(&mut out, u64::from(nn[g]));
                }
                for &(_, _, g) in &ord {
                    let v = if nn[g] != 0 { sf[g] } else { 0.0 };
                    out.extend_from_slice(&v.to_le_bytes());
                }
            } else {
                if !measure_int_groups(MeasureIntGroupsArgs {
                    mc,
                    perm: &perm,
                    gstart: &gstart,
                    ng,
                    nrows,
                    si: &mut si,
                    nn: &mut nn,
                    mn: &mut mn,
                    mx: &mut mx,
                    minmax,
                }) {
                    nn.copy_from_slice(&cnt);
                }
                for &(_, _, g) in &ord {
                    put_varint(&mut out, u64::from(nn[g]));
                }
                for &(_, _, g) in &ord {
                    put_zz128(&mut out, si[g]);
                }
                if minmax {
                    for pass in 0..2 {
                        for &(_, _, g) in &ord {
                            if nn[g] > 0 {
                                put_zz(&mut out, if pass != 0 { mx[g] } else { mn[g] });
                            }
                        }
                    }
                }
            }
        }
        Some((out, ng as u32))
    }
}
pub(crate) fn build_cube_vecs(
    s: &SiftColSchema,
    spec: &SiftCPaggSpecC,
    cols: &[SiftCPaggColC],
    nrows: u32,
    unit_bytes: usize,
    want_eout: bool,
) -> (Vec<u8>, Vec<u8>) {
    let (mut cube_out, mut elem_out) = (Vec::new(), Vec::new());
    if spec.off || nrows == 0 || (spec.ndims == 0 && (!want_eout || spec.nrollups == 0)) {
        return (cube_out, elem_out);
    }
    let (budget, cal_budget) = if spec.permille > 0 {
        (
            SIFT_PAGG_CUBE_MIN_BUDGET.max((unit_bytes / 1000) * (spec.permille as usize)),
            SIFT_PAGG_CUBE_MIN_BUDGET.max((unit_bytes / 1000) * SIFT_PAGG_CAL_PERMILLE),
        )
    } else {
        (0, 0)
    };
    if spec.ndims > 0 {
        let cubeg = spec
            .max_groups
            .min(f1_limit(c"explicit_groups", i64::from(SIFT_PAGG_CUBE_GROUPS)).max(0) as u32);
        let calg = if spec.cal_groups != 0 {
            spec.cal_groups
        } else {
            f1_limit(c"calendar_groups", SIFT_PAGG_CAL_GROUPS as i64).max(0) as u32
        };
        let (mut left, nd) = (cal_budget, spec.ndims as usize);
        let mut db: Vec<DimBuild> = Vec::with_capacity(nd);
        for d in 0..nd {
            let sd = &spec.dim[d];
            let mut minmax = spec.minmax && !sd.no_minmax;
            let mut entry = DimBuild {
                spec_idx: d,
                blob: Vec::new(),
                ok: false,
                keep: false,
                grain: 0,
                ngroups: 0,
            };
            if sd.cal {
                let dc = &cols[sd.leaf as usize];
                if col_usable(dc, nrows) {
                    let mut days = vec![0i64; nrows as usize];
                    let mut cells = vec![0i64; nrows as usize];
                    let is_date =
                        unsafe { (*s.cols.add(sd.leaf as usize)).col_type } == SIFT_COLT_DATE;
                    if cal_days_inner(dc, is_date, nrows, &mut days) {
                        let g0 = if sd.grain != 0 {
                            i32::from(sd.grain)
                        } else {
                            SIFT_CAL_DAY
                        };
                        let g1 = if sd.grain != 0 {
                            i32::from(sd.grain)
                        } else {
                            SIFT_CAL_YEAR
                        };
                        for g in g0..=g1 {
                            cal_cells_inner(dc, nrows, g, &days, &mut cells);
                            let mc = SiftCPaggColC {
                                key: cells.as_ptr(),
                                nulls: dc.nulls,
                                ovf: ptr::null(),
                                n: nrows,
                                ready: true,
                                ranged: false,
                                lo: 0,
                                hi: 0,
                            };
                            if let Some((b, ng)) =
                                build_dim_vec(s, sd, &mc, cols, nrows, calg, minmax)
                            {
                                let fits = sd.grain != 0
                                    || (u64::from(ng) * SIFT_PAGG_CAL_ROWS <= u64::from(nrows)
                                        && (cal_budget == 0 || b.len() < left));
                                if fits {
                                    entry.grain = g;
                                    entry.ngroups = ng;
                                    entry.blob = b;
                                    entry.ok = true;
                                    entry.keep = true;
                                    if cal_budget > 0 {
                                        left -= entry.blob.len();
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
                db.push(entry);
                continue;
            }
            if let Some((b, ng)) =
                build_dim_vec(s, sd, &cols[sd.leaf as usize], cols, nrows, cubeg, minmax)
                && u64::from(ng) * u64::from(spec.dim_rows) <= u64::from(nrows)
            {
                if minmax && spec.minmax_groups > 0 && ng > spec.minmax_groups {
                    minmax = false;
                    if let Some((b2, ng2)) =
                        build_dim_vec(s, sd, &cols[sd.leaf as usize], cols, nrows, cubeg, minmax)
                    {
                        entry.blob = b2;
                        entry.ngroups = ng2;
                        entry.ok = true;
                    }
                } else {
                    entry.blob = b;
                    entry.ngroups = ng;
                    entry.ok = true;
                }
            }
            db.push(entry);
        }
        let mut used = 0usize;
        for _ in 0..nd {
            let mut best: Option<usize> = None;
            for d in 0..nd {
                if db[d].ok && !db[d].keep {
                    let take = match best {
                        None => true,
                        Some(b) => db[d].blob.len() + db[d].blob.len() / 8 < db[b].blob.len(),
                    };
                    if take {
                        best = Some(d);
                    }
                }
            }
            let Some(b) = best else {
                break;
            };
            if budget > 0 && used + db[b].blob.len() + 1 > budget {
                db[b].ok = false;
                continue;
            }
            db[b].keep = true;
            used += db[b].blob.len();
        }
        let kept = db.iter().filter(|d| d.keep).count();
        if kept > 0 {
            cube_out.push(kept as u8);
            for d in &db {
                if d.keep {
                    let lf = i32::from(spec.dim[d.spec_idx].leaf) + d.grain * SIFT_PAGG_CAL;
                    put_varint(&mut cube_out, lf as u64);
                    put_varint(&mut cube_out, d.blob.len() as u64);
                }
            }
            for d in &db {
                if d.keep {
                    cube_out.extend_from_slice(&d.blob);
                }
            }
        }
    }
    if want_eout && spec.nrollups > 0 {
        let room = SIFT_PAGG_MIN_BUDGET.max((unit_bytes / 1000) * SIFT_PAGG_ROLLUP_PERMILLE);
        let limited = !spec.rfixed;
        let (mut lists, mut bodies) = (Vec::new(), Vec::new());
        for i in 0..(spec.nrollups as usize) {
            let ru = &spec.rollup[i];
            let is_rows = ru.list < 0;
            if let Some(b) = build_rollup_vec(BuildRollupVecArgs {
                s,
                ru,
                cols,
                nrows,
                fixed: spec.rfixed || is_rows,
                limited: limited && !is_rows,
                measlen: spec.measlen,
                room,
            }) {
                lists.push(ru.list);
                bodies.push(b);
            }
        }
        if !lists.is_empty() {
            elem_out.push(lists.len() as u8);
            for (&lf, b) in lists.iter().zip(bodies.iter()) {
                let code = if lf < 0 { s.ncols as u64 } else { lf as u64 };
                put_varint(&mut elem_out, code);
                put_varint(&mut elem_out, b.len() as u64);
            }
            for b in &bodies {
                elem_out.extend_from_slice(b);
            }
        }
    }
    (cube_out, elem_out)
}
pub unsafe fn sift_cpagg_cube(
    s: *const SiftColSchema,
    spec: *const SiftCPaggSpecC,
    cols: *const SiftCPaggColC,
    nrows: u32,
    unit_bytes: usize,
    out: *mut sift_abi::handles::StringInfoData,
    eout: *mut sift_abi::handles::StringInfoData,
) {
    unsafe {
        if s.is_null() || spec.is_null() || cols.is_null() || out.is_null() {
            return;
        }
        let (sr, sp) = (&*s, &*spec);
        let ncols = sr.ncols.max(0) as usize;
        let cslice = slice::from_raw_parts(cols, ncols);
        let (cube, elem) = build_cube_vecs(sr, sp, cslice, nrows, unit_bytes, !eout.is_null());
        if !cube.is_empty() {
            let _ = si_append(out.cast(), &cube);
        }
        if !eout.is_null() && !elem.is_empty() {
            let _ = si_append(eout.cast(), &elem);
        }
    }
}
pub(crate) struct BuildExceptsVecsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) s: &'a0 SiftColSchema,
    pub(crate) spec: &'a1 SiftCPaggSpecC,
    pub(crate) cols: &'a2 [SiftCPaggColC],
    pub(crate) eoff: *const *const u32,
    pub(crate) nrows: u32,
    pub(crate) leaf: i32,
    pub(crate) cube: &'a3 [u8],
    pub(crate) ecube: &'a4 [u8],
}
pub(crate) fn build_excepts_vecs(
    BuildExceptsVecsArgs {
        s,
        spec,
        cols,
        eoff,
        nrows,
        leaf,
        cube,
        ecube,
    }: BuildExceptsVecsArgs<'_, '_, '_, '_, '_>,
) -> Option<(Vec<u8>, Vec<u8>)> {
    unsafe {
        let ncols = s.ncols.max(0) as usize;
        let mut need = vec![false; ncols];
        if (cube.len() + ecube.len()) == 0 || !leaves_inner(s, cube, ecube, &mut need) {
            return None;
        }
        let limit = (nrows / SIFT_PAGG_EXC_DIV).max(1);
        let mut xleaf: Option<usize> = None;
        let mut best = u32::MAX;
        let cdefs = slice::from_raw_parts(s.cols, ncols);
        for c in 0..ncols {
            if cdefs[c].store != SIFT_COLS_INT
                || cdefs[c].parent >= 0
                || !cols[c].ready
                || cols[c].n != nrows
                || (leaf < 0 && cols[c].nulls.is_null())
                || has_ovf(&cols[c])
                || (leaf >= 0 && (c as i32) != leaf)
            {
                continue;
            }
            let mut k = 0u32;
            for i in 0..nrows {
                if !bit_test(cols[c].nulls, i) {
                    k += 1;
                }
            }
            if k > 0 && k <= limit && k < best {
                best = k;
                xleaf = Some(c);
            }
        }
        let xl = xleaf?;
        let mirror = mirror_inner(s, spec, cube, ecube)?;
        let mut xrow = Vec::with_capacity(best as usize);
        for i in 0..nrows {
            if !bit_test(cols[xl].nulls, i) {
                xrow.push(i);
            }
        }
        let nx = xrow.len() as u32;
        let mut tk: Vec<Vec<i64>> = vec![Vec::new(); ncols];
        let mut tn: Vec<Vec<u64>> = vec![Vec::new(); ncols];
        let mut to: Vec<Vec<u64>> = vec![Vec::new(); ncols];
        let mut xc: Vec<SiftCPaggColC> = Vec::with_capacity(ncols);
        for c in 0..ncols {
            let src = &cols[c];
            let off = if eoff.is_null() {
                ptr::null()
            } else {
                *eoff.add(c)
            };
            if !need[c]
                || !src.ready
                || src.key.is_null()
                || (cdefs[c].parent >= 0 && off.is_null())
            {
                xc.push(SiftCPaggColC {
                    key: ptr::null(),
                    nulls: ptr::null(),
                    ovf: ptr::null(),
                    n: 0,
                    ready: false,
                    ranged: false,
                    lo: 0,
                    hi: 0,
                });
                continue;
            }
            let mut n = 0usize;
            for &xr in &xrow {
                n += if !off.is_null() {
                    (*off.add(xr as usize + 1) - *off.add(xr as usize)) as usize
                } else {
                    1
                };
            }
            tk[c].resize(n.max(1), 0);
            tn[c].resize(n.div_ceil(64) + 1, 0);
            if !src.ovf.is_null() {
                to[c].resize(n.div_ceil(64) + 1, 0);
            }
            let mut out_i = 0usize;
            for &xr in &xrow {
                let (e0, e1) = if !off.is_null() {
                    (*off.add(xr as usize), *off.add(xr as usize + 1))
                } else {
                    (xr, xr + 1)
                };
                for e in e0..e1 {
                    tk[c][out_i] = *src.key.add(e as usize);
                    if bit_test(src.nulls, e) {
                        tn[c][out_i / 64] |= 1u64 << (out_i % 64);
                    }
                    if !src.ovf.is_null() && bit_test(src.ovf, e) {
                        to[c][out_i / 64] |= 1u64 << (out_i % 64);
                    }
                    out_i += 1;
                }
            }
            xc.push(SiftCPaggColC {
                key: tk[c].as_ptr(),
                nulls: if src.nulls.is_null() {
                    ptr::null()
                } else {
                    tn[c].as_ptr()
                },
                ovf: if src.ovf.is_null() {
                    ptr::null()
                } else {
                    to[c].as_ptr()
                },
                n: out_i as u32,
                ready: true,
                ranged: false,
                lo: 0,
                hi: 0,
            });
        }
        let (xb, xe) = build_cube_vecs(s, &mirror, &xc, nx, 0, true);
        let max_bytes = ((cube.len() + ecube.len()) / SIFT_PAGG_EXC_SHARE)
            .max((nrows as usize) / SIFT_PAGG_EXC_ROWS);
        if xb.len() + xe.len() > 0 && xb.len() + xe.len() <= max_bytes {
            let mut xcube_out = Vec::with_capacity(xb.len() + 4);
            put_varint(&mut xcube_out, xl as u64);
            xcube_out.extend_from_slice(&xb);
            Some((xcube_out, xe))
        } else {
            None
        }
    }
}
#[derive(Debug)]
pub struct SiftCpaggExceptsArgs {
    pub s: *const SiftColSchema,
    pub spec: *const SiftCPaggSpecC,
    pub cols: *const SiftCPaggColC,
    pub eoff: *const *const u32,
    pub nrows: u32,
    pub leaf: c_int,
    pub cube: *const u8,
    pub clen: u32,
    pub ecube: *const u8,
    pub elen: u32,
    pub xcube: *mut sift_abi::handles::StringInfoData,
    pub xecube: *mut sift_abi::handles::StringInfoData,
}
pub unsafe fn sift_cpagg_excepts(
    SiftCpaggExceptsArgs {
        s,
        spec,
        cols,
        eoff,
        nrows,
        leaf,
        cube,
        clen,
        ecube,
        elen,
        xcube,
        xecube,
    }: SiftCpaggExceptsArgs,
) -> bool {
    unsafe {
        if cols.is_null() || xcube.is_null() || xecube.is_null() {
            return false;
        }
        let (Some(sr), Some(sp)) = (s.as_ref(), spec.as_ref()) else {
            return false;
        };
        let ncols = sr.ncols.max(0) as usize;
        let cslice = slice::from_raw_parts(cols, ncols);
        let (cbytes, ebytes) = (
            crate::guard::opt_slice(cube, clen as usize),
            crate::guard::opt_slice(ecube, elen as usize),
        );
        let Some((xb, xe)) = build_excepts_vecs(BuildExceptsVecsArgs {
            s: sr,
            spec: sp,
            cols: cslice,
            eoff,
            nrows,
            leaf,
            cube: cbytes,
            ecube: ebytes,
        }) else {
            return false;
        };
        let _ = si_append(xcube.cast(), &xb);
        let _ = si_append(xecube.cast(), &xe);
        true
    }
}
