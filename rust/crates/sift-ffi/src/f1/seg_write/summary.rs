//! Zones, pre-aggregates, superunits, and version sections for Format 1
//! segment writer (`seg_write/summary.c` cutover).

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef,
};
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::host_helpers::{host_alloc, host_free};
use crate::f1::abi::bm::{
    HLL_MAGIC, LST_MAGIC, LstHeaderC, LstLeafC, PAGG_MAGIC, RUNS_MAGIC, SETS_MAGIC,
    SIFT_COL_FORMAT_KEYGROUPS, SIFT_COL_FORMAT_KINDS, SIFT_SUPER_MAX_FAN, SUPER_KMAGIC,
    SUPER_MAGIC, SetsHeaderC, SetsLeafC, SiftSectionRefC, SuperHeaderC, VERS_MAGIC, VersHeaderC,
    VersUnitC, ZONES_MAGIC, ZoneArraysC, sift_lst_leaf, sift_lst_nsample, sift_lst_sampled,
    sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_delete, sift_r3_mcxt_reset,
    sift_r3_mcxt_switch, sift_r3_si_init, sift_r3_sw_write, sift_sw_tell,
};
use crate::f1::common::align8;
use crate::f1::common::check_host_st;
use crate::f1::common::zero_si;
use crate::f1::core::SIFT_COLZ_INLINE;
use crate::f1::core::SIFT_COLZ_JNULL;
use crate::f1::core::SIFT_COLZ_OVERFLOW;
use crate::f1::core::SIFT_PAGEMASK_WORDS;
use crate::f1::core::SiftCZoneC;
use crate::f1::core::f1_limit;
use crate::f1::pagg::super_leaf::{sift_cpagg_super_cube, sift_cpagg_super_leaf};
use crate::f1::pagg::types::{SiftCAggC, SiftCLeafAggC, SiftCSuperLeafC};
use crate::f1::seg_write::groups::segw_kg_close;
use crate::f1::seg_write::{
    ColSegWriter, LST_MIN_UNITS, MirrorPrio, SetAcc, segw_sw_pad8, segw_write_mirrored,
};

#[inline]
fn super_leaf_ok(def: &SiftColDef) -> bool {
    def.store == SIFT_COLS_INT || def.store == SIFT_COLS_STR
}

#[inline]
fn zone_block_size(def: &SiftColDef, nsb: u32) -> usize {
    let n = nsb as usize;
    align8(n * (3 * size_of::<u64>() + 3 * size_of::<u32>()))
        + if def.store == SIFT_COLS_STR {
            n * 4 * size_of::<u64>()
        } else {
            0
        }
}

#[inline]
fn lagg_block_size(nsb: u32) -> usize {
    align8((nsb as usize) * (4 * size_of::<u64>() + size_of::<u32>()))
}

#[inline]
fn pagg_version(minor: u8) -> u32 {
    sift_f1_store::f1_preagg::pagg_version_for_minor(minor)
}

#[inline]
fn pagg_hdr_size(ver: u32, ncols: usize) -> usize {
    sift_f1_store::f1_preagg::pagg_hdr_size(ver, ncols)
}

fn unit_agg_of(z: &SiftCZoneC, la: Option<&SiftCLeafAggC>) -> SiftCAggC {
    let mut a = SiftCAggC {
        nvals: z.nvals,
        nnull: z.nnull,
        min: z.min,
        max: z.max,
        zflags: z.flags,
        has_sums: la.is_some(),
        ..Default::default()
    };
    if let Some(la) = la {
        a.sum = la.sum;
        a.sumsq = la.sumsq;
        a.flags = la.flags;
    }
    a
}

unsafe fn extend_pod_raw<T>(out: &mut Vec<u8>, p: *const T, count: usize) {
    // SAFETY: caller guarantees `p` covers `count` readable `T` elements.
    out.extend_from_slice(unsafe {
        core::slice::from_raw_parts(p.cast::<u8>(), count * size_of::<T>())
    });
}

