//! C-ABI FFI exports for Format 1 pre-aggregate cube decoding, census, and mirror
//! (`src/col/f1/preagg/preagg.h`), replacing `src/col/f1/preagg_read/preagg_read.c`.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;

use sift_abi::HostMemCtx;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::flip2_f1::pagg_types::{
    PAGG_MAX_TUPLES, PAGG_MEASLEN, PAGG_MINMAX, PAGG_NULLGROUP, Rd, SIFT_CAL_YEAR, SIFT_PAGG_CAL,
    SIFT_PAGG_CUBE_GROUPS, SIFT_PAGG_MAX_DIMS, SIFT_PAGG_MAX_MEAS, SIFT_PAGG_MAX_RDIMS,
    SIFT_PAGG_SPEC_DIMS, SiftCHistC, SiftCHistDimC, SiftCPaggCensusC, SiftCPaggSpecC,
    SiftCRollupNeedC, cal_type_inner, sift_cpagg_cal_key_ok,
};
use crate::flip2_f1::wide::SiftW128C;

/// Owned decoded measure for Rust-internal consumers (`pagg_super.rs`, `pagg_rollup_read.rs`).
pub(crate) struct OwnedMeas {
    pub(crate) leaf: i16,
    pub(crate) is_float: bool,
    pub(crate) nn: Vec<u32>,
    pub(crate) sum_i: Vec<i128>,
    pub(crate) min_i: Vec<i64>,
    pub(crate) max_i: Vec<i64>,
}

/// Owned decoded cube dimension for Rust-internal consumers (`pagg_super.rs`, `pagg_rollup_read.rs`).
pub(crate) struct OwnedHistDim {
    pub(crate) leaf: i32,
    pub(crate) has_null: bool,
    pub(crate) minmax: bool,
    pub(crate) key: Vec<i64>,
    pub(crate) count: Vec<u32>,
    pub(crate) meas: Vec<OwnedMeas>,
}

#[inline]
pub(crate) fn need_meas_idx(need: Option<&SiftCRollupNeedC>, leaf: i16) -> Option<usize> {
    let n = need?;
    (0..(n.nmeas as usize)).find(|&i| n.meas[i].leaf == leaf)
}

#[inline]
fn is_cal_dim(s: &SiftColSchema, l: u64) -> bool {
    let cal = SIFT_PAGG_CAL as u64;
    l >= cal
        && (l / cal) <= (SIFT_CAL_YEAR as u64)
        && (l % cal) < (s.ncols as u64)
        && cal_type_inner(s, (l % cal) as usize)
}

pub(crate) type DirEntries<'a> = (Vec<(i32, usize)>, &'a [u8]);

pub(crate) fn read_dir<'a>(
    s: &SiftColSchema,
    blob: &'a [u8],
    max: usize,
    cube: bool,
) -> Option<DirEntries<'a>> {
    let mut r = Rd::new(blob);
    let nd = usize::from(r.get_byte()?);
    if nd == 0 || nd > max {
        return None;
    }
    let mut entries = Vec::with_capacity(nd);
    let mut total = 0u64;
    for _ in 0..nd {
        let l = r.get_u();
        let n = r.get_u();
        let max_l = (s.ncols as u64) + u64::from(!cube);
        if r.bad || n == 0 || n > (blob.len() as u64) || (l >= max_l && !(cube && is_cal_dim(s, l)))
        {
            return None;
        }
        let lf = if l == (s.ncols as u64) { -1 } else { l as i32 };
        entries.push((lf, n as usize));
        total += n;
    }
    if (r.rem() as u64) != total {
        return None;
    }
    Some((entries, &blob[r.pos..]))
}

