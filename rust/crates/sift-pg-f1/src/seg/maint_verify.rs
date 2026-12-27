//! Format 1 segment deep verification (`src/col/f1/seg/maint.c` part 2:
//! `sift_cseg_verify` and all unit/dict/vers/set/run/hll/point/ktab checks).

use crate::common::host_out;
use core::ffi::c_int;
use core::ptr;
use sift_pg_base::host_result;

use sift_host::SiftError;

use crate::abi::bm::{
    RUNS_IDENT, RUNS_ORD, SETS_BLOOM, SETS_EXACT, SETS_PRES, SIFT_COL_FORMAT_COUNT,
    SIFT_COL_FORMAT_DICTIDX, SIFT_COL_FORMAT_EXCEPT, SIFT_COL_FORMAT_HASH, SIFT_COL_FORMAT_TAGS,
    SIFT_COL_MAX_COLS, SIFT_CRUN_ORD, SIFT_SEG_DIRTY, sift_r3_mcxt_current,
};
use crate::core::enc::sift_rs_cchunk_zone;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_keys};
use crate::core::{
    SIFT_COL_UNIT_MAX_ROWS, SIFT_COLENC_ISTR, SiftCChunkC, SiftCUnitViewC, SiftCZoneC,
};
use crate::pagg::build::sift_cpagg_leaf;
use crate::pagg::rollup_read::{sift_cpagg_check, sift_cpagg_check_excepts, sift_cpagg_leaves};
use crate::pagg::types::{SiftCAggC, SiftCLeafAggC};
use crate::seg::core::cseg_close_impl;
use crate::seg::core::cseg_unit_impl;
use crate::seg::core::sift_r3_live_ndead;
use crate::seg::dict::cseg_dict_impl;
use crate::seg::dict_exports::{sift_rs_cseg_dict_counted, sift_rs_cseg_dict_hashed};
use crate::seg::dict_search::{
    sift_rs_cseg_dict_count_check, sift_rs_cseg_dict_tsig_check, sift_rs_cseg_dict_verify_hash,
};
use crate::seg::maint::verify_vers;
use crate::seg::net_exports::sift_rs_cseg_net_verify;
use crate::seg::pagg::{
    cseg_cube_impl, cseg_ecube_impl, sift_rs_cseg_agg, sift_rs_cseg_xcube, sift_rs_cseg_xecube,
};
use crate::seg::points::sift_rs_cseg_point_ndense;
use crate::seg::points_stream::sift_rs_cseg_point_count;
use crate::seg::sets::{cseg_run_impl, cseg_run_kinds_impl, cseg_set_impl};
use crate::seg::sets_exports::{
    sift_rs_cseg_hll, sift_rs_cseg_hll_kinds, sift_rs_cseg_ktab, sift_rs_cseg_set_kinds,
};
use crate::seg::verify::{sift_rs_cseg_verify_mirror, sift_rs_cseg_verify_points};
use crate::seg::verify_super::sift_rs_cseg_verify_super;
use crate::seg::vers_live::sift_rs_cseg_live_verify;
use crate::seg::zone_prune::{sift_rs_cseg_verify_lst, sift_rs_cseg_zone};
use crate::seg::{
    SIFT_COL_PAD, SIFT_CSET_EXACT_K, SIFT_SB_SHIFT, SiftColSegmentC, seg_corrupt,
    sift_r3_cchunk_decode, sift_r3_cunit_chunk,
};
use crate::table::col::api::{SIFT_COLK_GROUP, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR};
use crate::table::col::dict_order::{sift_cdict_str, sift_cstr_cmp};
use crate::table::col::ktab::{SiftCKtab, sift_ktab_add, sift_ktab_begin, sift_ktab_check};
use crate::table::col::runs::{SiftCPaggColC, SiftCRunC};

use super::maint_verify_parts::*;

