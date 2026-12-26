//! Direct C-ABI entrypoint & helpers replacing `src/col/f2/compact/hybrid.c` (632 C LOC).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_UNKEYED};
use sift_host::SiftError;

use crate::f2::storage::abi::base::{
    CGranuleDesc, CVariantExcSummary, pg_alloc, pg_free, sift_f2d_part_section,
};
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftPart, CSiftPartDesc, CSiftRows};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::compact::epoch::sift_epoch_of_granule;
use crate::f2::storage::compact::exec_core::ext::sift_compact_open_input;
use crate::f2::storage::compact::hybrid_emit::CSiftHybridIn;
use crate::f2::storage::compact::hybrid_splice::sift_hybrid_same_cubes;
use crate::f2::storage::meta::key_marks::sift_key_marks_open;
use crate::f2::storage::part::base::api::{sift_part_read_section, sift_part_read_section_bytes};
use crate::f2::storage::part::marks::sift_f2_key_spec;
use crate::f2::storage::root::entry::{sift_f2_part_key_sig, sift_f2_spec_key_sig};

use super::hybrid_dict_api::{
    CSiftDictsEntry, CSiftPartDicts, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD,
};
use super::hybrid_write_api::sift_hybrid_granule_key_bounds;
use super::pg_try::{CSiftCompactDead, SIFT_MAX_PART_LEVEL, pg_try, pg_try_void};
use super::plan_api::sift_hybrid_lookup_open;

use crate::f2::storage::abi::consts::SIFT_KEY_COLS_MAX;

use crate::abi::consts::{
    SEC_ROW_PACK, SEC_SCHEMA, SEC_SCHEMA_DEFAULTS, SEC_TID_HASH, SEC_TID_INDEX,
};
use crate::f2::consts::{
    SEC_COL_STATS, SEC_DICTS, SEC_GRANULE_TSTRIDE, SEC_KEY_MARKS, SEC_MERGEABLE_STATS, SEC_PREAGG,
    SEC_SKIP_INDEX, SEC_TID_OFFSETS, SEC_VARIANT_EXC, SEC_ZONES,
};

use crate::f2::storage::compact::exec_core::hybrid_api::CHybEpochItem;

const _: () = assert!(size_of::<CHybEpochItem>() == 24);

#[inline]
unsafe fn sift_part_dicts(rel: *mut c_void, part: *const CSiftPart) -> *const CSiftPartDicts {
    (unsafe { crate::col::gran::tramps_b::sift_part_dicts(rel, part.cast()) }).cast()
}

use crate::f2::storage::compact::exec_core::adopt_api::sift_part_granule_dir;

pub(crate) use crate::f2::storage::compact::exec_core::hybrid_dict_api::sift_part_read_granule_into;

pub(crate) use crate::f2::storage::compact::sink::sift_granule_open_part;

#[inline]
pub(crate) unsafe fn sift_part_read_vers(
    rel: *mut c_void,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
) -> *mut c_void {
    unsafe { crate::col::gran::tramps_b::sift_part_read_vers(rel, part.cast(), dir.cast(), g) }
}

#[inline]
unsafe fn sift_preagg_part_open(rel: *mut c_void, part: *const CSiftPart) -> *mut c_void {
    (unsafe { crate::f2::preagg::api::engine_v2::sift_preagg_part_open(rel, part.cast()) }).cast()
}

#[inline]
unsafe fn sift_range_zone_read(
    rel: *mut c_void,
    part: *const CSiftPart,
    n_out: *mut c_int,
) -> *mut c_void {
    (unsafe { crate::col::gran::tramps_b::sift_range_zone_read(rel, part.cast(), n_out) })
        .cast_mut()
        .cast()
}

#[inline]
pub(crate) unsafe fn sift_rows_granule_len(rows: *const CSiftRows, from: c_int) -> c_int {
    unsafe { crate::col::gran::tramps_b::sift_rows_granule_len(rows.cast(), from) }
}
pub(crate) use crate::f2::storage::compact::exec_core::f2cv_op::sift_f2c_mem_cx_allocated;
use crate::f2::storage::compact::exec_core::f2cv_op::{
    sift_f2c_hyb_copy_preagg_plan, sift_f2c_hyb_derived_preagg,
};

use super::pg_leaves::{sift_f2c_hyb_fold_granule, sift_f2c_hyb_set_io_seq};

use super::rust_deps::sift_col_meta_preagg_extrema;