#[allow(clippy::too_many_arguments)]
unsafe fn append_super_leaf_aggs(
    w: &ColSegWriter,
    ncols: usize,
    nsu: usize,
    ua: &mut [SiftCAggC],
    require_multi: bool,
    out: &mut Vec<u8>,
    mut group_span: impl FnMut(usize) -> (usize, usize),
) {
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let def = unsafe { &*(*w.schema).cols.add(c) };
        if !super_leaf_ok(def) {
            continue;
        }
        let sums = def.store == SIFT_COLS_INT;
        for k in 0..nsu {
            let (first, count) = group_span(k);
            for (i, slot) in ua.iter_mut().enumerate().take(count) {
                let idx = (first + i) * ncols + c;
                // SAFETY: `first + i < w.nsb`.
                let z = unsafe { &*w.zones.add(idx) };
                let la = if sums {
                    // SAFETY: `idx < w.nsb * ncols`.
                    Some(unsafe { &*w.lagg.add(idx) })
                } else {
                    None
                };
                *slot = unit_agg_of(z, la);
            }
            let mut sl = SiftCSuperLeafC::default();
            // SAFETY: `sift_cpagg_super_leaf` is a Rust FFI helper.
            let ok = if require_multi && count < 2 {
                false
            } else {
                // SAFETY: `ua` covers `count` items.
                unsafe { sift_cpagg_super_leaf(ua.as_ptr(), count as u32, sums, &mut sl) }
            };
            if !ok {
                sl = SiftCSuperLeafC::default();
            }
            // SAFETY: `SiftCSuperLeafC` is 64-byte POD.
            unsafe { extend_pod_raw(out, &sl, 1) };
        }
    }
}

unsafe fn write_dir_and_si(
    sw: *mut core::ffi::c_void,
    dir: *const u64,
    dir_bytes: usize,
    si: &StringInfoDataC,
    pad: bool,
    write_empty_data: bool,
) -> Result<(), SiftError> {
    if pad {
        // SAFETY: aligns stream to 8 bytes.
        unsafe { segw_sw_pad8(sw)? };
    }
    crate::guard::host_try(|eb| {
        // SAFETY: writes directory bytes.
        unsafe { sift_r3_sw_write(sw, dir.cast(), dir_bytes, eb) }
    })?;
    if write_empty_data || si.len > 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: writes StringInfo payload bytes.
            unsafe { sift_r3_sw_write(sw, si.data.cast(), si.len as usize, eb) }
        })?;
    }
    Ok(())
}

unsafe fn build_key_super(w: &mut ColSegWriter, out: &mut Vec<u8>) -> Result<bool, SiftError> {
    // SAFETY: closes any open key group first.
    unsafe { segw_kg_close(w) }?;
    let Some(ref g) = w.kg else {
        return Ok(false);
    };
    if g.ng == 0 || w.nsb < 2 {
        return Ok(false);
    }
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let mut nleaf = 0u32;
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        if super_leaf_ok(unsafe { &*(*w.schema).cols.add(c) }) {
            nleaf += 1;
        }
    }
    let nsu = g.ng;
    let fan = u32::from(w.pagg.super_fan);
    let cubedir_off = if g.cube.len > 0 {
        (size_of::<SuperHeaderC>()
            + (nsu as usize) * 2 * size_of::<u64>()
            + size_of::<u64>()
            + (w.nsb as usize) * SIFT_PAGEMASK_WORDS * size_of::<u64>()
            + (nleaf as usize) * (nsu as usize) * size_of::<SiftCSuperLeafC>()) as u64
    } else {
        0
    };
    let h = SuperHeaderC {
        magic: SUPER_KMAGIC,
        fan,
        nsu,
        nleaf,
        cubedir_off,
        cube_bytes: g.cube.len as u64,
    };
    // SAFETY: POD slices for header, group arrays, pagemasks.
    unsafe {
        extend_pod_raw(out, &h, 1);
        extend_pod_raw(out, g.gfirst, nsu as usize);
        extend_pod_raw(out, g.gn, nsu as usize);
        out.extend_from_slice(&u64::from(fan).to_ne_bytes());
        extend_pod_raw(out, g.xsplit, nsu as usize);
        extend_pod_raw(out, w.pmask, (w.nsb as usize) * SIFT_PAGEMASK_WORDS);
    }
    let mut ua = vec![SiftCAggC::default(); SIFT_SUPER_MAX_FAN];
    // SAFETY: `g.gfirst`/`g.gn` cover `nsu`.
    unsafe {
        append_super_leaf_aggs(w, ncols, nsu as usize, &mut ua, false, out, |k| {
            (*g.gfirst.add(k) as usize, *g.gn.add(k) as usize)
        });
    }
    if cubedir_off != 0 {
        // SAFETY: `g.cubeoff` has `nsu + 1` entries and `g.cube.data` has `g.cube.len` bytes.
        unsafe {
            extend_pod_raw(out, g.cubeoff, (nsu as usize) + 1);
            extend_pod_raw(out, g.cube.data.cast::<u8>(), g.cube.len as usize);
        }
    }
    if g.sets.len > 0 {
        // SAFETY: `g.setsoff` has `nsu + 1` entries and `g.sets.data` has `g.sets.len` bytes.
        unsafe {
            extend_pod_raw(out, g.setsoff, (nsu as usize) + 1);
            extend_pod_raw(out, g.sets.data.cast::<u8>(), g.sets.len as usize);
        }
    }
    w.format = w.format.max(SIFT_COL_FORMAT_KEYGROUPS);
    Ok(true)
}

