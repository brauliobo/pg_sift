use crate::col::api::{SiftColDef, SiftColSchema};
use crate::col::runs::SiftCPaggColC;
use crate::col::setsum::bit_test;
use crate::host_helpers::{host_alloc, le_i64, si_append};
use core::ffi::c_int;
use core::ptr;
use sift_abi::bytes::u64_at;
use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_NUMERIC,
    SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
pub use sift_f1_store::f1_preagg::SIFT_PAGG_MAX_MEAS;
use sift_host::SiftError;
pub use sift_pg_base::abi::consts::SIFT_COL_MAX_COLS;
use sift_pg_base::c::{sift_host_alloc, sift_host_realloc};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub use sift_pg_col::host::types::{SIFT_KTAB_MEAS, SiftCHistDimC, SiftW128C};
use sift_shred::hash::sift_fib64;
const SIFT_KTAB_MAX_GROUPS: u32 = 16384;
const SIFT_KTAB_PERMILLE: usize = 30;
const KT_NONE: u32 = u32::MAX;
/// Prefix of `SiftCPaggSpec` in `src/col/f1/portable.h` covering fields read/written
/// by `sift_ktab_spec` and `sift_cset_keys_parse`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCPaggSpecHeadC {
    pub lean: bool,
    pub unordered: bool,
    pub off: bool,
    pub fixed: bool,
    pub rfixed: bool,
    pub skipped: *mut core::ffi::c_char,
    pub measlen: bool,
    pub cal_all: bool,
    pub table: bool,
    pub key_table: bool,
    pub minmax: bool,
    pub set: [bool; SIFT_COL_MAX_COLS],
    pub ktn: [u8; SIFT_COL_MAX_COLS],
    pub ktm: [[i16; SIFT_KTAB_MEAS]; SIFT_COL_MAX_COLS],
    pub keyauto: bool,
    pub super_fan: u16,
    pub cal_groups: u32,
    pub dsets: [bool; SIFT_COL_MAX_COLS],
    pub lookup: [bool; SIFT_COL_MAX_COLS],
    pub dict_hash: bool,
    pub lookup_pct: u8,
    pub pres: [bool; SIFT_COL_MAX_COLS],
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct KtMeas {
    nn: u32,
    pad: u32,
    mn: i64,
    mx: i64,
    sum: [u64; 2],
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct KtGroup {
    key: i64,
    cnt: u32,
    pad: u32,
    m: [KtMeas; SIFT_KTAB_MEAS],
}
#[derive(Copy, Clone, Debug, Default)]
struct KtHdr {
    leaf: u32,
    ng: u32,
    nm: u16,
    nullg: u16,
    meas: [i16; SIFT_KTAB_MEAS],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct KtLeaf {
    leaf: c_int,
    dead: bool,
    nm: c_int,
    meas: [i16; SIFT_KTAB_MEAS],
    ng: u32,
    cap: u32,
    hsize: u32,
    nullg: u32,
    hg: *mut u32,
    grp: *mut KtGroup,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftCKtab {
    s: *const SiftColSchema,
    cx: *mut HostMemCtx,
    nleaf: c_int,
    leaf: *mut KtLeaf,
    meas_ok: [bool; SIFT_COL_MAX_COLS],
}
#[inline]
const fn kt_rec_size(nm: usize) -> usize {
    16 + nm * 40
}
#[inline]
const fn blob_size(ng: u32, nm: usize) -> usize {
    16 + (ng as usize) * kt_rec_size(nm)
}
#[inline]
fn meas_leaf(d: &SiftColDef) -> bool {
    d.parent < 0
        && d.kind == SIFT_COLK_SCALAR
        && d.store == SIFT_COLS_INT
        && matches!(
            d.col_type,
            SIFT_COLT_INT2
                | SIFT_COLT_INT4
                | SIFT_COLT_INT8
                | SIFT_COLT_NUMERIC
                | SIFT_COLT_DATE
                | SIFT_COLT_TIMESTAMP
                | SIFT_COLT_TIMESTAMPTZ
        )
}
#[inline]
const fn meas_rank(d: &SiftColDef) -> c_int {
    if d.col_type == SIFT_COLT_NUMERIC {
        0
    } else if matches!(d.col_type, SIFT_COLT_DATE | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ) {
        1
    } else if d.col_type == SIFT_COLT_INT8 {
        2
    } else if d.col_type == SIFT_COLT_INT4 {
        3
    } else {
        4
    }
}
fn ktab_measures(s: &SiftColSchema, c: usize, meas: &mut [i16; SIFT_KTAB_MEAS]) -> c_int {
    let cols = s.cols();
    let mut n = 0usize;
    for rank in 0..=4 {
        for (m, col) in cols.iter().enumerate() {
            if n >= SIFT_KTAB_MEAS {
                break;
            }
            if m != c && meas_leaf(col) && meas_rank(col) == rank {
                meas[n] = m as i16;
                n += 1;
            }
        }
    }
    n as i32
}
#[inline]
fn slot_of(k: i64, mask: u32) -> u32 {
    ((sift_fib64(k as u64) >> 40) as u32) & mask
}
#[inline]
unsafe fn usable(c: &SiftCPaggColC, nrows: u32) -> bool {
    c.ready && c.n == nrows && unsafe { opt_slice(c.ovf, (nrows as usize).div_ceil(64)) }.iter().all(|&w| w == 0)
}
unsafe fn resize<T>(cx: &HostMemCtx, old: *mut T, count: usize) -> Result<*mut T, SiftError> {
    let mut err = SiftErrBuf::default();
    let bytes = count * size_of::<T>();
    let p = unsafe {
        if old.is_null() {
            sift_host_alloc(cx.as_ptr(), ptr::null_mut(), bytes, align_of::<T>(), true, &mut err)
        } else {
            sift_host_realloc(old.cast(), ptr::null_mut(), bytes, &mut err)
        }
    };
    if p.is_null() {
        return Err(sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(err.status), &err));
    }
    Ok(p.cast())
}
unsafe fn grow_leaf(cx: &HostMemCtx, l: &mut KtLeaf) -> Result<(), SiftError> {
    unsafe {
        let new_cap = if l.cap > 0 { l.cap * 2 } else { 256 };
        let hsize = 2 * new_cap;
        l.grp = resize(cx, l.grp, new_cap as usize)?;
        l.hg = resize(cx, l.hg, hsize as usize)?;
        sift_pg_base::zero::zero_slice(l.grp.add(l.cap as usize), (new_cap - l.cap) as usize);
        sift_pg_base::zero::fill_bytes(l.hg, u8::MAX, hsize as usize);
        l.cap = new_cap;
        l.hsize = hsize;
        let hg_slice = sift_pg_base::guard::opt_slice_mut(l.hg, hsize as usize);
        let grps = opt_slice(l.grp, l.ng as usize);
        let mask = l.hsize - 1;
        for (g_idx, grp) in grps.iter().enumerate() {
            let g = g_idx as u32;
            if g != l.nullg {
                let mut h = slot_of(grp.key, mask);
                while hg_slice[h as usize] != KT_NONE {
                    h = (h + 1) & mask;
                }
                hg_slice[h as usize] = g;
            }
        }
        Ok(())
    }
}
unsafe fn add_group(cx: &HostMemCtx, l: &mut KtLeaf) -> Result<u32, SiftError> {
    if l.ng == SIFT_KTAB_MAX_GROUPS {
        return Ok(KT_NONE);
    }
    if l.ng == l.cap {
        unsafe { grow_leaf(cx, l)? };
    }
    let g = l.ng;
    l.ng += 1;
    Ok(g)
}
unsafe fn group_of<'a>(
    cx: &HostMemCtx,
    l: &'a mut KtLeaf,
    isnull: bool,
    k: i64,
) -> Result<Option<&'a mut KtGroup>, SiftError> {
    unsafe {
        if isnull {
            if l.nullg == KT_NONE {
                l.nullg = add_group(cx, l)?;
                if l.nullg == KT_NONE {
                    return Ok(None);
                }
            }
            return Ok(sift_pg_base::guard::opt_slice_mut(l.grp, l.cap as usize).get_mut(l.nullg as usize));
        }
        let mut mask = l.hsize - 1;
        let mut h = slot_of(k, mask);
        {
            let hg = opt_slice(l.hg, l.hsize as usize);
            let grps = opt_slice(l.grp, l.cap as usize);
            loop {
                let slot = hg[h as usize];
                if slot == KT_NONE {
                    break;
                }
                if grps[slot as usize].key == k {
                    return Ok(sift_pg_base::guard::opt_slice_mut(l.grp, l.cap as usize).get_mut(slot as usize));
                }
                h = (h + 1) & mask;
            }
        }
        let g = add_group(cx, l)?;
        if g == KT_NONE {
            return Ok(None);
        }
        let hg = sift_pg_base::guard::opt_slice_mut(l.hg, l.hsize as usize);
        let grps = sift_pg_base::guard::opt_slice_mut(l.grp, l.cap as usize);
        grps[g as usize].key = k;
        mask = l.hsize - 1;
        h = slot_of(k, mask);
        while hg[h as usize] != KT_NONE {
            h = (h + 1) & mask;
        }
        hg[h as usize] = g;
        Ok(grps.get_mut(g as usize))
    }
}
fn live_meas(t: &SiftCKtab, l: &KtLeaf) -> c_int {
    l.meas[..l.nm.max(0) as usize].iter().take_while(|&&m| t.meas_ok[m as usize]).count() as c_int
}
fn encode_leaf_blob(l: &KtLeaf, nm: c_int) -> Vec<u8> {
    unsafe {
        let nm_us = nm as usize;
        let grps = opt_slice(l.grp, l.ng as usize);
        let mut sorted: Vec<KtGroup> = Vec::with_capacity(grps.len());
        for (g_idx, &grp) in grps.iter().enumerate() {
            if g_idx as u32 != l.nullg {
                sorted.push(grp);
            }
        }
        sift_host::sort::sort_unstable_by_key(&mut sorted[..], |g| g.key);
        if l.nullg != KT_NONE {
            sorted.push(grps[l.nullg as usize]);
        }
        let mut out = Vec::with_capacity(blob_size(l.ng, nm_us));
        out.extend_from_slice(&(l.leaf as u32).to_le_bytes());
        out.extend_from_slice(&l.ng.to_le_bytes());
        out.extend_from_slice(&(nm as u16).to_le_bytes());
        let nullg_flag: u16 = if l.nullg != KT_NONE { 1 } else { 0 };
        out.extend_from_slice(&nullg_flag.to_le_bytes());
        for m_idx in 0..SIFT_KTAB_MEAS {
            let mv = if m_idx < nm_us { l.meas[m_idx] } else { 0 };
            out.extend_from_slice(&mv.to_le_bytes());
        }
        for g in &sorted {
            out.extend_from_slice(&g.key.to_le_bytes());
            out.extend_from_slice(&g.cnt.to_le_bytes());
            out.extend_from_slice(&g.pad.to_le_bytes());
            for m in g.m.iter().take(nm_us) {
                out.extend_from_slice(&m.nn.to_le_bytes());
                out.extend_from_slice(&m.pad.to_le_bytes());
                out.extend_from_slice(&m.mn.to_le_bytes());
                out.extend_from_slice(&m.mx.to_le_bytes());
                out.extend_from_slice(&m.sum[0].to_le_bytes());
                out.extend_from_slice(&m.sum[1].to_le_bytes());
            }
        }
        out
    }
}
pub fn sift_ktab_spec(sr: &SiftColSchema, sp: &mut SiftCPaggSpecHeadC) {
    for (c, col) in sr.cols().iter().take(SIFT_COL_MAX_COLS).enumerate() {
        if sp.key_table && sp.set[c] && meas_leaf(col) {
            sp.ktn[c] = ktab_measures(sr, c, &mut sp.ktm[c]) as u8;
        } else {
            sp.ktn[c] = 0;
        }
    }
}
pub unsafe fn sift_ktab_begin<'a>(
    sr: &'a SiftColSchema,
    key: &[bool; SIFT_COL_MAX_COLS],
    mcxt: &'a HostMemCtx,
) -> Result<Option<&'a mut SiftCKtab>, SiftError> {
    unsafe {
        let ncols = sr.ncols().min(SIFT_COL_MAX_COLS);
        if !sr.cols().iter().zip(key).take(ncols).any(|(col, &on)| on && meas_leaf(col)) {
            return Ok(None);
        }
        let t_ptr = resize::<SiftCKtab>(mcxt, ptr::null_mut(), 1)?;
        let leaves = resize::<KtLeaf>(mcxt, ptr::null_mut(), ncols)?;
        let t = &mut *t_ptr;
        t.s = sr;
        t.cx = mcxt.as_ptr();
        t.leaf = leaves;
        t.nleaf = 0;
        let leaves_slice = sift_pg_base::guard::opt_slice_mut(leaves, ncols);
        for (c, (col, &on)) in sr.cols().iter().zip(key).take(ncols).enumerate() {
            t.meas_ok[c] = true;
            if !on || !meas_leaf(col) {
                continue;
            }
            let l = &mut leaves_slice[t.nleaf as usize];
            l.leaf = c as i32;
            l.nullg = KT_NONE;
            l.nm = ktab_measures(sr, c, &mut l.meas);
            grow_leaf(mcxt, l)?;
            t.nleaf += 1;
        }
        Ok(Some(t))
    }
}
pub unsafe fn sift_ktab_add(tr: &mut SiftCKtab, cols_in: &[SiftCPaggColC], nrows: u32) -> Result<(), SiftError> {
    unsafe {
        let sr = &*tr.s;
        let ncols = sr.ncols().min(SIFT_COL_MAX_COLS);
        let col_defs = &sr.cols()[..ncols];
        for (m, (col_def, col_in)) in col_defs.iter().zip(cols_in).enumerate() {
            if tr.meas_ok[m] && meas_leaf(col_def) && !usable(col_in, nrows) {
                tr.meas_ok[m] = false;
            }
        }
        let leaves = sift_pg_base::guard::opt_slice_mut(tr.leaf, tr.nleaf.max(0) as usize);
        for l in leaves {
            let kc = &cols_in[l.leaf as usize];
            let nm = live_meas(tr, l);
            l.dead = l.dead || !usable(kc, nrows);
            if l.dead {
                continue;
            }
            let kc_keys = opt_slice(kc.key, nrows as usize);
            let meas = l.meas;
            for (r_idx, &key) in kc_keys.iter().enumerate() {
                let r = r_idx as u32;
                let isnull = bit_test(kc.nulls, r);
                let Some(g) = group_of(&*tr.cx, l, isnull, key)? else {
                    l.dead = true;
                    break;
                };
                g.cnt += 1;
                for j in 0..(nm as usize) {
                    let mc = &cols_in[meas[j] as usize];
                    if bit_test(mc.nulls, r) {
                        continue;
                    }
                    let v = opt_slice(mc.key, nrows as usize)[r_idx];
                    let x = &mut g.m[j];
                    let lo = x.sum[0];
                    x.sum[0] = lo.wrapping_add(v as u64);
                    let carry = u64::from(x.sum[0] < lo);
                    x.sum[1] = x.sum[1].wrapping_add((v >> 63) as u64).wrapping_add(carry);
                    if x.nn == 0 {
                        x.mn = v;
                        x.mx = v;
                    } else {
                        x.mn = x.mn.min(v);
                        x.mx = x.mx.max(v);
                    }
                    x.nn += 1;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_ktab_finish(
    tr: &SiftCKtab,
    bytes: usize,
    out: &mut sift_pg_sys::pg::StringInfoData,
) -> Result<(), SiftError> {
    unsafe {
        let mut budget = (bytes / 1000) * SIFT_KTAB_PERMILLE;
        for l in sift_pg_base::guard::opt_slice(tr.leaf, tr.nleaf.max(0) as usize) {
            let mut nm = live_meas(tr, l);
            if l.dead || l.ng == 0 {
                continue;
            }
            while nm > 0 && blob_size(l.ng, nm as usize) > budget {
                nm -= 1;
            }
            let sz = blob_size(l.ng, nm as usize);
            if sz > budget {
                continue;
            }
            budget -= sz;
            let blob = encode_leaf_blob(l, nm);
            si_append(out, &blob)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_ktab_decode(sr: &SiftColSchema, bytes: &[u8], cx: &HostMemCtx, dim: &mut SiftCHistDimC) -> u32 {
    unsafe {
        if bytes.len() < 16 {
            return 0;
        }
        let h = KtHdr {
            leaf: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            ng: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            nm: u16::from_le_bytes([bytes[8], bytes[9]]),
            nullg: u16::from_le_bytes([bytes[10], bytes[11]]),
            meas: [i16::from_le_bytes([bytes[12], bytes[13]]), i16::from_le_bytes([bytes[14], bytes[15]])],
        };
        let nm = usize::from(h.nm);
        if h.ng == 0
            || h.ng > SIFT_KTAB_MAX_GROUPS
            || nm > SIFT_KTAB_MEAS
            || h.nullg > 1
            || h.leaf >= (sr.ncols() as u32)
        {
            return 0;
        }
        let col_defs = sr.cols();
        if !meas_leaf(&col_defs[h.leaf as usize]) {
            return 0;
        }
        let size = blob_size(h.ng, nm);
        if size > bytes.len() {
            return 0;
        }
        for m in 0..SIFT_KTAB_MEAS {
            if m < nm {
                let ml = h.meas[m];
                if ml < 0 || i32::from(ml) >= sr.ncols_raw() {
                    return 0;
                }
                if !meas_leaf(&col_defs[ml as usize]) {
                    return 0;
                }
            } else if h.meas[m] != 0 {
                return 0;
            }
        }
        *dim = FromZeros::new_zeroed();
        dim.leaf = h.leaf as i32;
        dim.ngroups = h.ng;
        dim.has_null = h.nullg != 0;
        dim.minmax = true;
        dim.nmeas = nm as i32;
        let ng_us = h.ng as usize;
        dim.key = host_alloc(cx.as_ptr(), ng_us * 8, 8, false).cast::<i64>();
        dim.count = host_alloc(cx.as_ptr(), ng_us * 4, 4, false).cast::<u32>();
        if dim.key.is_null() || dim.count.is_null() {
            return 0;
        }
        for m in 0..nm {
            dim.meas[m] = h.meas[m];
            dim.nn[m] = host_alloc(cx.as_ptr(), ng_us * 4, 4, false).cast::<u32>();
            dim.sum[m] = host_alloc(cx.as_ptr(), ng_us * 16, 8, false).cast::<SiftW128C>();
            dim.min[m] = host_alloc(cx.as_ptr(), ng_us * 8, 8, false).cast::<i64>();
            dim.max[m] = host_alloc(cx.as_ptr(), ng_us * 8, 8, false).cast::<i64>();
            if dim.nn[m].is_null() || dim.sum[m].is_null() || dim.min[m].is_null() || dim.max[m].is_null() {
                return 0;
            }
        }
        let dim_keys = sift_pg_base::guard::opt_slice_mut(dim.key, ng_us);
        let dim_counts = sift_pg_base::guard::opt_slice_mut(dim.count, ng_us);
        let rec_sz = kt_rec_size(nm);
        for i in 0..ng_us {
            let off = 16 + i * rec_sz;
            let rec = &bytes[off..off + rec_sz];
            let gkey = i64::from_le_bytes([rec[0], rec[1], rec[2], rec[3], rec[4], rec[5], rec[6], rec[7]]);
            let gcnt = u32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
            let gpad = u32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]);
            dim_keys[i] = gkey;
            dim_counts[i] = gcnt;
            if gpad != 0 || (h.nullg != 0 && i == ng_us - 1 && gkey != 0) {
                return 0;
            }
            for m in 0..nm {
                let mo = 16 + m * 40;
                let km = &rec[mo..mo + 40];
                let nn = u32::from_le_bytes([km[0], km[1], km[2], km[3]]);
                let pad = u32::from_le_bytes([km[4], km[5], km[6], km[7]]);
                if pad != 0 {
                    return 0;
                }
                let mn = le_i64(km, 8);
                let mx = le_i64(km, 16);
                let sum_lo = u64_at(km, 24);
                let sum_hi = u64_at(km, 32);
                sift_pg_base::guard::opt_slice_mut(dim.nn[m], ng_us)[i] = nn;
                sift_pg_base::guard::opt_slice_mut(dim.sum[m], ng_us)[i] = SiftW128C { lo: sum_lo, hi: sum_hi as i64 };
                sift_pg_base::guard::opt_slice_mut(dim.min[m], ng_us)[i] = mn;
                sift_pg_base::guard::opt_slice_mut(dim.max[m], ng_us)[i] = mx;
            }
            if i > 0 && i + usize::from(h.nullg) < ng_us && gkey <= dim_keys[i - 1] {
                return 0;
            }
        }
        size as u32
    }
}
pub unsafe fn sift_ktab_check(tr: Option<&SiftCKtab>, dr: Option<&SiftCHistDimC>) -> bool {
    unsafe {
        let (Some(tr), Some(dr)) = (tr, dr) else {
            return false;
        };
        let leaves = opt_slice(tr.leaf, tr.nleaf.max(0) as usize);
        let Some(l) = leaves.iter().find(|l| l.leaf == dr.leaf) else {
            return false;
        };
        if l.dead || dr.nmeas < 0 || dr.nmeas > live_meas(tr, l) {
            return false;
        }
        let blob = encode_leaf_blob(l, dr.nmeas);
        let mut er: SiftCHistDimC = FromZeros::new_zeroed();
        let used = sift_ktab_decode(&*tr.s, &blob, &*tr.cx, &mut er);
        if used as usize != blob.len() {
            return false;
        }
        if er.ngroups != dr.ngroups || er.has_null != dr.has_null {
            return false;
        }
        let (ng, nm) = (er.ngroups as usize, dr.nmeas as usize);
        if opt_slice(er.key, ng) != opt_slice(dr.key, ng)
            || opt_slice(er.count, ng) != opt_slice(dr.count, ng)
            || er.meas[..nm] != dr.meas[..nm]
        {
            return false;
        }
        for m in 0..nm {
            if opt_slice(er.nn[m], ng) != opt_slice(dr.nn[m], ng)
                || opt_slice(er.sum[m], ng) != opt_slice(dr.sum[m], ng)
                || opt_slice(er.min[m], ng) != opt_slice(dr.min[m], ng)
                || opt_slice(er.max[m], ng) != opt_slice(dr.max[m], ng)
            {
                return false;
            }
        }
        true
    }
}
