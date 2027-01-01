use super::maint_verify_parts::*;
use crate::abi::bm::{
    RUNS_IDENT, RUNS_ORD, SETS_BLOOM, SETS_EXACT, SETS_PRES, SIFT_COL_FORMAT_COUNT, SIFT_COL_FORMAT_DICTIDX,
    SIFT_COL_FORMAT_EXCEPT, SIFT_COL_FORMAT_HASH, SIFT_COL_FORMAT_TAGS, SIFT_COL_MAX_COLS, SIFT_CRUN_ORD,
    SIFT_SEG_DIRTY, sift_r3_mcxt_current,
};
use crate::common::host_out;
use crate::core::enc::sift_rs_cchunk_zone;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_keys};
use crate::core::{SIFT_COL_UNIT_MAX_ROWS, SIFT_COLENC_ISTR, SiftCChunkC, SiftCUnitViewC, SiftCZoneC};
use crate::pagg::build::sift_cpagg_leaf;
use crate::pagg::rollup_read::{sift_cpagg_check, sift_cpagg_check_excepts, sift_cpagg_leaves};
use crate::pagg::types::SiftCLeafAggC;
use crate::seg::core::{cseg_close_impl, cseg_unit, sift_r3_live_ndead};
use crate::seg::dict::cseg_dict;
use crate::seg::dict_exports::{dict_counted, dict_hashed};
use crate::seg::dict_search::{dict_count_check, dict_tsig_check, dict_verify_hash};
use crate::seg::maint::verify_vers;
use crate::seg::net_exports::net_verify;
use crate::seg::pagg::{unit_agg, unit_cube, unit_ecube, unit_xcube, unit_xecube};
use crate::seg::points::point_count;
use crate::seg::segment::Segment;
use crate::seg::sets::{LeafPart, RUNS, SETS, SKETCHES, unit_run};
use crate::seg::sets_exports::{key_table, unit_sketch};
use crate::seg::verify::{verify_mirror, verify_points};
use crate::seg::verify_super::verify_super;
use crate::seg::vers_live::live_verify;
use crate::seg::zone_prune::{leaf_zone, verify_lst};
use crate::seg::{
    SIFT_COL_PAD, SIFT_CSET_EXACT_K, SIFT_SB_SHIFT, seg_corrupt, sift_r3_cchunk_decode, sift_r3_cunit_chunk,
};
use crate::table::col::api::{SIFT_COLK_GROUP, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR};
use crate::table::col::dict_order::{sift_cdict_str, sift_cstr_cmp};
use crate::table::col::ktab::{SiftCKtab, sift_ktab_add, sift_ktab_begin, sift_ktab_check};
use crate::table::col::runs::SiftCPaggColC;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
unsafe fn verify_unit(
    s: Segment<'_>,
    u: u32,
    keys: &mut [u64],
    listed: &mut [u64],
    kt: *mut SiftCKtab,
    crows: &mut [Vec<u32>],
) -> Result<(), SiftError> {
    unsafe {
        let r = &s.units()[u as usize];
        let sc = s.schema;
        let sc_cols = s.columns();
        let ncols = sc_cols.len();
        let (rec, len) = cseg_unit(s, u)?;
        let (cubes, elem_cubes) = (unit_cube(s, u)?, unit_ecube(s, u)?);
        let ((cube, clen), (ecube, elen)) = (cubes.address(), elem_cubes.address());
        let mut v = SiftCUnitViewC::default();
        if !sift_cunit_parse(rec, len, sc, &mut v) || v.nrows != r.nrows {
            return Err(seg_corrupt(format!("Unit {u} (SB {}) does not parse or lists another row count.", r.id)));
        }
        let mut need = [false; SIFT_COL_MAX_COLS];
        if !sift_cpagg_leaves(sc, &cubes, &elem_cubes, need.as_mut_ptr()) {
            return Err(seg_corrupt(format!(
                "The cube or the element cubes of the unit of SB {} do not decode.",
                r.id
            )));
        }
        host_result!(sift_rs_cunit_keys(&v, r.id, keys.as_mut_ptr()))?;
        for i in 0..(r.nrows as usize) {
            let ki = keys[i];
            let bad_sb = !v.keyed && (((ki >> 16) as u32) >> SIFT_SB_SHIFT) != r.id;
            if bad_sb || (i > 0 && ki <= keys[i - 1]) || (ki & 0xFFFF) == 0 {
                return Err(seg_corrupt(format!(
                    "Row {i} of the unit of SB {} has key {ki:x} out of order or outside the SB.",
                    r.id
                )));
            }
        }
        let mut group_elems = [0u64; SIFT_COL_MAX_COLS];
        let mut pcol: Vec<SiftCPaggColC> = vec![FromZeros::new_zeroed(); ncols];
        let mut kept_vals: Vec<Vec<i64>> = vec![Vec::new(); ncols];
        let mut kept_nulls: Vec<Vec<u64>> = vec![Vec::new(); ncols];
        let fmt = s.entry.format;
        for (c, def) in sc_cols.iter().enumerate() {
            let expected_n = if def.parent < 0 { u64::from(r.nrows) } else { group_elems[def.parent as usize] };
            let mut ch = SiftCChunkC::default();
            let has_ch = host_out(false, |output, err| sift_r3_cunit_chunk(&v, c as i32, &mut ch, output, err))?;
            if !has_ch {
                let z = leaf_zone(s, c as i32, u)?;
                if u64::from(z.nvals) != expected_n || u64::from(z.nnull) != expected_n {
                    return Err(seg_corrupt(format!(
                        "Unit {u} has no chunk for leaf {c}, whose zone says {} values, {} of them NULL, of {expected_n}.",
                        z.nvals, z.nnull
                    )));
                }
                let words = (expected_n as usize).div_ceil(64);
                kept_vals[c] = vec![0i64; (expected_n as usize) + SIFT_COL_PAD / 8];
                let mut nl = vec![u64::MAX; words];
                if !expected_n.is_multiple_of(64) && words > 0 {
                    nl[words - 1] = (1u64 << (expected_n % 64)) - 1;
                }
                kept_nulls[c] = nl;
                pcol[c] = SiftCPaggColC {
                    key: kept_vals[c].as_ptr(),
                    nulls: kept_nulls[c].as_ptr(),
                    ovf: ptr::null(),
                    n: expected_n as u32,
                    ready: true,
                    ranged: false,
                    lo: 0,
                    hi: 0,
                };
                continue;
            }
            if ((ch.flags & SIFT_COLC_TAGS) != 0) != (fmt >= SIFT_COL_FORMAT_TAGS as u8 && !ch.ovf.is_null()) {
                let verb = if (ch.flags & SIFT_COLC_TAGS) != 0 { "has" } else { "lacks" };
                return Err(seg_corrupt(format!(
                    "The chunk of leaf {c} in the unit of SB {} {verb} the types of its overflow values (segment of column format 1.{fmt}).",
                    r.id
                )));
            }
            if (ch.flags & SIFT_COLC_KINDS) != 0 && fmt < SIFT_COL_FORMAT_TAGS as u8 {
                return Err(seg_corrupt(format!(
                    "The chunk of leaf {c} in the unit of SB {} has kinds in a segment of column format 1.{fmt}.",
                    r.id
                )));
            }
            if u64::from(ch.n) != expected_n {
                return Err(seg_corrupt(format!(
                    "Chunk of leaf {c} in the unit of SB {} holds {} values, expected {expected_n}.",
                    r.id, ch.n
                )));
            }
            let mut vals = vec![0i64; (ch.n as usize) + SIFT_COL_PAD / 8];
            host_result!(sift_r3_cchunk_decode(&ch, vals.as_mut_ptr()))?;
            let computed = host_out(SiftCZoneC::default(), |computed, eb| {
                sift_rs_cchunk_zone(&ch, u32::from(def.store), computed, eb)
            })?;
            let stored = leaf_zone(s, c as i32, u)?;
            if !zone_equal(def, &stored, &computed) {
                return Err(seg_corrupt(format!(
                    "The zone of leaf {c} in the unit of SB {} differs from its chunk.",
                    r.id
                )));
            }
            if def.kind == SIFT_COLK_GROUP {
                group_elems[c] = computed.sum_i as u64;
            }
            let ready = def.store != SIFT_COLS_VAR && ch.enc != SIFT_COLENC_ISTR;
            let pc = SiftCPaggColC {
                key: vals.as_ptr(),
                nulls: ch.nulls,
                ovf: ch.ovf,
                n: ch.n,
                ready,
                ranged: false,
                lo: 0,
                hi: 0,
            };
            if def.store == SIFT_COLS_INT {
                let mut la = SiftCLeafAggC::default();
                sift_cpagg_leaf(&pc, &mut la);
                let sa = unit_agg(s, c as i32, u)?;
                if sa.sum.lo != la.sum.lo
                    || sa.sum.hi != la.sum.hi
                    || sa.sumsq.lo != la.sumsq.lo
                    || sa.sumsq.hi != la.sumsq.hi
                    || sa.flags != la.flags
                {
                    return Err(seg_corrupt(format!(
                        "The exact sums of leaf {c} in the unit of SB {} differ from its chunk.",
                        r.id
                    )));
                }
            }
            verify_set(s, c as i32, u, &pc)?;
            verify_run(s, c as i32, u, &pc, keys)?;
            verify_hll(s, c as i32, u, &pc)?;
            let grp = if def.parent >= 0 { Some(&pcol[def.parent as usize]) } else { None };
            verify_point(s, c as i32, u, &pc, grp, keys, &mut listed[c])?;
            if def.store == SIFT_COLS_STR && ch.enc != SIFT_COLENC_ISTR {
                let d = cseg_dict(s, c as i32)?;
                let dn = (&*d).n;
                for i in 0..ch.n {
                    if !bit_test(ch.nulls, i) {
                        let code = vals[i as usize];
                        if (code as u64) >= u64::from(dn) {
                            return Err(seg_corrupt(format!(
                                "Leaf {c} of the unit of SB {} holds code {code} of a dictionary of {dn}.",
                                r.id
                            )));
                        }
                        if !crows[c].is_empty() {
                            crows[c][code as usize] += 1;
                        }
                    }
                }
            }
            if !crows[c].is_empty() && (ch.enc == SIFT_COLENC_ISTR || !ch.ovf.is_null()) {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {c} counts the rows of its strings, but the unit of SB {} stores them inline or has an overflow value.",
                    r.id
                )));
            }
            if need[c] || def.kind == SIFT_COLK_GROUP || !kt.is_null() {
                kept_vals[c] = vals;
                pcol[c] = SiftCPaggColC {
                    key: kept_vals[c].as_ptr(),
                    nulls: ch.nulls,
                    ovf: ch.ovf,
                    n: ch.n,
                    ready,
                    ranged: false,
                    lo: 0,
                    hi: 0,
                };
            } else {
                pcol[c] = SiftCPaggColC {
                    key: ptr::null(),
                    nulls: ch.nulls,
                    ovf: ch.ovf,
                    n: ch.n,
                    ready,
                    ranged: false,
                    lo: 0,
                    hi: 0,
                };
            }
        }
        if !kt.is_null() {
            sift_ktab_add(kt, pcol.as_ptr(), r.nrows);
        }
        if !sift_cpagg_check(sc, pcol.as_ptr(), r.nrows, cube, clen, ecube, elen, i32::from(fmt)) {
            return Err(seg_corrupt(format!(
                "The cube or the element cubes of the unit of SB {} differ from its chunks.",
                r.id
            )));
        }
        if fmt >= SIFT_COL_FORMAT_EXCEPT {
            let (xcubes, xelem_cubes) = (unit_xcube(s, u)?, unit_xecube(s, u)?);
            let ((xcube, xlen), (xecube, xelen)) = (xcubes.address(), xelem_cubes.address());
            let mut own: Vec<Vec<u32>> = vec![Vec::new(); ncols];
            let mut eoff: Vec<*const u32> = vec![ptr::null(); ncols];
            for (c, eoff_c) in eoff.iter_mut().enumerate().take(ncols) {
                let g = sc_cols[c].parent;
                if g < 0 || !need[g as usize] {
                    continue;
                }
                let gu = g as usize;
                if own[gu].is_empty() {
                    let mut o = vec![0u32; (r.nrows as usize) + 1];
                    for i in 0..(r.nrows as usize) {
                        o[i + 1] = o[i] + (kept_vals[gu][i] as u32);
                    }
                    own[gu] = o;
                }
                *eoff_c = own[gu].as_ptr();
            }
            let same = sift_cpagg_check_excepts(
                sc,
                pcol.as_ptr(),
                eoff.as_ptr(),
                r.nrows,
                cube,
                clen,
                ecube,
                elen,
                i32::from(fmt),
                xcube,
                xlen,
                xecube,
                xelen,
            );
            if !same {
                return Err(seg_corrupt(format!("The exceptions of the unit of SB {} differ from its chunks.", r.id)));
            }
        }
        Ok(())
    }
}
fn verify_dicts(handle: Segment<'_>) -> Result<(), SiftError> {
    unsafe {
        let fmt = handle.entry.format;
        for (c, def) in handle.columns().iter().enumerate() {
            if def.store != SIFT_COLS_STR {
                continue;
            }
            let d = cseg_dict(handle, c as i32)?;
            let dr = &*d;
            if !dr.blocked {
                continue;
            }
            if dict_counted(handle, c as i32)? && fmt < SIFT_COL_FORMAT_COUNT {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {c} counts the rows of its strings in a segment of column format 1.{fmt}."
                )));
            }
            if dict_hashed(handle, c as i32)? {
                if fmt < SIFT_COL_FORMAT_HASH {
                    return Err(seg_corrupt(format!(
                        "The dictionary of leaf {c} has a hash in a segment of column format 1.{fmt}."
                    )));
                }
                dict_verify_hash(handle, c as i32, d)?;
            }
            if fmt < SIFT_COL_FORMAT_DICTIDX {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {c} is stored in blocks in a segment of column format 1.{fmt}."
                )));
            }
            dict_tsig_check(handle, c as i32, d)?;
            if !dr.stored_order {
                continue;
            }
            let mut seen = vec![0u64; (dr.n as usize).div_ceil(64).max(1)];
            let sorted = opt_slice(dr.sorted, dr.n as usize);
            for (i, &code) in sorted.iter().enumerate() {
                let mut slen = 0u32;
                let cur = sift_cdict_str(d, code, &mut slen);
                if ((seen[(code >> 6) as usize] >> (code & 63)) & 1) != 0 {
                    return Err(seg_corrupt(format!(
                        "The order of the dictionary of leaf {c} lists code {code} twice."
                    )));
                }
                seen[(code >> 6) as usize] |= 1u64 << (code & 63);
                if i > 0 {
                    let mut prev_len = 0u32;
                    let prev_code = sorted[i - 1];
                    let prev = sift_cdict_str(d, prev_code, &mut prev_len);
                    if sift_cstr_cmp(prev, prev_len, cur, slen) >= 0 {
                        return Err(seg_corrupt(format!(
                            "The order of the dictionary of leaf {c} is not the byte order of its strings (position {i})."
                        )));
                    }
                }
            }
            crate::pg::error::check_interrupts()?;
        }
        Ok(())
    }
}
/// Checks that the record of leaf `c` lists the kinds that its units hold.
fn verify_kinds(
    seg: Segment<'_>,
    c: usize,
    part: &LeafPart,
    what: &str,
    unit_kind: impl Fn(u32) -> Result<u32, SiftError>,
) -> Result<(), SiftError> {
    let want = part.kinds(seg, c as i32)?;
    if want == 0 {
        return Ok(());
    }
    let have = (0..seg.nsb).try_fold(0, |have, u| Ok::<u32, SiftError>(have | unit_kind(u)?))?;
    if have != want {
        return Err(seg_corrupt(format!(
            "The record of the {what} of leaf {c} lists kinds {want}, its units hold {have}."
        )));
    }
    Ok(())
}
pub(crate) fn verify_segment(s: Segment<'_>) -> Result<u64, SiftError> {
    unsafe {
        let ncols = s.columns().len();
        let mut haskt = [false; SIFT_COL_MAX_COLS];
        for (c, slot) in haskt.iter_mut().enumerate().take(ncols) {
            *slot = key_table(s, c as i32)?.is_some();
        }
        let cur = sift_r3_mcxt_current();
        let kt = sift_ktab_begin(s.schema, haskt.as_ptr(), cur);
        live_verify(s)?;
        verify_mirror(s)?;
        verify_vers(s)?;
        verify_dicts(s)?;
        let mut crows: Vec<Vec<u32>> = vec![Vec::new(); ncols];
        for (c, row_vec) in crows.iter_mut().enumerate() {
            if dict_counted(s, c as i32)? {
                let d = cseg_dict(s, c as i32)?;
                *row_vec = vec![0u32; ((&*d).n as usize).max(1)];
            }
        }
        let dense = verify_points(s)?;
        verify_lst(s)?;
        net_verify(s)?;
        let mut keys = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
        let mut listed = vec![0u64; ncols];
        for u in 0..s.nsb {
            verify_unit(s, u, &mut keys, &mut listed, kt, &mut crows)?;
            crate::pg::error::check_interrupts()?;
        }
        for (c, &lc) in listed.iter().enumerate() {
            let pcnt = point_count(s, c as i32)?;
            if lc + u64::from(dense[c]) != u64::from(pcnt) {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {c} lists {pcnt} rows, its units hold {lc} values."
                )));
            }
        }
        for (c, &has) in haskt.iter().enumerate().take(ncols) {
            if has && !sift_ktab_check(kt, key_table(s, c as i32)?.map_or(ptr::null(), ptr::from_ref)) {
                return Err(seg_corrupt(format!("The key table of leaf {c} differs from the units.")));
            }
        }
        for (c, row_vec) in crows.iter().enumerate() {
            if !row_vec.is_empty() {
                dict_count_check(s, c as i32, row_vec)?;
            }
        }
        verify_super(s)?;
        for c in 0..ncols {
            verify_kinds(s, c, &SETS, "small-set summaries", |u| {
                Ok(SETS.blob(s, c as i32, u)?.first().map_or(0, |&kind| match kind {
                    SIFT_CSET_EXACT_K => SETS_EXACT,
                    SIFT_CSET_BLOOM => SETS_BLOOM,
                    _ => SETS_PRES,
                }))
            })?;
        }
        for c in 0..ncols {
            verify_kinds(s, c, &RUNS, "sorted runs", |u| {
                Ok(unit_run(s, c as i32, u)?.map_or(
                    0,
                    |(run, _)| {
                        if run.kind == SIFT_CRUN_ORD { RUNS_ORD } else { RUNS_IDENT }
                    },
                ))
            })?;
        }
        for c in 0..ncols {
            verify_kinds(s, c, &SKETCHES, "sketches", |u| {
                Ok(unit_sketch(s, c as i32, u)?.first().map_or(0, |&form| u32::from(form)))
            })?;
        }
        let mut live = s.header().ndocs;
        if (s.entry.flags & SIFT_SEG_DIRTY) != 0 {
            let ndead = sift_r3_live_ndead(s)?;
            live -= ndead;
        }
        cseg_close_impl(s.as_ptr())?;
        Ok(live)
    }
}