unsafe fn build_super(w: &mut ColSegWriter, out: &mut Vec<u8>) -> Result<bool, SiftError> {
    if w.kg.is_some() {
        // SAFETY: delegates to key-group builder.
        return unsafe { build_key_super(w, out) };
    }
    let nsb = w.nsb;
    let fan = u32::from(w.pagg.super_fan).min(nsb);
    if fan == 0 || nsb < 2 {
        return Ok(false);
    }
    let nsu = nsb.div_ceil(fan);
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let mut nleaf = 0u32;
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        if super_leaf_ok(unsafe { &*(*w.schema).cols.add(c) }) {
            nleaf += 1;
        }
    }
    let mut eb = SiftErrBuf::zeroed();
    let mut cx = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates scratch MemoryContext under `w.mcxt`.
        unsafe { sift_r3_mcxt_create(w.mcxt, c"sift col superunits".as_ptr(), false, &mut cx, eb) }
    })?;

    let mut cdir = vec![0u64; (nsu as usize) + 1];
    let mut cubes = zero_si();
    // SAFETY: initializes `cubes` in current context.
    let cur = unsafe { sift_r3_mcxt_current() };
    // SAFETY: pointers and bounds validated by segment writer invariants.
    let st = unsafe { sift_r3_si_init(cur, &mut cubes, &mut eb) };
    if st != sift_abi::SiftStatus::Ok {
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: cleans up `cx`.
        unsafe { sift_r3_mcxt_delete(cx, &mut eb2) };
        check_host_st(st, &eb)?;
    }

    // SAFETY: switches into `cx` for per-group merges, always restored before exit.
    let old = unsafe { sift_r3_mcxt_switch(cx) };
    let mut blobs = vec![ptr::null::<u8>(); fan as usize];
    let mut lens = vec![0u32; fan as usize];
    let merge_res = (|| -> Result<(), SiftError> {
        for k in 0..nsu {
            let n = fan.min(nsb - k * fan);
            let mut anycube = false;
            let before = cubes.len;
            cdir[k as usize] = before as u64;
            for i in 0..(n as usize) {
                let u = (k * fan) as usize + i;
                // SAFETY: `u + 1 <= nsb`.
                let (o0, o1) = unsafe { (*w.cubeoff.add(u), *w.cubeoff.add(u + 1)) };
                let blen = (o1 - o0) as u32;
                // SAFETY: `o0 <= w.cube.len`.
                blobs[i] = unsafe { w.cube.data.cast::<u8>().add(o0 as usize) };
                lens[i] = blen;
                anycube |= blen > 0;
            }
            if n >= 2
                && anycube
                // SAFETY: `sift_cpagg_super_cube` is a Rust FFI helper.
                && !unsafe {
                    sift_cpagg_super_cube(
                        w.schema,
                        blobs.as_ptr(),
                        lens.as_ptr(),
                        n,
                        (&mut cubes as *mut StringInfoDataC).cast(),
                    )
                }
            {
                cubes.len = before;
            }
            crate::guard::host_try(|eb| {
                // SAFETY: resets scratch context after each group.
                unsafe { sift_r3_mcxt_reset(cx, eb) }
            })?;
        }
        Ok(())
    })();
    // SAFETY: restores previous MemoryContext.
    unsafe { sift_r3_mcxt_switch(old) };
    let mut eb2 = SiftErrBuf::zeroed();
    // SAFETY: deletes scratch MemoryContext.
    let _ = unsafe { sift_r3_mcxt_delete(cx, &mut eb2) };
    if let Err(e) = merge_res {
        // SAFETY: frees `cubes` buffer on error.
        unsafe { host_free(cubes.data.cast()) };
        return Err(e);
    }

    cdir[nsu as usize] = cubes.len as u64;
    let cubedir_off = if cubes.len > 0 {
        align8(
            size_of::<SuperHeaderC>()
                + (nsb as usize) * SIFT_PAGEMASK_WORDS * size_of::<u64>()
                + (nleaf as usize) * (nsu as usize) * size_of::<SiftCSuperLeafC>(),
        ) as u64
    } else {
        0
    };
    let h = SuperHeaderC {
        magic: SUPER_MAGIC,
        fan,
        nsu,
        nleaf,
        cubedir_off,
        cube_bytes: cubes.len as u64,
    };
    // SAFETY: POD slices for header and pagemask.
    unsafe {
        extend_pod_raw(out, &h, 1);
        extend_pod_raw(out, w.pmask, (nsb as usize) * SIFT_PAGEMASK_WORDS);
    }
    let mut ua = vec![SiftCAggC::default(); fan as usize];
    // SAFETY: writes per-leaf superunit aggregate blocks.
    unsafe {
        append_super_leaf_aggs(w, ncols, nsu as usize, &mut ua, true, out, |k| {
            let ku = k as u32;
            ((ku * fan) as usize, fan.min(nsb - ku * fan) as usize)
        });
    }
    if cubedir_off != 0 {
        // SAFETY: `cdir` and `cubes` are valid.
        unsafe {
            extend_pod_raw(out, cdir.as_ptr(), (nsu as usize) + 1);
            extend_pod_raw(out, cubes.data.cast::<u8>(), cubes.len as usize);
        }
    }
    // SAFETY: frees `cubes.data`.
    unsafe { host_free(cubes.data.cast()) };
    Ok(true)
}