fn decode_dim_into(
    s: &SiftColSchema,
    body: &[u8],
    leaf: i32,
    mcxt: *mut HostMemCtx,
    need: Option<&SiftCRollupNeedC>,
    hd: *mut SiftCHistDimC,
) -> bool {
    // SAFETY: `hd` is writable; zero-initialize.
    unsafe { ptr::write_bytes(hd, 0, 1) };
    // SAFETY: `hd` is initialized.
    let hr = unsafe { &mut *hd };
    hr.leaf = leaf;
    let mut r = Rd::new(body);
    if r.rem() < 2 {
        return false;
    }
    let nm = usize::from(r.get_byte().unwrap_or(0));
    let ng = r.get_u() as usize;
    let Some(fl) = r.get_byte() else {
        return false;
    };
    if nm > SIFT_PAGG_MAX_MEAS
        || ng == 0
        || ng > (SIFT_PAGG_CUBE_GROUPS as usize)
        || (fl & !(PAGG_NULLGROUP | PAGG_MINMAX)) != 0
    {
        return false;
    }
    hr.ngroups = ng as u32;
    hr.has_null = (fl & PAGG_NULLGROUP) != 0;
    hr.minmax = (fl & PAGG_MINMAX) != 0;
    let mut stored = [0i16; SIFT_PAGG_MAX_MEAS];
    for slot in stored.iter_mut().take(nm) {
        let ml = r.get_u();
        if r.bad || ml >= (s.ncols as u64) {
            return false;
        }
        *slot = ml as i16;
    }
    // SAFETY: allocates `key[ng]` and `count[ng]` in `mcxt`.
    let key_ptr = unsafe { host_alloc(mcxt, ng * size_of::<i64>(), 8, true) }.cast::<i64>();
    // SAFETY: allocates `count[ng]` in `mcxt`.
    let cnt_ptr = unsafe { host_alloc(mcxt, ng * size_of::<u32>(), 4, false) }.cast::<u32>();
    if key_ptr.is_null() || cnt_ptr.is_null() {
        return false;
    }
    hr.key = key_ptr;
    hr.count = cnt_ptr;
    // SAFETY: allocated above with `ng` elements.
    let keys = unsafe { slice::from_raw_parts_mut(key_ptr, ng) };
    // SAFETY: allocated above with `ng` elements.
    let counts = unsafe { slice::from_raw_parts_mut(cnt_ptr, ng) };
    let nk = ng - usize::from(hr.has_null);
    for i in 0..nk {
        keys[i] = if i == 0 {
            r.get_zz()
        } else {
            (keys[i - 1] as u64).wrapping_add(r.get_u()) as i64
        };
    }
    if leaf >= SIFT_PAGG_CAL {
        // SAFETY: `leaf % SIFT_PAGG_CAL < s.ncols`.
        let ct = i32::from(unsafe { (*s.cols.add((leaf % SIFT_PAGG_CAL) as usize)).col_type });
        let gr = leaf / SIFT_PAGG_CAL;
        for i in 0..nk {
            if !sift_cpagg_cal_key_ok(ct, gr, keys[i]) || (i > 0 && keys[i] <= keys[i - 1]) {
                return false;
            }
        }
    }
    for slot in counts.iter_mut() {
        *slot = r.get_u() as u32;
    }
    for &ml in stored.iter().take(nm) {
        // SAFETY: `ml < s.ncols`.
        let store = unsafe { (*s.cols.add(ml as usize)).store };
        let fl_m = store == SIFT_COLS_F4 || store == SIFT_COLS_F8;
        let k = need_meas_idx(need, ml);
        let want = need.is_none() || k.is_some();
        let wantmm = match (need, k) {
            (None, _) => true,
            (Some(n), Some(ki)) => n.meas[ki].minmax,
            _ => false,
        };
        let mut nnz = 0u32;
        if !want {
            if hr.minmax && !fl_m {
                for _ in 0..ng {
                    if r.get_u() != 0 {
                        nnz += 1;
                    }
                }
            } else {
                r.skip_u(ng as u32);
            }
            if fl_m && !r.skip_f8(ng) {
                return false;
            }
            if !fl_m {
                r.skip_u((ng as u32) + if hr.minmax { 2 * nnz } else { 0 });
            }
            continue;
        }
        let m = hr.nmeas as usize;
        hr.meas[m] = ml;
        hr.nmeas += 1;
        // SAFETY: `mcxt` is valid for host allocation.
        let Some((nn_ptr, nnz_read)) = (unsafe { r.read_nn_array(mcxt, ng) }) else {
            return false;
        };
        hr.nn[m] = nn_ptr;
        // SAFETY: `nn_ptr` holds `ng` initialized entries from `read_nn_array`.
        let nns = unsafe { slice::from_raw_parts(nn_ptr, ng) };
        nnz = nnz_read;
        if fl_m {
            if r.rem() < ng * 8 {
                return false;
            }
            // SAFETY: allocates `sumf[ng]` in `mcxt`.
            let sf_ptr = unsafe { host_alloc(mcxt, ng * size_of::<f64>(), 8, false) }.cast::<f64>();
            if sf_ptr.is_null() {
                return false;
            }
            hr.sumf[m] = sf_ptr;
            // SAFETY: `r.rem() >= ng * 8` and `sf_ptr` has `ng * 8` writable bytes.
            unsafe {
                ptr::copy_nonoverlapping(r.data.as_ptr().add(r.pos), sf_ptr.cast::<u8>(), ng * 8)
            };
            r.pos += ng * 8;
            continue;
        }
        // SAFETY: allocates `sum[ng]` in `mcxt`.
        let sum_ptr =
            unsafe { host_alloc(mcxt, ng * size_of::<SiftW128C>(), 8, false) }.cast::<SiftW128C>();
        if sum_ptr.is_null() {
            return false;
        }
        hr.sum[m] = sum_ptr;
        // SAFETY: `sum_ptr` has `ng` writable elements.
        let sums = unsafe { slice::from_raw_parts_mut(sum_ptr, ng) };
        for slot in sums.iter_mut() {
            *slot = SiftW128C::from_i128(r.get_zz128());
        }
        if !hr.minmax {
            continue;
        }
        if !wantmm {
            r.skip_u(2 * nnz);
            continue;
        }
        // SAFETY: allocates zeroed `min[ng]` and `max[ng]` in `mcxt`.
        let mn_ptr = unsafe { host_alloc(mcxt, ng * size_of::<i64>(), 8, true) }.cast::<i64>();
        // SAFETY: allocates zeroed `max[ng]` in `mcxt`.
        let mx_ptr = unsafe { host_alloc(mcxt, ng * size_of::<i64>(), 8, true) }.cast::<i64>();
        if mn_ptr.is_null() || mx_ptr.is_null() {
            return false;
        }
        hr.min[m] = mn_ptr;
        hr.max[m] = mx_ptr;
        // SAFETY: `mn_ptr` and `mx_ptr` each hold `ng` writable i64s.
        let mins = unsafe { slice::from_raw_parts_mut(mn_ptr, ng) };
        // SAFETY: `mx_ptr` holds `ng` writable i64s.
        let maxs = unsafe { slice::from_raw_parts_mut(mx_ptr, ng) };
        for i in 0..ng {
            if nns[i] > 0 {
                mins[i] = r.get_zz();
            }
        }
        for i in 0..ng {
            if nns[i] > 0 {
                maxs[i] = r.get_zz();
            }
        }
        for i in 0..ng {
            if mins[i] > maxs[i] {
                return false;
            }
        }
    }
    !r.bad && r.pos == body.len()
}

