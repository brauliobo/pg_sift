use crate::abi::F1SchemaView;
use crate::core::wide::SiftW128C;
use crate::pagg::build::{build_cube_vecs, build_excepts_vecs};
use crate::pagg::read::{decode_cube_owned, need_meas_idx, read_dir};
#[cfg(feature = "host-pg")]
use crate::pagg::types::SiftCHistDimC;
use crate::pagg::types::{
    PAGG_MAX_TUPLES, PAGG_MEASLEN, Rd, SIFT_PAGG_CAL, SIFT_PAGG_CUBE_GROUPS, SIFT_PAGG_KEYGROUP_CAL_GROUPS,
    SIFT_PAGG_MAX_MEAS, SIFT_PAGG_MAX_RDIMS, SIFT_PAGG_MAX_ROLLUPS, SIFT_PAGG_ROLLUP_TUPLES, SIFT_PAGG_ROWS_CELLS,
    SiftCPaggRollupC, SiftCPaggSpecC, SiftCRollupC, SiftCRollupNeedC,
};
use crate::table::col::api::SiftColSchema;
use crate::table::col::runs::SiftCPaggColC;
use crate::table::host_helpers::{host_alloc, si_append};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8};
use sift_f1_store::enc::{
    SIFT_COL_FORMAT_CALENDAR, SIFT_COL_FORMAT_MEASLEN, SIFT_COL_FORMAT_MINMAX, SIFT_COL_FORMAT_ROWS,
};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
struct OwnedRollupHead {
    list: i32,
    nt: u32,
    measlen: bool,
    dims: Vec<i16>,
    meas: Vec<i16>,
}
fn need_dim(need: Option<&SiftCRollupNeedC>, leaf: i16) -> bool {
    match need {
        None => true,
        Some(n) => n.dim[..n.ndims as usize].contains(&leaf),
    }
}
fn read_rollup_head(s: F1SchemaView<'_>, rd: &mut Rd<'_>) -> Option<OwnedRollupHead> {
    if rd.rem() < 3 {
        return None;
    }
    let ndims = usize::from(rd.get_byte()?);
    let raw_nm = rd.get_byte()?;
    let measlen = (raw_nm & PAGG_MEASLEN) != 0;
    rd.measlen = measlen;
    let nmeas = usize::from(raw_nm & !PAGG_MEASLEN);
    let nt = rd.get_u() as u32;
    if ndims == 0 || ndims > SIFT_PAGG_MAX_RDIMS || nmeas > SIFT_PAGG_MAX_MEAS || nt == 0 || nt > PAGG_MAX_TUPLES {
        return None;
    }
    let mut dims = Vec::with_capacity(ndims);
    let mut list = -1i32;
    for j in 0..ndims {
        let l = rd.get_u();
        if rd.bad || l >= (s.ncols() as u64) {
            return None;
        }
        let parent = i32::from(s.col(l as usize)?.parent);
        if j > 0 && list != parent {
            return None;
        }
        list = parent;
        dims.push(l as i16);
    }
    let max_nt = if list < 0 { SIFT_PAGG_ROWS_CELLS } else { SIFT_PAGG_ROLLUP_TUPLES };
    if nt > max_nt {
        return None;
    }
    let mut meas = Vec::with_capacity(nmeas);
    for _ in 0..nmeas {
        let l = rd.get_u();
        if rd.bad || l >= (s.ncols() as u64) {
            return None;
        }
        let parent = i32::from(s.col(l as usize)?.parent);
        if parent != list {
            return None;
        }
        meas.push(l as i16);
    }
    Some(OwnedRollupHead { list, nt, measlen, dims, meas })
}
fn validate_rollup_owned(s: F1SchemaView<'_>, blob: &[u8]) -> Option<OwnedRollupHead> {
    let mut rd = Rd::new(blob);
    let head = read_rollup_head(s, &mut rd)?;
    let (nt_u32, dims, meas) = (head.nt, &head.dims, &head.meas);
    let nt = nt_u32 as usize;
    for _ in 0..dims.len() {
        let any = rd.get_byte()?;
        if any > 1 {
            return None;
        }
        let mut nnull = 0u32;
        if any != 0 {
            let nb = nt.div_ceil(8);
            if rd.rem() < nb {
                return None;
            }
            for t in 0..nt {
                if ((rd.data[rd.pos + t / 8] >> (t % 8)) & 1) != 0 {
                    nnull += 1;
                }
            }
            rd.pos += nb;
        }
        rd.skip_u(nt_u32 - nnull);
    }
    let mut counts = Vec::with_capacity(nt);
    for _ in 0..nt {
        let c = rd.get_u() as u32;
        if c == 0 {
            return None;
        }
        counts.push(c);
    }
    for &ml in meas {
        let store = s.col(ml as usize)?.store;
        let fl = store == SIFT_COLS_F4 || store == SIFT_COLS_F8;
        let mend = if rd.measlen {
            let mlen = rd.get_u() as usize;
            if rd.bad || mlen > rd.rem() {
                return None;
            }
            Some(rd.pos + mlen)
        } else {
            None
        };
        let mut nns = Vec::with_capacity(nt);
        for &cnt in &counts {
            let nv = rd.get_u() as u32;
            if nv > cnt {
                return None;
            }
            nns.push(nv);
        }
        if fl {
            if !rd.skip_f8(nt) {
                return None;
            }
            let mut fmn = vec![0f64; nt];
            for t in 0..nt {
                if nns[t] > 0 {
                    if rd.rem() < 8 {
                        return None;
                    }
                    let b = &rd.data[rd.pos..rd.pos + 8];
                    fmn[t] = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                    rd.pos += 8;
                }
            }
            for t in 0..nt {
                if nns[t] > 0 {
                    if rd.rem() < 8 {
                        return None;
                    }
                    let b = &rd.data[rd.pos..rd.pos + 8];
                    let fmx = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                    rd.pos += 8;
                    if fmn[t] > fmx {
                        return None;
                    }
                }
            }
        } else {
            rd.skip_u(nt_u32);
            let mut imn = vec![0i64; nt];
            for t in 0..nt {
                if nns[t] > 0 {
                    imn[t] = rd.get_zz();
                }
            }
            for t in 0..nt {
                if nns[t] > 0 {
                    let imx = rd.get_zz();
                    if imn[t] > imx {
                        return None;
                    }
                }
            }
        }
        if let Some(end) = mend
            && rd.pos != end
        {
            return None;
        }
    }
    if rd.bad || rd.pos != blob.len() {
        return None;
    }
    Some(head)
}
pub unsafe fn sift_cpagg_rollup_decode_need(
    s: *const SiftColSchema,
    blob: &[u8],
    len: u32,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    r: *mut SiftCRollupC,
) -> bool {
    unsafe {
        let Some(sv) = F1SchemaView::from_ptr(s) else {
            return false;
        };
        if r.is_null() {
            return false;
        }
        sift_pg_base::zero::zero_slice(r, 1);
        let rr = &mut *r;
        rr.list = -1;
        if blob.is_empty() || len == 0 {
            return false;
        }
        let (raw, need_ref) = (blob, need.as_ref());
        let mut rd = Rd::new(raw);
        let Some(head) = read_rollup_head(sv, &mut rd) else {
            return false;
        };
        let (list, nt_u32, measlen, dims, meas) = (head.list, head.nt, head.measlen, head.dims, head.meas);
        let nt = nt_u32 as usize;
        rr.list = list;
        rr.ntuples = nt_u32;
        rr.ndims = dims.len() as c_int;
        rr.nmeas = meas.len() as c_int;
        rr.measlen = measlen;
        for (j, &d) in dims.iter().enumerate() {
            rr.dim[j] = d;
        }
        for (m, &ml) in meas.iter().enumerate() {
            rr.meas[m] = ml;
        }
        for (j, &dl) in dims.iter().enumerate() {
            let Some(any) = rd.get_byte() else {
                return false;
            };
            if any > 1 {
                return false;
            }
            let want = need_dim(need_ref, dl);
            let mut nnull = 0u32;
            let mut nulls_ptr: *mut u8 = ptr::null_mut();
            if any != 0 {
                let nb = nt.div_ceil(8);
                if rd.rem() < nb {
                    return false;
                }
                if want {
                    nulls_ptr = host_alloc(mcxt, nt, 1, true).cast::<u8>();
                    if nulls_ptr.is_null() {
                        return false;
                    }
                    let ns = crate::guard::opt_slice_mut(nulls_ptr, nt);
                    for (t, slot) in ns.iter_mut().enumerate() {
                        let bit = (rd.data[rd.pos + t / 8] >> (t % 8)) & 1;
                        *slot = bit;
                        nnull += u32::from(bit);
                    }
                } else {
                    for t in 0..nt {
                        nnull += u32::from((rd.data[rd.pos + t / 8] >> (t % 8)) & 1);
                    }
                }
                rd.pos += nb;
            }
            if !want {
                rd.skip_u(nt_u32 - nnull);
                continue;
            }
            let kptr = host_alloc(mcxt, nt * size_of::<i64>(), 8, true).cast::<i64>();
            if kptr.is_null() {
                return false;
            }
            rr.key[j] = kptr;
            rr.isnull[j] = nulls_ptr;
            let ks = crate::guard::opt_slice_mut(kptr, nt);
            let mut prev = 0i64;
            for (t, slot) in ks.iter_mut().enumerate() {
                if !nulls_ptr.is_null() && *nulls_ptr.add(t) != 0 {
                    continue;
                }
                prev = (prev as u64).wrapping_add(rd.get_zz() as u64) as i64;
                *slot = prev;
            }
        }
        let cnt_ptr = host_alloc(mcxt, nt * size_of::<u32>(), 4, false).cast::<u32>();
        if cnt_ptr.is_null() {
            return false;
        }
        rr.count = cnt_ptr;
        let counts = crate::guard::opt_slice_mut(cnt_ptr, nt);
        for slot in counts.iter_mut() {
            *slot = rd.get_u() as u32;
        }
        for (m, &ml) in meas.iter().enumerate() {
            let store = sv.col(ml as usize).map_or(0, |c| c.store);
            let fl = store == SIFT_COLS_F4 || store == SIFT_COLS_F8;
            let k = need_meas_idx(need_ref, ml);
            let want = need_ref.is_none() || k.is_some();
            let want_sums = match (need_ref, k) {
                (None, _) => true,
                (Some(n), Some(ki)) => n.meas[ki].sums,
                _ => false,
            };
            let want_mm = match (need_ref, k) {
                (None, _) => true,
                (Some(n), Some(ki)) => n.meas[ki].minmax,
                _ => false,
            };
            let mend = if rd.measlen {
                let mlen = rd.get_u() as usize;
                if rd.bad || mlen > rd.rem() {
                    return false;
                }
                let end = rd.pos + mlen;
                if !want {
                    rd.pos = end;
                    continue;
                }
                Some(end)
            } else {
                None
            };
            let mut nnz = 0u32;
            if want {
                let Some((nn_ptr, nnz_read)) = rd.read_nn_array(mcxt, nt) else {
                    return false;
                };
                rr.nn[m] = nn_ptr;
                nnz = nnz_read;
            } else {
                for _ in 0..nt {
                    if rd.get_u() != 0 {
                        nnz += 1;
                    }
                }
            }
            if fl {
                if rd.rem() < nt * 8 {
                    return false;
                }
                if want_sums {
                    let sf_ptr = host_alloc(mcxt, nt * size_of::<f64>(), 8, false).cast::<f64>();
                    if sf_ptr.is_null() {
                        return false;
                    }
                    rr.sumf[m] = sf_ptr;
                    sift_pg_base::guard::copy_opt(rd.data.as_ptr().add(rd.pos), sf_ptr.cast::<u8>(), nt * 8);
                }
                rd.pos += nt * 8;
            } else if !want_sums {
                rd.skip_u(nt_u32);
            } else {
                let sptr = host_alloc(mcxt, nt * size_of::<SiftW128C>(), 8, false).cast::<SiftW128C>();
                if sptr.is_null() {
                    return false;
                }
                rr.sum[m] = sptr;
                let sums = crate::guard::opt_slice_mut(sptr, nt);
                for slot in sums.iter_mut() {
                    *slot = SiftW128C::from_i128(rd.get_zz128());
                }
            }
            if !want_mm {
                if fl {
                    if !rd.skip_f8((nnz as usize) * 2) {
                        return false;
                    }
                } else {
                    rd.skip_u(nnz * 2);
                }
            } else if fl {
                let nns = crate::guard::opt_slice(rr.nn[m], nt);
                let Some((mn, mx)) = read_minmax_pair::<f64, _>(&mut rd, mcxt, nns, |r| {
                    if r.rem() < 8 {
                        return None;
                    }
                    let b = &r.data[r.pos..r.pos + 8];
                    let v = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                    r.pos += 8;
                    Some(v)
                }) else {
                    return false;
                };
                rr.minf[m] = mn;
                rr.maxf[m] = mx;
            } else {
                let nns = crate::guard::opt_slice(rr.nn[m], nt);
                let Some((mn, mx)) = read_minmax_pair::<i64, _>(&mut rd, mcxt, nns, |r| Some(r.get_zz())) else {
                    return false;
                };
                rr.min[m] = mn;
                rr.max[m] = mx;
            }
            if let Some(end) = mend
                && rd.pos != end
            {
                return false;
            }
        }
        if rd.bad || rd.pos != raw.len() {
            return false;
        }
        for &c in counts.iter() {
            if c == 0 {
                return false;
            }
        }
        for m in 0..(rr.nmeas as usize) {
            if rr.nn[m].is_null() {
                continue;
            }
            let nns = crate::guard::opt_slice(rr.nn[m], nt);
            let mins = (!rr.min[m].is_null()).then(|| crate::guard::opt_slice(rr.min[m], nt));
            let maxs = (!rr.max[m].is_null()).then(|| crate::guard::opt_slice(rr.max[m], nt));
            let minfs = (!rr.minf[m].is_null()).then(|| crate::guard::opt_slice(rr.minf[m], nt));
            let maxfs = (!rr.maxf[m].is_null()).then(|| crate::guard::opt_slice(rr.maxf[m], nt));
            for t in 0..nt {
                if nns[t] > counts[t] {
                    return false;
                }
                if nns[t] > 0 {
                    if let (Some(mn), Some(mx)) = (mins, maxs)
                        && mn[t] > mx[t]
                    {
                        return false;
                    }
                    if let (Some(mn), Some(mx)) = (minfs, maxfs)
                        && mn[t] > mx[t]
                    {
                        return false;
                    }
                }
            }
        }
        true
    }
}
pub unsafe fn sift_cpagg_rollup_decode(
    s: *const SiftColSchema,
    blob: *const u8,
    len: u32,
    mcxt: *mut HostMemCtx,
    r: *mut SiftCRollupC,
) -> bool {
    unsafe { sift_cpagg_rollup_decode_need(s, opt_slice(blob, len as usize), len, mcxt, ptr::null(), r) }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn rollup_dim(rr: &SiftCRollupC, leaf: c_int, mcxt: *mut HostMemCtx, o: &mut SiftCHistDimC) -> bool {
    // SAFETY: `rr`'s column arrays hold `rr.ntuples` elements and `mcxt` is a live memory context.
    unsafe {
        let Some(j) = (0..(rr.ndims as usize)).find(|&i| i32::from(rr.dim[i]) == leaf) else {
            return false;
        };
        *o = sift_pg_base::zero::FromZeros::new_zeroed();
        o.leaf = leaf;
        o.nmeas = rr.nmeas;
        let nt = rr.ntuples as usize;
        let isnull_sl = (!rr.isnull[j].is_null()).then(|| crate::guard::opt_slice(rr.isnull[j], nt));
        let key_sl = crate::guard::opt_slice(rr.key[j], nt);
        let rcnt_sl = crate::guard::opt_slice(rr.count, nt);
        let is_null_at = |idx: usize| isnull_sl.is_some_and(|s| s[idx] != 0);
        let mut ord: Vec<usize> = (0..nt).collect();
        sift_host::sort::sort_unstable_by(&mut ord[..], &mut |&a, &b| {
            let (na, nb) = (is_null_at(a), is_null_at(b));
            if na != nb {
                return na.cmp(&nb);
            }
            if !na && key_sl[a] != key_sl[b] {
                return key_sl[a].cmp(&key_sl[b]);
            }
            a.cmp(&b)
        });
        o.key = host_alloc(mcxt, nt * size_of::<i64>(), 8, true).cast::<i64>();
        o.count = host_alloc(mcxt, nt * size_of::<u32>(), 4, true).cast::<u32>();
        let nm = rr.nmeas as usize;
        for m in 0..nm {
            o.meas[m] = rr.meas[m];
            o.nn[m] = host_alloc(mcxt, nt * size_of::<u32>(), 4, true).cast::<u32>();
            if !rr.sum[m].is_null() {
                o.sum[m] = host_alloc(mcxt, nt * size_of::<SiftW128C>(), 8, true).cast::<SiftW128C>();
            } else {
                o.sumf[m] = host_alloc(mcxt, nt * size_of::<f64>(), 8, true).cast::<f64>();
            }
        }
        let (okey, ocnt) = (crate::guard::opt_slice_mut(o.key, nt), crate::guard::opt_slice_mut(o.count, nt));
        let mut ng = 0usize;
        for (i, &t) in ord.iter().enumerate() {
            let nul = is_null_at(t);
            let new_group = if i == 0 {
                true
            } else {
                let prev_t = ord[i - 1];
                let prev_nul = is_null_at(prev_t);
                nul != prev_nul || (!nul && key_sl[t] != key_sl[prev_t])
            };
            if new_group {
                ng += 1;
            }
            let g = ng - 1;
            okey[g] = key_sl[t];
            ocnt[g] += rcnt_sl[t];
            for m in 0..nm {
                let r_nn = crate::guard::opt_slice(rr.nn[m], nt)[t];
                let o_nn_sl = crate::guard::opt_slice_mut(o.nn[m], nt);
                let o_nn = o_nn_sl[g];
                if !o.sumf[m].is_null() {
                    let r_sf = crate::guard::opt_slice(rr.sumf[m], nt)[t];
                    let o_sf = crate::guard::opt_slice_mut(o.sumf[m], nt);
                    o_sf[g] = if r_nn > 0 && o_nn == 0 { r_sf } else { o_sf[g] + r_sf };
                }
                if !o.sum[m].is_null() {
                    let s1 = crate::guard::opt_slice(rr.sum[m], nt)[t].to_i128();
                    let o_sum = crate::guard::opt_slice_mut(o.sum[m], nt);
                    o_sum[g] = SiftW128C::from_i128(o_sum[g].to_i128().wrapping_add(s1));
                }
                o_nn_sl[g] = o_nn + r_nn;
            }
        }
        o.ngroups = ng as u32;
        o.has_null = ng > 0 && is_null_at(ord[nt - 1]);
        true
    }
}
pub(crate) fn leaves_inner(s: F1SchemaView<'_>, blob: &[u8], eblob: &[u8], need: &mut [bool]) -> bool {
    if !blob.is_empty() {
        let Some(dims) = decode_cube_owned(s, blob) else {
            return false;
        };
        for d in &dims {
            need[(d.leaf % SIFT_PAGG_CAL) as usize] = true;
            for m in &d.meas {
                need[m.leaf as usize] = true;
            }
        }
    }
    if !eblob.is_empty() {
        let Some((entries, mut p)) = read_dir(s, eblob, SIFT_PAGG_MAX_ROLLUPS, false) else {
            return false;
        };
        for (lf, blen) in entries {
            let Some(ru) = validate_rollup_owned(s, &p[..blen]) else {
                return false;
            };
            p = &p[blen..];
            if ru.list != lf {
                return false;
            }
            if ru.list >= 0 {
                need[ru.list as usize] = true;
            }
            for &d in &ru.dims {
                need[d as usize] = true;
            }
            for &m in &ru.meas {
                need[m as usize] = true;
            }
        }
    }
    true
}
pub unsafe fn sift_cpagg_leaves(s: *const SiftColSchema, blob: &[u8], eblob: &[u8], need: *mut bool) -> bool {
    unsafe {
        if s.is_null() || need.is_null() {
            return false;
        }
        let Some(sv) = F1SchemaView::from_ptr(s) else {
            return false;
        };
        let ns = crate::guard::opt_slice_mut(need, sv.ncols());
        let (cb, eb) = (blob, eblob);
        leaves_inner(sv, cb, eb, ns)
    }
}
fn spec_of_blobs(s: F1SchemaView<'_>, blob: &[u8], eblob: &[u8], format: i32) -> Option<SiftCPaggSpecC> {
    let mut spec: SiftCPaggSpecC = sift_pg_base::zero::FromZeros::new_zeroed();
    spec.fixed = true;
    spec.rfixed = true;
    spec.max_groups = SIFT_PAGG_CUBE_GROUPS;
    spec.cal_groups = SIFT_PAGG_KEYGROUP_CAL_GROUPS;
    if !blob.is_empty() {
        let dims = decode_cube_owned(s, blob)?;
        if dims[0].minmax && format < i32::from(SIFT_COL_FORMAT_MINMAX) {
            return None;
        }
        for d in &dims {
            spec.minmax |= d.minmax;
            let idx = spec.ndims as usize;
            spec.ndims += 1;
            let dm = &mut spec.dim[idx];
            dm.leaf = (d.leaf % SIFT_PAGG_CAL) as i16;
            dm.cal = d.leaf >= SIFT_PAGG_CAL;
            dm.grain = (d.leaf / SIFT_PAGG_CAL) as u8;
            dm.no_minmax = !d.minmax;
            if dm.cal && format < i32::from(SIFT_COL_FORMAT_CALENDAR) {
                return None;
            }
            dm.nmeas = d.meas.len() as u8;
            for (i, m) in d.meas.iter().enumerate() {
                dm.meas[i] = m.leaf;
            }
        }
    }
    if !eblob.is_empty() {
        let (entries, mut p) = read_dir(s, eblob, SIFT_PAGG_MAX_ROLLUPS, false)?;
        for (lf, blen) in entries {
            let ru = validate_rollup_owned(s, &p[..blen])?;
            p = &p[blen..];
            if ru.list != lf
                || (ru.list < 0 && format < i32::from(SIFT_COL_FORMAT_ROWS))
                || ru.measlen != (format >= i32::from(SIFT_COL_FORMAT_MEASLEN))
            {
                return None;
            }
            spec.measlen = ru.measlen;
            let idx = spec.nrollups as usize;
            spec.nrollups += 1;
            let dst = &mut spec.rollup[idx];
            *dst = SiftCPaggRollupC {
                list: ru.list as i16,
                ndims: ru.dims.len() as u8,
                nmeas: ru.meas.len() as u8,
                ..SiftCPaggRollupC::default()
            };
            for (i, &d) in ru.dims.iter().enumerate() {
                dst.dim[i] = d;
            }
            for (i, &m) in ru.meas.iter().enumerate() {
                dst.meas[i] = m;
            }
        }
    }
    Some(spec)
}
unsafe fn read_minmax_pair<T: Copy, F>(
    rd: &mut Rd<'_>,
    mcxt: *mut HostMemCtx,
    nns: &[u32],
    mut read_one: F,
) -> Option<(*mut T, *mut T)>
where
    F: FnMut(&mut Rd<'_>) -> Option<T>,
{
    let nt = nns.len();
    // SAFETY: `mcxt` is a live memory context; `mn_ptr` and `mx_ptr` hold `nt` elements.
    unsafe {
        let mn_ptr = host_alloc(mcxt, nt * size_of::<T>(), core::mem::align_of::<T>(), true).cast::<T>();
        let mx_ptr = host_alloc(mcxt, nt * size_of::<T>(), core::mem::align_of::<T>(), true).cast::<T>();
        if mn_ptr.is_null() || mx_ptr.is_null() {
            return None;
        }
        for dst_ptr in [mn_ptr, mx_ptr] {
            let dst = crate::guard::opt_slice_mut(dst_ptr, nt);
            for (t, &nv) in nns.iter().enumerate() {
                if nv != 0 {
                    dst[t] = read_one(rd)?;
                }
            }
        }
        Some((mn_ptr, mx_ptr))
    }
}
type CheckCtx<'a> = (F1SchemaView<'a>, &'a [SiftCPaggColC], &'a [u8], &'a [u8], SiftCPaggSpecC);
unsafe fn open_check_ctx<'a>(
    s: *const SiftColSchema,
    cols: *const SiftCPaggColC,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
    format: c_int,
) -> Option<CheckCtx<'a>> {
    unsafe {
        let sv = F1SchemaView::from_ptr(s)?;
        if cols.is_null() {
            return None;
        }
        let cslice = crate::guard::opt_slice(cols, sv.ncols());
        let (cb, eb) = (crate::guard::opt_slice(blob, len as usize), crate::guard::opt_slice(eblob, elen as usize));
        let spec = spec_of_blobs(sv, cb, eb, format)?;
        Some((sv, cslice, cb, eb, spec))
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_cpagg_cube_like(
    s: *const SiftColSchema,
    cols: *const SiftCPaggColC,
    nrows: u32,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
    format: c_int,
    out: *mut sift_pg_sys::pg::StringInfoData,
    eout: *mut sift_pg_sys::pg::StringInfoData,
) -> Result<bool, SiftError> {
    unsafe {
        if s.is_null() || cols.is_null() || out.is_null() {
            return Ok(false);
        }
        let Some((sr, cslice, _, _, spec)) = open_check_ctx(s, cols, blob, len, eblob, elen, format) else {
            return Ok(false);
        };
        let (again, eagain) = build_cube_vecs(sr, &spec, cslice, nrows, 0, elen > 0 && !eout.is_null());
        si_append(out, &again)?;
        si_append(eout, &eagain)?;
        Ok(true)
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_cpagg_check(
    s: *const SiftColSchema,
    cols: *const SiftCPaggColC,
    nrows: u32,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
    format: c_int,
) -> bool {
    let Some((sr, cslice, cb, eb, spec)) = (unsafe { open_check_ctx(s, cols, blob, len, eblob, elen, format) }) else {
        return false;
    };
    let (again, eagain) = build_cube_vecs(sr, &spec, cslice, nrows, 0, elen > 0);
    again.as_slice() == cb && eagain.as_slice() == eb
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_cpagg_check_excepts(
    s: *const SiftColSchema,
    cols: *const SiftCPaggColC,
    eoff: *const *const u32,
    nrows: u32,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
    format: c_int,
    xblob: *const u8,
    xlen: u32,
    xeblob: *const u8,
    xelen: u32,
) -> bool {
    unsafe {
        if xlen == 0 {
            return xelen == 0;
        }
        if xblob.is_null() {
            return false;
        }
        let Some((sr, cslice, cb, eb, spec)) = open_check_ctx(s, cols, blob, len, eblob, elen, format) else {
            return false;
        };
        let (xb, xeb) =
            (crate::guard::opt_slice(xblob, xlen as usize), crate::guard::opt_slice(xeblob, xelen as usize));
        let mut rd = Rd::new(xb);
        let leaf = rd.get_u();
        if rd.bad || leaf >= (sr.ncols() as u64) {
            return false;
        }
        match build_excepts_vecs(sr, &spec, cslice, eoff, nrows, leaf as i32, cb, eb) {
            Some((xa, xea)) => xa.as_slice() == xb && xea.as_slice() == xeb,
            None => false,
        }
    }
}
