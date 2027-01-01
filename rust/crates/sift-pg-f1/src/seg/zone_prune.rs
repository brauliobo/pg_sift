//! Reads zone maps, leaf statistics, and overflow samples of a Format 1 segment.
use crate::abi::bm::{
    DICTS_MAGIC, LST_MAGIC, LstHeaderC, LstLeafC, SIFT_COL_FORMAT_HEADS, SIFT_COL_FORMAT_KINDS, SIFT_COL_MAX_COLS,
    SIFT_COLK_GROUP, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEC_DOCMAP, SIFT_SEG_LSTATS, ZONES_MAGIC, ZoneArraysC,
};
use crate::common::{align8, align8_u64, host_out};
use crate::core::unit_read::sift_cunit_parse_head;
use crate::core::{
    SIFT_COLZ_INLINE, SIFT_COLZ_JNULL, SIFT_COLZ_NOSUM, SIFT_COLZ_OVERFLOW, SiftCChunkC, SiftCUnitViewC, SiftCZoneC,
};
use crate::host::{sift_cseg_zones_find, sift_cseg_zones_keep};
use crate::seg::core::{cseg_unit_fill, cseg_unit_head};
use crate::seg::gorder::sub::{gord_leaf, gorder_has};
use crate::seg::pagg::zone_block_size;
use crate::seg::points_read::point_leaves;
use crate::seg::segment::Segment;
use crate::seg::sets::{RUNS, SETS, unit_run};
use crate::seg::{
    LST_ANY_INL, LST_ANY_OVF, LST_HAS_JNULL, LST_HAS_OVF, LST_HAS_RANGE, LST_HAS_SUM, LST_NOKINDS,
    SIFT_COL_ZONE_SAMPLE, SIFT_CSET_HDR, SiftColLeafStatsC, head_cached, payload_bytes, seg_corrupt,
    sift_r3_cunit_chunk,
};
use crate::table::col::api::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef};
use crate::table::host_helpers::host_alloc;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::col::SIFT_COLD_ASTEXT;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
const SET_STATS_UNITS: u32 = 64;
const OVF_STATS_UNITS: u32 = 4;
#[inline]
fn col_def_has_kinds(def: &SiftColDef) -> bool {
    // SAFETY: `def` is a valid `SiftColDef` reference.
    unsafe { crate::table::col::api::def_has_kinds(def) }
}
#[inline]
fn lst_stride(nsb: u32) -> u32 {
    nsb.div_ceil(SIFT_COL_ZONE_SAMPLE).max(1)
}
pub fn sift_lst_sampled(d: &SiftColDef) -> bool {
    d.store == SIFT_COLS_INT && d.kind != SIFT_COLK_GROUP
}
pub fn sift_lst_nsample(nsb: u32) -> u32 {
    let st = lst_stride(nsb);
    nsb.div_ceil(st)
}
pub fn leaf_stats_init(acc: &mut SiftColLeafStatsC) {
    *acc = SiftColLeafStatsC { min: i64::MAX, max: i64::MIN, has_range: true, has_sum: true, ..Default::default() };
}
pub unsafe fn sift_col_leaf_stats_init(acc: *mut SiftColLeafStatsC) {
    // SAFETY: caller passes a valid writable `SiftColLeafStatsC` pointer.
    leaf_stats_init(unsafe { &mut *acc });
}
#[inline]
fn kinds_exact_at(format: i32, def: &SiftColDef, nnull: u32, nvals: u32) -> bool {
    if format >= i32::from(SIFT_COL_FORMAT_KINDS) || !col_def_has_kinds(def) {
        return true;
    }
    nnull == 0 && !((def.flags & SIFT_COLD_ASTEXT) != 0 && nvals > 0)
}
pub(super) fn sample_zone(z: &Zones<'_>, u: u32) -> (i64, i64) {
    let idx = u as usize;
    if z.flags[idx] & SIFT_COLZ_OVERFLOW != 0 {
        (i64::MIN, i64::MAX)
    } else if z.nnull[idx] >= z.nvals[idx] {
        (i64::MAX, i64::MIN)
    } else {
        (z.min[idx], z.max[idx])
    }
}
fn zone_stats(def: &SiftColDef, format: i32, z: &Zones<'_>, acc: &mut SiftColLeafStatsC) {
    for (u, &flags) in z.flags.iter().enumerate() {
        let (nnull, nvals) = (z.nnull[u], z.nvals[u]);
        let (mn, mx) = (z.min[u], z.max[u]);
        let any = nnull < nvals;
        acc.nunits += 1.0;
        acc.nvals += f64::from(nvals);
        acc.nnull += f64::from(nnull);
        acc.nokinds |= !kinds_exact_at(format, def, nnull, nvals);
        acc.has_jnull |= (flags & SIFT_COLZ_JNULL) != 0;
        if (flags & SIFT_COLZ_OVERFLOW) != 0 {
            acc.has_range = false;
            acc.has_sum = false;
            acc.has_ovf = true;
            acc.novf += 1.0;
        }
        if def.kind == SIFT_COLK_GROUP {
            acc.has_sum &= (flags & SIFT_COLZ_NOSUM) == 0;
        }
        if def.store == SIFT_COLS_INT && any {
            if mn < acc.min {
                acc.min = mn;
            }
            if mx > acc.max {
                acc.max = mx;
            }
            acc.span += (mx as f64) - (mn as f64) + 1.0;
            acc.nzone += 1.0;
        } else if def.store != SIFT_COLS_INT {
            acc.has_range = false;
        }
        if def.kind == SIFT_COLK_GROUP {
            acc.sum += z.sum[u] as f64;
        }
    }
}
pub unsafe fn sift_lst_leaf(
    def: &SiftColDef,
    format: c_int,
    nsb: u32,
    z: &ZoneArraysC,
    out: *mut LstLeafC,
    lo: *mut i64,
    hi: *mut i64,
) {
    let mut a = SiftColLeafStatsC::default();
    leaf_stats_init(&mut a);
    unsafe {
        let zones = Zones::new(z, nsb as usize);
        zone_stats(def, format, &zones, &mut a);
        let (zr, mut fl) = (z, 0u32);
        if a.has_range {
            fl |= LST_HAS_RANGE;
        }
        if a.has_sum {
            fl |= LST_HAS_SUM;
        }
        if a.has_ovf {
            fl |= LST_HAS_OVF;
        }
        if a.has_jnull {
            fl |= LST_HAS_JNULL;
        }
        if a.nokinds {
            fl |= LST_NOKINDS;
        }
        if zr.any_inl {
            fl |= LST_ANY_INL;
        }
        if zr.any_ovf {
            fl |= LST_ANY_OVF;
        }
        *out = LstLeafC {
            nvals: a.nvals,
            nnull: a.nnull,
            sum: a.sum,
            span: a.span,
            nzone: a.nzone,
            novf: a.novf,
            min: a.min,
            max: a.max,
            sample_off: 0,
            flags: fl,
            pad: 0,
        };
        if !lo.is_null() {
            let ns = sift_lst_nsample(nsb);
            let st = lst_stride(nsb);
            let lo_sl = opt_slice_mut(lo, ns as usize);
            let hi_sl = opt_slice_mut(hi, ns as usize);
            for k in 0..ns {
                let (l, h) = sample_zone(&zones, k * st);
                lo_sl[k as usize] = l;
                hi_sl[k as usize] = h;
            }
        }
    }
}
pub(super) struct Zones<'a> {
    pub sum: &'a [i64],
    pub min: &'a [i64],
    pub max: &'a [i64],
    pub nnull: &'a [u32],
    pub nvals: &'a [u32],
    pub flags: &'a [u32],
    pub set: &'a [[u64; 4]],
    pub any_inl: bool,
    pub any_ovf: bool,
}
impl<'a> Zones<'a> {
    pub(super) unsafe fn new(raw: &'a ZoneArraysC, len: usize) -> Self {
        unsafe {
            Self {
                sum: opt_slice(raw.sum, len),
                min: opt_slice(raw.min, len),
                max: opt_slice(raw.max, len),
                nnull: opt_slice(raw.nnull, len),
                nvals: opt_slice(raw.nvals, len),
                flags: opt_slice(raw.flags, len),
                set: opt_slice(raw.set, len),
                any_inl: raw.any_inl,
                any_ovf: raw.any_ovf,
            }
        }
    }
}
unsafe fn zone_words(cx: *mut HostMemCtx, z: &mut ZoneArraysC, nsb: u32) {
    unsafe {
        let nw = (nsb as usize).div_ceil(64);
        let (wmin, wmax, wbad) = {
            let wm: *mut i64 = host_alloc(cx, 2 * nw * size_of::<i64>(), 8, false).cast();
            let wx = wm.add(nw);
            let wb: *mut u64 = host_alloc(cx, nw.div_ceil(64) * size_of::<u64>(), 8, true).cast();
            (wm, wx, wb)
        };
        let zones = Zones::new(z, nsb as usize);
        let bad = opt_slice_mut(wbad, nw.div_ceil(64));
        let wmin_sl = opt_slice_mut(wmin, nw);
        let wmax_sl = opt_slice_mut(wmax, nw);
        for w in 0..nw {
            let mut mn = i64::MAX;
            let mut mx = i64::MIN;
            let end = (nsb as usize).min((w + 1) * 64);
            for u in (w * 64)..end {
                let zv_min = zones.min[u];
                let zv_max = zones.max[u];
                if zv_min < mn {
                    mn = zv_min;
                }
                if zv_max > mx {
                    mx = zv_max;
                }
                if (zones.flags[u] & (SIFT_COLZ_OVERFLOW | SIFT_COLZ_INLINE)) != 0 {
                    bad[w / 64] |= 1u64 << (w % 64);
                }
            }
            wmin_sl[w] = mn;
            wmax_sl[w] = mx;
        }
        z.wmin = wmin;
        z.wmax = wmax;
        z.wbad = wbad;
    }
}
pub(crate) fn zone_arrays(seg: Segment<'_>, col: c_int) -> Result<*const ZoneArraysC, SiftError> {
    let ncols = seg.columns().len();
    let c = col as usize;
    if seg.leaf(col).zones.is_null() && head_cached() {
        // SAFETY: `seg` is an open segment.
        let zones = unsafe { sift_cseg_zones_find(seg.as_ptr().cast(), col).cast() };
        seg.change_leaf(col, |leaf| leaf.zones = zones);
    }
    if seg.leaf(col).zones.is_null() {
        let def = &seg.columns()[c];
        let sec = seg.section(SIFT_SEC_DICTIDX);
        let sz = zone_block_size(def, seg.nsb);
        // SAFETY: `seg.mcxt` is live.
        let cx = unsafe { super::sets::create_small_mcxt(seg.mcxt, c"sift cache segment zones")? };
        let tab = read_leaf_offset_table(seg, sec.off, ncols, ZONES_MAGIC, "ZONES")?;
        let off = tab[c];
        if !off.is_multiple_of(8) || off + (sz as u64) > sec.len {
            return Err(seg_corrupt(format!("The zones of leaf {col} ({off}, {sz} bytes) lie outside the section.")));
        }
        let nsb = seg.nsb as usize;
        // SAFETY: `cx` is a fresh context that owns `z` and `blk` for the segment or cache lifetime.
        let z: *mut ZoneArraysC = unsafe {
            let z: *mut ZoneArraysC = host_alloc(cx, size_of::<ZoneArraysC>(), 8, true).cast();
            let blk: *mut u8 = host_alloc(cx, sz.max(1), 8, false).cast();
            seg.read(sec.off + off, opt_slice_mut(blk, sz))?;
            let zr = &mut *z;
            let mn = blk.cast::<i64>();
            let mx = mn.add(nsb);
            let sum = mx.add(nsb);
            let nnull = sum.add(nsb).cast::<u32>();
            let nvals = nnull.add(nsb);
            let flags = nvals.add(nsb);
            zr.min = mn;
            zr.max = mx;
            zr.sum = sum;
            zr.nnull = nnull;
            zr.nvals = nvals;
            zr.flags = flags;
            if def.store == SIFT_COLS_STR {
                let set_off = align8(nsb * (3 * size_of::<u64>() + 3 * size_of::<u32>()));
                zr.set = blk.add(set_off).cast();
            }
            for &f in opt_slice(flags, nsb) {
                zr.any_ovf |= (f & SIFT_COLZ_OVERFLOW) != 0;
                zr.any_inl |= (f & SIFT_COLZ_INLINE) != 0;
            }
            if def.store != SIFT_COLS_STR && seg.nsb > 64 {
                zone_words(cx, zr, seg.nsb);
            }
            z
        };
        seg.change_leaf(col, |leaf| leaf.zones = z);
        if head_cached() {
            // SAFETY: `cx` owns `z` and is handed to the zone cache.
            unsafe { sift_cseg_zones_keep(seg.as_ptr().cast(), col, cx, z.cast()) };
        }
    }
    Ok(seg.leaf(col).zones)
}
/// The zones of leaf `col`.
pub(super) fn leaf_zones(seg: Segment<'_>, col: c_int) -> Result<Zones<'_>, SiftError> {
    let raw = zone_arrays(seg, col)?;
    // SAFETY: the segment is open, its zones stay with it, and they have one value for each unit.
    Ok(unsafe { Zones::new(&*raw, seg.nsb as usize) })
}
pub(crate) fn leaf_zone(seg: Segment<'_>, col: c_int, u: u32) -> Result<SiftCZoneC, SiftError> {
    let z = leaf_zones(seg, col)?;
    let def = &seg.columns()[col as usize];
    let idx = u as usize;
    let mut o = SiftCZoneC {
        min: z.min[idx],
        max: z.max[idx],
        nnull: z.nnull[idx],
        nvals: z.nvals[idx],
        flags: z.flags[idx],
        ..Default::default()
    };
    let sv = z.sum[idx];
    if def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8 {
        o.sum_f = f64::from_bits(sv as u64);
    } else {
        o.sum_i = sv;
    }
    if !z.set.is_empty() {
        o.set = z.set[idx];
    }
    Ok(o)
}
fn read_leaf_offset_table(
    seg: Segment<'_>,
    sec_off: u64,
    ncols: usize,
    magic: u32,
    label: &str,
) -> Result<[u64; SIFT_COL_MAX_COLS], SiftError> {
    let hdr: [u32; 2] = seg.read_one(sec_off)?;
    if hdr[0] != magic || hdr[1] != (ncols as u32) {
        return Err(seg_corrupt(format!("{label} section starts with 0x{:08x}, {} leaves.", hdr[0], hdr[1])));
    }
    let mut tab = [0u64; SIFT_COL_MAX_COLS];
    seg.read(sec_off + 8, &mut tab[..ncols])?;
    Ok(tab)
}
fn dict_count(seg: Segment<'_>, col: c_int) -> Result<u32, SiftError> {
    let sec = seg.section(SIFT_SEC_DICT);
    let ncols = seg.columns().len();
    let tab = read_leaf_offset_table(seg, sec.off, ncols, DICTS_MAGIC, "DICTS")?;
    let off = tab[col as usize];
    if off == 0 || off + 8 > sec.len {
        return Err(seg_corrupt(format!("Leaf {col} has no dictionary.")));
    }
    seg.read_one(sec.off + off + 4)
}
pub(crate) fn kinds_exact(seg: Segment<'_>) -> Result<bool, SiftError> {
    if seg.entry.format >= SIFT_COL_FORMAT_KINDS as u8 {
        return Ok(true);
    }
    for (c, def) in seg.columns().iter().enumerate() {
        if !col_def_has_kinds(def) {
            continue;
        }
        let z = leaf_zones(seg, c as i32)?;
        for (&nn, &nv) in z.nnull.iter().zip(z.nvals) {
            if !kinds_exact_at(i32::from(seg.entry.format), def, nn, nv) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
fn sample_overflow(seg: Segment<'_>, col: c_int, z: &Zones<'_>, acc: &mut SiftColLeafStatsC) -> Result<(), SiftError> {
    let ncols = seg.columns().len();
    let flagged = z.flags.iter().filter(|&&f| (f & SIFT_COLZ_OVERFLOW) != 0).count() as u32;
    let stride = (flagged / OVF_STATS_UNITS).max(1);
    let mut k = 0u32;
    for (u_idx, &zf) in z.flags.iter().enumerate() {
        if (zf & SIFT_COLZ_OVERFLOW) == 0 {
            continue;
        }
        let u = u_idx as u32;
        let cur = k;
        k += 1;
        if !cur.is_multiple_of(stride) {
            continue;
        }
        let (rec, len, avail) = cseg_unit_head(seg, u)?;
        let mut v = SiftCUnitViewC::default();
        // SAFETY: `rec` holds `avail` bytes of `len`, and `seg.schema` is valid.
        if !unsafe { sift_cunit_parse_head(rec, avail, len, seg.schema, &mut v) } {
            continue;
        }
        // SAFETY: `v.chunk_len` and `v.chunk_off` hold `ncols` entries for a parsed unit view.
        let (clen, coff) =
            unsafe { (opt_slice(v.chunk_len, ncols)[col as usize], opt_slice(v.chunk_off, ncols)[col as usize]) };
        if clen == 0 {
            continue;
        }
        cseg_unit_fill(seg, u, coff, clen)?;
        let mut ch = SiftCChunkC::default();
        // SAFETY: `v` is a parsed unit view whose chunk `col` was just filled.
        let ok = unsafe { host_out(false, |output, err| sift_r3_cunit_chunk(&v, col, &mut ch, output, err))? };
        if !ok {
            continue;
        }
        acc.ovf_vals += f64::from(ch.n);
        if !ch.ovf.is_null() {
            let nw = (ch.n as usize).div_ceil(64);
            // SAFETY: `ch.ovf` holds `nw` words when non-null.
            for (i, &w_raw) in unsafe { opt_slice(ch.ovf, nw) }.iter().enumerate() {
                let mut w = w_raw;
                if i == (ch.n as usize) / 64 && !ch.n.is_multiple_of(64) {
                    w &= (1u64 << (ch.n % 64)) - 1;
                }
                acc.ovf_slots += f64::from(w.count_ones());
            }
        }
    }
    Ok(())
}
pub(crate) fn lst_block(seg: Segment<'_>) -> Result<*const u8, SiftError> {
    let pv = seg.state();
    if !pv.lst_read.get() {
        pv.lst_read.set(true);
        if (seg.entry.flags & SIFT_SEG_LSTATS) != 0 {
            let d = seg.section(SIFT_SEC_DOCMAP);
            let at = align8_u64(d.off + d.len);
            let size = payload_bytes(seg.npages());
            if at + (size_of::<LstHeaderC>() as u64) > size {
                return Err(seg_corrupt(format!(
                    "The directory entry says the segment has leaf statistics, the stream ends at {size}."
                )));
            }
            let h: LstHeaderC = seg.read_one(at)?;
            let ncols = seg.columns().len() as u32;
            if h.magic != LST_MAGIC
                || h.ncols != ncols
                || h.nsb != seg.nsb
                || h.nsample != sift_lst_nsample(seg.nsb)
                || h.len < (size_of::<LstHeaderC>() as u64) + u64::from(h.ncols) * (size_of::<LstLeafC>() as u64)
                || at + h.len > size
            {
                return Err(seg_corrupt(format!(
                    "The leaf statistics (0x{:08x}, {} leaves, {} units, {} bytes) do not fit the segment.",
                    h.magic, h.ncols, h.nsb, h.len
                )));
            }
            // SAFETY: `seg.mcxt` is live; `blk` lives as long as the segment.
            let blk: *mut u8 = unsafe {
                let blk: *mut u8 = host_alloc(seg.mcxt, h.len as usize, 8, false).cast();
                seg.read(at, opt_slice_mut(blk, h.len as usize))?;
                blk
            };
            pv.lst.set(blk);
        }
    }
    Ok(pv.lst.get())
}
#[inline]
unsafe fn lst_leaf_ref<'a>(blk: *const u8, col: usize) -> &'a LstLeafC {
    unsafe {
        let leaves: *const LstLeafC = blk.add(size_of::<LstHeaderC>()).cast();
        &opt_slice(leaves, col + 1)[col]
    }
}
pub(crate) unsafe fn lst_sample(blk: *const u8, col: usize) -> *const i64 {
    unsafe {
        let h = &*blk.cast::<LstHeaderC>();
        let off = lst_leaf_ref(blk, col).sample_off;
        if off == 0 || !off.is_multiple_of(8) || off + 2 * u64::from(h.nsample) * (size_of::<i64>() as u64) > h.len {
            return ptr::null();
        }
        blk.add(off as usize).cast::<i64>()
    }
}
pub(crate) fn verify_lst(seg: Segment<'_>) -> Result<(), SiftError> {
    let blk = lst_block(seg)?;
    if blk.is_null() {
        return Ok(());
    }
    // SAFETY: `blk` was validated by `lst_block` and lives in `seg.mcxt`.
    unsafe {
        let ns = (&*blk.cast::<LstHeaderC>()).nsample as usize;
        for (c, def) in seg.columns().iter().enumerate() {
            let have = lst_leaf_ref(blk, c);
            let smp = lst_sample(blk, c);
            let sampled = sift_lst_sampled(def);
            if sampled != (have.sample_off != 0) || (have.sample_off != 0 && smp.is_null()) {
                let kind = if have.sample_off != 0 { "a" } else { "no" };
                return Err(seg_corrupt(format!("The leaf statistics of leaf {c} have {kind} sample.")));
            }
            let mut buf = if smp.is_null() { Vec::new() } else { vec![0i64; 2 * ns] };
            let lo = if buf.is_empty() { ptr::null_mut() } else { buf.as_mut_ptr() };
            let hi = if buf.is_empty() { ptr::null_mut() } else { lo.add(ns) };
            let za = zone_arrays(seg, c as i32)?;
            let mut want = LstLeafC::default();
            sift_lst_leaf(def, i32::from(seg.entry.format), seg.nsb, &*za, &mut want, lo, hi);
            want.sample_off = have.sample_off;
            let want_bytes: *const u8 = (&raw const want).cast();
            let have_bytes: *const u8 = (have as *const LstLeafC).cast();
            let same_leaf =
                opt_slice(want_bytes, size_of::<LstLeafC>()) == opt_slice(have_bytes, size_of::<LstLeafC>());
            let same_smp = buf.is_empty() || opt_slice(smp, 2 * ns) == buf.as_slice();
            if !same_leaf || !same_smp {
                return Err(seg_corrupt(format!(
                    "The leaf statistics of leaf {c} differ from the zones of its units."
                )));
            }
        }
    }
    Ok(())
}
pub(crate) fn leaf_stats(seg: Segment<'_>, col: c_int, acc: &mut SiftColLeafStatsC) -> Result<(), SiftError> {
    let c = col as usize;
    let def = &seg.columns()[c];
    let blk = lst_block(seg)?;
    // SAFETY: `blk` is null or validated by `lst_block` in `seg.mcxt`.
    let l = if blk.is_null() { None } else { Some(unsafe { lst_leaf_ref(blk, c) }) };
    let inl = if let Some(l) = l.filter(|l| (l.flags & LST_ANY_OVF) == 0) {
        acc.nunits += f64::from(seg.nsb);
        acc.nvals += l.nvals;
        acc.nnull += l.nnull;
        acc.nokinds |= (l.flags & LST_NOKINDS) != 0;
        acc.has_jnull |= (l.flags & LST_HAS_JNULL) != 0;
        acc.has_range &= (l.flags & LST_HAS_RANGE) != 0;
        acc.has_sum &= (l.flags & LST_HAS_SUM) != 0;
        acc.has_ovf |= (l.flags & LST_HAS_OVF) != 0;
        acc.novf += l.novf;
        if l.min < acc.min {
            acc.min = l.min;
        }
        if l.max > acc.max {
            acc.max = l.max;
        }
        acc.span += l.span;
        acc.nzone += l.nzone;
        acc.sum += l.sum;
        (l.flags & LST_ANY_INL) != 0
    } else {
        let z = leaf_zones(seg, col)?;
        zone_stats(def, i32::from(seg.entry.format), &z, acc);
        if z.any_ovf {
            sample_overflow(seg, col, &z, acc)?;
        }
        z.any_inl
    };
    if def.store == SIFT_COLS_STR {
        acc.inl |= inl;
        let dn = dict_count(seg, col)?;
        if dn > acc.dict_n {
            acc.dict_n = dn;
        }
    }
    let pl = point_leaves(seg)?;
    if !pl.is_empty() {
        let p = &pl[c];
        if p.nslots != 0 {
            acc.point_units += f64::from(seg.nsb);
            if p.tids {
                acc.point_tid_units += f64::from(seg.nsb);
            }
            acc.point_keys += f64::from(p.nkeys);
            acc.point_rows += f64::from(p.count);
        }
    }
    if seg.entry.format >= SIFT_COL_FORMAT_HEADS && RUNS.kinds(seg, col)? != 0 {
        let stride = (seg.nsb / SET_STATS_UNITS).max(1) as usize;
        let (mut seen, mut with) = (0u32, 0u32);
        for u in (0..seg.nsb).step_by(stride) {
            with += u32::from(unit_run(seg, col, u)?.is_some_and(|(run, _)| run.heads > 0));
            seen += 1;
        }
        acc.head_units += f64::from(seg.nsb) * f64::from(with) / f64::from(seen.max(1));
    }
    if !gorder_has(seg, col)? {
        acc.gord_free_rows += seg.entry.ndocs as f64;
    }
    let ncols_i = seg.columns().len() as c_int;
    for k in 0..2 {
        if let Some(g) = gord_leaf(seg, col + k * ncols_i)? {
            // SAFETY: `g` is a valid `GOrdLeafC` in `seg.mcxt`.
            let gr = unsafe { &*g };
            if gr.hdr.vtotal != 0 {
                acc.gord_ends_rows += f64::from(gr.hdr.vtotal);
                acc.gord_ends_bytes += gr.bytes as f64;
            } else {
                acc.gord_rows += f64::from(gr.hdr.entries);
                acc.gord_bytes += gr.bytes as f64;
                acc.gord_chunks += f64::from(gr.hdr.chunks);
                if gr.hdr.quant != 0 {
                    acc.gord_compact_blocks += 1.0;
                }
            }
            if gr.hdr.strperm {
                acc.gord_perm += 1.0;
            }
            if gr.hdr.strbytes != 0 {
                acc.gord_coll =
                    if acc.gord_coll != 0 && acc.gord_coll != gr.hdr.collid { u32::MAX } else { gr.hdr.collid };
            }
            if gr.hdr.gcol >= 0 {
                acc.gord_grp_rows += f64::from(gr.hdr.entries);
                acc.gord_gcol = gr.hdr.gcol;
            }
        }
    }
    if SETS.leaf(seg, col)?.is_some() {
        let stride = (seg.nsb / SET_STATS_UNITS).max(1) as usize;
        for u in (0..seg.nsb).step_by(stride) {
            acc.set_sampled += 1.0;
            let blob = SETS.blob(seg, col, u)?;
            if let Some(&[.., a, b, c, d]) = blob.first_chunk::<8>().filter(|_| blob.len() >= SIFT_CSET_HDR) {
                acc.set_units += 1.0;
                acc.set_keys += f64::from(u32::from_ne_bytes([a, b, c, d]));
            }
        }
    } else {
        acc.set_sampled += f64::from(seg.nsb.min(SET_STATS_UNITS));
    }
    Ok(())
}
