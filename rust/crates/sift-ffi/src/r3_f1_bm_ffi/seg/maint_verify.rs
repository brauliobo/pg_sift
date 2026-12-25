//! Format 1 segment deep verification (`src/col/f1/seg/maint.c` part 2:
//! `sift_cseg_verify` and all unit/dict/vers/set/run/hll/point/ktab checks).

use core::ffi::c_int;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLK_GROUP, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR};
use crate::am_table_ffi::f1_dict_order::{sift_cdict_str, sift_cstr_cmp};
use crate::am_table_ffi::f1_ktab::{SiftCKtab, sift_ktab_add, sift_ktab_begin, sift_ktab_check};
use crate::am_table_ffi::f1_runs::{SiftCPaggColC, SiftCRunC};
use crate::c_host::sift_host_check_interrupts;
use crate::flip2_f1::enc::sift_rs_cchunk_zone;
use crate::flip2_f1::pagg_build::sift_cpagg_leaf;
use crate::flip2_f1::pagg_rollup_read::{
    sift_cpagg_check, sift_cpagg_check_excepts, sift_cpagg_leaves,
};
use crate::flip2_f1::pagg_types::{SiftCAggC, SiftCLeafAggC};
use crate::flip2_f1::unit_read::{sift_cunit_parse, sift_rs_cunit_keys};
use crate::flip2_f1::{
    SIFT_COL_UNIT_MAX_ROWS, SIFT_COLENC_ISTR, SiftCChunkC, SiftCUnitViewC, SiftCZoneC,
};
use crate::r3_f1_bm_ffi::abi::{
    RUNS_IDENT, RUNS_ORD, SETS_BLOOM, SETS_EXACT, SETS_PRES, SIFT_COL_FORMAT_COUNT,
    SIFT_COL_FORMAT_DICTIDX, SIFT_COL_FORMAT_EXCEPT, SIFT_COL_FORMAT_HASH, SIFT_COL_FORMAT_TAGS,
    SIFT_COL_MAX_COLS, SIFT_CRUN_ORD, SIFT_SEG_DIRTY, sift_r3_mcxt_current,
};
use crate::r3_f1_bm_ffi::seg::dict::cseg_dict_impl;
use crate::r3_f1_bm_ffi::seg::dict_ffi::{sift_rs_cseg_dict_counted, sift_rs_cseg_dict_hashed};
use crate::r3_f1_bm_ffi::seg::dict_search::{
    sift_rs_cseg_dict_count_check, sift_rs_cseg_dict_tsig_check, sift_rs_cseg_dict_verify_hash,
};
use crate::r3_f1_bm_ffi::seg::maint::verify_vers;
use crate::r3_f1_bm_ffi::seg::net_ffi::sift_rs_cseg_net_verify;
use crate::r3_f1_bm_ffi::seg::pagg::{
    cseg_cube_impl, cseg_ecube_impl, sift_rs_cseg_agg, sift_rs_cseg_xcube, sift_rs_cseg_xecube,
};
use crate::r3_f1_bm_ffi::seg::points::sift_rs_cseg_point_ndense;
use crate::r3_f1_bm_ffi::seg::points_stream::sift_rs_cseg_point_count;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_unit_impl, sift_r3_live_ndead};
use crate::r3_f1_bm_ffi::seg::sets::{cseg_run_impl, cseg_run_kinds_impl, cseg_set_impl};
use crate::r3_f1_bm_ffi::seg::sets_ffi::{
    sift_rs_cseg_hll, sift_rs_cseg_hll_kinds, sift_rs_cseg_ktab, sift_rs_cseg_set_kinds,
};
use crate::r3_f1_bm_ffi::seg::verify::{sift_rs_cseg_verify_mirror, sift_rs_cseg_verify_points};
use crate::r3_f1_bm_ffi::seg::verify_super::sift_rs_cseg_verify_super;
use crate::r3_f1_bm_ffi::seg::vers_live::sift_rs_cseg_live_verify;
use crate::r3_f1_bm_ffi::seg::zone_prune::{sift_rs_cseg_verify_lst, sift_rs_cseg_zone};
use crate::r3_f1_bm_ffi::seg::{
    SIFT_COL_PAD, SIFT_CSET_EXACT_K, SIFT_SB_SHIFT, SiftColSegmentC, seg_corrupt,
    sift_r3_cchunk_decode, sift_r3_cunit_chunk,
};

