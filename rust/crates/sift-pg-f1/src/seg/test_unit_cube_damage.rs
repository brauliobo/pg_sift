//! Rust test harnesses replacing `src/col/f1/test/{unit_damage,cube_damage}.c`.

use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_delete;
use crate::seg::pagg::cseg_cube_impl;
use crate::seg::seg_core::cseg_unit_impl;
use core::ffi::{CStr, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::col::pg_prim::{
    sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_pfree, sift_cpg_strinfo_init,
    sift_host_pg_mcxt_reset,
};
use crate::core::chunk::{sift_cchunk_parse, sift_rs_cchunk_strs};
use crate::core::chunk_dec::sift_rs_cchunk_decode;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_chunk, sift_rs_cunit_keys};
use crate::core::{SiftCChunkC, SiftCUnitViewC};
use crate::pagg::read::{sift_cpagg_census, sift_cpagg_decode};
use crate::pagg::rollup_read::sift_cpagg_rollup_decode;
use crate::pagg::types::{
    SiftCHistC, SiftCPaggCensusC, SiftCPaggSpecC, SiftCRollupC, sift_cpagg_cal_key_ok,
};
use crate::seg::SiftColSegmentC;
use crate::seg::pagg::{sift_rs_cseg_ecube, sift_rs_cseg_rollup};
use crate::table::col::api::{SiftColSchema, sift_cschema_parse, sift_cschema_serialize};
use crate::table::col::gorder::StringInfoDataC;

use crate::consts::{SIFT_COL_PAD, SIFT_COLENC_STRS, SIFT_PAGG_CAL};
const DAMAGE_POSITIONS: u32 = 600;
use crate::seg::test_set_damage::TEST_VALS;

pub use sift_pg_col::host::types::SiftTestDamageC;

fn cube_sound(sc: &SiftColSchema, h: &SiftCHistC) -> bool {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        for d in 0..(h.ndims as usize) {
            let hd = &h.dim[d];
            if hd.leaf >= SIFT_PAGG_CAL {
                let lim = hd.ngroups - u32::from(hd.has_null);
                let col_type =
                    c_int::from((*sc.cols.add((hd.leaf % SIFT_PAGG_CAL) as usize)).col_type);
                let grain = hd.leaf / SIFT_PAGG_CAL;
                for g in 0..(lim as usize) {
                    let k = *hd.key.add(g);
                    if !sift_cpagg_cal_key_ok(col_type, grain, k)
                        || (g > 0 && k <= *hd.key.add(g - 1))
                    {
                        return false;
                    }
                }
            }
            for m in 0..(hd.nmeas as usize) {
                if hd.min[m].is_null() {
                    continue;
                }
                for g in 0..(hd.ngroups as usize) {
                    if *hd.nn[m].add(g) > 0 && *hd.min[m].add(g) > *hd.max[m].add(g) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

fn census_odd_units(
    sc: *const SiftColSchema,
    spec: *const SiftCPaggSpecC,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
) -> i64 {
    let mut c = MaybeUninit::<SiftCPaggCensusC>::zeroed();
    // SAFETY: `spec`, `sc`, `blob[..len]`, `eblob[..elen]` are valid per caller.
    unsafe {
        sift_cpagg_census(
            sc,
            spec,
            (*spec).minmax,
            blob,
            len,
            eblob,
            elen,
            c.as_mut_ptr(),
        );
        i64::from(c.assume_init().odd)
    }
}

/// Direct C-ABI implementation of `sift_test_cube_damage` (`src/col/f1/portable.h`).
///
/// # Safety
/// `sc`, `blob[..len]`, `cx`, and `r` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_cube_damage(
    sc: *const SiftColSchema,
    spec: *const SiftCPaggSpecC,
    blob: *const u8,
    len: u32,
    eblob: *const u8,
    elen: u32,
    cx: *mut HostMemCtx,
    r: *mut SiftTestDamageC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let len_u = len as usize;
        let (orig, r) = (core::slice::from_raw_parts(blob, len_u), &mut *r);
        let mut copy = vec![0u8; len_u];
        let mut h = MaybeUninit::<SiftCHistC>::zeroed();
        let mut eb = SiftErrBuf::uninit_header();
        r.blobs += 1;
        let _ = sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr());
        if sift_cpagg_decode(sc, blob, len, cx, h.as_mut_ptr()) {
            let hv = h.assume_init();
            r.intact += 1;
            r.minmax += i64::from(hv.dim[0].minmax);
            for d in 0..(hv.ndims as usize) {
                if hv.dim[d].leaf >= SIFT_PAGG_CAL {
                    r.calendar += 1;
                    break;
                }
            }
        }
        let eff_elen = if eblob.is_null() { 0 } else { elen };
        for l in 0..len {
            let _ = sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr());
            copy[..l as usize].copy_from_slice(&orig[..l as usize]);
            r.cut += 1;
            if sift_cpagg_decode(sc, copy.as_ptr(), l, cx, h.as_mut_ptr()) {
                r.cut_accepted += 1;
            }
            if !spec.is_null() {
                r.census_cut_odd += census_odd_units(sc, spec, copy.as_ptr(), l, eblob, eff_elen);
            }
        }
        for i in 0..len_u {
            for &vbyte in &TEST_VALS {
                copy.copy_from_slice(orig);
                if copy[i] == vbyte {
                    continue;
                }
                copy[i] = vbyte;
                let _ = sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr());
                r.damaged += 1;
                if !spec.is_null() {
                    r.census_odd += census_odd_units(sc, spec, copy.as_ptr(), len, eblob, eff_elen);
                }
                if sift_cpagg_decode(sc, copy.as_ptr(), len, cx, h.as_mut_ptr()) {
                    let hv = h.assume_init();
                    r.accepted += 1;
                    if !cube_sound(&*(sc), &hv) {
                        r.unsound += 1;
                    }
                }
            }
        }
    }
}

