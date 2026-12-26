//! C-ABI FFI exports for Format 1 rollup reading and preagg byte-for-byte verification
//! (`src/col/f1/preagg/preagg.h`), replacing `src/col/f1/preagg_read/{rollup.c,check.c}`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;

use sift_abi::HostMemCtx;
use sift_f1_store::enc::{
    SIFT_COL_FORMAT_CALENDAR, SIFT_COL_FORMAT_MEASLEN, SIFT_COL_FORMAT_MINMAX, SIFT_COL_FORMAT_ROWS,
};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_runs::SiftCPaggColC;
use crate::am_table_ffi::host_helpers::{host_alloc, si_append};
use crate::f1::core::wide::SiftW128C;
use crate::f1::pagg::build::{build_cube_vecs, build_excepts_vecs};
use crate::f1::pagg::read::{decode_cube_owned, need_meas_idx, read_dir};
use crate::f1::pagg::types::{
    PAGG_MAX_TUPLES, PAGG_MEASLEN, Rd, SIFT_PAGG_CAL, SIFT_PAGG_CUBE_GROUPS,
    SIFT_PAGG_KEYGROUP_CAL_GROUPS, SIFT_PAGG_MAX_MEAS, SIFT_PAGG_MAX_RDIMS, SIFT_PAGG_MAX_ROLLUPS,
    SIFT_PAGG_ROLLUP_TUPLES, SIFT_PAGG_ROWS_CELLS, SiftCHistDimC, SiftCPaggRollupC, SiftCPaggSpecC,
    SiftCRollupC, SiftCRollupNeedC,
};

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

fn read_rollup_head(s: &SiftColSchema, rd: &mut Rd<'_>) -> Option<OwnedRollupHead> {
    if rd.rem() < 3 {
        return None;
    }
    let ndims = usize::from(rd.get_byte()?);
    let raw_nm = rd.get_byte()?;
    let measlen = (raw_nm & PAGG_MEASLEN) != 0;
    rd.measlen = measlen;
    let nmeas = usize::from(raw_nm & !PAGG_MEASLEN);
    let nt = rd.get_u() as u32;
    if ndims == 0
        || ndims > SIFT_PAGG_MAX_RDIMS
        || nmeas > SIFT_PAGG_MAX_MEAS
        || nt == 0
        || nt > PAGG_MAX_TUPLES
    {
        return None;
    }
    let mut dims = Vec::with_capacity(ndims);
    let mut list = -1i32;
    for j in 0..ndims {
        let l = rd.get_u();
        if rd.bad || l >= (s.ncols as u64) {
            return None;
        }
        // SAFETY: `l < s.ncols`.
        let parent = i32::from(unsafe { (*s.cols.add(l as usize)).parent });
        if j > 0 && list != parent {
            return None;
        }
        list = parent;
        dims.push(l as i16);
    }
    let max_nt = if list < 0 {
        SIFT_PAGG_ROWS_CELLS
    } else {
        SIFT_PAGG_ROLLUP_TUPLES
    };
    if nt > max_nt {
        return None;
    }
    let mut meas = Vec::with_capacity(nmeas);
    for _ in 0..nmeas {
        let l = rd.get_u();
        if rd.bad || l >= (s.ncols as u64) {
            return None;
        }
        // SAFETY: `l < s.ncols`.
        let parent = i32::from(unsafe { (*s.cols.add(l as usize)).parent });
        if parent != list {
            return None;
        }
        meas.push(l as i16);
    }
    Some(OwnedRollupHead {
        list,
        nt,
        measlen,
        dims,
        meas,
    })
}