use super::maint_verify_parts::*;

unsafe fn verify_unit(
    seg: *mut SiftColSegmentC,
    u: u32,
    keys: &mut [u64],
    listed: &mut [u64],
    kt: *mut SiftCKtab,
    crows: &mut [Vec<u32>],
) -> Result<(), SiftError> {
    // SAFETY: `seg` is valid and properly aligned per caller contract.
    let s = unsafe { &*seg };
    // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
    let r = unsafe { &*s.sbdir.add(u as usize) };
    let sc = s.schema;
    // SAFETY: `sc` is valid and non-null per caller contract.
    let ncols = unsafe { (*sc).ncols as usize };
    let mut len = 0u32;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_impl`.
    let rec = unsafe { cseg_unit_impl(seg, u, &mut len)? };
    let mut clen = 0u32;
    let mut elen = 0u32;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_cube_impl`.
    let cube = unsafe { cseg_cube_impl(seg, u, &mut clen)? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_ecube_impl`.
    let ecube = unsafe { cseg_ecube_impl(seg, u, &mut elen)? };
    // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
    let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cunit_parse`.
    if !unsafe { sift_cunit_parse(rec, len, sc, &mut v) } || v.nrows != r.nrows {
        return Err(seg_corrupt(format!(
            "Unit {u} (SB {}) does not parse or lists another row count.",
            r.id
        )));
    }
    let mut need = [false; SIFT_COL_MAX_COLS];
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cpagg_leaves`.
    if !unsafe { sift_cpagg_leaves(sc, cube, clen, ecube, elen, need.as_mut_ptr()) } {
        return Err(seg_corrupt(format!(
            "The cube or the element cubes of the unit of SB {} do not decode.",
            r.id
        )));
    }
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cunit_keys`.
        unsafe { sift_rs_cunit_keys(&v, r.id, keys.as_mut_ptr(), eb) }
    })?;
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
    // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
    let mut pcol: Vec<SiftCPaggColC> = vec![unsafe { core::mem::zeroed() }; ncols];
    let mut kept_vals: Vec<Vec<i64>> = vec![Vec::new(); ncols];
    let mut kept_nulls: Vec<Vec<u64>> = vec![Vec::new(); ncols];
    let fmt = s.entry.format;

    for c in 0..ncols {
        // SAFETY: `sc` is valid and non-null per caller contract.
        let def = unsafe { &*(*sc).cols.add(c) };
        let expected_n = if def.parent < 0 {
            u64::from(r.nrows)
        } else {
            group_elems[def.parent as usize]
        };
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut ch: SiftCChunkC = unsafe { core::mem::zeroed() };
        let mut has_ch = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_cunit_chunk`.
            unsafe { sift_r3_cunit_chunk(&v, c as c_int, &mut ch, &mut has_ch, eb) }
        })?;
        if !has_ch {
            let mut z = SiftCZoneC::default();
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_zone`.
                unsafe { sift_rs_cseg_zone(seg, c as c_int, u, &mut z, eb) }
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
        if ((ch.flags & SIFT_COLC_TAGS) != 0) != (fmt >= SIFT_COL_FORMAT_TAGS && !ch.ovf.is_null())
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
        if (ch.flags & SIFT_COLC_KINDS) != 0 && fmt < SIFT_COL_FORMAT_TAGS {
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
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_cchunk_decode`.
            unsafe { sift_r3_cchunk_decode(&ch, vals.as_mut_ptr(), eb) }
        })?;
        let mut computed = SiftCZoneC::default();
        let mut stored = SiftCZoneC::default();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cchunk_zone`.
            unsafe { sift_rs_cchunk_zone(&ch, u32::from(def.store), &mut computed, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_zone`.
            unsafe { sift_rs_cseg_zone(seg, c as c_int, u, &mut stored, eb) }
        })?;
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
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cpagg_leaf`.
            unsafe { sift_cpagg_leaf(&pc, &mut la) };
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_agg`.
                unsafe { sift_rs_cseg_agg(seg, c as c_int, u, &mut sa, eb) }
            })?;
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
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `verify_set`, `verify_run`.
        unsafe {
            verify_set(seg, c as c_int, u, &pc)?;
            verify_run(seg, c as c_int, u, &pc, keys.as_ptr())?;
            verify_hll(seg, c as c_int, u, &pc)?;
            let grp = if def.parent >= 0 {
                Some(&pcol[def.parent as usize])
            } else {
                None
            };
            verify_point(seg, c as c_int, u, &pc, grp, keys.as_ptr(), &mut listed[c])?;
        }
        if def.store == SIFT_COLS_STR && ch.enc != SIFT_COLENC_ISTR {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
            let d = unsafe { cseg_dict_impl(seg, c as c_int)? };
            // SAFETY: `d` is valid and non-null per caller contract.
            let dn = unsafe { (*d).n };
            for i in 0..ch.n {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
                if !unsafe { bit_test(ch.nulls, i) } {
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
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_ktab_add`.
        unsafe { sift_ktab_add(kt, pcol.as_ptr(), r.nrows) };
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cpagg_check`.
    if !unsafe {
        sift_cpagg_check(
            sc,
            pcol.as_ptr(),
            r.nrows,
            cube,
            clen,
            ecube,
            elen,
            i32::from(fmt),
        )
    } {
        return Err(seg_corrupt(format!(
            "The cube or the element cubes of the unit of SB {} differ from its chunks.",
            r.id
        )));
    }
    if fmt >= SIFT_COL_FORMAT_EXCEPT {
        let mut xlen = 0u32;
        let mut xelen = 0u32;
        let mut xcube: *const u8 = ptr::null();
        let mut xecube: *const u8 = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_xcube`.
            unsafe { sift_rs_cseg_xcube(seg, u, &mut xlen, &mut xcube, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_xecube`.
            unsafe { sift_rs_cseg_xecube(seg, u, &mut xelen, &mut xecube, eb) }
        })?;
        let mut own: Vec<Vec<u32>> = vec![Vec::new(); ncols];
        let mut eoff: Vec<*const u32> = vec![ptr::null(); ncols];
        for (c, eoff_c) in eoff.iter_mut().enumerate().take(ncols) {
            // SAFETY: `sc` is valid and non-null per caller contract.
            let g = unsafe { (*(*sc).cols.add(c)).parent };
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
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cpagg_check_excepts`.
        let same = unsafe {
            sift_cpagg_check_excepts(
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
            )
        };
        if !same {
            return Err(seg_corrupt(format!(
                "The exceptions of the unit of SB {} differ from its chunks.",
                r.id
            )));
        }
    }
    Ok(())
}

unsafe fn verify_dicts(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    // SAFETY: `seg` is valid and properly aligned per caller contract.
    let s = unsafe { &*seg };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*s.schema).ncols as usize };
    let fmt = s.entry.format;
    for c in 0..ncols {
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        if unsafe { (*(*s.schema).cols.add(c)).store } != SIFT_COLS_STR {
            continue;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
        let d = unsafe { cseg_dict_impl(seg, c as c_int)? };
        // SAFETY: `d` is valid and properly aligned per caller contract.
        let dr = unsafe { &*d };
        if !dr.blocked {
            continue;
        }
        let mut counted = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_dict_counted`.
            unsafe { sift_rs_cseg_dict_counted(seg, c as c_int, &mut counted, eb) }
        })?;
        if counted && fmt < SIFT_COL_FORMAT_COUNT {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {c} counts the rows of its strings in a segment of column format 1.{fmt}."
            )));
        }
        let mut hashed = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_dict_hashed`.
            unsafe { sift_rs_cseg_dict_hashed(seg, c as c_int, &mut hashed, eb) }
        })?;
        if hashed {
            if fmt < SIFT_COL_FORMAT_HASH {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {c} has a hash in a segment of column format 1.{fmt}."
                )));
            }
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_dict_verify_hash`.
                unsafe { sift_rs_cseg_dict_verify_hash(seg, c as c_int, d, eb) }
            })?;
        }
        if fmt < SIFT_COL_FORMAT_DICTIDX {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {c} is stored in blocks in a segment of column format 1.{fmt}."
            )));
        }
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_dict_tsig_check`.
            unsafe { sift_rs_cseg_dict_tsig_check(seg, c as c_int, d, eb) }
        })?;
        if !dr.stored_order {
            continue;
        }
        let mut seen = vec![0u64; (dr.n as usize).div_ceil(64).max(1)];
        for i in 0..(dr.n as usize) {
            // SAFETY: `dr.sorted.add` is valid and within bounds per caller contract.
            let code = unsafe { *dr.sorted.add(i) };
            let mut slen = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_str`.
            let cur = unsafe { sift_cdict_str(d, code, &mut slen) };
            if ((seen[(code >> 6) as usize] >> (code & 63)) & 1) != 0 {
                return Err(seg_corrupt(format!(
                    "The order of the dictionary of leaf {c} lists code {code} twice."
                )));
            }
            seen[(code >> 6) as usize] |= 1u64 << (code & 63);
            if i > 0 {
                let mut prev_len = 0u32;
                // SAFETY: `dr.sorted.add` is valid and within bounds per caller contract.
                let prev_code = unsafe { *dr.sorted.add(i - 1) };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_str`.
                let prev = unsafe { sift_cdict_str(d, prev_code, &mut prev_len) };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cstr_cmp`.
                if unsafe { sift_cstr_cmp(prev, prev_len, cur, slen) } >= 0 {
                    return Err(seg_corrupt(format!(
                        "The order of the dictionary of leaf {c} is not the byte order of its strings (position {i})."
                    )));
                }
            }
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_host_check_interrupts`.
        crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
    }
    Ok(())
}

