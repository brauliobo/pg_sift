use crate::abi::consts::{
    SEC_ROW_PACK, SEC_SCHEMA, SEC_SCHEMA_DEFAULTS, SEC_TID_HASH, SEC_TID_INDEX,
};
use crate::f2::consts::{
    SEC_COL_STATS, SEC_DICTS, SEC_GRANULE_TSTRIDE, SEC_KEY_MARKS, SEC_MERGEABLE_STATS, SEC_PREAGG,
    SEC_SKIP_INDEX, SEC_TID_OFFSETS, SEC_VARIANT_EXC, SEC_ZONES,
};
use crate::f2::storage::abi::base::{
    CGranuleDesc, CVariantExcSummary, pg_alloc, pg_free, sift_f2d_part_section,
};
use crate::f2::storage::abi::consts::SIFT_KEY_COLS_MAX;
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftPart, CSiftPartDesc, CSiftRows};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::compact::epoch::sift_epoch_of_granule;
use crate::f2::storage::compact::hybrid::emit::CSiftHybridIn;
use crate::f2::storage::compact::hybrid::splice::sift_hybrid_same_cubes;
use crate::f2::storage::compact::runner::hybrid::api::CHybEpochItem;
use crate::f2::storage::compact::runner::part_io::sift_compact_open_input;
use crate::f2::storage::meta::key_marks::sift_key_marks_open;
use crate::f2::storage::part::base::api::{sift_part_read_section, sift_part_read_section_bytes};
use crate::f2::storage::part::marks::sift_f2_key_spec;
use crate::f2::storage::root::entry::{sift_f2_part_key_sig, sift_f2_spec_key_sig};
use crate::storage::compact::runner::hybrid::dict_api::{
    CSiftPartDicts, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD,
};
use crate::storage::compact::runner::hybrid::write_api::sift_hybrid_granule_key_bounds;
use crate::storage::compact::runner::pg_try::{
    CSiftCompactDead, SIFT_MAX_PART_LEVEL, pg_try, pg_try_void,
};
use crate::storage::compact::runner::plan_api::sift_hybrid_lookup_open;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_UNKEYED};
use sift_abi::handles::{SiftPreaggPart, SiftRangeZone};
use sift_host::SiftError;
const _: () = assert!(size_of::<CHybEpochItem>() == 24);
#[inline]
unsafe fn sift_part_dicts(rel: *mut HostRel, part: *const CSiftPart) -> *const CSiftPartDicts {
    (unsafe { crate::host::sift_part_dicts(rel.cast(), part.cast()) }).cast()
}
use crate::f2::storage::compact::runner::adopt_api::sift_part_granule_dir;
pub use crate::f2::storage::compact::runner::hybrid::dict_api::sift_part_read_granule_into;
pub(crate) use crate::f2::storage::compact::sink::sift_granule_open_part;
#[inline]
pub(crate) unsafe fn sift_part_read_vers(
    rel: *mut HostRel,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
) -> *mut sift_abi::ffi::CSiftRowVer {
    unsafe { crate::host::sift_part_read_vers(rel, part.cast(), dir.cast(), g) }
}
#[inline]
unsafe fn sift_preagg_part_open(rel: *mut HostRel, part: *const CSiftPart) -> *mut SiftPreaggPart {
    (unsafe { crate::host::sift_preagg_part_open(rel, part) }).cast()
}
#[inline]
unsafe fn sift_range_zone_read(
    rel: *mut HostRel,
    part: *const CSiftPart,
    n_out: *mut c_int,
) -> *mut SiftRangeZone {
    (unsafe { crate::host::sift_range_zone_read(rel, part.cast(), n_out) }).cast_mut()
}
#[inline]
pub(crate) unsafe fn sift_rows_granule_len(rows: *const CSiftRows, from: c_int) -> c_int {
    unsafe { crate::host::sift_rows_granule_len(rows.cast(), from) }
}
pub(crate) use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_mem_cx_allocated;
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_hyb_copy_preagg_plan, sift_f2c_hyb_derived_preagg,
};
use crate::storage::compact::runner::pg_leaves::{
    sift_f2c_hyb_fold_granule, sift_f2c_hyb_set_io_seq,
};
use crate::storage::compact::runner::rust_deps::sift_col_meta_preagg_extrema;
unsafe fn dict_range(ds: *const CSiftPartDicts, col: c_int, kind: u8) -> Option<(u64, u64)> {
    unsafe {
        let ds = ds.as_ref()?;
        let entries = sift_pg_base::guard::opt_slice(ds.d, ds.n.max(0) as usize);
        let i = entries
            .iter()
            .position(|di| c_int::from(di.col) == col && u16::from(di.kind) == u16::from(kind))?;
        let entry = &*ds.dir.add(i);
        Some((entry.off, entry.len))
    }
}
unsafe fn part_codec_entry_matches(
    rel: *mut HostRel,
    a: *const CSiftPart,
    b: *const CSiftPart,
    col: c_int,
    kind: u8,
) -> bool {
    unsafe {
        let da = sift_part_dicts(rel, a);
        let db = sift_part_dicts(rel, b);
        let Some((off_b, len_b)) = dict_range(db, col, kind) else {
            return true;
        };
        let Some((off_a, len_a)) = dict_range(da, col, kind) else {
            return false;
        };
        if len_a != len_b {
            return false;
        }
        let len = len_a as usize;
        let ba = pg_alloc(ptr::null_mut(), len.max(1), false);
        let bb = pg_alloc(ptr::null_mut(), len.max(1), false);
        sift_part_read_section_bytes(
            rel,
            a,
            sift_f2d_part_section(a, SEC_DICTS),
            off_a,
            len_a,
            ba.cast(),
        );
        sift_part_read_section_bytes(
            rel,
            b,
            sift_f2d_part_section(b, SEC_DICTS),
            off_b,
            len_b,
            bb.cast(),
        );
        let eq = sift_pg_base::guard::opt_slice(ba, len) == sift_pg_base::guard::opt_slice(bb, len);
        pg_free(ba);
        pg_free(bb);
        eq
    }
}
unsafe fn granule_epoch_of(h: &CSiftHybridCtx, p: c_int, g: u32, ok: *mut bool) -> i64 {
    unsafe {
        *ok = true;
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
            inp.zones.byte_add(z_idx * 24).cast(),
            (*inp.dir.add(g as usize)).nrows,
            ok,
        )
    }
}