unsafe fn verify_unit(
    seg: *mut SiftColSegmentC,
    u: u32,
    keys: &mut [u64],
    listed: &mut [u64],
    kt: *mut SiftCKtab,
    crows: &mut [Vec<u32>],
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let r = &*s.sbdir.add(u as usize);
        let sc = s.schema;
        let ncols = (*sc).ncols as usize;
        let mut len = 0u32;
        let rec = cseg_unit_impl(seg, u, &mut len)?;
        let mut clen = 0u32;
        let mut elen = 0u32;
        let cube = cseg_cube_impl(seg, u, &mut clen)?;
        let ecube = cseg_ecube_impl(seg, u, &mut elen)?;
        let mut v: SiftCUnitViewC = core::mem::zeroed();
        if !sift_cunit_parse(rec, len, sc, &mut v) || v.nrows != r.nrows {
            return Err(seg_corrupt(format!(
                "Unit {u} (SB {}) does not parse or lists another row count.",
                r.id
            )));
        }
        let mut need = [false; SIFT_COL_MAX_COLS];
        if !sift_cpagg_leaves(sc, cube, clen, ecube, elen, need.as_mut_ptr()) {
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
        let mut pcol: Vec<SiftCPaggColC> = vec![core::mem::zeroed(); ncols];
        let mut kept_vals: Vec<Vec<i64>> = vec![Vec::new(); ncols];
        let mut kept_nulls: Vec<Vec<u64>> = vec![Vec::new(); ncols];
        let fmt = s.entry.format;

        for c in 0..ncols {
            let def = &*(*sc).cols.add(c);
            let expected_n = if def.parent < 0 {
                u64::from(r.nrows)
            } else {
                group_elems[def.parent as usize]
            };
            let mut ch: SiftCChunkC = core::mem::zeroed();
            let has_ch = host_out(false, |output, err| {
                sift_r3_cunit_chunk(&v, c as c_int, &mut ch, output, err)
            })?;
            if !has_ch {
                let z = sift_pg_base::guard::result_out(SiftCZoneC::default(), |output| {
                    sift_rs_cseg_zone(seg, c as c_int, u, output)
                })?;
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
            if ((ch.flags & SIFT_COLC_TAGS) != 0)
                != (fmt >= SIFT_COL_FORMAT_TAGS as u8 && !ch.ovf.is_null())
            {
                let verb = if (ch.flags & SIFT_COLC_TAGS) != 0 {
                    "has"
                } else {
                    "lacks"
                };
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

            let mut stored = SiftCZoneC::default();
            let computed = host_out(SiftCZoneC::default(), |computed, eb| {
                sift_rs_cchunk_zone(&ch, u32::from(def.store), computed, eb)
            })?;
            { sift_rs_cseg_zone(seg, c as c_int, u, &mut stored) }?;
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
                let mut sa = SiftCAggC::default();
                sift_cpagg_leaf(&pc, &mut la);
                sift_rs_cseg_agg(seg, c as c_int, u, &mut sa)?;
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

            verify_set(seg, c as c_int, u, &pc)?;
            verify_run(seg, c as c_int, u, &pc, keys.as_ptr())?;
            verify_hll(seg, c as c_int, u, &pc)?;
            let grp = if def.parent >= 0 {
                Some(&pcol[def.parent as usize])
            } else {
                None
            };
            verify_point(seg, c as c_int, u, &pc, grp, keys.as_ptr(), &mut listed[c])?;

            if def.store == SIFT_COLS_STR && ch.enc != SIFT_COLENC_ISTR {
                let d = cseg_dict_impl(seg, c as c_int)?;
                let dn = (*d).n;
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
        if !sift_cpagg_check(
            sc,
            pcol.as_ptr(),
            r.nrows,
            cube,
            clen,
            ecube,
            elen,
            i32::from(fmt),
        ) {
            return Err(seg_corrupt(format!(
                "The cube or the element cubes of the unit of SB {} differ from its chunks.",
                r.id
            )));
        }
        if fmt >= SIFT_COL_FORMAT_EXCEPT {
            let mut xlen = 0u32;
            let mut xelen = 0u32;
            let mut xcube = ptr::null();
            let mut xecube = ptr::null();
            sift_rs_cseg_xcube(seg, u, &mut xlen, &mut xcube)?;
            sift_rs_cseg_xecube(seg, u, &mut xelen, &mut xecube)?;
            let mut own: Vec<Vec<u32>> = vec![Vec::new(); ncols];
            let mut eoff: Vec<*const u32> = vec![ptr::null(); ncols];
            for (c, eoff_c) in eoff.iter_mut().enumerate().take(ncols) {
                let g = (*(*sc).cols.add(c)).parent;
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
                if xcube.is_null() { 0 } else { xlen },
                xecube,
                if xecube.is_null() { 0 } else { xelen },
            );
            if !same {
                return Err(seg_corrupt(format!(
                    "The exceptions of the unit of SB {} differ from its chunks.",
                    r.id
                )));
            }
        }
        Ok(())
    }
}

unsafe fn verify_dicts(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let ncols = (*s.schema).ncols as usize;
        let fmt = s.entry.format;
        for c in 0..ncols {
            if (*(*s.schema).cols.add(c)).store != SIFT_COLS_STR {
                continue;
            }
            let d = cseg_dict_impl(seg, c as c_int)?;
            let dr = &*d;
            if !dr.blocked {
                continue;
            }
            let counted = sift_pg_base::guard::result_out(false, |output| {
                sift_rs_cseg_dict_counted(seg, c as c_int, output)
            })?;
            if counted && fmt < SIFT_COL_FORMAT_COUNT {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {c} counts the rows of its strings in a segment of column format 1.{fmt}."
                )));
            }
            let mut hashed = false;
            sift_rs_cseg_dict_hashed(seg, c as c_int, &mut hashed)?;
            if hashed {
                if fmt < SIFT_COL_FORMAT_HASH {
                    return Err(seg_corrupt(format!(
                        "The dictionary of leaf {c} has a hash in a segment of column format 1.{fmt}."
                    )));
                }
                sift_rs_cseg_dict_verify_hash(seg, c as c_int, d)?;
            }
            if fmt < SIFT_COL_FORMAT_DICTIDX {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {c} is stored in blocks in a segment of column format 1.{fmt}."
                )));
            }
            sift_rs_cseg_dict_tsig_check(seg, c as c_int, d)?;
            if !dr.stored_order {
                continue;
            }
            let mut seen = vec![0u64; (dr.n as usize).div_ceil(64).max(1)];
            for i in 0..(dr.n as usize) {
                let code = *dr.sorted.add(i);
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
                    let prev_code = *dr.sorted.add(i - 1);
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

/// # Safety
/// `seg`, `out` must be valid.
pub unsafe fn sift_rs_cseg_verify(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let ncols = (*s.schema).ncols as usize;
        let mut haskt = [false; SIFT_COL_MAX_COLS];
        for (c, slot) in haskt.iter_mut().enumerate().take(ncols) {
            let dim: *const crate::pagg::types::SiftCHistDimC =
                sift_pg_base::guard::result_out(ptr::null(), |output| {
                    sift_rs_cseg_ktab(seg, c as c_int, output)
                })?;
            *slot = !dim.is_null();
        }
        let cur = sift_r3_mcxt_current();
        let kt = sift_ktab_begin(s.schema, haskt.as_ptr(), cur);

        sift_rs_cseg_live_verify(seg)?;
        sift_rs_cseg_verify_mirror(seg)?;
        verify_vers(seg)?;
        verify_dicts(seg)?;

        let mut crows: Vec<Vec<u32>> = vec![Vec::new(); ncols];
        for (c, row_vec) in crows.iter_mut().enumerate() {
            let counted = sift_pg_base::guard::result_out(false, |output| {
                sift_rs_cseg_dict_counted(seg, c as c_int, output)
            })?;
            if counted {
                let d = cseg_dict_impl(seg, c as c_int)?;
                *row_vec = vec![0u32; ((*d).n as usize).max(1)];
            }
        }
        sift_rs_cseg_verify_points(seg)?;
        sift_rs_cseg_verify_lst(seg)?;
        sift_rs_cseg_net_verify(seg)?;

        let mut keys = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
        let mut listed = vec![0u64; ncols];
        for u in 0..s.nsb {
            verify_unit(seg, u, &mut keys, &mut listed, kt, &mut crows)?;
            crate::pg::error::check_interrupts()?;
        }
        for (c, &lc) in listed.iter().enumerate() {
            let mut pcnt = 0u32;
            let ndense = host_out(0u32, |ndense, eb| {
                sift_rs_cseg_point_ndense(seg, c as c_int, ndense, eb)
            })?;
            host_result!(sift_rs_cseg_point_count(seg, c as c_int, &mut pcnt))?;
            if lc + u64::from(ndense) != u64::from(pcnt) {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {c} lists {pcnt} rows, its units hold {lc} values."
                )));
            }
        }
        for (c, &has) in haskt.iter().enumerate().take(ncols) {
            if has {
                let dim: *const crate::pagg::types::SiftCHistDimC =
                    sift_pg_base::guard::result_out(ptr::null(), |output| {
                        sift_rs_cseg_ktab(seg, c as c_int, output)
                    })?;
                if !sift_ktab_check(kt, dim) {
                    return Err(seg_corrupt(format!(
                        "The key table of leaf {c} differs from the units."
                    )));
                }
            }
        }
        for (c, row_vec) in crows.iter().enumerate() {
            if !row_vec.is_empty() {
                sift_rs_cseg_dict_count_check(seg, c as c_int, row_vec.as_ptr())?;
            }
        }
        sift_rs_cseg_verify_super(seg)?;
        for c in 0..ncols {
            let want = sift_pg_base::guard::result_out(0u32, |output| {
                sift_rs_cseg_set_kinds(seg, c as c_int, output)
            })?;
            if want != 0 {
                let mut have = 0u32;
                for u in 0..s.nsb {
                    let mut len = 0u32;
                    let blob = cseg_set_impl(seg, c as c_int, u, &mut len)?;
                    if !blob.is_null() && len > 0 {
                        let k = *blob;
                        have |= if k == SIFT_CSET_EXACT_K {
                            SETS_EXACT
                        } else if k == SIFT_CSET_BLOOM {
                            SETS_BLOOM
                        } else {
                            SETS_PRES
                        };
                    }
                }
                if have != want {
                    return Err(seg_corrupt(format!(
                        "The record of the small-set summaries of leaf {c} lists kinds {want}, its units hold {have}."
                    )));
                }
            }
        }
        for c in 0..ncols {
            let want = cseg_run_kinds_impl(seg, c as c_int)?;
            if want != 0 {
                let mut have = 0u32;
                for u in 0..s.nsb {
                    let mut r = SiftCRunC::default();
                    let mut at = 0u64;
                    if cseg_run_impl(seg, c as c_int, u, &mut r, &mut at)? {
                        have |= if r.kind == SIFT_CRUN_ORD {
                            RUNS_ORD
                        } else {
                            RUNS_IDENT
                        };
                    }
                }
                if have != want {
                    return Err(seg_corrupt(format!(
                        "The record of the sorted runs of leaf {c} lists kinds {want}, its units hold {have}."
                    )));
                }
            }
        }
        for c in 0..ncols {
            let mut want = 0u32;
            sift_rs_cseg_hll_kinds(seg, c as c_int, &mut want)?;
            if want != 0 {
                let mut have = 0u32;
                for u in 0..s.nsb {
                    let mut len = 0u32;
                    let blob: *const u8 = sift_pg_base::guard::result_out(ptr::null(), |output| {
                        sift_rs_cseg_hll(seg, c as c_int, u, &mut len, output)
                    })?;
                    if !blob.is_null() {
                        have |= u32::from(*blob);
                    }
                }
                if have != want {
                    return Err(seg_corrupt(format!(
                        "The record of the sketches of leaf {c} lists forms {want}, its units hold {have}."
                    )));
                }
            }
        }
        let mut live = (*s.hdr).ndocs;
        if (s.entry.flags & SIFT_SEG_DIRTY) != 0 {
            let ndead = sift_r3_live_ndead(seg)?;
            live -= ndead;
        }
        cseg_close_impl(seg)?;
        *out = live;
        Ok(())
    }
}
