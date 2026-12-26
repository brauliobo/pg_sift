//! Format 1 net pre-aggregates sidecar for dirty units (`seg/net.c` cutover).

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SIFT_COLS_VAR;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::f1_runs::SiftCPaggColC;
use crate::am_table_ffi::host_helpers::{host_alloc, host_realloc};
use crate::f1::common::check_host_st;
use crate::f1::core::SIFT_COLENC_ISTR;
use crate::f1::core::SIFT_COLZ_JNULL;
use crate::f1::core::SiftCChunkC;
use crate::f1::core::SiftCUnitViewC;
use crate::f1::core::SiftCZoneC;
use crate::f1::core::enc::sift_cchunk_zone_keys;
use crate::f1::core::unit_read::sift_cunit_parse;
use crate::f1::core::wide::SiftW128C;
use crate::f1::pagg::build::sift_cpagg_leaf_in;
use crate::f1::pagg::rollup_read::sift_cpagg_cube_like;
use crate::f1::pagg::types::{SiftCAggC, SiftCLeafAggC};
use crate::f1::seg::{
    SIFT_COL_PAD, SIFT_PAGE_PAYLOAD_U64, SIFT_SEG_NET, SiftColSegmentC, payload_bytes, seg_corrupt,
    sift_r3_cchunk_decode, sift_r3_cseg_agg, sift_r3_cseg_cube, sift_r3_cseg_ecube,
    sift_r3_cseg_live, sift_r3_cseg_unit, sift_r3_cseg_xcube, sift_r3_cunit_chunk,
    sift_r3_seg_read, sift_r3_unit_dirty,
};

pub(crate) const NET_MAGIC: u32 = 0x5445_474E;
pub(crate) const NET_TRAILER: u64 = 16;
pub(crate) const NET_NONE: u32 = u32::MAX;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct NetHeaderC {
    pub magic: u32,
    pub nsb: u32,
    pub ncols: u32,
    pub pad: u32,
    pub units_off: u64,
    pub agg_off: u64,
    pub blob_off: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct NetUnitC {
    pub ndead: u32,
    pub len: [u32; 2],
    pub pad: u32,
    pub off: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, PartialEq)]
pub(crate) struct NetAggC {
    pub nvals: u32,
    nnull: u32,
    min: i64,
    max: i64,
    sum_f: f64,
    sum: [u64; 2],
    sumsq: [u64; 2],
    zflags: u32,
    flags: u32,
    has_sums: u32,
    pub pad: u32,
}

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

