//! Reads and builds net (post-delete) pre-aggregates for dirty Format 1 segments.
use crate::common::host_out;
use crate::core::enc::sift_cchunk_zone_keys;
use crate::core::unit_read::sift_cunit_parse;
use crate::core::wide::SiftW128C;
use crate::core::{SIFT_COLENC_ISTR, SIFT_COLZ_JNULL, SiftCChunkC, SiftCUnitViewC, SiftCZoneC};
use crate::pagg::build::sift_cpagg_leaf_in;
use crate::pagg::rollup_read::sift_cpagg_cube_like;
use crate::pagg::types::{SiftCAggC, SiftCLeafAggC};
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
use crate::table::host_helpers::{host_alloc, host_realloc};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
pub(crate) use sift_f1_store::seg_net_records::{NET_MAGIC, NET_TRAILER, NetAggC, NetHeaderC, NetUnitC};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
pub(crate) const NET_NONE: u32 = u32::MAX;
#[repr(C)]
pub(crate) struct SegNetC {
    h: NetHeaderC,
    pub unit: *mut NetUnitC,
    agg: *mut *mut NetAggC,
    buf: [*mut u8; 2],
    cap: [usize; 2],
    pub at: u64,
}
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
pub(crate) fn seg_net(seg: Segment<'_>) -> Result<*mut SegNetC, SiftError> {
    let pv = seg.state();
    if !pv.net_read.get() {
        pv.net_read.set(true);
        if (seg.entry.flags & SIFT_SEG_NET) != 0 {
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
                || at + (size_of::<NetHeaderC>() as u64) > size - NET_TRAILER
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
                || at + h.len > size - NET_TRAILER
                || h.units_off != (size_of::<NetHeaderC>() as u64)
                || h.agg_off < h.units_off + u64::from(seg.nsb) * (size_of::<NetUnitC>() as u64)
                || h.blob_off < h.agg_off + u64::from(h.ncols) * u64::from(seg.nsb) * (size_of::<NetAggC>() as u64)
                || h.len < h.blob_off
            {
                return Err(seg_corrupt(format!(
                    "The net pre-aggregates (0x{:08x}, {} units, {} leaves, {} bytes) do not fit the segment.",
                    h.magic, h.nsb, h.ncols, h.len
                )));
            }
            let units_bytes = (seg.nsb as usize) * size_of::<NetUnitC>();
            // SAFETY: `seg.mcxt` is live; allocations live as long as the segment.
            let n: *mut SegNetC = unsafe {
                let n: *mut SegNetC = host_alloc(seg.mcxt, size_of::<SegNetC>(), 8, true).cast();
                let nr = &mut *n;
                nr.at = at;
                nr.h = h;
                nr.unit = host_alloc(seg.mcxt, units_bytes.max(1), 8, false).cast();
                nr.agg = host_alloc(seg.mcxt, (h.ncols as usize).max(1) * size_of::<*mut NetAggC>(), 8, true).cast();
                seg.read(at + h.units_off, opt_slice_mut(nr.unit, seg.nsb as usize))?;
                for (u, nu) in opt_slice(nr.unit, seg.nsb as usize).iter().enumerate() {
                    if nu.off + u64::from(nu.len[0]) + u64::from(nu.len[1]) > h.len - h.blob_off {
                        return Err(seg_corrupt(format!(
                            "The net pre-aggregates of unit {u} lie outside the sidecar."
                        )));
                    }
                }
                n
            };
            pv.net.set(n.cast());
        }
    }
    Ok(pv.net.get().cast())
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
    let n = seg_net(seg)?;
    // SAFETY: `seg_net` returns null or a valid `SegNetC` allocated in `seg.mcxt`.
    let Some(nr) = (unsafe { n.as_ref() }) else {
        return Ok(false);
    };
    // SAFETY: `nr.unit` holds `seg.nsb` units.
    let nu = unsafe { &opt_slice(nr.unit, seg.nsb as usize)[u as usize] };
    Ok(nu.ndead == ndead && (nu.len[0] + nu.len[1]) > 0)
}
pub(crate) fn net_blob(seg: Segment<'_>, u: u32, kind: c_int) -> Result<(*const u8, u32), SiftError> {
    let n = seg_net(seg)?;
    // SAFETY: caller only calls `net_blob` when `net_has` succeeded, so `n` is non-null and in `seg.mcxt`.
    unsafe {
        let wr = &mut *n;
        let k = kind as usize;
        let (at, blob_off) = (wr.at, wr.h.blob_off);
        let nu = opt_slice(wr.unit, seg.nsb as usize)[u as usize];
        let len = nu.len[k];
        if len == 0 {
            return Ok((ptr::null(), 0));
        }
        if (len as usize) > wr.cap[k] {
            wr.cap[k] = (len as usize).max(2 * wr.cap[k]);
            wr.buf[k] = if wr.buf[k].is_null() {
                host_alloc(seg.mcxt, wr.cap[k], 8, false).cast()
            } else {
                host_realloc(wr.buf[k].cast(), wr.cap[k]).cast()
            };
        }
        let off = at + blob_off + nu.off + if k == 1 { u64::from(nu.len[0]) } else { 0 };
        seg.read(off, opt_slice_mut(wr.buf[k], len as usize))?;
        Ok((wr.buf[k], len))
    }
}
pub(crate) fn net_agg(seg: Segment<'_>, col: c_int, u: u32) -> Result<Option<SiftCAggC>, SiftError> {
    let n = seg_net(seg)?;
    let c = col as usize;
    let ncols = seg.columns().len();
    let nsb = seg.nsb as usize;
    // SAFETY: `n` is non-null and allocated in `seg.mcxt`; `agg_sl` has `ncols` slots.
    unsafe {
        let nr = &*n;
        let agg_sl = opt_slice_mut(nr.agg, ncols);
        if agg_sl[c].is_null() {
            let bytes = nsb * size_of::<NetAggC>();
            let blk: *mut NetAggC = host_alloc(seg.mcxt, bytes.max(1), 8, false).cast();
            let off = (nr.at + nr.h.agg_off) + (c as u64) * (bytes as u64);
            seg.read(off, opt_slice_mut(blk, nsb))?;
            agg_sl[c] = blk;
        }
        let x = &opt_slice(agg_sl[c], nsb)[u as usize];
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
}
pub(crate) fn net_schema_ok(seg: Segment<'_>) -> bool {
    seg.columns().iter().all(|c| c.parent < 0)
}
pub(crate) unsafe fn net_unit(
    seg: Segment<'_>,
    u: u32,
    live: &[u64],
    ndead: u32,
    cube: *mut StringInfoDataC,
    ecube: *mut StringInfoDataC,
    agg: &mut [SiftCAggC],
) -> Result<bool, SiftError> {
    unsafe {
        let r = seg.units()[u as usize];
        let (ncols, nl) = (seg.columns().len(), r.nrows - ndead);
        let (rec, len) = cseg_unit(seg, u)?;
        let (cb, clen) = unit_cube(seg, u)?.address();
        let (eb_ptr, elen) = unit_ecube(seg, u)?.address();
        if (clen + elen) == 0 || !unit_xcube(seg, u)?.is_empty() {
            return Ok(false);
        }
        let mut v = SiftCUnitViewC::default();
        if !sift_cunit_parse(rec, len, seg.schema, &mut v) || v.nrows != r.nrows {
            return Err(seg_corrupt(format!("Unit {u} (SB {}) does not parse.", r.id)));
        }
        let mut dead = Vec::with_capacity((ndead as usize) + 1);
        for (w, &lw) in live[..col_nwords(r.nrows)].iter().enumerate() {
            let mut x = !lw;
            while x != 0 && dead.len() < (ndead as usize) {
                let row = (w as u32) * 64 + x.trailing_zeros();
                if row >= r.nrows {
                    break;
                }
                dead.push(row);
                x &= x - 1;
            }
            if dead.len() >= (ndead as usize) {
                break;
            }
        }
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
            cube.cast(),
            ecube.cast(),
        );
        drop(val_vecs);
        drop(null_vecs);
        built
    }
}