/// FFI entrypoint for `sift_cseg_verify`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_verify(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid and properly aligned per caller contract.
        let s = unsafe { &*seg };
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*s.schema).ncols as usize };
        let mut haskt = [false; SIFT_COL_MAX_COLS];
        for (c, slot) in haskt.iter_mut().enumerate().take(ncols) {
            let mut dim: *const crate::flip2_f1::pagg_types::SiftCHistDimC = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_ktab`.
                unsafe { sift_rs_cseg_ktab(seg, c as c_int, &mut dim, eb) }
            })?;
            *slot = !dim.is_null();
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
        let cur = unsafe { sift_r3_mcxt_current() };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_ktab_begin`.
        let kt = unsafe { sift_ktab_begin(s.schema, haskt.as_ptr(), cur) };

        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_live_verify`.
        crate::guard::host_try(|eb| unsafe { sift_rs_cseg_live_verify(seg, eb) })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_verify_mirror`.
        crate::guard::host_try(|eb| unsafe { sift_rs_cseg_verify_mirror(seg, eb) })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `verify_vers`.
        unsafe { verify_vers(seg)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `verify_dicts`.
        unsafe { verify_dicts(seg)? };

        let mut crows: Vec<Vec<u32>> = vec![Vec::new(); ncols];
        for (c, row_vec) in crows.iter_mut().enumerate() {
            let mut counted = false;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_dict_counted`.
                unsafe { sift_rs_cseg_dict_counted(seg, c as c_int, &mut counted, eb) }
            })?;
            if counted {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
                let d = unsafe { cseg_dict_impl(seg, c as c_int)? };
                // SAFETY: `d` is valid and non-null per caller contract.
                *row_vec = vec![0u32; (unsafe { (*d).n } as usize).max(1)];
            }
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_verify_points`.
        crate::guard::host_try(|eb| unsafe { sift_rs_cseg_verify_points(seg, eb) })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_verify_lst`.
        crate::guard::host_try(|eb| unsafe { sift_rs_cseg_verify_lst(seg, eb) })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_net_verify`.
        crate::guard::host_try(|eb| unsafe { sift_rs_cseg_net_verify(seg, eb) })?;

        let mut keys = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
        let mut listed = vec![0u64; ncols];
        for u in 0..s.nsb {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `verify_unit`.
            unsafe { verify_unit(seg, u, &mut keys, &mut listed, kt, &mut crows)? };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_host_check_interrupts`.
            crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
        }
        for (c, &lc) in listed.iter().enumerate() {
            let mut ndense = 0u32;
            let mut pcnt = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_point_ndense`.
                unsafe { sift_rs_cseg_point_ndense(seg, c as c_int, &mut ndense, eb) }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_point_count`.
                unsafe { sift_rs_cseg_point_count(seg, c as c_int, &mut pcnt, eb) }
            })?;
            if lc + u64::from(ndense) != u64::from(pcnt) {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {c} lists {pcnt} rows, its units hold {lc} values."
                )));
            }
        }
        for (c, &has) in haskt.iter().enumerate().take(ncols) {
            if has {
                let mut dim: *const crate::flip2_f1::pagg_types::SiftCHistDimC = ptr::null();
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_ktab`.
                    unsafe { sift_rs_cseg_ktab(seg, c as c_int, &mut dim, eb) }
                })?;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_ktab_check`.
                if !unsafe { sift_ktab_check(kt, dim.cast()) } {
                    return Err(seg_corrupt(format!(
                        "The key table of leaf {c} differs from the units."
                    )));
                }
            }
        }
        for (c, row_vec) in crows.iter().enumerate() {
            if !row_vec.is_empty() {
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_dict_count_check`.
                    unsafe { sift_rs_cseg_dict_count_check(seg, c as c_int, row_vec.as_ptr(), eb) }
                })?;
            }
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_verify_super`.
        crate::guard::host_try(|eb| unsafe { sift_rs_cseg_verify_super(seg, eb) })?;
        for c in 0..ncols {
            let mut want = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_set_kinds`.
                unsafe { sift_rs_cseg_set_kinds(seg, c as c_int, &mut want, eb) }
            })?;
            if want != 0 {
                let mut have = 0u32;
                for u in 0..s.nsb {
                    let mut len = 0u32;
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_set_impl`.
                    let blob = unsafe { cseg_set_impl(seg, c as c_int, u, &mut len)? };
                    if !blob.is_null() && len > 0 {
                        // SAFETY: `blob` is valid and within bounds per caller contract.
                        let k = unsafe { *blob };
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
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_run_kinds_impl`.
            let want = unsafe { cseg_run_kinds_impl(seg, c as c_int)? };
            if want != 0 {
                let mut have = 0u32;
                for u in 0..s.nsb {
                    // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
                    let mut r: SiftCRunC = unsafe { core::mem::zeroed() };
                    let mut at = 0u64;
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_run_impl`.
                    if unsafe { cseg_run_impl(seg, c as c_int, u, &mut r, &mut at)? } {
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
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_hll_kinds`.
                unsafe { sift_rs_cseg_hll_kinds(seg, c as c_int, &mut want, eb) }
            })?;
            if want != 0 {
                let mut have = 0u32;
                for u in 0..s.nsb {
                    let mut len = 0u32;
                    let mut blob: *const u8 = ptr::null();
                    crate::guard::host_try(|eb| {
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_hll`.
                        unsafe { sift_rs_cseg_hll(seg, c as c_int, u, &mut len, &mut blob, eb) }
                    })?;
                    if !blob.is_null() {
                        // SAFETY: `blob` is valid and within bounds per caller contract.
                        have |= u32::from(unsafe { *blob });
                    }
                }
                if have != want {
                    return Err(seg_corrupt(format!(
                        "The record of the sketches of leaf {c} lists forms {want}, its units hold {have}."
                    )));
                }
            }
        }
        // SAFETY: `s.hdr` is valid and non-null per caller contract.
        let mut live = unsafe { (*s.hdr).ndocs };
        if (s.entry.flags & SIFT_SEG_DIRTY) != 0 {
            let mut ndead = 0u64;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_live_ndead`.
            crate::guard::host_try(|eb| unsafe { sift_r3_live_ndead(seg, &mut ndead, eb) })?;
            live -= ndead;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_close_impl`.
        unsafe { cseg_close_impl(seg)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = live };
        Ok(())
    })
}