unsafe fn find_dict_entry(
    ds: *const CSiftPartDicts,
    col: c_int,
    kind: u8,
) -> *const CSiftDictsEntry {
    if ds.is_null() {
        return ptr::null();
    }
    // SAFETY: `ds` holds `ds->n` entries.
    unsafe {
        for i in 0..(*ds).n.max(0) as usize {
            let di = &*(*ds).d.add(i);
            if c_int::from(di.col) == col && u16::from(di.kind) == kind as u16 {
                return (*ds).dir.add(i);
            }
        }
    }
    ptr::null()
}

unsafe fn part_codec_entry_matches(
    rel: *mut c_void,
    a: *const CSiftPart,
    b: *const CSiftPart,
    col: c_int,
    kind: u8,
) -> bool {
    // SAFETY: compares raw codec dict bytes for `col`/`kind` between parts `a` and `b`.
    unsafe {
        let da = sift_part_dicts(rel, a);
        let db = sift_part_dicts(rel, b);
        let ea = find_dict_entry(da, col, kind);
        let eb = find_dict_entry(db, col, kind);
        if eb.is_null() {
            return true;
        }
        if ea.is_null() || (*ea).len != (*eb).len {
            return false;
        }
        let len = (*ea).len as usize;
        let ba = pg_alloc(ptr::null_mut(), len.max(1), false);
        let bb = pg_alloc(ptr::null_mut(), len.max(1), false);
        sift_part_read_section_bytes(
            rel,
            a.cast(),
            sift_f2d_part_section(a.cast(), SEC_DICTS).cast(),
            (*ea).off,
            (*ea).len,
            ba.cast(),
        );
        sift_part_read_section_bytes(
            rel,
            b.cast(),
            sift_f2d_part_section(b.cast(), SEC_DICTS).cast(),
            (*eb).off,
            (*eb).len,
            bb.cast(),
        );
        let eq = core::slice::from_raw_parts(ba, len) == core::slice::from_raw_parts(bb, len);
        pg_free(ba.cast());
        pg_free(bb.cast());
        eq
    }
}

unsafe fn granule_epoch_of(hx: *const CSiftHybridCtx, p: c_int, g: u32, ok: *mut bool) -> i64 {
    // SAFETY: reads granule time-column zone and maps to epoch.
    unsafe {
        *ok = true;
        let h = &*hx;
        if !h.split {
            return 0;
        }
        let cut = &*h.cut;
        let tc = (*h.spec).time_cols[cut.slot as usize] - 1;
        let inp = &*h.in_parts.add(p as usize);
        if !h.bounds_hold || tc < 0 || inp.zones.is_null() {
            *ok = false;
            return 0;
        }
        let z_idx = (tc as usize) * (inp.ngranules as usize) + (g as usize);
        sift_epoch_of_granule(
            h.cut.cast(),
            inp.zones.cast::<u8>().add(z_idx * 24).cast(),
            (*inp.dir.add(g as usize)).nrows,
            ok,
        )
    }
}

/// Replaces `sift_w14_hyb_class_helper_try` directly in Rust.
///
/// # Safety
/// All pointers match `hybrid_exec_ffi` invariants.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn hyb_class_helper_try(
    hx_p: *const c_void,
    op: c_int,
    p: c_int,
    g: u32,
    c: c_int,
    key_lo_out: *mut u8,
    key_hi_out: *mut u8,
    i64_out: *mut i64,
    bool_out: *mut bool,
    u8_out: *mut u8,
) -> Result<(), SiftError> {
    // SAFETY: dispatches classification helper under `pg_try`.
    unsafe {
        pg_try_void(move || {
            let hx = &*hx_p.cast::<CSiftHybridCtx>();
            let pu = p as usize;
            let dom = hx.dp.dominant as usize;
            let dom_part = (*hx.in_parts.add(dom)).part.cast::<CSiftPart>();
            let inp = &*hx.in_parts.add(pu);
            let inp_part = inp.part.cast::<CSiftPart>();
            match op {
                0 => {
                    let dd = sift_part_dicts(hx.rel, dom_part);
                    let dp = sift_part_dicts(hx.rel, inp_part);
                    let mut diff = 0u8;
                    if !part_codec_entry_matches(
                        hx.rel,
                        dom_part,
                        inp_part,
                        c,
                        SIFT_DICT_KIND_ZSTD as u8,
                    ) || !part_codec_entry_matches(
                        hx.rel,
                        dom_part,
                        inp_part,
                        c,
                        SIFT_DICT_KIND_FSST as u8,
                    ) {
                        diff |= 1;
                    }
                    let has_d = !find_dict_entry(dd, c, SIFT_DICT_KIND_STR as u8).is_null();
                    let has_p = !find_dict_entry(dp, c, SIFT_DICT_KIND_STR as u8).is_null();
                    if has_d != has_p {
                        diff |= if has_d { 4 } else { 2 };
                    }
                    *u8_out = diff;
                }
                1 => {
                    let pa_ok = !hx.has_preagg
                        || sift_hybrid_same_cubes((*hx.in_parts.add(dom)).pp, inp.pp);
                    let der_ok = hx.derived.is_null()
                        || (!inp.derived.is_null()
                            && sift_hybrid_same_cubes(
                                hx.derived_cubes,
                                sift_f2c_hyb_derived_preagg(inp.derived),
                            ));
                    *bool_out = pa_ok && der_ok;
                }
                2 => {
                    *bool_out = sift_f2c_hyb_fold_granule(hx.fold, inp.d.part_gen, g);
                }
                3 => {
                    *i64_out = granule_epoch_of(hx, p, g, bool_out);
                }
                4 => {
                    sift_hybrid_granule_key_bounds(hx, inp, g, key_lo_out, key_hi_out);
                }
                _ => {
                    *i64_out = i64::from((*inp_part).hdr.granule_rows);
                }
            }
        })
    }
}