pub(crate) unsafe fn seg_net(seg: *mut SiftColSegmentC) -> Result<*mut SegNetC, SiftError> {
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
    let pv = unsafe { &mut *s.priv_ptr };
    if !pv.net_read {
        pv.net_read = true;
        if (s.entry.flags & SIFT_SEG_NET) != 0 {
            let size = payload_bytes(s.sr.npages);
            if size < NET_TRAILER {
                return Err(seg_corrupt(format!(
                    "The directory entry says the segment has net pre-aggregates, the stream ends at {size}."
                )));
            }
            let mut trailer = [0u64; 2];
            crate::guard::host_try(|eb| {
                // SAFETY: reads 16-byte trailer at end of stream.
                unsafe {
                    sift_r3_seg_read(
                        seg,
                        size - NET_TRAILER,
                        NET_TRAILER as usize,
                        trailer.as_mut_ptr().cast(),
                        eb,
                    )
                }
            })?;
            // SAFETY: allocates `SegNetC` in `s.mcxt`.
            let n: *mut SegNetC =
                unsafe { host_alloc(s.mcxt, size_of::<SegNetC>(), 8, true) }.cast();
            // SAFETY: `n` is valid.
            let nr = unsafe { &mut *n };
            nr.at = trailer[1];
            if trailer[0] != u64::from(NET_MAGIC)
                || !nr.at.is_multiple_of(SIFT_PAGE_PAYLOAD_U64)
                || nr.at + (size_of::<NetHeaderC>() as u64) > size - NET_TRAILER
            {
                return Err(seg_corrupt(format!(
                    "The trailer of the net pre-aggregates (0x{:x}, at {}) does not fit the stream of {size} bytes.",
                    trailer[0], trailer[1]
                )));
            }
            crate::guard::host_try(|eb| {
                // SAFETY: reads `NetHeaderC`.
                unsafe {
                    sift_r3_seg_read(
                        seg,
                        nr.at,
                        size_of::<NetHeaderC>(),
                        (&mut nr.h as *mut NetHeaderC).cast(),
                        eb,
                    )
                }
            })?;
            // SAFETY: `s.schema` is valid.
            let ncols = unsafe { (*s.schema).ncols as u32 };
            if nr.h.magic != NET_MAGIC
                || nr.h.nsb != s.nsb
                || nr.h.ncols != ncols
                || nr.at + nr.h.len > size - NET_TRAILER
                || nr.h.units_off != (size_of::<NetHeaderC>() as u64)
                || nr.h.agg_off < nr.h.units_off + u64::from(s.nsb) * (size_of::<NetUnitC>() as u64)
                || nr.h.blob_off
                    < nr.h.agg_off
                        + u64::from(nr.h.ncols) * u64::from(s.nsb) * (size_of::<NetAggC>() as u64)
                || nr.h.len < nr.h.blob_off
            {
                return Err(seg_corrupt(format!(
                    "The net pre-aggregates (0x{:08x}, {} units, {} leaves, {} bytes) do not fit the segment.",
                    nr.h.magic, nr.h.nsb, nr.h.ncols, nr.h.len
                )));
            }
            let units_bytes = (s.nsb as usize) * size_of::<NetUnitC>();
            // SAFETY: allocates `unit` and `agg` arrays in `s.mcxt`.
            unsafe {
                nr.unit = host_alloc(s.mcxt, units_bytes.max(1), 8, false).cast();
                nr.agg = host_alloc(
                    s.mcxt,
                    (nr.h.ncols as usize).max(1) * size_of::<*mut NetAggC>(),
                    8,
                    true,
                )
                .cast();
            }
            crate::guard::host_try(|eb| {
                // SAFETY: reads unit records.
                unsafe {
                    sift_r3_seg_read(seg, nr.at + nr.h.units_off, units_bytes, nr.unit.cast(), eb)
                }
            })?;
            for u in 0..s.nsb {
                // SAFETY: `u < s.nsb`.
                let nu = unsafe { &*nr.unit.add(u as usize) };
                if nu.off + u64::from(nu.len[0]) + u64::from(nu.len[1]) > nr.h.len - nr.h.blob_off {
                    return Err(seg_corrupt(format!(
                        "The net pre-aggregates of unit {u} lie outside the sidecar."
                    )));
                }
            }
            pv.net = n.cast();
        }
    }
    Ok(pv.net.cast())
}

pub(crate) unsafe fn live_dead_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    live: *mut u64,
) -> Result<u32, SiftError> {
    let mut dirty = false;
    crate::guard::host_try(|eb| {
        // SAFETY: checks whether unit `u` is dirty.
        unsafe { sift_r3_unit_dirty(seg, u, &mut dirty, eb) }
    })?;
    if !dirty {
        return Ok(0);
    }
    crate::guard::host_try(|eb| {
        // SAFETY: reads live bitmap for unit `u`.
        unsafe { sift_r3_cseg_live(seg, u, live, eb) }
    })?;
    // SAFETY: `seg.sbdir[u]` is valid.
    let n = unsafe { (*(*seg).sbdir.add(u as usize)).nrows };
    let nw = col_nwords(n);
    let mut alive = 0u32;
    for w in 0..nw {
        // SAFETY: `live` has `nw` words.
        alive += unsafe { *live.add(w) }.count_ones();
    }
    Ok(n - alive)
}

pub(crate) unsafe fn net_has_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    ndead: u32,
) -> Result<bool, SiftError> {
    // SAFETY: loads net header if present.
    let n = unsafe { seg_net(seg) }?;
    if n.is_null() {
        return Ok(false);
    }
    // SAFETY: `u < nsb`.
    let nu = unsafe { &*(*n).unit.add(u as usize) };
    Ok(nu.ndead == ndead && (nu.len[0] + nu.len[1]) > 0)
}