fn validate_rollup_owned(s: &SiftColSchema, blob: &[u8]) -> Option<OwnedRollupHead> {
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
        // SAFETY: `ml < s.ncols`.
        let store = unsafe { (*s.cols.add(ml as usize)).store };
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

/// Decodes a rollup blob keeping only columns requested in `need` (`sift_cpagg_rollup_decode_need`).
///
/// # Safety
/// `s`, `blob[0..len]`, `mcxt`, optional `need`, and `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_rollup_decode_need(
    s: *const SiftColSchema,
    blob: *const u8,
    len: u32,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    r: *mut SiftCRollupC,
) -> bool {
    if s.is_null() || r.is_null() {
        return false;
    }
    // SAFETY: `r` is writable; zero-initialize.
    unsafe { ptr::write_bytes(r, 0, 1) };
    // SAFETY: `r` is initialized.
    let rr = unsafe { &mut *r };
    rr.list = -1;
    if blob.is_null() || len == 0 {
        return false;
    }
    // SAFETY: caller guarantees valid `s` and `blob[0..len]`.
    let sr = unsafe { &*s };
    // SAFETY: `blob` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(blob, len as usize) };
    // SAFETY: `need` is null or valid.
    let need_ref = unsafe { need.as_ref() };

    let mut rd = Rd::new(raw);
    let Some(head) = read_rollup_head(sr, &mut rd) else {
        return false;
    };
    let (list, nt_u32, measlen, dims, meas) =
        (head.list, head.nt, head.measlen, head.dims, head.meas);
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
                // SAFETY: allocates zeroed `isnull[nt]` in `mcxt`.
                nulls_ptr = unsafe { host_alloc(mcxt, nt, 1, true) }.cast::<u8>();
                if nulls_ptr.is_null() {
                    return false;
                }
                // SAFETY: `nulls_ptr` holds `nt` writable bytes.
                let ns = unsafe { slice::from_raw_parts_mut(nulls_ptr, nt) };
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
        // SAFETY: allocates zeroed `key[nt]` in `mcxt`.
        let kptr = unsafe { host_alloc(mcxt, nt * size_of::<i64>(), 8, true) }.cast::<i64>();
        if kptr.is_null() {
            return false;
        }
        rr.key[j] = kptr;
        rr.isnull[j] = nulls_ptr;
        // SAFETY: `kptr` has `nt` writable i64s.
        let ks = unsafe { slice::from_raw_parts_mut(kptr, nt) };
        let mut prev = 0i64;
        for (t, slot) in ks.iter_mut().enumerate() {
            // SAFETY: `nulls_ptr` holds `nt` bytes when non-null.
            if !nulls_ptr.is_null() && unsafe { *nulls_ptr.add(t) } != 0 {
                continue;
            }
            prev = (prev as u64).wrapping_add(rd.get_zz() as u64) as i64;
            *slot = prev;
        }
    }

    // SAFETY: allocates `count[nt]` in `mcxt`.
    let cnt_ptr = unsafe { host_alloc(mcxt, nt * size_of::<u32>(), 4, false) }.cast::<u32>();
    if cnt_ptr.is_null() {
        return false;
    }
    rr.count = cnt_ptr;
    // SAFETY: `cnt_ptr` has `nt` writable u32s.
    let counts = unsafe { slice::from_raw_parts_mut(cnt_ptr, nt) };
    for slot in counts.iter_mut() {
        *slot = rd.get_u() as u32;
    }

    for (m, &ml) in meas.iter().enumerate() {
        // SAFETY: `ml < sr.ncols`.
        let store = unsafe { (*sr.cols.add(ml as usize)).store };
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
            // SAFETY: `mcxt` is valid for host allocation.
            let Some((nn_ptr, nnz_read)) = (unsafe { rd.read_nn_array(mcxt, nt) }) else {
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
                // SAFETY: allocates `sumf[nt]` in `mcxt`.
                let sf_ptr =
                    unsafe { host_alloc(mcxt, nt * size_of::<f64>(), 8, false) }.cast::<f64>();
                if sf_ptr.is_null() {
                    return false;
                }
                rr.sumf[m] = sf_ptr;
                // SAFETY: `rd.rem() >= nt * 8`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        rd.data.as_ptr().add(rd.pos),
                        sf_ptr.cast::<u8>(),
                        nt * 8,
                    )
                };
            }
            rd.pos += nt * 8;
        } else if !want_sums {
            rd.skip_u(nt_u32);
        } else {
            // SAFETY: allocates `sum[nt]` in `mcxt`.
            let sptr = unsafe { host_alloc(mcxt, nt * size_of::<SiftW128C>(), 8, false) }
                .cast::<SiftW128C>();
            if sptr.is_null() {
                return false;
            }
            rr.sum[m] = sptr;
            // SAFETY: `sptr` has `nt` writable elements.
            let sums = unsafe { slice::from_raw_parts_mut(sptr, nt) };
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
            // SAFETY: `mcxt` and `rr.nn[m]` are valid for `nt` entries.
            let Some((mn, mx)) = (unsafe {
                read_minmax_pair::<f64, _>(&mut rd, mcxt, rr.nn[m], nt, |r| {
                    if r.rem() < 8 {
                        return None;
                    }
                    let b = &r.data[r.pos..r.pos + 8];
                    let v = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                    r.pos += 8;
                    Some(v)
                })
            }) else {
                return false;
            };
            rr.minf[m] = mn;
            rr.maxf[m] = mx;
        } else {
            // SAFETY: `mcxt` and `rr.nn[m]` are valid for `nt` entries.
            let Some((mn, mx)) = (unsafe {
                read_minmax_pair::<i64, _>(&mut rd, mcxt, rr.nn[m], nt, |r| Some(r.get_zz()))
            }) else {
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
        // SAFETY: `rr.nn[m]` holds `nt` elements.
        let nns = unsafe { slice::from_raw_parts(rr.nn[m], nt) };
        for t in 0..nt {
            if nns[t] > counts[t] {
                return false;
            }
            if nns[t] > 0 {
                // SAFETY: `rr.min[m]`/`rr.max[m]` hold `nt` elements when non-null.
                if !rr.min[m].is_null() && unsafe { *rr.min[m].add(t) > *rr.max[m].add(t) } {
                    return false;
                }
                // SAFETY: `rr.minf[m]`/`rr.maxf[m]` hold `nt` elements when non-null.
                if !rr.minf[m].is_null() && unsafe { *rr.minf[m].add(t) > *rr.maxf[m].add(t) } {
                    return false;
                }
            }
        }
    }
    true
}