fn check_tstride_bytes(sec: *const u8, len: u64, ngranules: u32) -> Option<&'static str> {
    if len < 8 {
        return Some("the time strides are shorter than their header");
    }
    // SAFETY: `sec` holds `len >= 8` bytes.
    let (h_ng, h_tot) = unsafe {
        let ng = u32::from_ne_bytes(*(sec.cast::<[u8; 4]>()));
        let tot = u32::from_ne_bytes(*(sec.add(4).cast::<[u8; 4]>()));
        (ng, tot)
    };
    let head = ((8u64 + (u64::from(h_ng) + 1) * 4) + 7) & !7;
    if h_ng != ngranules || len != head + u64::from(h_tot) * 16 {
        return Some("the time strides are not of the granules of the part");
    }
    let mut prev = 0u32;
    for g in 0..=u64::from(h_ng) {
        // SAFETY: `8 + g * 4 + 4 <= len`.
        let off = unsafe { u32::from_ne_bytes(*(sec.add(8 + (g as usize) * 4).cast::<[u8; 4]>())) };
        if off < prev
            || off > h_tot
            || (g == 0 && off != 0)
            || (g == u64::from(h_ng) && off != h_tot)
        {
            return Some("the time strides of the granules do not ascend from 0 to their total");
        }
        prev = off;
    }
    None
}

unsafe fn same_optional_section(
    rel: *mut c_void,
    a: *const CSiftPart,
    b: *const CSiftPart,
    tag: u16,
) -> bool {
    // SAFETY: reads section `tag` from both parts and compares raw bytes.
    unsafe {
        let (mut la, mut lb) = (0u64, 0u64);
        let pa = sift_part_read_section(rel, a.cast(), tag, &mut la);
        let pb = sift_part_read_section(rel, b.cast(), tag, &mut lb);
        let eq = pa.is_null() == pb.is_null()
            && la == lb
            && (pa.is_null()
                || core::slice::from_raw_parts(pa.cast::<u8>(), la as usize)
                    == core::slice::from_raw_parts(pb.cast::<u8>(), lb as usize));
        if !pa.is_null() {
            pg_free(pa);
        }
        if !pb.is_null() {
            pg_free(pb);
        }
        eq
    }
}

unsafe fn input_section_try(
    rel: *mut c_void,
    p: *const CSiftPart,
    tag: u16,
    need: u64,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: reads section under `pg_try` and validates minimum byte length.
    let (sec, len) = unsafe {
        pg_try(move || {
            let mut l = 0u64;
            let s = sift_part_read_section(rel, p.cast(), tag, &mut l);
            (s, l)
        })?
    };
    if !sec.is_null() && len < need {
        return Err(corrupt_err(format!(
            "Section 0x{tag:04x} of the part lacks the {need} bytes its granules index."
        )));
    }
    Ok(sec)
}