unsafe fn layout_blobs(
    w: &ColSegWriter,
    acc: *const SetAcc,
    at_io: &mut usize,
) -> (Vec<SetsLeafC>, u64, u64) {
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let mut at = *at_io;
    let start = at as u64;
    let mut count = 0usize;
    for c in 0..ncols {
        // SAFETY: `acc` has `ncols` entries.
        if unsafe { (*acc.add(c)).any } {
            count += 1;
        }
    }
    at += size_of::<SetsHeaderC>() + count * size_of::<SetsLeafC>();
    let mut sl = Vec::with_capacity(count);
    for c in 0..ncols {
        // SAFETY: `acc` has `ncols` entries.
        let a = unsafe { &*acc.add(c) };
        if a.any {
            at = align8(at);
            sl.push(SetsLeafC {
                leaf: c as u32,
                flags: a.kinds,
                dir_off: at as u64,
                bytes: a.blobs.len as u64,
            });
            at += ((w.nsb as usize) + 1) * size_of::<u64>() + (a.blobs.len as usize);
        }
    }
    let aligned = align8(at);
    *at_io = aligned;
    (sl, start, (aligned as u64) - start)
}

unsafe fn write_blobs(
    w: &mut ColSegWriter,
    acc: *const SetAcc,
    magic: u32,
    sl: &[SetsLeafC],
) -> Result<(), SiftError> {
    let sh = SetsHeaderC {
        magic,
        version: 1,
        nleaves: sl.len() as u32,
        nsb: w.nsb,
    };
    // SAFETY: pads and writes mirrored header + leaf records.
    unsafe {
        segw_sw_pad8(w.sw)?;
        segw_write_mirrored(
            w,
            MirrorPrio::Sets,
            core::slice::from_raw_parts(
                (&sh as *const SetsHeaderC).cast::<u8>(),
                size_of::<SetsHeaderC>(),
            ),
        )?;
        segw_write_mirrored(
            w,
            MirrorPrio::Sets,
            core::slice::from_raw_parts(sl.as_ptr().cast::<u8>(), size_of_val(sl)),
        )?;
    }
    for rec in sl {
        // SAFETY: `rec.leaf < ncols`.
        let a = unsafe { &*acc.add(rec.leaf as usize) };
        // SAFETY: pads and writes offset directory and blobs.
        unsafe { segw_sw_pad8(w.sw) }?;
        crate::guard::host_try(|eb| {
            // SAFETY: pointers and bounds validated by segment writer invariants.
            unsafe {
                sift_r3_sw_write(
                    w.sw,
                    a.off.cast(),
                    ((w.nsb as usize) + 1) * size_of::<u64>(),
                    eb,
                )
            }
        })?;
        if a.blobs.len > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: pointers and bounds validated by segment writer invariants.
                unsafe { sift_r3_sw_write(w.sw, a.blobs.data.cast(), a.blobs.len as usize, eb) }
            })?;
        }
    }
    // SAFETY: final 8-byte alignment.
    unsafe { segw_sw_pad8(w.sw) }?;
    Ok(())
}