pub(crate) fn decode_cube_owned(s: &SiftColSchema, blob: &[u8]) -> Option<Vec<OwnedHistDim>> {
    let (entries, mut p) = read_dir(s, blob, SIFT_PAGG_MAX_DIMS, true)?;
    let mut dims = Vec::with_capacity(entries.len());
    for (leaf, blen) in entries {
        let body = &p[..blen];
        p = &p[blen..];
        let mut r = Rd::new(body);
        if r.rem() < 2 {
            return None;
        }
        let nm = usize::from(r.get_byte()?);
        let ng = r.get_u() as usize;
        let fl = r.get_byte()?;
        if nm > SIFT_PAGG_MAX_MEAS
            || ng == 0
            || ng > (SIFT_PAGG_CUBE_GROUPS as usize)
            || (fl & !(PAGG_NULLGROUP | PAGG_MINMAX)) != 0
        {
            return None;
        }
        let has_null = (fl & PAGG_NULLGROUP) != 0;
        let minmax = (fl & PAGG_MINMAX) != 0;
        let mut mleaves = Vec::with_capacity(nm);
        for _ in 0..nm {
            let ml = r.get_u();
            if r.bad || ml >= (s.ncols as u64) {
                return None;
            }
            mleaves.push(ml as i16);
        }
        let mut key = vec![0i64; ng];
        let nk = ng - usize::from(has_null);
        for i in 0..nk {
            key[i] = if i == 0 {
                r.get_zz()
            } else {
                (key[i - 1] as u64).wrapping_add(r.get_u()) as i64
            };
        }
        if leaf >= SIFT_PAGG_CAL {
            // SAFETY: `leaf % SIFT_PAGG_CAL < s.ncols`.
            let ct = i32::from(unsafe { (*s.cols.add((leaf % SIFT_PAGG_CAL) as usize)).col_type });
            let gr = leaf / SIFT_PAGG_CAL;
            for i in 0..nk {
                if !sift_cpagg_cal_key_ok(ct, gr, key[i]) || (i > 0 && key[i] <= key[i - 1]) {
                    return None;
                }
            }
        }
        let mut count = Vec::with_capacity(ng);
        for _ in 0..ng {
            count.push(r.get_u() as u32);
        }
        let mut meas = Vec::with_capacity(nm);
        for ml in mleaves {
            // SAFETY: `ml < s.ncols`.
            let store = unsafe { (*s.cols.add(ml as usize)).store };
            let is_float = store == SIFT_COLS_F4 || store == SIFT_COLS_F8;
            let mut nn = Vec::with_capacity(ng);
            for _ in 0..ng {
                nn.push(r.get_u() as u32);
            }
            if is_float {
                if !r.skip_f8(ng) {
                    return None;
                }
                meas.push(OwnedMeas {
                    leaf: ml,
                    is_float: true,
                    nn,
                    sum_i: Vec::new(),
                    min_i: Vec::new(),
                    max_i: Vec::new(),
                });
            } else {
                let mut sum_i = Vec::with_capacity(ng);
                for _ in 0..ng {
                    sum_i.push(r.get_zz128());
                }
                let mut min_i = Vec::new();
                let mut max_i = Vec::new();
                if minmax {
                    min_i.resize(ng, 0);
                    max_i.resize(ng, 0);
                    for i in 0..ng {
                        if nn[i] > 0 {
                            min_i[i] = r.get_zz();
                        }
                    }
                    for i in 0..ng {
                        if nn[i] > 0 {
                            max_i[i] = r.get_zz();
                        }
                    }
                    for i in 0..ng {
                        if min_i[i] > max_i[i] {
                            return None;
                        }
                    }
                }
                meas.push(OwnedMeas {
                    leaf: ml,
                    is_float: false,
                    nn,
                    sum_i,
                    min_i,
                    max_i,
                });
            }
        }
        if r.bad || r.pos != body.len() {
            return None;
        }
        dims.push(OwnedHistDim {
            leaf,
            has_null,
            minmax,
            key,
            count,
            meas,
        });
    }
    Some(dims)
}