/// Runs cube or row-rollup damage tests on one stored unit (`seg`, `u`).
///
/// # Safety
/// `seg`, `spec`, `cx`, `r` must be valid pointers.
pub unsafe fn sift_rs_test_unit_cube_damage(
    seg: *mut SiftColSegmentC,
    u: u32,
    rows: bool,
    spec: *const SiftCPaggSpecC,
    cx: *mut HostMemCtx,
    r: *mut SiftTestDamageC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut len = 0u32;
        let mut blob = ptr::null();
        if rows {
            sift_rs_cseg_rollup(seg, u, -1, &mut len, &mut blob)?;
        } else {
            blob = cseg_cube_impl(seg, u, &mut len)?;
        }
        if blob.is_null() {
            return Ok(());
        }
        let sc = (*seg).schema;
        if rows {
            let len_u = len as usize;
            let orig = core::slice::from_raw_parts(blob, len_u).to_vec();
            let mut copy = vec![0u8; len_u];
            let mut ro = MaybeUninit::<SiftCRollupC>::zeroed();
            let mut eb = SiftErrBuf::uninit_header();
            let r = &mut *r;
            r.blobs += 1;
            let _ = sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr());
            if sift_cpagg_rollup_decode(sc, orig.as_ptr(), len, cx, ro.as_mut_ptr()) {
                r.intact += 1;
            }
            for l in 0..len {
                let _ = sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr());
                copy[..l as usize].copy_from_slice(&orig[..l as usize]);
                r.cut += 1;
                if sift_cpagg_rollup_decode(sc, copy.as_ptr(), l, cx, ro.as_mut_ptr()) {
                    r.cut_accepted += 1;
                }
            }
            for i in 0..len_u {
                for &vbyte in &TEST_VALS {
                    copy.copy_from_slice(&orig);
                    if copy[i] == vbyte {
                        continue;
                    }
                    copy[i] = vbyte;
                    let _ = sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr());
                    r.damaged += 1;
                    if sift_cpagg_rollup_decode(sc, copy.as_ptr(), len, cx, ro.as_mut_ptr()) {
                        r.accepted += 1;
                    }
                }
            }
        } else {
            let mut elen = 0u32;
            let mut ecube = ptr::null();
            sift_rs_cseg_ecube(seg, u, &mut elen, &mut ecube)?;
            sift_test_cube_damage(sc, spec, blob, len, ecube, elen, cx, r);
        }
        Ok(())
    }
}

fn chunk_sound(c: &SiftCChunkC) -> bool {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let words = ((c.n as usize) + 63) / 64;
        let rem = (c.n as usize) % 64;
        let tail = if rem != 0 { !0u64 << rem } else { 0 };
        for w in 0..words {
            let nul = if c.nulls.is_null() {
                0
            } else {
                *c.nulls.add(w)
            };
            let ovf = if c.ovf.is_null() { 0 } else { *c.ovf.add(w) };
            if (ovf & !nul) != 0 || (w + 1 == words && ((nul | ovf) & tail) != 0) {
                return false;
            }
            let mut seen = 0u64;
            for tag in 1..c.kind.len() {
                let m = if c.kind[tag].is_null() {
                    0
                } else {
                    *c.kind[tag].add(w)
                };
                let bad_null = if tag == usize::from(SIFT_COLTAG_JNULL) {
                    (m & !nul) != 0
                } else {
                    (m & nul) != 0
                };
                if (m & (seen | ovf)) != 0 || bad_null || (w + 1 == words && (m & tail) != 0) {
                    return false;
                }
                seen |= m;
            }
        }
        true
    }
}