pub(crate) unsafe fn hyb_class_helper_try(
    hx_p: *const CSiftHybridCtx,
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
    unsafe {
        pg_try_void(move || {
            let hx = &*hx_p;
            let pu = p as usize;
            let dom = hx.dp.dominant as usize;
            let dom_part = (*hx.in_parts.add(dom)).part;
            let inp = &*hx.in_parts.add(pu);
            let inp_part = inp.part;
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
                    let has_d = dict_range(dd, c, SIFT_DICT_KIND_STR as u8).is_some();
                    let has_p = dict_range(dp, c, SIFT_DICT_KIND_STR as u8).is_some();
                    if has_d != has_p {
                        diff |= if has_d { 4 } else { 2 };
                    }
                    *u8_out = diff;
                }
                1 => {
                    let pa_ok = !hx.has_preagg
                        || sift_hybrid_same_cubes((*hx.in_parts.add(dom)).pp.cast(), inp.pp.cast());
                    let der_ok = hx.derived.is_null()
                        || (!inp.derived.is_null()
                            && sift_hybrid_same_cubes(
                                hx.derived_cubes.cast(),
                                sift_f2c_hyb_derived_preagg(inp.derived.cast()).cast(),
                            ));
                    *bool_out = pa_ok && der_ok;
                }
                2 => {
                    *bool_out = sift_f2c_hyb_fold_granule(hx.fold, inp.d.part_gen, g);
                }
                3 => {
                    *i64_out = granule_epoch_of(&*hx, p, g, bool_out);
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
    unsafe {
        if len < 8 {
            return Some("the time strides are shorter than their header");
        }
        let (h_ng, h_tot) = {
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
            let off = u32::from_ne_bytes(*(sec.add(8 + (g as usize) * 4).cast::<[u8; 4]>()));
            if off < prev
                || off > h_tot
                || (g == 0 && off != 0)
                || (g == u64::from(h_ng) && off != h_tot)
            {
                return Some(
                    "the time strides of the granules do not ascend from 0 to their total",
                );
            }
            prev = off;
        }
        None
    }
}
unsafe fn same_optional_section(
    rel: *mut HostRel,
    a: *const CSiftPart,
    b: *const CSiftPart,
    tag: u16,
) -> bool {
    unsafe {
        let (mut la, mut lb) = (0u64, 0u64);
        let pa = sift_part_read_section(rel, a, tag, &mut la);
        let pb = sift_part_read_section(rel, b, tag, &mut lb);
        let eq = pa.is_null() == pb.is_null()
            && la == lb
            && (pa.is_null()
                || sift_pg_base::guard::opt_slice(pa.cast::<u8>(), la as usize)
                    == sift_pg_base::guard::opt_slice(pb.cast::<u8>(), lb as usize));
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
    rel: *mut HostRel,
    p: *const CSiftPart,
    tag: u16,
    need: u64,
) -> Result<*mut c_void, SiftError> {
    let (sec, len) = unsafe {
        pg_try(move || {
            let mut l = 0u64;
            let s = sift_part_read_section(rel, p, tag, &mut l);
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
    unsafe {
        let h = &mut *hx;
        let sp = &*h.spec;
        let rel = h.rel;
        let nc = sp.ncols;
        let nsort_k = (sp.nsort as usize).min(SIFT_KEY_COLS_MAX);
        let mut kinds = [0i32; SIFT_KEY_COLS_MAX];
        let mut hints = [0u8; SIFT_KEY_COLS_MAX];
        let col_kinds = sift_pg_base::guard::opt_slice(sp.kinds, nc as usize);
        let col_hints = sift_pg_base::guard::opt_slice(sp.hints, nc as usize);
        for (k, &col) in sift_pg_base::guard::opt_slice(sp.sort_cols, nsort_k)
            .iter()
            .enumerate()
        {
            let sc = usize::from(col);
            kinds[k] = col_kinds[sc];
            if !col_hints.is_empty() {
                hints[k] = col_hints[sc];
            }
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
        let spec_ksig = sift_f2_spec_key_sig(h.spec);
        let mut dom: c_int = -1;
        let (mut best_l2, mut best_any) = (0u64, 0u64);
        for (i, &ati) in sift_pg_base::guard::opt_slice(at, h.ngens.max(0) as usize)
            .iter()
            .enumerate()
        {
            let desc = *ati;
            if (desc.ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
                return Ok(false);
            }
            let h = &*hx;
            let input = h.in_parts.add(i);
            let inp = &mut *input;
            inp.d = desc;
            let pi = sift_pg_base::guard::opt_slice(parts_in, h.ngens as usize)[i];
            let pid = h.part_id as u32;
            let part = if !pi.is_null() {
                pi
            } else {
                let (p_out, cx_out) = pg_try(move || {
                    let mut cx_raw = ptr::null_mut();
                    let p = sift_compact_open_input(rel, ati.cast(), pid, &mut cx_raw)
                        .cast::<CSiftPart>();
                    (p, cx_raw)
                })?;
                inp.cx = cx_out.cast();
                p_out
            };
            inp.part = part;
            sift_f2c_hyb_set_io_seq(&mut *part);
            let ksig_ok = pg_try(move || sift_f2_part_key_sig(rel, part) == spec_ksig)?;
            let hdr = &(&*part).hdr;
            if (hdr.flags & SIFT_PART_FLAG_UNKEYED) != 0 || c_int::from(hdr.ncols) != nc || !ksig_ok
            {
                return Ok(false);
            }
            if !sift_f2d_part_section(part, SEC_ROW_PACK).is_null() {
                inp.force_rewrite = true;
            }
            let dir = pg_try(move || sift_part_granule_dir(rel, part))?;
            inp.dir = dir;
            let ng = (&*part).hdr.ngranules;
            inp.ngranules = ng;
            let grows = pg_alloc(
                ptr::null_mut(),
                (ng.max(1) as usize) * size_of::<u16>(),
                false,
            )
            .cast::<u16>();
            for (g, granule) in sift_pg_base::guard::opt_slice(dir, ng as usize)
                .iter()
                .enumerate()
            {
                grows.add(g).write(granule.nrows);
            }
            inp.grows = grows;
            sift_pg_base::guard::copy_opt(
                deads.add(i).cast::<u8>(),
                (&raw mut inp.dead).cast::<u8>(),
                size_of::<CSiftCompactDead>(),
            );
            let (km_blob, km_len) = pg_try(move || {
                let mut l = 0u64;
                let b = sift_part_read_section(rel, part, SEC_KEY_MARKS, &mut l);
                (b, l)
            })?;
            inp.km_blob = km_blob;
            inp.km_len = km_len;
            inp.km_ok = !km_blob.is_null()
                && sift_key_marks_open(
                    km_blob.cast(),
                    km_len,
                    (&raw const h.km_spec_ncols).cast(),
                    ng,
                    (&raw mut inp.km).cast(),
                )
                .is_null()
                && inp.km.has_hi;
            inp.tix = input_section_try(rel, part, SEC_TID_INDEX, u64::from(ng) * 24)?;
            inp.zones =
                input_section_try(rel, part, SEC_ZONES, (nc as u64) * u64::from(ng) * 24)?.cast();
            inp.tid_end = input_section_try(rel, part, SEC_TID_OFFSETS, u64::from(ng) * 4)?.cast();
            pg_try_void(move || {
                sift_hybrid_lookup_open(hx, input);
                let inp = &mut *input;
                inp.pp = sift_preagg_part_open(rel, part).cast();
                if !inp.pp.is_null() {
                    inp.pa_blob = sift_part_read_section(rel, part, SEC_PREAGG, &mut inp.pa_len);
                }
                inp.cs_blob = sift_part_read_section(rel, part, SEC_COL_STATS, &mut inp.cs_len);
                inp.ms_blob =
                    sift_part_read_section(rel, part, SEC_MERGEABLE_STATS, &mut inp.ms_len);
                inp.skip_blob =
                    sift_part_read_section(rel, part, SEC_SKIP_INDEX, &mut inp.skip_len);
                inp.rz = sift_range_zone_read(rel, part, &mut inp.nrz).cast();
            })?;
            let (excs, ex_len) = pg_try(move || {
                let mut l = 0u64;
                let p = sift_part_read_section(rel, part, SEC_VARIANT_EXC, &mut l);
                (p, l)
            })?;
            if !excs.is_null() && !ex_len.is_multiple_of(size_of::<CVariantExcSummary>() as u64) {
                return Err(corrupt_err(
                    "The variant exceptions of the part are not whole entries.",
                ));
            }
            let inp = &mut *input;
            inp.excs = excs.cast();
            inp.nexcs = if !excs.is_null() {
                (ex_len as usize / size_of::<CVariantExcSummary>()) as c_int
            } else {
                0
            };
            let (ts_sec, ts_len) = pg_try(move || {
                let mut l = 0u64;
                let p = sift_part_read_section(rel, part, SEC_GRANULE_TSTRIDE, &mut l);
                (p, l)
            })?;
            if !ts_sec.is_null() {
                if let Some(wrong) = check_tstride_bytes(ts_sec.cast(), ts_len, ng) {
                    return Err(corrupt_err(format!(
                        "The time stride index of the part does not hold its granules: {wrong}."
                    )));
                }
            }
            inp.tstride_sec = ts_sec.cast();
            inp.tstride_len = ts_len;
            let h = &mut *hx;
            h.has_tstride |= !ts_sec.is_null();
            h.any_tid_hash |= !sift_f2d_part_section(part, SEC_TID_HASH).is_null();
            if !inp.force_rewrite
                && (!sp.preagg || !inp.pp.is_null())
                && (h.derived.is_null() || !inp.derived.is_null())
            {
                if desc.level >= SIFT_MAX_PART_LEVEL as u8 && desc.nrows > best_l2 {
                    best_l2 = desc.nrows;
                    dom = i as c_int;
                }
                if desc.nrows > best_any && best_l2 == 0 {
                    best_any = desc.nrows;
                    dom = i as c_int;
                }
            }
        }
        let h = &mut *hx;
        if !h.derived.is_null() && dom < 0 {
            return Ok(false);
        }
        let dom_u = dom.max(0) as usize;
        let inputs = sift_pg_base::guard::opt_slice_mut(h.in_parts, h.ngens.max(1) as usize);
        if !h.derived.is_null() {
            h.derived_cubes = sift_f2c_hyb_derived_preagg(inputs[dom_u].derived.cast());
        }
        h.dp.dominant = dom_u as c_int;
        h.dp.nparts = h.ngens;
        h.dp.ncols = nc;
        if inputs[dom_u].force_rewrite {
            return Ok(false);
        }
        let dom_part = inputs[dom_u].part;
        for (i, input) in inputs.iter_mut().enumerate() {
            if i != dom_u {
                let p = input.part;
                let same = pg_try(move || {
                    same_optional_section(rel, dom_part, p, SEC_SCHEMA)
                        && same_optional_section(rel, dom_part, p, SEC_SCHEMA_DEFAULTS)
                })?;
                if !same {
                    input.force_rewrite = true;
                }
            }
        }
        if sp.preagg {
            let pp0 = inputs[dom_u].pp;
            if pp0.is_null() {
                return Ok(false);
            }
            h.has_preagg = true;
            let extrema = pg_try(move || sift_col_meta_preagg_extrema(rel))?;
            sift_f2c_hyb_copy_preagg_plan(
                (&raw mut h.pa_plan).cast(),
                pp0.cast(),
                sp.preagg_decl.cast(),
                nc,
                extrema,
            );
        }
        Ok(true)
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