/// Decodes a complete cube blob into `h` with arrays allocated in `mcxt` (`sift_cpagg_decode`).
///
/// # Safety
/// `s`, `blob[0..len]`, `mcxt`, and `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_decode(
    s: *const SiftColSchema,
    blob: *const u8,
    len: u32,
    mcxt: *mut HostMemCtx,
    h: *mut SiftCHistC,
) -> bool {
    if s.is_null() || h.is_null() {
        return false;
    }
    // SAFETY: `h` is writable; zero-initialize.
    unsafe { ptr::write_bytes(h, 0, 1) };
    if blob.is_null() || len == 0 {
        return false;
    }
    // SAFETY: caller guarantees valid `s` and `blob[0..len]`.
    let sr = unsafe { &*s };
    // SAFETY: `blob` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(blob, len as usize) };
    let Some((entries, mut p)) = read_dir(sr, raw, SIFT_PAGG_MAX_DIMS, true) else {
        return false;
    };
    // SAFETY: `h` is initialized.
    let hr = unsafe { &mut *h };
    for (d, (leaf, blen)) in entries.iter().enumerate() {
        if !decode_dim_into(sr, &p[..*blen], *leaf, mcxt, None, &raw mut hr.dim[d]) {
            return false;
        }
        p = &p[*blen..];
    }
    hr.ndims = entries.len() as c_int;
    true
}