/// Decodes a complete rollup blob (`sift_cpagg_rollup_decode`).
///
/// # Safety
/// `s`, `blob[0..len]`, `mcxt`, and `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_rollup_decode(
    s: *const SiftColSchema,
    blob: *const u8,
    len: u32,
    mcxt: *mut HostMemCtx,
    r: *mut SiftCRollupC,
) -> bool {
    // SAFETY: forwards to `sift_cpagg_rollup_decode_need`.
    unsafe { sift_cpagg_rollup_decode_need(s, blob, len, mcxt, ptr::null(), r) }
}

/// Projects a decoded rollup onto one dimension `leaf` (`sift_cpagg_rollup_dim`).
///
/// # Safety
/// `s`, `r`, `mcxt`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_rollup_dim(
    _s: *const SiftColSchema,
    r: *const SiftCRollupC,
    leaf: c_int,
    mcxt: *mut HostMemCtx,
    out: *mut SiftCHistDimC,
) -> bool {
    if r.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `r`.
    let rr = unsafe { &*r };
    let Some(j) = (0..(rr.ndims as usize)).find(|&i| i32::from(rr.dim[i]) == leaf) else {
        return false;
    };
    // SAFETY: `out` is writable; zero-initialize.
    unsafe { ptr::write_bytes(out, 0, 1) };
    // SAFETY: `out` is initialized.
    let o = unsafe { &mut *out };
    o.leaf = leaf;
    o.nmeas = rr.nmeas;
    let nt = rr.ntuples as usize;
    let isnull_j = rr.isnull[j];
    let key_j = rr.key[j];
    let mut ord: Vec<usize> = (0..nt).collect();
    ord.sort_unstable_by(|&a, &b| {
        // SAFETY: `isnull_j` covers `nt` bytes when non-null.
        let na = !isnull_j.is_null() && unsafe { *isnull_j.add(a) } != 0;
        // SAFETY: `isnull_j` covers `nt` bytes when non-null.
        let nb = !isnull_j.is_null() && unsafe { *isnull_j.add(b) } != 0;
        if na != nb {
            return na.cmp(&nb);
        }
        if !na {
            // SAFETY: `key_j` covers `nt` entries.
            let ka = unsafe { *key_j.add(a) };
            // SAFETY: `key_j` covers `nt` entries.
            let kb = unsafe { *key_j.add(b) };
            if ka != kb {
                return ka.cmp(&kb);
            }
        }
        a.cmp(&b)
    });

    // SAFETY: allocates output arrays in `mcxt`.
    o.key = unsafe { host_alloc(mcxt, nt * size_of::<i64>(), 8, true) }.cast::<i64>();
    // SAFETY: allocates `count` array in `mcxt`.
    o.count = unsafe { host_alloc(mcxt, nt * size_of::<u32>(), 4, true) }.cast::<u32>();
    for m in 0..(rr.nmeas as usize) {
        o.meas[m] = rr.meas[m];
        // SAFETY: allocates `nn[nt]` in `mcxt`.
        o.nn[m] = unsafe { host_alloc(mcxt, nt * size_of::<u32>(), 4, true) }.cast::<u32>();
        if !rr.sum[m].is_null() {
            // SAFETY: allocates `sum[nt]` in `mcxt`.
            o.sum[m] = unsafe { host_alloc(mcxt, nt * size_of::<SiftW128C>(), 8, true) }
                .cast::<SiftW128C>();
        } else {
            // SAFETY: allocates `sumf[nt]` in `mcxt`.
            o.sumf[m] = unsafe { host_alloc(mcxt, nt * size_of::<f64>(), 8, true) }.cast::<f64>();
        }
    }

    let mut ng = 0usize;
    for (i, &t) in ord.iter().enumerate() {
        // SAFETY: `isnull_j` covers `nt` bytes when non-null.
        let nul = !isnull_j.is_null() && unsafe { *isnull_j.add(t) } != 0;
        let new_group = if i == 0 {
            true
        } else {
            let prev_t = ord[i - 1];
            // SAFETY: `isnull_j` covers `nt` bytes when non-null.
            let prev_nul = !isnull_j.is_null() && unsafe { *isnull_j.add(prev_t) } != 0;
            // SAFETY: `key_j` covers `nt` entries.
            nul != prev_nul || (!nul && unsafe { *key_j.add(t) != *key_j.add(prev_t) })
        };
        if new_group {
            ng += 1;
        }
        let g = ng - 1;
        // SAFETY: `g < nt` and `t < nt`.
        unsafe {
            *o.key.add(g) = *key_j.add(t);
            *o.count.add(g) += *rr.count.add(t);
        }
        for m in 0..(rr.nmeas as usize) {
            // SAFETY: `t < nt` and `g < nt`.
            unsafe {
                let r_nn = *rr.nn[m].add(t);
                let o_nn = *o.nn[m].add(g);
                if !o.sumf[m].is_null() {
                    if r_nn > 0 && o_nn == 0 {
                        *o.sumf[m].add(g) = *rr.sumf[m].add(t);
                    } else {
                        *o.sumf[m].add(g) += *rr.sumf[m].add(t);
                    }
                }
                if !o.sum[m].is_null() {
                    let s0 = (*o.sum[m].add(g)).to_i128();
                    let s1 = (*rr.sum[m].add(t)).to_i128();
                    *o.sum[m].add(g) = SiftW128C::from_i128(s0.wrapping_add(s1));
                }
                *o.nn[m].add(g) = o_nn + r_nn;
            }
        }
    }
    o.ngroups = ng as u32;
    o.has_null = ng > 0
        && !isnull_j.is_null()
        // SAFETY: `ord[nt - 1] < nt`.
        && unsafe { *isnull_j.add(ord[nt - 1]) } != 0;
    true
}