unsafe fn write_pagg(w: &mut ColSegWriter) -> Result<(), SiftError> {
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let nsb = w.nsb;
    let ver = pagg_version(w.format);
    let hsz = pagg_hdr_size(ver, ncols);
    let mut at = hsz;
    let mut hbuf = vec![0u8; hsz];

    let mut super_buf: Vec<u8> = Vec::new();
    // SAFETY: builds superunit block if `ver > 3`.
    let has_super = ver > 3 && unsafe { build_super(w, &mut super_buf) }?;

    let put_u32 = |buf: &mut [u8], off: usize, v: u32| {
        buf[off..off + 4].copy_from_slice(&v.to_ne_bytes());
    };
    let put_u64 = |buf: &mut [u8], off: usize, v: u64| {
        buf[off..off + 8].copy_from_slice(&v.to_ne_bytes());
    };
    let lagg_slot = |idx: usize| 32 + idx * 8;

    put_u32(&mut hbuf, 0, PAGG_MAGIC);
    put_u32(&mut hbuf, 4, ver);
    put_u32(&mut hbuf, 8, ncols as u32);
    put_u32(&mut hbuf, 12, nsb);

    let mut lagg_offs = vec![0u64; ncols];
    for (c, slot) in lagg_offs.iter_mut().enumerate().take(ncols) {
        // SAFETY: `c < ncols`.
        if unsafe { (*(*w.schema).cols.add(c)).store } == SIFT_COLS_INT {
            *slot = at as u64;
            put_u64(&mut hbuf, lagg_slot(c), *slot);
            at += lagg_block_size(nsb);
        }
    }
    if w.cube.len > 0 {
        put_u64(&mut hbuf, 16, at as u64);
        put_u64(&mut hbuf, 24, w.cube.len as u64);
        at = align8(at + ((nsb as usize) + 1) * size_of::<u64>() + (w.cube.len as usize));
    }
    if w.ecube.len > 0 {
        put_u64(&mut hbuf, lagg_slot(ncols), at as u64);
        put_u64(&mut hbuf, lagg_slot(ncols + 1), w.ecube.len as u64);
        at = align8(at + ((nsb as usize) + 1) * size_of::<u64>() + (w.ecube.len as usize));
    }
    let sets = if ver > 2 && w.anysets {
        // SAFETY: `w.set` is valid when `w.anysets` is true.
        let (sl, start, bytes) = unsafe { layout_blobs(w, w.set, &mut at) };
        put_u64(&mut hbuf, lagg_slot(ncols + 2), start);
        put_u64(&mut hbuf, lagg_slot(ncols + 3), bytes);
        Some(sl)
    } else {
        None
    };
    if has_super {
        put_u64(&mut hbuf, lagg_slot(ncols + 4), at as u64);
        put_u64(&mut hbuf, lagg_slot(ncols + 5), super_buf.len() as u64);
        at = align8(at + super_buf.len());
    }
    let runs = if ver > 4 && w.anyruns {
        // SAFETY: `w.run` is valid when `w.anyruns` is true.
        let (sl, start, bytes) = unsafe { layout_blobs(w, w.run, &mut at) };
        put_u64(&mut hbuf, lagg_slot(ncols + 6), start);
        put_u64(&mut hbuf, lagg_slot(ncols + 7), bytes);
        Some(sl)
    } else {
        None
    };
    if ver > 5 && w.anyexc {
        at = align8(at);
        put_u64(&mut hbuf, lagg_slot(ncols + 8), at as u64);
        put_u64(&mut hbuf, lagg_slot(ncols + 9), w.xcube.len as u64);
        at = align8(at + ((nsb as usize) + 1) * size_of::<u64>() + (w.xcube.len as usize));
        if w.xecube.len > 0 {
            put_u64(&mut hbuf, lagg_slot(ncols + 10), at as u64);
            put_u64(&mut hbuf, lagg_slot(ncols + 11), w.xecube.len as u64);
            at = align8(at + ((nsb as usize) + 1) * size_of::<u64>() + (w.xecube.len as usize));
        }
    }
    let hlls = if ver > 6 && w.anyhll {
        // SAFETY: `w.hll` is valid when `w.anyhll` is true.
        let (sl, start, bytes) = unsafe { layout_blobs(w, w.hll, &mut at) };
        put_u64(&mut hbuf, lagg_slot(ncols + 12), start);
        put_u64(&mut hbuf, lagg_slot(ncols + 13), bytes);
        Some(sl)
    } else {
        None
    };
    if ver > 7 && w.ktab.len > 0 {
        put_u64(&mut hbuf, lagg_slot(ncols + 14), align8(at) as u64);
        put_u64(&mut hbuf, lagg_slot(ncols + 15), w.ktab.len as u64);
    }

    // SAFETY: writes PaggHeader mirrored.
    unsafe { segw_write_mirrored(w, MirrorPrio::Pagg, &hbuf) }?;
    let mut eb = SiftErrBuf::zeroed();
    let lb_sz = lagg_block_size(nsb);
    let mut blk = vec![0u8; lb_sz];
    for (c, &loff) in lagg_offs.iter().enumerate().take(ncols) {
        if loff == 0 {
            continue;
        }
        blk.fill(0);
        let n = nsb as usize;
        for u in 0..n {
            // SAFETY: `u * ncols + c < nsb * ncols`.
            let a = unsafe { &*w.lagg.add(u * ncols + c) };
            let slo_off = u * 8;
            let shi_off = (n + u) * 8;
            let qlo_off = (2 * n + u) * 8;
            let qhi_off = (3 * n + u) * 8;
            let fl_off = 4 * n * 8 + u * 4;
            blk[slo_off..slo_off + 8].copy_from_slice(&a.sum.lo.to_ne_bytes());
            blk[shi_off..shi_off + 8].copy_from_slice(&a.sum.hi.to_ne_bytes());
            blk[qlo_off..qlo_off + 8].copy_from_slice(&a.sumsq.lo.to_ne_bytes());
            blk[qhi_off..qhi_off + 8].copy_from_slice(&a.sumsq.hi.to_ne_bytes());
            blk[fl_off..fl_off + 4].copy_from_slice(&a.flags.to_ne_bytes());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: writes `blk` to `w.sw`.
            unsafe { sift_r3_sw_write(w.sw, blk.as_ptr().cast(), lb_sz, eb) }
        })?;
    }

    let dir_bytes = ((nsb as usize) + 1) * size_of::<u64>();
    if w.cube.len > 0 {
        // SAFETY: writes cube directory and blobs.
        unsafe { write_dir_and_si(w.sw, w.cubeoff, dir_bytes, &w.cube, false, true)? };
    }
    if w.ecube.len > 0 {
        // SAFETY: pads and writes element cube directory and blobs.
        unsafe { write_dir_and_si(w.sw, w.ecubeoff, dir_bytes, &w.ecube, true, true)? };
    }
    if let Some(ref sl) = sets {
        // SAFETY: writes SETS section.
        unsafe { write_blobs(w, w.set, SETS_MAGIC, sl) }?;
    }
    if has_super {
        // SAFETY: pads and writes superunit block.
        unsafe { segw_sw_pad8(w.sw) }?;
        let st =
            // SAFETY: pointers and bounds validated by segment writer invariants.
            unsafe { sift_r3_sw_write(w.sw, super_buf.as_ptr().cast(), super_buf.len(), &mut eb) };
        check_host_st(st, &eb)?;
    }
    if let Some(ref sl) = runs {
        // SAFETY: writes RUNS section.
        unsafe { write_blobs(w, w.run, RUNS_MAGIC, sl) }?;
    }
    if ver > 5 && w.anyexc {
        // SAFETY: pads and writes exception cubes.
        unsafe { write_dir_and_si(w.sw, w.xcubeoff, dir_bytes, &w.xcube, true, false)? };
        if w.xecube.len > 0 {
            // SAFETY: pads and writes exception element cubes.
            unsafe { write_dir_and_si(w.sw, w.xecubeoff, dir_bytes, &w.xecube, true, true)? };
        }
    }
    if let Some(ref sl) = hlls {
        // SAFETY: writes HLL section.
        unsafe { write_blobs(w, w.hll, HLL_MAGIC, sl) }?;
    }
    if ver > 7 && w.ktab.len > 0 {
        // SAFETY: pads and writes key tables.
        unsafe { segw_sw_pad8(w.sw) }?;
        let st =
            // SAFETY: pointers and bounds validated by segment writer invariants.
            unsafe { sift_r3_sw_write(w.sw, w.ktab.data.cast(), w.ktab.len as usize, &mut eb) };
        check_host_st(st, &eb)?;
    }
    Ok(())
}