pub(crate) unsafe fn init_inputs(
    hx: *mut CSiftHybridCtx,
    at: *const *const CSiftPartDesc,
    parts_in: *const *mut CSiftPart,
    deads: *const CSiftCompactDead,
) -> Result<bool, SiftError> {
    // SAFETY: initializes `hx->in_parts`, chooses dominant part, and validates schemas/preagg.
    unsafe {
        let h = &mut *hx;
        let sp = &*h.spec;
        let rel = h.rel;
        let nc = sp.ncols;
        let nsort_k = (sp.nsort as usize).min(SIFT_KEY_COLS_MAX);
        let mut kinds = [0i32; SIFT_KEY_COLS_MAX];
        let mut hints = [0u8; SIFT_KEY_COLS_MAX];
        for k in 0..nsort_k {
            let sc = usize::from(*sp.sort_cols.add(k));
            kinds[k] = *sp.kinds.add(sc);
            hints[k] = if !sp.hints.is_null() {
                *sp.hints.add(sc)
            } else {
                0
            };
        }
        if !sift_f2_key_spec(
            kinds.as_ptr(),
            hints.as_ptr(),
            sp.sort_flags.as_ptr(),
            nsort_k as c_int,
            (&raw mut h.km_spec_ncols).cast(),
        ) {
            return Ok(false);
        }
        h.in_parts = pg_alloc(
            ptr::null_mut(),
            (h.ngens.max(1) as usize) * size_of::<CSiftHybridIn>(),
            true,
        )
        .cast();
        let spec_ksig = sift_f2_spec_key_sig(h.spec.cast());
        let mut dom: c_int = -1;
        let (mut best_l2, mut best_any) = (0u64, 0u64);
        for i in 0..h.ngens.max(0) as usize {
            let ati = *at.add(i);
            if ((*ati).ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
                return Ok(false);
            }
            let inp = h.in_parts.add(i);
            (*inp).d = *ati;
            let pi = *parts_in.add(i);
            let pid = h.part_id as u32;
            let part = if !pi.is_null() {
                pi
            } else {
                let (p_out, cx_out) = pg_try(move || {
                    let mut cx_raw: *mut c_void = ptr::null_mut();
                    let p = sift_compact_open_input(rel, ati.cast(), pid, &mut cx_raw)
                        .cast::<CSiftPart>();
                    (p, cx_raw.cast::<HostMemCtx>())
                })?;
                (*inp).cx = cx_out.cast();
                p_out
            };
            (*inp).part = part.cast();
            sift_f2c_hyb_set_io_seq(part);
            let ksig_ok = pg_try(move || sift_f2_part_key_sig(rel, part.cast()) == spec_ksig)?;
            if ((*part).hdr.flags & SIFT_PART_FLAG_UNKEYED) != 0
                || c_int::from((*part).hdr.ncols) != nc
                || !ksig_ok
            {
                return Ok(false);
            }
            if !sift_f2d_part_section(part.cast(), SEC_ROW_PACK).is_null() {
                (*inp).force_rewrite = true;
            }
            let dir = pg_try(move || sift_part_granule_dir(rel, part))?;
            (*inp).dir = dir;
            let ng = (*part).hdr.ngranules;
            (*inp).ngranules = ng;
            let grows = pg_alloc(
                ptr::null_mut(),
                (ng.max(1) as usize) * size_of::<u16>(),
                false,
            )
            .cast::<u16>();
            for g in 0..ng as usize {
                *grows.add(g) = (*dir.add(g)).nrows;
            }
            (*inp).grows = grows;
            ptr::copy_nonoverlapping(
                deads.add(i).cast::<u8>(),
                (&raw mut (*inp).dead).cast::<u8>(),
                size_of::<CSiftCompactDead>(),
            );
            let (km_blob, km_len) = pg_try(move || {
                let mut l = 0u64;
                let b = sift_part_read_section(rel, part.cast(), SEC_KEY_MARKS, &mut l);
                (b, l)
            })?;
            (*inp).km_blob = km_blob;
            (*inp).km_len = km_len;
            (*inp).km_ok = !km_blob.is_null()
                && sift_key_marks_open(
                    km_blob,
                    km_len,
                    (&raw const h.km_spec_ncols).cast(),
                    ng,
                    (&raw mut (*inp).km).cast(),
                )
                .is_null()
                && (*inp).km.has_hi;
            (*inp).tix = input_section_try(rel, part, SEC_TID_INDEX, u64::from(ng) * 24)?.cast();
            (*inp).zones =
                input_section_try(rel, part, SEC_ZONES, (nc as u64) * u64::from(ng) * 24)?.cast();
            (*inp).tid_end =
                input_section_try(rel, part, SEC_TID_OFFSETS, u64::from(ng) * 4)?.cast();
            pg_try_void(move || {
                sift_hybrid_lookup_open(hx, inp);
                (*inp).pp = sift_preagg_part_open(rel, part);
                if !(*inp).pp.is_null() {
                    (*inp).pa_blob =
                        sift_part_read_section(rel, part.cast(), SEC_PREAGG, &mut (*inp).pa_len);
                }
                (*inp).cs_blob =
                    sift_part_read_section(rel, part.cast(), SEC_COL_STATS, &mut (*inp).cs_len);
                (*inp).ms_blob = sift_part_read_section(
                    rel,
                    part.cast(),
                    SEC_MERGEABLE_STATS,
                    &mut (*inp).ms_len,
                );
                (*inp).skip_blob =
                    sift_part_read_section(rel, part.cast(), SEC_SKIP_INDEX, &mut (*inp).skip_len);
                (*inp).rz = sift_range_zone_read(rel, part, &mut (*inp).nrz).cast();
            })?;
            let (excs, ex_len) = pg_try(move || {
                let mut l = 0u64;
                let p = sift_part_read_section(rel, part.cast(), SEC_VARIANT_EXC, &mut l);
                (p, l)
            })?;
            if !excs.is_null() && !ex_len.is_multiple_of(size_of::<CVariantExcSummary>() as u64) {
                return Err(corrupt_err(
                    "The variant exceptions of the part are not whole entries.",
                ));
            }
            (*inp).excs = excs.cast();
            (*inp).nexcs = if !excs.is_null() {
                (ex_len as usize / size_of::<CVariantExcSummary>()) as c_int
            } else {
                0
            };
            let (ts_sec, ts_len) = pg_try(move || {
                let mut l = 0u64;
                let p = sift_part_read_section(rel, part.cast(), SEC_GRANULE_TSTRIDE, &mut l);
                (p, l)
            })?;
            if !ts_sec.is_null() {
                if let Some(wrong) = check_tstride_bytes(ts_sec.cast(), ts_len, ng) {
                    return Err(corrupt_err(format!(
                        "The time stride index of the part does not hold its granules: {wrong}."
                    )));
                }
            }
            (*inp).tstride_sec = ts_sec.cast();
            (*inp).tstride_len = ts_len;
            h.has_tstride |= !ts_sec.is_null();
            h.any_tid_hash |= !sift_f2d_part_section(part.cast(), SEC_TID_HASH).is_null();
            if !(*inp).force_rewrite
                && (!sp.preagg || !(*inp).pp.is_null())
                && (h.derived.is_null() || !(*inp).derived.is_null())
            {
                if (*ati).level >= SIFT_MAX_PART_LEVEL as u8 && (*ati).nrows > best_l2 {
                    best_l2 = (*ati).nrows;
                    dom = i as c_int;
                }
                if (*ati).nrows > best_any && best_l2 == 0 {
                    best_any = (*ati).nrows;
                    dom = i as c_int;
                }
            }
        }
        if !h.derived.is_null() && dom < 0 {
            return Ok(false);
        }
        let dom_u = dom.max(0) as usize;
        if !h.derived.is_null() {
            h.derived_cubes = sift_f2c_hyb_derived_preagg((*h.in_parts.add(dom_u)).derived);
        }
        h.dp.dominant = dom_u as c_int;
        h.dp.nparts = h.ngens;
        h.dp.ncols = nc;
        if (*h.in_parts.add(dom_u)).force_rewrite {
            return Ok(false);
        }
        let dom_part = (*h.in_parts.add(dom_u)).part.cast::<CSiftPart>();
        for i in 0..h.ngens.max(0) as usize {
            if i != dom_u {
                let p = (*h.in_parts.add(i)).part.cast::<CSiftPart>();
                let same = pg_try(move || {
                    same_optional_section(rel, dom_part, p, SEC_SCHEMA)
                        && same_optional_section(rel, dom_part, p, SEC_SCHEMA_DEFAULTS)
                })?;
                if !same {
                    (*h.in_parts.add(i)).force_rewrite = true;
                }
            }
        }
        if sp.preagg {
            let pp0 = (*h.in_parts.add(dom_u)).pp;
            if pp0.is_null() {
                return Ok(false);
            }
            h.has_preagg = true;
            let extrema = pg_try(move || sift_col_meta_preagg_extrema(rel))?;
            sift_f2c_hyb_copy_preagg_plan(h.pa_plan.as_mut_ptr(), pp0, sp.preagg_decl, nc, extrema);
        }
        Ok(true)
    }
}

#[cfg(feature = "testing")]
/// # Safety
/// Test entrypoint wrapping `init_inputs` for unit tests.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_init_inputs(
    hx: *mut CSiftHybridCtx,
    at: *const *const CSiftPartDesc,
    parts_in: *const *mut CSiftPart,
    deads: *const CSiftCompactDead,
) -> bool {
    // SAFETY: delegates to `init_inputs` and reports any error to PostgreSQL.
    unsafe {
        let rel = (*hx).rel;
        super::pg_try::run_pg_call_out(rel, false, || init_inputs(hx, at, parts_in, deads))
    }
}

pub(crate) use crate::f2::storage::compact::exec_core::adopt_api::sift_mem_allocset_create;