pub(crate) unsafe fn net_blob_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    kind: c_int,
    len_out: &mut u32,
) -> Result<*const u8, SiftError> {
    // SAFETY: loads net sidecar.
    let w = unsafe { seg_net(seg) }?;
    let k = kind as usize;
    // SAFETY: `w` is non-null (caller checked `net_has`) and `u < nsb`.
    let (at, blob_off, nu) = unsafe { ((*w).at, (*w).h.blob_off, *(*w).unit.add(u as usize)) };
    *len_out = nu.len[k];
    if *len_out == 0 {
        return Ok(ptr::null());
    }
    // SAFETY: grows scratch buffer in `seg.mcxt` if needed.
    unsafe {
        let wr = &mut *w;
        if (*len_out as usize) > wr.cap[k] {
            wr.cap[k] = (*len_out as usize).max(2 * wr.cap[k]);
            wr.buf[k] = if wr.buf[k].is_null() {
                host_alloc((*seg).mcxt, wr.cap[k], 8, false).cast()
            } else {
                host_realloc(wr.buf[k].cast(), wr.cap[k]).cast()
            };
        }
        let mut eb = SiftErrBuf::zeroed();
        let off = at + blob_off + nu.off + if k == 1 { u64::from(nu.len[0]) } else { 0 };
        let st = sift_r3_seg_read(seg, off, *len_out as usize, wr.buf[k].cast(), &mut eb);
        check_host_st(st, &eb)?;
        Ok(wr.buf[k])
    }
}

pub(crate) unsafe fn net_agg_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    a: *mut SiftCAggC,
) -> Result<bool, SiftError> {
    // SAFETY: loads net sidecar.
    let n = unsafe { seg_net(seg) }?;
    let c = col as usize;
    // SAFETY: `n` is valid and `seg.nsb` matches `n.h.nsb`.
    let nsb = unsafe { (*seg).nsb as usize };
    // SAFETY: reads leaf agg array on first use.
    let slot = unsafe { (*n).agg.add(c) };
    // SAFETY: `slot` is valid.
    if unsafe { (*slot).is_null() } {
        let bytes = nsb * size_of::<NetAggC>();
        // SAFETY: allocates in `seg.mcxt`.
        let blk: *mut NetAggC = unsafe { host_alloc((*seg).mcxt, bytes.max(1), 8, false) }.cast();
        // SAFETY: reads `bytes` from sidecar.
        let off = unsafe { (*n).at + (*n).h.agg_off } + (c as u64) * (bytes as u64);
        crate::guard::host_try(|eb| {
            // SAFETY: `blk` has `bytes` writable bytes.
            unsafe { sift_r3_seg_read(seg, off, bytes, blk.cast(), eb) }
        })?;
        // SAFETY: caches `blk`.
        unsafe { *slot = blk };
    }
    // SAFETY: `u < nsb`.
    let x = unsafe { &*(*slot).add(u as usize) };
    if x.nvals == u32::MAX {
        return Ok(false);
    }
    // SAFETY: populates `*a`.
    unsafe {
        *a = SiftCAggC {
            nvals: x.nvals,
            nnull: x.nnull,
            min: x.min,
            max: x.max,
            sum_f: x.sum_f,
            sum: SiftW128C {
                lo: x.sum[0],
                hi: x.sum[1] as i64,
            },
            sumsq: SiftW128C {
                lo: x.sumsq[0],
                hi: x.sumsq[1] as i64,
            },
            zflags: x.zflags,
            flags: x.flags,
            has_sums: x.has_sums != 0,
        };
    }
    Ok(true)
}

pub(crate) unsafe fn net_schema_ok(seg: &SiftColSegmentC) -> bool {
    // SAFETY: `seg.schema` is valid.
    let sc = unsafe { &*seg.schema };
    for c in 0..(sc.ncols as usize) {
        // SAFETY: `c < ncols`.
        if unsafe { (*sc.cols.add(c)).parent } >= 0 {
            return false;
        }
    }
    true
}