/// Decodes one dimension `leaf` from a cube blob (`sift_cpagg_decode_dim`).
///
/// # Safety
/// `s`, `blob[0..len]`, `mcxt`, optional `need`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_decode_dim(
    s: *const SiftColSchema,
    blob: *const u8,
    len: u32,
    mcxt: *mut HostMemCtx,
    leaf: c_int,
    need: *const SiftCRollupNeedC,
    out: *mut SiftCHistDimC,
) -> c_int {
    if s.is_null() || blob.is_null() || len == 0 || out.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees valid `s` and `blob[0..len]`.
    let sr = unsafe { &*s };
    // SAFETY: `blob` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(blob, len as usize) };
    let Some((entries, mut p)) = read_dir(sr, raw, SIFT_PAGG_MAX_DIMS, true) else {
        return -1;
    };
    // SAFETY: `need` is null or valid.
    let need_ref = unsafe { need.as_ref() };
    for (lf, blen) in entries {
        if lf == leaf
            || (leaf >= SIFT_PAGG_CAL
                && lf >= SIFT_PAGG_CAL
                && lf % SIFT_PAGG_CAL == leaf % SIFT_PAGG_CAL)
        {
            return if decode_dim_into(sr, &p[..blen], lf, mcxt, need_ref, out) {
                1
            } else {
                -1
            };
        }
        p = &p[blen..];
    }
    0
}

/// Locates rollup for `group` inside element blob `eblob` (`sift_cpagg_elem_cube`).
///
/// # Safety
/// `s`, `eblob[0..elen]`, and `len_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_elem_cube(
    s: *const SiftColSchema,
    eblob: *const u8,
    elen: u32,
    group: c_int,
    len_out: *mut u32,
) -> *const u8 {
    if len_out.is_null() {
        return ptr::null();
    }
    // SAFETY: `len_out` is writable.
    unsafe { *len_out = 0 };
    if s.is_null() || eblob.is_null() || elen == 0 {
        // SAFETY: `len_out` is writable.
        unsafe { *len_out = u32::MAX };
        return ptr::null();
    }
    // SAFETY: caller guarantees valid `s` and `eblob[0..elen]`.
    let sr = unsafe { &*s };
    // SAFETY: `eblob` holds `elen` readable bytes.
    let raw = unsafe { slice::from_raw_parts(eblob, elen as usize) };
    let Some((entries, mut p)) = read_dir(sr, raw, SIFT_PAGG_SPEC_DIMS, false) else {
        // SAFETY: `len_out` is writable.
        unsafe { *len_out = u32::MAX };
        return ptr::null();
    };
    for (lf, blen) in entries {
        if lf == group {
            // SAFETY: `len_out` is writable.
            unsafe { *len_out = blen as u32 };
            return p.as_ptr();
        }
        p = &p[blen..];
    }
    ptr::null()
}

