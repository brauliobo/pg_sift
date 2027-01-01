//! Reads and builds net (post-delete) pre-aggregates for dirty Format 1 segments.
use crate::common::host_out;
use crate::core::enc::sift_cchunk_zone_keys;
use crate::core::unit_read::sift_cunit_parse;
use crate::core::wide::SiftW128C;
use crate::core::{SIFT_COLENC_ISTR, SIFT_COLZ_JNULL, SiftCChunkC, SiftCUnitViewC, SiftCZoneC};
use crate::pagg::build::sift_cpagg_leaf_in;
use crate::pagg::rollup_read::sift_cpagg_cube_like;
use crate::pagg::types::{SiftCAggC, SiftCLeafAggC};
use crate::seg::as_cells;
use crate::seg::blob::Blob;
use crate::seg::core::{cseg_live, cseg_unit, unit_dirty};
use crate::seg::pagg::{unit_agg, unit_cube, unit_ecube, unit_xcube};
use crate::seg::segment::Segment;
use crate::seg::{
    SEGMENT_PAGE_PAYLOAD_BYTES, SIFT_COL_PAD, SIFT_SEG_NET, payload_bytes, seg_corrupt, sift_r3_cchunk_decode,
    sift_r3_cunit_chunk,
};
use crate::table::col::api::SIFT_COLS_VAR;
use crate::table::col::gorder::StringInfoDataC;
use crate::table::col::runs::SiftCPaggColC;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
pub(crate) use sift_f1_store::seg_net_records::{NET_MAGIC, NET_TRAILER, NetAggC, NetHeaderC, NetUnitC};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtOps, PgVec};
use sift_pg_col::host::types::NetSidecar;
pub(crate) const NET_NONE: u32 = u32::MAX;
#[inline]
pub(crate) fn col_nwords(n: u32) -> usize {
    (n as usize).div_ceil(64).div_ceil(8) * 8
}
#[inline]
pub(crate) fn put_agg(a: &SiftCAggC) -> NetAggC {
    NetAggC {
        nvals: a.nvals,
        nnull: a.nnull,
        min: a.min,
        max: a.max,
        sum_f: a.sum_f,
        sum: [a.sum.lo, a.sum.hi as u64],
        sumsq: [a.sumsq.lo, a.sumsq.hi as u64],
        zflags: a.zflags,
        flags: a.flags,
        has_sums: u32::from(a.has_sums),
        pad: 0,
    }
}
fn read_units<T: crate::seg::segment::Stored + Default>(seg: Segment<'_>, at: u64) -> Result<&[T], SiftError> {
    let mut records = PgVec::with_capacity_in(seg.memory(), seg.nsb as usize)?;
    for _ in 0..seg.nsb {
        records.push(T::default())?;
    }
    seg.read(at, &mut records)?;
    Ok(records.into_slice()?.leak())
}
pub(crate) fn seg_net(seg: Segment<'_>) -> Result<Option<&NetSidecar<'_>>, SiftError> {
    if seg.entry.flags & SIFT_SEG_NET == 0 {
        return Ok(None);
    }
    let slot = &seg.state().net;
    if let Some(net) = slot.get() {
        return Ok(Some(net));
    }
    let size = payload_bytes(seg.npages());
    if size < NET_TRAILER {
        return Err(seg_corrupt(format!(
            "The directory entry says the segment has net pre-aggregates, the stream ends at {size}."
        )));
    }
    let trailer: [u64; 2] = seg.read_one(size - NET_TRAILER)?;
    let at = trailer[1];
    if trailer[0] != u64::from(NET_MAGIC)
        || !at.is_multiple_of(SEGMENT_PAGE_PAYLOAD_BYTES)
        || at.saturating_add(size_of::<NetHeaderC>() as u64) > size - NET_TRAILER
    {
        return Err(seg_corrupt(format!(
            "The trailer of the net pre-aggregates (0x{:x}, at {}) does not fit the stream of {size} bytes.",
            trailer[0], trailer[1]
        )));
    }
    let h: NetHeaderC = seg.read_one(at)?;
    let ncols = seg.columns().len() as u32;
    if h.magic != NET_MAGIC
        || h.nsb != seg.nsb
        || h.ncols != ncols
        || h.len > size - NET_TRAILER - at
        || h.units_off != (size_of::<NetHeaderC>() as u64)
        || h.agg_off < h.units_off + u64::from(seg.nsb) * (size_of::<NetUnitC>() as u64)
        || h.blob_off < h.agg_off.saturating_add(u64::from(h.ncols) * u64::from(seg.nsb) * size_of::<NetAggC>() as u64)
        || h.len < h.blob_off
    {
        return Err(seg_corrupt(format!(
            "The net pre-aggregates (0x{:08x}, {} units, {} leaves, {} bytes) do not fit the segment.",
            h.magic, h.nsb, h.ncols, h.len
        )));
    }
    let units = read_units::<NetUnitC>(seg, at + h.units_off)?;
    for (u, nu) in units.iter().enumerate() {
        let bytes = u64::from(nu.len[0]) + u64::from(nu.len[1]);
        if nu.off.saturating_add(bytes) > h.len - h.blob_off {
            return Err(seg_corrupt(format!("The net pre-aggregates of unit {u} lie outside the sidecar.")));
        }
    }
    let memory = seg.memory();
    let net = memory.alloc(NetSidecar {
        at,
        header: h,
        units,
        sums: as_cells(memory.alloc_slice(&vec![None; ncols as usize])?),
        blobs: Default::default(),
    })?;
    slot.set(Some(net));
    Ok(Some(net))
}
pub(crate) fn live_dead(seg: Segment<'_>, u: u32, live: &mut [u64]) -> Result<u32, SiftError> {
    if !unit_dirty(seg, u)? {
        return Ok(0);
    }
    let n = seg.units()[u as usize].nrows;
    let nw = col_nwords(n);
    cseg_live(seg, u, live)?;
    let alive: u32 = live[..nw].iter().map(|w| w.count_ones()).sum();
    Ok(n - alive)
}
pub(crate) fn net_has(seg: Segment<'_>, u: u32, ndead: u32) -> Result<bool, SiftError> {
    let Some(net) = seg_net(seg)? else { return Ok(false) };
    let unit = &net.units[u as usize];
    Ok(unit.ndead == ndead && unit.len != [0, 0])
}
pub(crate) fn net_blob(seg: Segment<'_>, u: u32, kind: usize) -> Result<Blob<'_>, SiftError> {
    let net = seg_net(seg)?.ok_or_else(|| seg_corrupt("The segment has no net pre-aggregates."))?;
    let unit = &net.units[u as usize];
    let offset = net.at + net.header.blob_off + unit.off + if kind == 1 { u64::from(unit.len[0]) } else { 0 };
    Blob::empty(&net.blobs[kind]).read(seg, offset, unit.len[kind] as usize)
}
pub(crate) fn net_agg(seg: Segment<'_>, col: c_int, u: u32) -> Result<Option<SiftCAggC>, SiftError> {
    let Some(net) = seg_net(seg)? else { return Ok(None) };
    let slot = &net.sums[col as usize];
    let sums = match slot.get() {
        Some(sums) => sums,
        None => {
            let off = net.at + net.header.agg_off + col as u64 * u64::from(seg.nsb) * size_of::<NetAggC>() as u64;
            let sums = read_units(seg, off)?;
            slot.set(Some(sums));
            sums
        }
    };
    let x = &sums[u as usize];
    if x.nvals == u32::MAX {
        return Ok(None);
    }
    Ok(Some(SiftCAggC {
        nvals: x.nvals,
        nnull: x.nnull,
        min: x.min,
        max: x.max,
        sum_f: x.sum_f,
        sum: SiftW128C { lo: x.sum[0], hi: x.sum[1] as i64 },
        sumsq: SiftW128C { lo: x.sumsq[0], hi: x.sumsq[1] as i64 },
        zflags: x.zflags,
        flags: x.flags,
        has_sums: x.has_sums != 0,
    }))
}
pub(crate) fn net_schema_ok(seg: Segment<'_>) -> bool {
    seg.columns().iter().all(|c| c.parent < 0)
}
pub(crate) unsafe fn net_unit(
    seg: Segment<'_>,
    u: u32,
    live: &[u64],
    ndead: u32,
    cube: &mut StringInfoDataC,
    ecube: &mut StringInfoDataC,
    agg: &mut [SiftCAggC],
) -> Result<bool, SiftError> {
    unsafe {
        let r = seg.units()[u as usize];
        let (ncols, nl) = (seg.columns().len(), r.nrows - ndead);
        let (rec, len) = cseg_unit(seg, u)?;
        let base = unit_cube(seg, u)?;
        let elements = unit_ecube(seg, u)?;
        let (cb, clen) = base.address();
        let (eb_ptr, elen) = elements.address();
        if (base.is_empty() && elements.is_empty()) || !unit_xcube(seg, u)?.is_empty() {
            return Ok(false);
        }
        let mut v = SiftCUnitViewC::default();
        if !sift_cunit_parse(rec, len, seg.schema, &mut v) || v.nrows != r.nrows {
            return Err(seg_corrupt(format!("Unit {u} (SB {}) does not parse.", r.id)));
        }
        let mut dead = Vec::with_capacity((ndead as usize) + 1);
        dead.extend(crate::seg::dead::dead_ordinals(live, r.nrows as usize).take(ndead as usize));
        dead.push(r.nrows);
        let mut pcol = vec![
            SiftCPaggColC {
                key: ptr::null(),
                nulls: ptr::null(),
                ovf: ptr::null(),
                n: 0,
                ready: false,
                ranged: false,
                lo: 0,
                hi: 0,
            };
            ncols
        ];
        let mut val_vecs: Vec<Vec<i64>> = Vec::with_capacity(ncols);
        let mut null_vecs: Vec<Vec<u64>> = Vec::with_capacity(ncols);
        let allnull = vec![u64::MAX; col_nwords(r.nrows) + 1];
        for (c, def) in seg.columns().iter().enumerate() {
            let mut ch = SiftCChunkC::default();
            let ok_ch = host_out(false, |output, err| sift_r3_cunit_chunk(&v, c as i32, &mut ch, output, err))?;
            let absent = !ok_ch;
            if absent {
                ch.n = r.nrows;
                ch.nulls = allnull.as_ptr();
            }
            if !ch.ovf.is_null() || ch.n != r.nrows {
                return Ok(false);
            }
            let mut vals = vec![0i64; (ch.n as usize) + SIFT_COL_PAD / 8];
            if !absent {
                host_result!(sift_r3_cchunk_decode(&ch, vals.as_mut_ptr()))?;
            }
            let (mut k, mut prev) = (0usize, 0usize);
            for &d in &dead {
                let du = d as usize;
                let span = du - prev;
                if k != prev && span > 0 {
                    vals.copy_within(prev..du, k);
                }
                k += span;
                prev = du + 1;
            }
            let mut nulls_vec = Vec::new();
            let nulls_ptr = if !ch.nulls.is_null() {
                let nw = col_nwords(nl);
                nulls_vec.resize(nw + 1, 0u64);
                let live_sl = &live[..col_nwords(r.nrows)];
                let ch_nulls_sl = opt_slice(ch.nulls, col_nwords(r.nrows));
                let mut kk = 0usize;
                for i in 0..(r.nrows as usize) {
                    if ((live_sl[i / 64] >> (i % 64)) & 1) != 0 {
                        if ((ch_nulls_sl[i / 64] >> (i % 64)) & 1) != 0 {
                            nulls_vec[kk / 64] |= 1u64 << (kk % 64);
                        }
                        kk += 1;
                    }
                }
                if nulls_vec[..nw].iter().any(|&word| word != 0) { nulls_vec.as_ptr() } else { ptr::null() }
            } else {
                ptr::null()
            };
            let ready = def.store != SIFT_COLS_VAR && ch.enc != SIFT_COLENC_ISTR;
            let mut pc = SiftCPaggColC {
                key: vals.as_ptr(),
                nulls: nulls_ptr,
                ovf: ptr::null(),
                n: nl,
                ready,
                ranged: false,
                lo: 0,
                hi: 0,
            };
            let orig = unit_agg(seg, c as i32, u)?;
            if !ready {
                agg[c] = SiftCAggC { nvals: u32::MAX, ..Default::default() };
            } else {
                let mut z = SiftCZoneC::default();
                sift_cchunk_zone_keys(
                    opt_slice(vals.as_ptr(), nl as usize),
                    nulls_ptr,
                    ptr::null(),
                    nl,
                    u32::from(def.store),
                    &mut z,
                );
                pc.ranged = z.nvals > z.nnull;
                pc.lo = z.min;
                pc.hi = z.max;
                agg[c] = SiftCAggC {
                    nvals: z.nvals,
                    nnull: z.nnull,
                    min: z.min,
                    max: z.max,
                    sum_f: z.sum_f,
                    zflags: z.flags | (orig.zflags & SIFT_COLZ_JNULL),
                    has_sums: orig.has_sums,
                    ..Default::default()
                };
                if orig.has_sums {
                    let mut la = SiftCLeafAggC::default();
                    sift_cpagg_leaf_in(&pc, z.min, z.max, &mut la);
                    agg[c].sum = la.sum;
                    agg[c].sumsq = la.sumsq;
                    agg[c].flags = la.flags;
                }
            }
            pcol[c] = pc;
            val_vecs.push(vals);
            null_vecs.push(nulls_vec);
        }
        let built = sift_cpagg_cube_like(
            seg.schema,
            pcol.as_ptr(),
            nl,
            cb,
            clen,
            eb_ptr,
            elen,
            i32::from(seg.entry.format),
            ptr::from_mut(cube).cast(),
            ptr::from_mut(ecube).cast(),
        );
        drop(val_vecs);
        drop(null_vecs);
        built
    }
}