pub(crate) unsafe fn net_unit(
    seg: *mut SiftColSegmentC,
    u: u32,
    live: *const u64,
    ndead: u32,
    cube: *mut StringInfoDataC,
    ecube: *mut StringInfoDataC,
    agg: &mut [SiftCAggC],
) -> Result<bool, SiftError> {
    // SAFETY: `seg`, `seg.sbdir[u]`, and `seg.schema` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.sbdir.add` is valid and within bounds per caller contract.
    let r = unsafe { *s.sbdir.add(u as usize) };
    // SAFETY: `s.schema` is valid and properly aligned per caller contract.
    let sc = unsafe { &*s.schema };
    let ncols = sc.ncols as usize;
    let nl = r.nrows - ndead;
    let (mut len, mut clen, mut elen, mut xlen) = (0u32, 0u32, 0u32, 0u32);
    let (mut rec, mut cb, mut eb_ptr, mut xb) =
        (ptr::null(), ptr::null(), ptr::null(), ptr::null());
    // SAFETY: reads unit, cube, ecube, xcube payloads under `SIFT_HOST_TRY`.
    unsafe {
        for (f, lp, pp) in [
            (
                sift_r3_cseg_unit
                    as unsafe extern "C" fn(
                        *mut SiftColSegmentC,
                        u32,
                        *mut u32,
                        *mut *const u8,
                        *mut SiftErrBuf,
                    ) -> sift_abi::SiftStatus,
                &mut len,
                &mut rec,
            ),
            (sift_r3_cseg_cube, &mut clen, &mut cb),
            (sift_r3_cseg_ecube, &mut elen, &mut eb_ptr),
            (sift_r3_cseg_xcube, &mut xlen, &mut xb),
        ] {
            crate::guard::host_try(|err| f(seg, u, lp, pp, err))?;
        }
    }
    if (clen + elen) == 0 || !xb.is_null() {
        return Ok(false);
    }
    // SAFETY: zero-init `SiftCUnitViewC` and parse unit.
    let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
    // SAFETY: `sift_cunit_parse` is a Rust FFI helper.
    if !unsafe { sift_cunit_parse(rec, len, s.schema, &mut v) } || v.nrows != r.nrows {
        return Err(seg_corrupt(format!(
            "Unit {u} (SB {}) does not parse.",
            r.id
        )));
    }
    let mut dead = Vec::with_capacity((ndead as usize) + 1);
    // SAFETY: `live` covers `r.nrows` bits.
    unsafe {
        let live_words = core::slice::from_raw_parts(live, col_nwords(r.nrows));
        for (w, &lw) in live_words.iter().enumerate() {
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

    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let def = unsafe { &*sc.cols.add(c) };
        // SAFETY: zero-init `SiftCChunkC`.
        let mut ch: SiftCChunkC = unsafe { core::mem::zeroed() };
        let mut ok_ch = false;
        crate::guard::host_try(|err| {
            // SAFETY: parses chunk `c`.
            unsafe { sift_r3_cunit_chunk(&v, c as c_int, &mut ch, &mut ok_ch, err) }
        })?;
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
            crate::guard::host_try(|err| {
                // SAFETY: decodes chunk into `vals`.
                unsafe { sift_r3_cchunk_decode(&ch, vals.as_mut_ptr(), err) }
            })?;
        }
        let mut k = 0usize;
        let mut prev = 0usize;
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
            let mut kk = 0usize;
            for i in 0..(r.nrows as usize) {
                // SAFETY: `live` and `ch.nulls` cover `r.nrows` bits.
                if (unsafe { *live.add(i / 64) } >> (i % 64)) & 1 != 0 {
                    // SAFETY: `i < r.nrows`.
                    if !ch.nulls.is_null()
                        // SAFETY: `ch.nulls.add` is valid and within bounds per caller contract.
                        && (unsafe { *ch.nulls.add(i / 64) } >> (i % 64)) & 1 != 0
                    {
                        nulls_vec[kk / 64] |= 1u64 << (kk % 64);
                    }
                    kk += 1;
                }
            }
            if nulls_vec[..nw].iter().any(|&word| word != 0) {
                nulls_vec.as_ptr()
            } else {
                ptr::null()
            }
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
        let mut orig = SiftCAggC::default();
        crate::guard::host_try(|err| {
            // SAFETY: reads original unit aggregate.
            unsafe { sift_r3_cseg_agg(seg, c as c_int, u, &mut orig, err) }
        })?;
        if !ready {
            agg[c] = SiftCAggC {
                nvals: u32::MAX,
                ..Default::default()
            };
        } else {
            let mut z = SiftCZoneC::default();
            // SAFETY: computes zone over live keys.
            unsafe {
                sift_cchunk_zone_keys(
                    vals.as_ptr(),
                    nulls_ptr,
                    ptr::null(),
                    nl,
                    u32::from(def.store),
                    &mut z,
                );
            }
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
                // SAFETY: `sift_cpagg_leaf_in` is a Rust FFI helper.
                unsafe { sift_cpagg_leaf_in(&pc, z.min, z.max, &mut la) };
                agg[c].sum = la.sum;
                agg[c].sumsq = la.sumsq;
                agg[c].flags = la.flags;
            }
        }
        pcol[c] = pc;
        val_vecs.push(vals);
        null_vecs.push(nulls_vec);
    }
    // SAFETY: `sift_cpagg_cube_like` is a Rust FFI helper.
    let built = unsafe {
        sift_cpagg_cube_like(
            s.schema,
            pcol.as_ptr(),
            nl,
            cb,
            clen,
            eb_ptr,
            elen,
            i32::from(s.entry.format),
            cube.cast(),
            ecube.cast(),
        )
    };
    drop(val_vecs);
    drop(null_vecs);
    Ok(built)
}