pub(crate) unsafe fn segw_write_zones(
    w: &mut ColSegWriter,
    sec: &mut SiftSectionRefC,
) -> Result<(), SiftError> {
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let dirsz = 2 * size_of::<u32>() + ncols * size_of::<u64>();
    let dir_aligned = align8(dirsz);
    let mut at = dir_aligned;
    let mut dir = vec![0u8; dir_aligned];
    dir[0..4].copy_from_slice(&ZONES_MAGIC.to_ne_bytes());
    dir[4..8].copy_from_slice(&(ncols as u32).to_ne_bytes());

    let min_units = f1_limit(c"lst_min_units", LST_MIN_UNITS) as u32;
    if w.nsb >= min_units {
        let ns = sift_lst_nsample(w.nsb);
        let mut len = size_of::<LstHeaderC>() + ncols * size_of::<LstLeafC>();
        for c in 0..ncols {
            // SAFETY: `c < ncols`.
            if unsafe { sift_lst_sampled((*w.schema).cols.add(c)) } {
                len += 2 * (ns as usize) * size_of::<i64>();
            }
        }
        // SAFETY: allocates `w.lst` in `w.mcxt`.
        w.lst = unsafe { host_alloc(w.mcxt, len, 8, true) }.cast();
        w.lstlen = len;
        let lh = LstHeaderC {
            magic: LST_MAGIC,
            ncols: ncols as u32,
            nsb: w.nsb,
            nsample: ns,
            len: len as u64,
        };
        // SAFETY: `w.lst` has at least `sizeof(LstHeaderC)` bytes.
        unsafe { ptr::write(w.lst.cast::<LstHeaderC>(), lh) };
    }
    for c in 0..ncols {
        let pos = 8 + c * 8;
        dir[pos..pos + 8].copy_from_slice(&(at as u64).to_ne_bytes());
        // SAFETY: `c < ncols`.
        at += zone_block_size(unsafe { &*(*w.schema).cols.add(c) }, w.nsb);
    }

    // SAFETY: pads `w.sw` and writes zone directory mirrored.
    unsafe {
        segw_sw_pad8(w.sw)?;
        sec.off = sift_sw_tell(w.sw);
        segw_write_mirrored(w, MirrorPrio::Zones, &dir)?;
    }

    let nsb = w.nsb as usize;
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let def = unsafe { &*(*w.schema).cols.add(c) };
        let sz = zone_block_size(def, w.nsb);
        let mut blk = vec![0u64; sz.div_ceil(8)];
        let blk_ptr = blk.as_mut_ptr();
        let mn = blk_ptr;
        // SAFETY: offsets inside `blk` match `zone_block_size`.
        let mx = unsafe { mn.add(nsb) };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let sum = unsafe { mx.add(nsb) };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let nnull = unsafe { sum.add(nsb) }.cast::<u32>();
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let nvals = unsafe { nnull.add(nsb) };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let flags = unsafe { nvals.add(nsb) };
        let set_byte_off = align8(nsb * (3 * size_of::<u64>() + 3 * size_of::<u32>()));
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let set_ptr = unsafe { blk_ptr.cast::<u8>().add(set_byte_off) }.cast::<u64>();

        for u in 0..nsb {
            // SAFETY: `u * ncols + c < nsb * ncols`.
            let z = unsafe { &*w.zones.add(u * ncols + c) };
            // SAFETY: within `blk`.
            unsafe {
                *mn.add(u) = z.min as u64;
                *mx.add(u) = z.max as u64;
                *sum.add(u) = if def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8 {
                    z.sum_f.to_bits()
                } else {
                    z.sum_i as u64
                };
                *nnull.add(u) = z.nnull;
                *nvals.add(u) = z.nvals;
                *flags.add(u) = if w.format >= SIFT_COL_FORMAT_KINDS {
                    z.flags
                } else {
                    z.flags & !SIFT_COLZ_JNULL
                };
                if def.store == SIFT_COLS_STR {
                    ptr::copy_nonoverlapping(z.set.as_ptr(), set_ptr.add(u * 4), 4);
                }
            }
        }
        if !w.lst.is_null() {
            // SAFETY: `w.lst` begins with `LstHeaderC` followed by `ncols` `LstLeafC`s and samples.
            unsafe {
                let lh = &*w.lst.cast::<LstHeaderC>();
                let rec = w.lst.add(size_of::<LstHeaderC>()).cast::<LstLeafC>().add(c);
                let mut any_ovf = false;
                let mut any_inl = false;
                for u in 0..nsb {
                    let f = *flags.add(u);
                    any_ovf |= (f & SIFT_COLZ_OVERFLOW) != 0;
                    any_inl |= (f & SIFT_COLZ_INLINE) != 0;
                }
                let za = ZoneArraysC {
                    min: mn.cast(),
                    max: mx.cast(),
                    sum: sum.cast(),
                    nnull,
                    nvals,
                    flags,
                    set: ptr::null(),
                    wmin: ptr::null(),
                    wmax: ptr::null(),
                    wbad: ptr::null(),
                    any_ovf,
                    any_inl,
                };
                let lo: *mut i64 = if sift_lst_sampled(def) {
                    let mut sat = size_of::<LstHeaderC>() + ncols * size_of::<LstLeafC>();
                    for k in 0..c {
                        if sift_lst_sampled((*w.schema).cols.add(k)) {
                            sat += 2 * (lh.nsample as usize) * size_of::<i64>();
                        }
                    }
                    w.lst.add(sat).cast::<i64>()
                } else {
                    ptr::null_mut()
                };
                let hi = if lo.is_null() {
                    ptr::null_mut()
                } else {
                    lo.add(lh.nsample as usize)
                };
                sift_lst_leaf(def, c_int::from(w.format), w.nsb, &za, rec, lo, hi);
                if !lo.is_null() {
                    (*rec).sample_off = (lo.cast::<u8>()).offset_from(w.lst) as u64;
                }
            }
        }
        // SAFETY: `blk` covers `sz` bytes.
        let blk_bytes = unsafe { core::slice::from_raw_parts(blk_ptr.cast::<u8>(), sz) };
        // SAFETY: writes zone array mirrored.
        unsafe { segw_write_mirrored(w, MirrorPrio::ZoneArr, blk_bytes) }?;
    }

    // SAFETY: pads, writes pre-aggregates, pads, updates section length.
    unsafe {
        segw_sw_pad8(w.sw)?;
        write_pagg(w)?;
        segw_sw_pad8(w.sw)?;
        sec.len = sift_sw_tell(w.sw) - sec.off;
    }
    Ok(())
}