fn peek_dim(s: &SiftColSchema, p: &[u8]) -> Option<(u8, Vec<i16>)> {
    if p.len() < 3 {
        return None;
    }
    let mut r = Rd::new(p);
    let nmeas = usize::from(r.get_byte()?);
    let ng = r.get_u();
    let fl = r.get_byte()?;
    if r.bad || nmeas > SIFT_PAGG_MAX_MEAS || ng == 0 || ng > u64::from(SIFT_PAGG_CUBE_GROUPS) {
        return None;
    }
    let mut meas = Vec::with_capacity(nmeas);
    for _ in 0..nmeas {
        let l = r.get_u();
        if r.bad || l >= (s.ncols as u64) {
            return None;
        }
        meas.push(l as i16);
    }
    Some((fl, meas))
}

fn peek_rollup(s: &SiftColSchema, p: &[u8]) -> Option<(Vec<i16>, Vec<i16>)> {
    if p.len() < 3 {
        return None;
    }
    let mut r = Rd::new(p);
    let nd = usize::from(r.get_byte()?);
    let nm = usize::from(r.get_byte()? & !PAGG_MEASLEN);
    let nt = r.get_u();
    if nd == 0
        || nd > SIFT_PAGG_MAX_RDIMS
        || nm > SIFT_PAGG_MAX_MEAS
        || nt == 0
        || nt > u64::from(PAGG_MAX_TUPLES)
    {
        return None;
    }
    let mut dims = Vec::with_capacity(nd);
    let mut meas = Vec::with_capacity(nm);
    for j in 0..(nd + nm) {
        let l = r.get_u();
        if r.bad || l >= (s.ncols as u64) {
            return None;
        }
        if j < nd {
            dims.push(l as i16);
        } else {
            meas.push(l as i16);
        }
    }
    Some((dims, meas))
}

pub(crate) fn mirror_inner(
    s: &SiftColSchema,
    spec: &SiftCPaggSpecC,
    blob: &[u8],
    eblob: &[u8],
) -> Option<SiftCPaggSpecC> {
    let mut out = *spec;
    out.ndims = 0;
    out.nrollups = 0;
    out.fixed = true;
    out.rfixed = true;
    out.minmax = false;
    out.permille = 0;
    if !blob.is_empty() {
        let (entries, mut p) = read_dir(s, blob, SIFT_PAGG_MAX_DIMS, true)?;
        for (lf, blen) in entries {
            let mut k = 0usize;
            while k < (spec.ndims as usize) {
                let dm = &spec.dim[k];
                let hit = if dm.cal {
                    lf >= SIFT_PAGG_CAL && (lf % SIFT_PAGG_CAL) == i32::from(dm.leaf)
                } else {
                    i32::from(dm.leaf) == lf
                };
                if hit {
                    break;
                }
                k += 1;
            }
            if k == (spec.ndims as usize) {
                return None;
            }
            let (_, meas) = peek_dim(s, &p[..blen])?;
            p = &p[blen..];
            let idx = out.ndims as usize;
            out.ndims += 1;
            let to = &mut out.dim[idx];
            *to = spec.dim[k];
            to.grain = if spec.dim[k].cal {
                (lf / SIFT_PAGG_CAL) as u8
            } else {
                0
            };
            to.nmeas = meas.len() as u8;
            for (i, &m) in meas.iter().enumerate() {
                to.meas[i] = m;
            }
        }
    }
    if !eblob.is_empty() {
        let (entries, mut p) = read_dir(s, eblob, SIFT_PAGG_SPEC_DIMS, false)?;
        for (lf, blen) in entries {
            let k =
                (0..(spec.nrollups as usize)).find(|&i| i32::from(spec.rollup[i].list) == lf)?;
            let (dims, meas) = peek_rollup(s, &p[..blen])?;
            p = &p[blen..];
            let idx = out.nrollups as usize;
            out.nrollups += 1;
            let to = &mut out.rollup[idx];
            *to = spec.rollup[k];
            to.ndims = dims.len() as u8;
            for (i, &d) in dims.iter().enumerate() {
                to.dim[i] = d;
            }
            to.nmeas = meas.len() as u8;
            for (i, &m) in meas.iter().enumerate() {
                to.meas[i] = m;
            }
        }
    }
    Some(out)
}