struct UnitDmgState {
    section: c_int,
    sc: *const SiftColSchema,
    cx: *mut HostMemCtx,
    needed: u32,
    flags: u32,
    sound: bool,
}

fn status_is_expected_refusal(st: SiftStatus) -> bool {
    matches!(
        st,
        SiftStatus::ErrCorruptData | SiftStatus::ErrCorruptIndex | SiftStatus::ErrUnsupported
    )
}

fn chunk_read(d: &mut UnitDmgState, c: &SiftCChunkC) -> Result<(), SiftStatus> {
    d.flags |= u32::from(c.flags) | (1u32 << (8 + u32::from(c.enc)));
    d.sound &= chunk_sound(c);
    if c.n > (1u32 << 20) {
        return Ok(());
    }
    let mut eb = SiftErrBuf::uninit_header();
    if c.enc == SIFT_COLENC_STRS {
        let mut off = ptr::null_mut();
        let mut bytes = ptr::null_mut();
        // SAFETY: decodes string chunk into `d.cx`.
        let st = unsafe { sift_rs_cchunk_strs(c, d.cx, &mut off, &mut bytes, eb.as_mut_ptr()) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    } else {
        let mut out = vec![0i64; c.n as usize + SIFT_COL_PAD / 8];
        // SAFETY: decodes numeric chunk.
        let st = unsafe { sift_rs_cchunk_decode(c, out.as_mut_ptr(), eb.as_mut_ptr()) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    Ok(())
}

fn damage_read(d: &mut UnitDmgState, p: &[u8], orig: &SiftColSchema) -> bool {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut eb = SiftErrBuf::uninit_header();
        let _ = sift_host_pg_mcxt_reset(d.cx, eb.as_mut_ptr());
        let old = sift_cpg_mcxt_switch(d.cx);
        d.sound = true;
        let res = (|| -> Result<bool, SiftStatus> {
            let mut c = MaybeUninit::<SiftCChunkC>::zeroed();
            match d.section {
                1 => {
                    if !sift_cchunk_parse(p.as_ptr(), p.len() as u32, c.as_mut_ptr()) {
                        return Ok(false);
                    }
                    let cv = c.assume_init();
                    d.needed = cv.payload.offset_from(p.as_ptr()) as u32 + cv.paylen;
                    chunk_read(d, &cv)?;
                    Ok(true)
                }
                0 => {
                    let mut v = MaybeUninit::<SiftCUnitViewC>::zeroed();
                    if !sift_cunit_parse(p.as_ptr(), p.len() as u32, d.sc, v.as_mut_ptr()) {
                        return Ok(false);
                    }
                    let vv = v.assume_init();
                    d.needed = 0;
                    let ncols = (*d.sc).ncols as usize;
                    for col in 0..ncols {
                        let mut has = false;
                        let st = sift_rs_cunit_chunk(
                            &vv,
                            col as c_int,
                            c.as_mut_ptr(),
                            &mut has,
                            eb.as_mut_ptr(),
                        );
                        if st != SiftStatus::Ok {
                            return Err(st);
                        }
                        if has {
                            let end = *vv.chunk_off.add(col) + *vv.chunk_len.add(col);
                            d.needed = d.needed.max(end);
                            let cv = c.assume_init();
                            chunk_read(d, &cv)?;
                        }
                    }
                    let mut keys = vec![0u64; vv.nrows as usize + 1];
                    let st = sift_rs_cunit_keys(&vv, 7, keys.as_mut_ptr(), eb.as_mut_ptr());
                    if st != SiftStatus::Ok {
                        return Err(st);
                    }
                    for r in 1..(vv.nrows as usize) {
                        d.sound &= keys[r - 1] < keys[r];
                    }
                    Ok(true)
                }
                _ => {
                    let s = sift_cschema_parse(d.cx, p.as_ptr().cast(), p.len());
                    if s.is_null() {
                        return Ok(false);
                    }
                    d.needed = p.len() as u32;

                    let on = orig.ncols;
                    let sn = (*s).ncols;
                    for i in 0..(sn as usize) {
                        if (i as c_int) >= on {
                            d.sound = false;
                            break;
                        }
                        let a = &*(*s).cols.add(i);
                        let b = &*orig.cols.add(i);
                        d.sound &= a.id == b.id
                            && a.parent == b.parent
                            && a.kind == b.kind
                            && a.store == b.store
                            && a.attno == b.attno
                            && a.col_type == b.col_type
                            && a.scale == b.scale
                            && a.lanes == b.lanes
                            && a.lane == b.lane
                            && CStr::from_ptr(a.path) == CStr::from_ptr(b.path);
                    }
                    d.sound &= sn == on;

                    Ok(true)
                }
            }
        })();
        let _ = sift_cpg_mcxt_switch(old);
        match res {
            Ok(ok) => ok,
            Err(st) => {
                d.sound = status_is_expected_refusal(st);
                false
            }
        }
    }
}

fn damage_object(d: &mut UnitDmgState, blob: &[u8], orig: *const SiftColSchema, t: &mut [i64; 7]) {
    let len = blob.len() as u32;
    let stride = 1 + len / DAMAGE_POSITIONS;
    let mut copy = vec![0u8; blob.len() + SIFT_COL_PAD];
    t[0] += 1;
    copy[..blob.len()].copy_from_slice(blob);
    if damage_read(d, &copy[..blob.len()], unsafe { &*(orig) }) && d.sound {
        t[1] += 1;
    } else {
        t[6] += 1;
    }
    let needed = d.needed;
    let mut l = 0u32;
    while l < len {
        copy.fill(0);
        copy[..l as usize].copy_from_slice(&blob[..l as usize]);
        t[2] += 1;
        if damage_read(d, &copy[..l as usize], unsafe { &*(orig) }) {
            t[3] += 1;
            if l < needed || !d.sound {
                t[6] += 1;
            }
        } else if !d.sound {
            t[6] += 1;
        }
        l += if l < 64 || l + 64 >= len { 1 } else { stride };
    }
    let mut i = 0u32;
    while i < len {
        let iu = i as usize;
        for k in 0..(TEST_VALS.len() + 2) {
            let v = if k < TEST_VALS.len() {
                TEST_VALS[k]
            } else {
                blob[iu] ^ if k == TEST_VALS.len() { 0x01 } else { 0x80 }
            };
            if v == blob[iu] {
                continue;
            }
            copy[..blob.len()].copy_from_slice(blob);
            copy[iu] = v;
            t[4] += 1;
            if damage_read(d, &copy[..blob.len()], unsafe { &*(orig) }) {
                t[5] += 1;
                if !d.sound {
                    t[6] += 1;
                }
            } else if !d.sound {
                t[6] += 1;
            }
        }
        i += if i < 64 || i + 64 >= len { 1 } else { stride };
    }
}

/// Runs `sift._test_col_damage` for schema (section=2) or one stored unit (section=0 unit, 1 chunk).
///
/// # Safety
/// `sc`, `seg` (when section!=2), `tally_io` (7 i64s), `flags_io` must be valid.
pub unsafe fn sift_rs_test_col_damage_step(
    section: c_int,
    sc: *const SiftColSchema,
    seg: *mut SiftColSegmentC,
    u: u32,
    tally_io: *mut i64,
    flags_io: *mut u32,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let cx = create_context(cur, c"damage", false)?;
        let mut t = [0i64; 7];
        ptr::copy_nonoverlapping(tally_io, t.as_mut_ptr(), 7);
        let mut d = UnitDmgState {
            section,
            sc,
            cx,
            needed: 0,
            flags: *flags_io,
            sound: true,
        };
        let res = (|| -> Result<(), SiftError> {
            if section == 2 {
                let mut buf = StringInfoDataC {
                    data: ptr::null_mut(),
                    len: 0,
                    maxlen: 0,
                    cursor: 0,
                };
                host_result!(sift_cpg_strinfo_init((&raw mut buf).cast()))?;
                sift_cschema_serialize(sc, (&raw mut buf).cast());
                let slice =
                    core::slice::from_raw_parts(buf.data.cast::<u8>(), buf.len.max(0) as usize);
                damage_object(&mut d, slice, sc, &mut t);
                sift_cpg_pfree(buf.data.cast());
            } else {
                let mut rlen = 0u32;
                let rec = cseg_unit_impl(seg, u, &mut rlen)?;
                let rslice = core::slice::from_raw_parts(rec, rlen as usize);
                if section == 0 {
                    damage_object(&mut d, rslice, ptr::null(), &mut t);
                } else {
                    let mut uv = MaybeUninit::<SiftCUnitViewC>::zeroed();
                    if sift_cunit_parse(rec, rlen, sc, uv.as_mut_ptr()) {
                        let vv = uv.assume_init();
                        let ncols = (*sc).ncols as usize;
                        for col in 0..ncols {
                            let (off, clen) = (
                                *vv.chunk_off.add(col) as usize,
                                *vv.chunk_len.add(col) as usize,
                            );
                            if clen > 0 {
                                damage_object(
                                    &mut d,
                                    &rslice[off..off + clen],
                                    ptr::null(),
                                    &mut t,
                                );
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        let del_res = host_mcxt_delete(cx);
        res?;
        del_res?;

        ptr::copy_nonoverlapping(t.as_ptr(), tally_io, 7);
        *flags_io = d.flags;

        Ok(())
    }
}
