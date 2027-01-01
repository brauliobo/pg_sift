use crate::abi::F1SchemaView;
use crate::col::pg_prim::sift_cpg_mcxt_current;
use crate::consts::{SIFT_COL_PAD, SIFT_COLENC_STRS, SIFT_PAGG_CAL};
use crate::core::chunk::{sift_cchunk_parse, sift_rs_cchunk_strs};
use crate::core::chunk_dec::sift_rs_cchunk_decode;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_chunk, sift_rs_cunit_keys};
use crate::core::{SiftCChunkC, SiftCUnitViewC};
use crate::leaf::helpers::create_context;
use crate::pagg::read::{sift_cpagg_census, sift_cpagg_decode};
use crate::pagg::rollup_read::sift_cpagg_rollup_decode;
use crate::pagg::types::{SiftCHistC, SiftCPaggCensusC, SiftCPaggSpecC, SiftCRollupC, sift_cpagg_cal_key_ok};
use crate::pg::mcxt::host_mcxt_delete;
use crate::seg::SiftColSegmentC;
use crate::seg::core::cseg_unit;
use crate::seg::pagg::{unit_cube, unit_ecube, unit_rollup};
use crate::seg::segment::Segment;
use crate::table::col::api::{SiftColSchema, cschema_serialize_vec, sift_cschema_parse};
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::mcxt::pg_mcxt_reset;
use sift_pg_base::zero::FromZeros;
const DAMAGE_POSITIONS: u32 = 600;
use crate::seg::test_set_damage::TEST_VALS;
pub use sift_pg_col::host::types::SiftTestDamageC;
fn cube_sound(sc: &SiftColSchema, h: &SiftCHistC) -> bool {
    unsafe {
        let sc_cols = sc.cols();
        for d in 0..(h.ndims as usize) {
            let hd = &h.dim[d];
            if hd.leaf >= SIFT_PAGG_CAL {
                let lim = (hd.ngroups - u32::from(hd.has_null)) as usize;
                let col_type = c_int::from(sc_cols[(hd.leaf % SIFT_PAGG_CAL) as usize].col_type);
                let grain = hd.leaf / SIFT_PAGG_CAL;
                let keys = opt_slice(hd.key, lim);
                for (g, &k) in keys.iter().enumerate() {
                    if !sift_cpagg_cal_key_ok(col_type, grain, k) || (g > 0 && k <= keys[g - 1]) {
                        return false;
                    }
                }
            }
            let ng = hd.ngroups as usize;
            for m in 0..(hd.nmeas as usize) {
                if hd.min[m].is_null() {
                    continue;
                }
                let nn = opt_slice(hd.nn[m], ng);
                let mn = opt_slice(hd.min[m], ng);
                let mx = opt_slice(hd.max[m], ng);
                for g in 0..ng {
                    if nn[g] > 0 && mn[g] > mx[g] {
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
    let mut c = SiftCPaggCensusC::default();
    unsafe {
        sift_cpagg_census(F1SchemaView::from_ptr(sc), spec, (&*spec).minmax, blob, len, eblob, elen, &raw mut c);
        i64::from(c.odd)
    }
}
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
    unsafe {
        let schema_view = F1SchemaView::from_ptr(sc);
        let len_u = len as usize;
        let (orig, r) = (crate::guard::opt_slice(blob, len_u), &mut *r);
        let mut copy = vec![0u8; len_u];
        let mut h: SiftCHistC = FromZeros::new_zeroed();
        r.blobs += 1;
        pg_mcxt_reset(cx);
        if sift_cpagg_decode(schema_view, opt_slice(blob, len as usize), len, cx, &raw mut h) {
            let hv = h;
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
            pg_mcxt_reset(cx);
            copy[..l as usize].copy_from_slice(&orig[..l as usize]);
            r.cut += 1;
            if sift_cpagg_decode(schema_view, opt_slice(copy.as_ptr(), l as usize), l, cx, &raw mut h) {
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
                pg_mcxt_reset(cx);
                r.damaged += 1;
                if !spec.is_null() {
                    r.census_odd += census_odd_units(sc, spec, copy.as_ptr(), len, eblob, eff_elen);
                }
                if sift_cpagg_decode(schema_view, opt_slice(copy.as_ptr(), len as usize), len, cx, &raw mut h) {
                    let hv = h;
                    r.accepted += 1;
                    if !cube_sound(&*(sc), &hv) {
                        r.unsound += 1;
                    }
                }
            }
        }
    }
}
pub unsafe fn sift_rs_test_unit_cube_damage(
    seg: *mut SiftColSegmentC,
    u: u32,
    rows: bool,
    spec: *const SiftCPaggSpecC,
    cx: *mut HostMemCtx,
    r: *mut SiftTestDamageC,
) -> Result<(), SiftError> {
    unsafe {
        let s = Segment::from_raw(seg);
        let (blob, len) = if rows { unit_rollup(s, u, -1)? } else { unit_cube(s, u)?.address() };
        if blob.is_null() {
            return Ok(());
        }
        let sc = s.schema();
        let schema_view = Some(F1SchemaView::from_ref(sc));
        if rows {
            let len_u = len as usize;
            let orig = crate::guard::opt_slice(blob, len_u).to_vec();
            let mut copy = vec![0u8; len_u];
            let mut ro: SiftCRollupC = FromZeros::new_zeroed();
            let r = &mut *r;
            r.blobs += 1;
            pg_mcxt_reset(cx);
            if sift_cpagg_rollup_decode(schema_view, orig.as_ptr(), len, cx, &raw mut ro) {
                r.intact += 1;
            }
            for l in 0..len {
                pg_mcxt_reset(cx);
                copy[..l as usize].copy_from_slice(&orig[..l as usize]);
                r.cut += 1;
                if sift_cpagg_rollup_decode(schema_view, copy.as_ptr(), l, cx, &raw mut ro) {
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
                    pg_mcxt_reset(cx);
                    r.damaged += 1;
                    if sift_cpagg_rollup_decode(schema_view, copy.as_ptr(), len, cx, &raw mut ro) {
                        r.accepted += 1;
                    }
                }
            }
        } else {
            let (ecube, elen) = unit_ecube(s, u)?.address();
            sift_test_cube_damage(sc, spec, blob, len, ecube, elen, cx, r);
        }
        Ok(())
    }
}
fn chunk_sound(c: &SiftCChunkC) -> bool {
    unsafe {
        let words = ((c.n as usize) + 63) / 64;
        let rem = (c.n as usize) % 64;
        let tail = if rem != 0 { !0u64 << rem } else { 0 };
        let nul_sl = opt_slice(c.nulls, words);
        let ovf_sl = opt_slice(c.ovf, words);
        for w in 0..words {
            let nul = if nul_sl.is_empty() { 0 } else { nul_sl[w] };
            let ovf = if ovf_sl.is_empty() { 0 } else { ovf_sl[w] };
            if (ovf & !nul) != 0 || (w + 1 == words && ((nul | ovf) & tail) != 0) {
                return false;
            }
            let mut seen = 0u64;
            for tag in 1..c.kind.len() {
                let m = if c.kind[tag].is_null() { 0 } else { opt_slice(c.kind[tag], words)[w] };
                let bad_null = if tag == usize::from(SIFT_COLTAG_JNULL) { (m & !nul) != 0 } else { (m & nul) != 0 };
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
    matches!(st, SiftStatus::ErrCorruptData | SiftStatus::ErrCorruptIndex | SiftStatus::ErrUnsupported)
}
fn chunk_read(d: &mut UnitDmgState, c: &SiftCChunkC) -> Result<(), SiftError> {
    unsafe {
        d.flags |= u32::from(c.flags) | (1u32 << (8 + u32::from(c.enc)));
        d.sound &= chunk_sound(c);
        if c.n > (1u32 << 20) {
            return Ok(());
        }
        if c.enc == SIFT_COLENC_STRS {
            let (mut off, mut bytes) = (ptr::null_mut(), ptr::null_mut());
            host_result!(sift_rs_cchunk_strs(c, d.cx, &mut off, &mut bytes))?;
        } else {
            let mut out = vec![0i64; c.n as usize + SIFT_COL_PAD / 8];
            host_result!(sift_rs_cchunk_decode(c, out.as_mut_ptr()))?;
        }
        Ok(())
    }
}
fn damage_read(d: &mut UnitDmgState, p: &[u8], orig: &SiftColSchema) -> bool {
    unsafe {
        pg_mcxt_reset(d.cx);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(d.cx);
        d.sound = true;
        let res = (|| -> Result<bool, SiftError> {
            let mut c = SiftCChunkC::default();
            match d.section {
                1 => {
                    if !sift_cchunk_parse(p.as_ptr(), p.len() as u32, &raw mut c) {
                        return Ok(false);
                    }
                    let cv = c;
                    d.needed = cv.payload.offset_from(p.as_ptr()) as u32 + cv.paylen;
                    chunk_read(d, &cv)?;
                    Ok(true)
                }
                0 => {
                    let mut v = SiftCUnitViewC::default();
                    if !sift_cunit_parse(p.as_ptr(), p.len() as u32, d.sc, &raw mut v) {
                        return Ok(false);
                    }
                    let mut vv = v;
                    d.needed = 0;
                    let ncols = (&*d.sc).ncols();
                    let coff = opt_slice(vv.chunk_off, ncols);
                    let clen = opt_slice(vv.chunk_len, ncols);
                    for col in 0..ncols {
                        let mut has = false;
                        host_result!(sift_rs_cunit_chunk(&vv, col as i32, &raw mut c, &mut has))?;
                        if has {
                            let end = coff[col] + clen[col];
                            d.needed = d.needed.max(end);
                            let cv = c;
                            chunk_read(d, &cv)?;
                        }
                    }
                    let mut keys = vec![0u64; vv.nrows as usize + 1];
                    host_result!(sift_rs_cunit_keys(&raw mut vv, 7, keys.as_mut_ptr()))?;
                    for r in 1..(vv.nrows as usize) {
                        d.sound &= keys[r - 1] < keys[r];
                    }
                    Ok(true)
                }
                _ => {
                    let s = sift_cschema_parse(d.cx, p.as_ptr().cast(), p.len());
                    let Some(sr) = s.as_ref() else {
                        return Ok(false);
                    };
                    d.needed = p.len() as u32;
                    let (on, sn) = (orig.ncols_raw(), sr.ncols_raw());
                    let s_cols = opt_slice(sr.cols_ptr(), sn as usize);
                    let o_cols = opt_slice(orig.cols_ptr(), on as usize);
                    for (i, a) in s_cols.iter().enumerate() {
                        if (i as i32) >= on {
                            d.sound = false;
                            break;
                        }
                        let b = &o_cols[i];
                        d.sound &= a.id == b.id
                            && a.parent == b.parent
                            && a.kind == b.kind
                            && a.store == b.store
                            && a.attno == b.attno
                            && a.col_type == b.col_type
                            && a.scale == b.scale
                            && a.lanes == b.lanes
                            && a.lane == b.lane
                            && ((a.path.is_null() && b.path.is_null())
                                || (!a.path.is_null()
                                    && !b.path.is_null()
                                    && CStr::from_ptr(a.path) == CStr::from_ptr(b.path)));
                    }
                    d.sound &= sn == on;
                    Ok(true)
                }
            }
        })();
        drop(_old_mcxt);
        match res {
            Ok(ok) => ok,
            Err(e) => {
                d.sound = status_is_expected_refusal(e.status());
                false
            }
        }
    }
}
fn damage_object(d: &mut UnitDmgState, blob: &[u8], orig: *const SiftColSchema, t: &mut [i64; 7]) {
    unsafe {
        let len = blob.len() as u32;
        let stride = 1 + len / DAMAGE_POSITIONS;
        let mut copy = vec![0u8; blob.len() + SIFT_COL_PAD];
        t[0] += 1;
        copy[..blob.len()].copy_from_slice(blob);
        if damage_read(d, &copy[..blob.len()], &*(orig)) && d.sound {
            t[1] += 1;
        } else {
            t[6] += 1;
        }
        let (needed, mut l) = (d.needed, 0u32);
        loop {
            if l >= len {
                break;
            }
            copy.fill(0);
            copy[..l as usize].copy_from_slice(&blob[..l as usize]);
            t[2] += 1;
            if damage_read(d, &copy[..l as usize], &*(orig)) {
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
        loop {
            if i >= len {
                break;
            }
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
                if damage_read(d, &copy[..blob.len()], &*(orig)) {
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
}
pub unsafe fn sift_rs_test_col_damage_step(
    section: c_int,
    sc: *const SiftColSchema,
    seg: *mut SiftColSegmentC,
    u: u32,
    tally_io: *mut i64,
    flags_io: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let cx = create_context(cur, c"damage", false)?;
        let mut t = [0i64; 7];
        sift_pg_base::guard::copy_opt(tally_io, t.as_mut_ptr(), 7);
        let mut d = UnitDmgState { section, sc, cx, needed: 0, flags: *flags_io, sound: true };
        let res = (|| -> Result<(), SiftError> {
            if section == 2 {
                damage_object(&mut d, &cschema_serialize_vec(sc.as_ref()), sc, &mut t);
            } else {
                let record = cseg_unit(Segment::from_raw(seg), u)?;
                let (rec, rlen) = record.address();
                let rslice = crate::guard::opt_slice(rec, rlen as usize);
                if section == 0 {
                    damage_object(&mut d, rslice, ptr::null(), &mut t);
                } else {
                    let mut uv = SiftCUnitViewC::default();
                    if sift_cunit_parse(rec, rlen, sc, &raw mut uv) {
                        let vv = uv;
                        let ncols = (&*sc).ncols();
                        let coff = opt_slice(vv.chunk_off, ncols);
                        let clen = opt_slice(vv.chunk_len, ncols);
                        for col in 0..ncols {
                            let (off, clen_u) = (coff[col] as usize, clen[col] as usize);
                            if clen_u > 0 {
                                damage_object(&mut d, &rslice[off..off + clen_u], ptr::null(), &mut t);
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
        sift_pg_base::guard::copy_opt(t.as_ptr(), tally_io, 7);
        *flags_io = d.flags;
        Ok(())
    }
}
