//! Reads zone maps, leaf statistics, and overflow samples of a Format 1 segment.
use crate::abi::bm::{
    DICTS_MAGIC, LST_MAGIC, LstHeaderC, LstLeafC, SIFT_COL_FORMAT_HEADS, SIFT_COL_FORMAT_KINDS, SIFT_COL_MAX_COLS,
    SIFT_COLK_GROUP, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEC_DOCMAP, SIFT_SEG_LSTATS, ZONES_MAGIC, ZoneArraysC,
};
use crate::common::{align8_u64, host_out};
use crate::core::{
    SIFT_COLZ_INLINE, SIFT_COLZ_JNULL, SIFT_COLZ_NOSUM, SIFT_COLZ_OVERFLOW, SiftCChunkC, SiftCUnitViewC, SiftCZoneC,
};
use crate::host::{sift_cseg_zones_find, sift_cseg_zones_keep};
use crate::seg::core::{cseg_unit_fill, unit_head_view};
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
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLD_ASTEXT;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_col::host::types::{LeafStatsBlock, ZoneWords, Zones};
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
    unsafe {
        let len = nsb as usize;
        let zones = Zones {
            sum: opt_slice(z.sum, len),
            min: opt_slice(z.min, len),
            max: opt_slice(z.max, len),
            nnull: opt_slice(z.nnull, len),
            nvals: opt_slice(z.nvals, len),
            flags: opt_slice(z.flags, len),
            any_inl: z.any_inl,
            any_ovf: z.any_ovf,
            ..Default::default()
        };
        let n = if lo.is_null() { 0 } else { sift_lst_nsample(nsb) as usize };
        let samples = (opt_slice_mut(lo, n), opt_slice_mut(hi, n));
        *out = stats_record(def, format, &zones, samples);
    }
}
fn stats_record(def: &SiftColDef, format: i32, zones: &Zones<'_>, samples: (&mut [i64], &mut [i64])) -> LstLeafC {
    let nsb = zones.flags.len() as u32;
    let mut a = SiftColLeafStatsC::default();
    leaf_stats_init(&mut a);
    zone_stats(def, format, zones, &mut a);
    let mut fl = 0u32;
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
    if zones.any_inl {
        fl |= LST_ANY_INL;
    }
    if zones.any_ovf {
        fl |= LST_ANY_OVF;
    }
    let out = LstLeafC {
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
    if !samples.0.is_empty() {
        let st = lst_stride(nsb);
        let (lo, hi) = samples;
        for (k, (l, h)) in lo.iter_mut().zip(hi).enumerate() {
            (*l, *h) = sample_zone(zones, k as u32 * st);
        }
    }
    out
}
fn zone_words<'s>(memory: McxtRef<'s>, zones: &Zones<'_>) -> Result<ZoneWords<'s>, SiftError> {
    let nw = zones.flags.len().div_ceil(64);
    let (min, max) = memory.alloc_zeroed_slice::<i64>(2 * nw)?.split_at_mut(nw);
    let bad = memory.alloc_zeroed_slice::<u64>(nw.div_ceil(64))?;
    for (w, flags) in zones.flags.chunks(64).enumerate() {
        let units = w * 64..w * 64 + flags.len();
        min[w] = zones.min[units.clone()].iter().copied().fold(i64::MAX, i64::min);
        max[w] = zones.max[units].iter().copied().fold(i64::MIN, i64::max);
        if flags.iter().any(|f| f & (SIFT_COLZ_OVERFLOW | SIFT_COLZ_INLINE) != 0) {
            bad[w / 64] |= 1u64 << (w % 64);
        }
    }
    Ok(ZoneWords { min, max, bad })
}
fn zone_block(block: &[i64], n: usize) -> Zones<'_> {
    let (min, rest) = block.split_at(n);
    let (max, rest) = rest.split_at(n);
    let (sum, rest) = rest.split_at(n);
    let (counts, sets) = rest.split_at((3 * n).div_ceil(2));
    // SAFETY: both ranges start on an eight-byte boundary. The counts may have one trailing padding word.
    let (_, counts, _) = unsafe { counts.align_to::<u32>() };
    let (_, set, _) = unsafe { sets.align_to::<[u64; 4]>() };
    let (nnull, counts) = counts.split_at(n);
    let (nvals, flags) = counts.split_at(n);
    let flags = &flags[..n];
    let combined = flags.iter().fold(0, |bits, f| bits | f);
    Zones {
        min,
        max,
        sum,
        nnull,
        nvals,
        flags,
        set,
        words: None,
        any_ovf: combined & SIFT_COLZ_OVERFLOW != 0,
        any_inl: combined & SIFT_COLZ_INLINE != 0,
    }
}
fn read_zones(seg: Segment<'_>, col: c_int) -> Result<&Zones<'_>, SiftError> {
    let c = col as usize;
    let def = &seg.columns()[c];
    let sec = seg.section(SIFT_SEC_DICTIDX);
    let sz = zone_block_size(def, seg.nsb);
    let off = read_leaf_offset_table(seg, sec.off, seg.columns().len(), ZONES_MAGIC, "ZONES")?[c];
    if !off.is_multiple_of(8) || !super::pagg::seg_within(sec.len, off, sz as u64, 0) {
        return Err(seg_corrupt(format!("The zones of leaf {col} ({off}, {sz} bytes) lie outside the section.")));
    }
    // SAFETY: the segment owns this child context until the cache takes it and pins the entry for the segment.
    let memory = unsafe { McxtRef::from_raw(super::sets::create_small_mcxt(seg.mcxt, c"sift cache segment zones")?) };
    let block = memory.alloc_zeroed_slice::<i64>(sz / 8)?;
    seg.read(sec.off + off, block)?;
    let mut zones = zone_block(block, seg.nsb as usize);
    if def.store != SIFT_COLS_STR && seg.nsb > 64 {
        zones.words = Some(zone_words(memory, &zones)?);
    }
    let zones = memory.alloc(zones)?;
    if head_cached() {
        // SAFETY: this opaque slot stores only Zones and owns all of its backing slices.
        unsafe { sift_cseg_zones_keep(seg.as_ptr().cast(), col, memory.as_ptr(), ptr::from_mut(zones).cast()) };
    }
    Ok(zones)
}
pub(super) fn leaf_zones(seg: Segment<'_>, col: c_int) -> Result<&Zones<'_>, SiftError> {
    if let Some(zones) = seg.leaf(col).zones {
        return Ok(zones);
    }
    let cached = if head_cached() {
        // SAFETY: a hit pins the zones and their backing context until the segment closes.
        unsafe { sift_cseg_zones_find(seg.as_ptr().cast(), col).cast::<Zones<'_>>().as_ref() }
    } else {
        None
    };
    let zones = match cached {
        Some(zones) => zones,
        None => read_zones(seg, col)?,
    };
    seg.change_leaf(col, |leaf| leaf.zones = Some(zones));
    Ok(zones)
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
pub(super) fn read_leaf_offset_table(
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
        let mut v = SiftCUnitViewC::default();
        if !unit_head_view(seg, u, &mut v)? {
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
pub(super) fn lst_block(seg: Segment<'_>) -> Result<Option<LeafStatsBlock<'_>>, SiftError> {
    if seg.entry.flags & SIFT_SEG_LSTATS == 0 {
        return Ok(None);
    }
    let slot = &seg.state().lst;
    if let Some(block) = slot.get() {
        return Ok(Some(block));
    }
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
        || h.len > size - at
    {
        return Err(seg_corrupt(format!(
            "The leaf statistics (0x{:08x}, {} leaves, {} units, {} bytes) do not fit the segment.",
            h.magic, h.ncols, h.nsb, h.len
        )));
    }
    let data = seg.memory().alloc_zeroed_slice::<i64>(h.len as usize / 8)?;
    seg.read(at, data)?;
    let records = &data[size_of::<LstHeaderC>() / 8..];
    // SAFETY: the aligned records contain only numbers, and the header bounds the leaf count.
    let (_, records, _) = unsafe { records.align_to::<LstLeafC>() };
    let block = LeafStatsBlock { leaves: &records[..ncols as usize], data, nsample: h.nsample as usize };
    slot.set(Some(block));
    Ok(Some(block))
}
fn leaf_bits(leaf: &LstLeafC) -> &[u64] {
    // SAFETY: the aligned wire record contains only numbers and no padding. Compare floating-point bits exactly.
    unsafe { core::slice::from_ref(leaf).align_to::<u64>().1 }
}
pub(crate) fn verify_lst(seg: Segment<'_>) -> Result<(), SiftError> {
    let Some(block) = lst_block(seg)? else { return Ok(()) };
    for (c, def) in seg.columns().iter().enumerate() {
        let have = &block.leaves[c];
        let sample = block.sample(c);
        if sift_lst_sampled(def) != (have.sample_off != 0) || (have.sample_off != 0 && sample.is_none()) {
            let kind = if have.sample_off != 0 { "a" } else { "no" };
            return Err(seg_corrupt(format!("The leaf statistics of leaf {c} have {kind} sample.")));
        }
        let sample = sample.unwrap_or_default();
        let mut buf = vec![0i64; sample.len()];
        let zones = leaf_zones(seg, c as i32)?;
        let mut want = stats_record(def, i32::from(seg.entry.format), zones, buf.split_at_mut(sample.len() / 2));
        want.sample_off = have.sample_off;
        if leaf_bits(&want) != leaf_bits(have) || buf != sample {
            return Err(seg_corrupt(format!("The leaf statistics of leaf {c} differ from the zones of its units.")));
        }
    }
    Ok(())
}
pub(crate) fn leaf_stats(seg: Segment<'_>, col: c_int, acc: &mut SiftColLeafStatsC) -> Result<(), SiftError> {
    let c = col as usize;
    let def = &seg.columns()[c];
    let l = lst_block(seg)?.map(|block| &block.leaves[c]);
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
        zone_stats(def, i32::from(seg.entry.format), z, acc);
        if z.any_ovf {
            sample_overflow(seg, col, z, acc)?;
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
            let gr = g.borrow();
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