pub(crate) unsafe fn segw_write_vers(w: &ColSegWriter) -> Result<(), SiftError> {
    let h = VersHeaderC {
        magic: VERS_MAGIC,
        version: 1,
        nsb: w.nsb,
        flags: 0,
        min_xid: w.vmin,
        max_xid: w.vmax,
        blob_bytes: w.vblob.len as u64,
    };
    let mut eb = SiftErrBuf::zeroed();
    crate::guard::host_try(|eb| {
        // SAFETY: writes version header, unit directory, and vectors to `w.sw`.
        unsafe {
            sift_r3_sw_write(
                w.sw,
                (&h as *const VersHeaderC).cast(),
                size_of::<VersHeaderC>(),
                eb,
            )
        }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: pointers and bounds validated by segment writer invariants.
        unsafe {
            sift_r3_sw_write(
                w.sw,
                w.vunit.cast(),
                (w.nsb as usize) * size_of::<VersUnitC>(),
                eb,
            )
        }
    })?;
    if w.vblob.len > 0 {
        let st =
            // SAFETY: pointers and bounds validated by segment writer invariants.
            unsafe { sift_r3_sw_write(w.sw, w.vblob.data.cast(), w.vblob.len as usize, &mut eb) };
        check_host_st(st, &eb)?;
    }
    // SAFETY: pads stream to 8 bytes.
    unsafe { segw_sw_pad8(w.sw) }?;
    Ok(())
}