fn leaves_within(have: &[i16], spec: &[i16], exact: bool) -> bool {
    if exact && have.len() != spec.len() {
        return false;
    }
    have.iter().all(|h| spec.contains(h))
}

/// Accumulates census counts for one unit's stored preagg blobs (`sift_cpagg_census`).
///
/// # Safety
/// `s`, `spec`, `c`, and byte slices must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_census(
    s: *const SiftColSchema,
    spec: *const SiftCPaggSpecC,
    minmax: bool,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
    c: *mut SiftCPaggCensusC,
) {
    if s.is_null() || spec.is_null() || c.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid pointers.
    let (sr, sp, cr) = unsafe { (&*s, &*spec, &mut *c) };
    let mut odd = false;
    cr.units += 1;
    if len > 0 && !blob.is_null() {
        // SAFETY: `blob` holds `len` readable bytes.
        let raw = unsafe { slice::from_raw_parts(blob, len as usize) };
        match read_dir(sr, raw, SIFT_PAGG_MAX_DIMS, true) {
            None => odd = true,
            Some((entries, mut p)) => {
                for (lf, blen) in entries {
                    let body = &p[..blen];
                    p = &p[blen..];
                    let k = (0..(sp.ndims as usize)).find(|&i| {
                        let dm = &sp.dim[i];
                        if dm.cal {
                            lf >= SIFT_PAGG_CAL && (lf % SIFT_PAGG_CAL) == i32::from(dm.leaf)
                        } else {
                            i32::from(dm.leaf) == lf
                        }
                    });
                    let (Some(ki), Some((fl, meas))) = (k, peek_dim(sr, body)) else {
                        odd = true;
                        continue;
                    };
                    cr.dim[ki] += 1;
                    let has_mm = (fl & PAGG_MINMAX) != 0;
                    if has_mm {
                        cr.mm[ki] += 1;
                    }
                    let sm = &sp.dim[ki].meas[..sp.dim[ki].nmeas as usize];
                    if has_mm != minmax || !leaves_within(&meas, sm, sp.fixed) {
                        odd = true;
                    }
                }
            }
        }
    }
    if elen > 0 && !eblob.is_null() {
        // SAFETY: `eblob` holds `elen` readable bytes.
        let raw = unsafe { slice::from_raw_parts(eblob, elen as usize) };
        match read_dir(sr, raw, SIFT_PAGG_SPEC_DIMS, false) {
            None => odd = true,
            Some((entries, mut p)) => {
                for (lf, blen) in entries {
                    let body = &p[..blen];
                    p = &p[blen..];
                    let k =
                        (0..(sp.nrollups as usize)).find(|&i| i32::from(sp.rollup[i].list) == lf);
                    let (Some(ki), Some((dims, meas))) = (k, peek_rollup(sr, body)) else {
                        odd = true;
                        continue;
                    };
                    cr.roll[ki] += 1;
                    let ru = &sp.rollup[ki];
                    if !leaves_within(
                        &dims,
                        &ru.dim[..ru.ndims as usize],
                        sp.rfixed || ru.list < 0,
                    ) || !leaves_within(&meas, &ru.meas[..ru.nmeas as usize], false)
                    {
                        odd = true;
                    }
                }
            }
        }
    }
    if odd {
        cr.odd += 1;
    }
}

/// Returns measure slot index for leaf `m` in `d`, or `-1` (`sift_cpagg_meas_slot`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_meas_slot(d: *const SiftCHistDimC, m: c_int) -> c_int {
    if d.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &*d };
    for i in 0..(dr.nmeas as usize) {
        if i32::from(dr.meas[i]) == m {
            return i as c_int;
        }
    }
    -1
}