pub(crate) fn leaves_inner(
    s: &SiftColSchema,
    blob: &[u8],
    eblob: &[u8],
    need: &mut [bool],
) -> bool {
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

/// Marks leaves referenced by cube & element blobs in `need[0..s.ncols]` (`sift_cpagg_leaves`).
///
/// # Safety
/// `s`, `need[0..s.ncols]`, and byte slices must be valid.
pub unsafe extern "C" fn sift_cpagg_leaves(
    s: *const SiftColSchema,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
    need: *mut bool,
) -> bool {
    if s.is_null() || need.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s` and `need[0..s.ncols]`.
    let sr = unsafe { &*s };
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `need` holds `ncols` writable bools.
    let ns = unsafe { slice::from_raw_parts_mut(need, ncols) };
    // SAFETY: `blob` and `eblob` hold `len` and `elen` readable bytes when non-null.
    let (cb, eb) = unsafe {
        (
            crate::f1::core::slice_or_empty(blob, len),
            crate::f1::core::slice_or_empty(eblob, elen),
        )
    };
    leaves_inner(sr, cb, eb, ns)
}

fn spec_of_blobs(
    s: &SiftColSchema,
    blob: &[u8],
    eblob: &[u8],
    format: i32,
) -> Option<SiftCPaggSpecC> {
    // SAFETY: zero-initialized plain C struct.
    let mut spec: SiftCPaggSpecC = unsafe { core::mem::zeroed() };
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
    nn_ptr: *const u32,
    nt: usize,
    mut read_one: F,
) -> Option<(*mut T, *mut T)>
where
    F: FnMut(&mut Rd<'_>) -> Option<T>,
{
    // SAFETY: allocates zeroed `min[nt]` and `max[nt]` in `mcxt`.
    let mn_ptr = unsafe { host_alloc(mcxt, nt * size_of::<T>(), core::mem::align_of::<T>(), true) }
        .cast::<T>();
    // SAFETY: allocates zeroed `max[nt]` in `mcxt`.
    let mx_ptr = unsafe { host_alloc(mcxt, nt * size_of::<T>(), core::mem::align_of::<T>(), true) }
        .cast::<T>();
    if mn_ptr.is_null() || mx_ptr.is_null() {
        return None;
    }
    // SAFETY: `nn_ptr` has `nt` elements.
    let nns = unsafe { slice::from_raw_parts(nn_ptr, nt) };
    for pass in 0..2 {
        let dst = if pass != 0 { mx_ptr } else { mn_ptr };
        for (t, &nv) in nns.iter().enumerate() {
            if nv == 0 {
                continue;
            }
            let v = read_one(rd)?;
            // SAFETY: `t < nt`.
            unsafe { *dst.add(t) = v };
        }
    }
    Some((mn_ptr, mx_ptr))
}

type CheckCtx<'a> = (
    &'a SiftColSchema,
    &'a [SiftCPaggColC],
    &'a [u8],
    &'a [u8],
    SiftCPaggSpecC,
);

unsafe fn open_check_ctx<'a>(
    s: *const SiftColSchema,
    cols: *const SiftCPaggColC,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
    format: c_int,
) -> Option<CheckCtx<'a>> {
    if s.is_null() || cols.is_null() {
        return None;
    }
    // SAFETY: caller guarantees valid `s`, `cols`, `blob`, `eblob`.
    let sr = unsafe { &*s };
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `cols` holds `ncols` entries.
    let cslice = unsafe { slice::from_raw_parts(cols, ncols) };
    // SAFETY: `blob` and `eblob` hold `len` and `elen` readable bytes.
    let (cb, eb) = unsafe {
        (
            crate::f1::core::slice_or_empty(blob, len),
            crate::f1::core::slice_or_empty(eblob, elen),
        )
    };
    let spec = spec_of_blobs(sr, cb, eb, format)?;
    Some((sr, cslice, cb, eb, spec))
}

/// Rebuilds preagg blobs matching stored schema/dims/rollups (`sift_cpagg_cube_like`).
///
/// # Safety
/// All pointers must be valid per `src/col/f1/preagg/preagg.h`.
pub unsafe extern "C" fn sift_cpagg_cube_like(
    s: *const SiftColSchema,
    cols: *const SiftCPaggColC,
    nrows: u32,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
    format: c_int,
    out: *mut c_void,
    eout: *mut c_void,
) -> bool {
    if s.is_null() || cols.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s`, `cols`, `blob`, `eblob`.
    let Some((sr, cslice, cb, eb, spec)) =
        (unsafe { open_check_ctx(s, cols, blob, len, eblob, elen, format) })
    else {
        return false;
    };
    let (again, eagain) = build_cube_vecs(sr, &spec, cslice, nrows, 0, elen > 0 && !eout.is_null());
    if !again.is_empty() {
        // SAFETY: `out` is a valid `StringInfo`.
        let _ = unsafe { si_append(out, &again) };
    }
    if elen > 0 && !eout.is_null() && !eagain.is_empty() {
        // SAFETY: `eout` is a valid `StringInfo`.
        let _ = unsafe { si_append(eout, &eagain) };
    }
    let _ = (cb, eb);
    true
}

/// Verifies stored cube & element blobs byte-for-byte against unit columns (`sift_cpagg_check`).
///
/// # Safety
/// All pointers must be valid per `src/col/f1/preagg/preagg.h`.
pub unsafe extern "C" fn sift_cpagg_check(
    s: *const SiftColSchema,
    cols: *const SiftCPaggColC,
    nrows: u32,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
    format: c_int,
) -> bool {
    // SAFETY: caller guarantees valid `s`, `cols`, `blob`, `eblob`.
    let Some((sr, cslice, cb, eb, spec)) =
        (unsafe { open_check_ctx(s, cols, blob, len, eblob, elen, format) })
    else {
        return false;
    };
    let (again, eagain) = build_cube_vecs(sr, &spec, cslice, nrows, 0, elen > 0);
    again.as_slice() == cb && eagain.as_slice() == eb
}

/// Verifies stored exception blobs byte-for-byte (`sift_cpagg_check_excepts`).
///
/// # Safety
/// All pointers must be valid per `src/col/f1/preagg/preagg.h`.
pub unsafe extern "C" fn sift_cpagg_check_excepts(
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
    if xlen == 0 {
        return xelen == 0;
    }
    if xblob.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s`, `cols`, `blob`, `eblob`.
    let Some((sr, cslice, cb, eb, spec)) =
        (unsafe { open_check_ctx(s, cols, blob, len, eblob, elen, format) })
    else {
        return false;
    };
    // SAFETY: `xblob` and `xeblob` hold `xlen` and `xelen` readable bytes.
    let (xb, xeb) = unsafe {
        (
            crate::f1::core::slice_or_empty(xblob, xlen),
            crate::f1::core::slice_or_empty(xeblob, xelen),
        )
    };
    let mut rd = Rd::new(xb);
    let leaf = rd.get_u();
    if rd.bad || leaf >= (sr.ncols as u64) {
        return false;
    }
    match build_excepts_vecs(sr, &spec, cslice, eoff, nrows, leaf as i32, cb, eb) {
        Some((xa, xea)) => xa.as_slice() == xb && xea.as_slice() == xeb,
        None => false,
    }
}
