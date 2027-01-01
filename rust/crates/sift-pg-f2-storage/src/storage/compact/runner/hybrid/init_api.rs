use crate::abi::consts::{SEC_ROW_PACK, SEC_SCHEMA, SEC_SCHEMA_DEFAULTS, SEC_TID_HASH, SEC_TID_INDEX};
use crate::f2::consts::{
    SEC_COL_STATS, SEC_DICTS, SEC_GRANULE_TSTRIDE, SEC_KEY_MARKS, SEC_MERGEABLE_STATS, SEC_PREAGG, SEC_SKIP_INDEX,
    SEC_TID_OFFSETS, SEC_VARIANT_EXC, SEC_ZONES, SIFT_KEY_BYTES_MAX,
};
use crate::f2::storage::abi::base::{pg_free, sift_f2d_part_section};
use crate::f2::storage::abi::consts::SIFT_KEY_COLS_MAX;
use crate::f2::storage::abi::{PartViewRef, structs::CSiftHybridCtx};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::compact::epoch::epoch_of_granule;
use crate::f2::storage::compact::hybrid::emit::HybridInput;
use crate::f2::storage::compact::hybrid::splice::sift_hybrid_same_cubes;
pub(crate) use crate::f2::storage::compact::runner::hybrid::dict_api::read_granule;
use crate::f2::storage::compact::runner::part_io::sift_compact_open_input;
pub(crate) use crate::f2::storage::compact::sink::sift_granule_open_part;
use crate::f2::storage::meta::key_marks::HeldKeyMarks;
use crate::f2::storage::part::base::api::sift_part_read_section_bytes;
use crate::f2::storage::part::marks::sift_f2_key_spec;
use crate::f2::storage::preagg::v2_read::section::open_preagg;
use crate::f2::storage::root::entry::{sift_f2_spec_key_sig, sift_rs_f2_part_key_sig};
use crate::host::sift_part_dicts;
pub(crate) use crate::host::sift_part_read_vers;
use crate::storage::compact::runner::hybrid::dict_api::{
    CSiftPartDicts, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD,
};
use crate::storage::compact::runner::hybrid::write_api::sift_hybrid_granule_key_bounds;
use crate::storage::compact::runner::pg_try::{SIFT_MAX_PART_LEVEL, pg_try, pg_try_void};
use crate::storage::compact::runner::plan_api::sift_hybrid_lookup_open;
use crate::storage::preagg::v2_wire::CPreaggPart;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_UNKEYED};
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;

use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_hyb_copy_preagg_plan;
pub(crate) use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_mem_cx_allocated;
use crate::storage::compact::runner::pg_leaves::{sift_f2c_hyb_fold_granule, sift_f2c_hyb_set_io_seq};
use crate::storage::compact::runner::rust_deps::sift_col_meta_preagg_extrema;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
unsafe fn dict_range(ds: Option<&CSiftPartDicts>, col: c_int, kind: u8) -> Option<(u64, u64)> {
    unsafe {
        let ds = ds?;
        let entries = sift_pg_base::guard::opt_slice(ds.d, ds.n.max(0) as usize);
        let i = entries.iter().position(|di| c_int::from(di.col) == col && u16::from(di.kind) == u16::from(kind))?;
        let entry = &*ds.dir.add(i);
        Some((entry.off, entry.len))
    }
}
unsafe fn part_codec_entry_matches(
    rel: &HostRel,
    a: PartViewRef<'_>,
    b: PartViewRef<'_>,
    col: c_int,
    kind: u8,
) -> bool {
    unsafe {
        let da = sift_part_dicts(rel, &*a.open().raw().as_ptr());
        let db = sift_part_dicts(rel, &*b.open().raw().as_ptr());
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
        let ba = callback_result(alloc_typed::<u8>(len.max(1), false));
        let bb = callback_result(alloc_typed::<u8>(len.max(1), false));
        sift_part_read_section_bytes(
            rel.as_ptr(),
            a.open().raw().as_ptr(),
            sift_f2d_part_section(a.open().raw().as_ptr(), SEC_DICTS),
            off_a,
            len_a,
            ba.cast(),
        );
        sift_part_read_section_bytes(
            rel.as_ptr(),
            b.open().raw().as_ptr(),
            sift_f2d_part_section(b.open().raw().as_ptr(), SEC_DICTS),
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
/// The epoch of a granule, and whether all its rows are known to fall in it.
pub(crate) unsafe fn granule_epoch(h: &CSiftHybridCtx<'_>, p: usize, g: u32) -> Result<(i64, bool), SiftError> {
    unsafe {
        if !h.split {
            return Ok((0, true));
        }
        let (cut, inp) = (h.cut, &h.in_parts[p]);
        let tc = h.spec.time_cols[cut.slot as usize] - 1;
        if !h.bounds_hold || tc < 0 || inp.zones.is_empty() {
            return Ok((0, false));
        }
        let zone = inp.zones[tc as usize * inp.dir.len() + g as usize].as_ptr();
        let epoch = epoch_of_granule(cut, &*zone.cast(), (inp.dir[g as usize]).nrows);
        Ok((epoch.unwrap_or(0), epoch.is_some()))
    }
}

/// How the codecs of string column `c` differ from those of the dominant part, as `check_granule_codec_bad` reads it.
pub(crate) unsafe fn codec_differences(h: &CSiftHybridCtx<'_>, p: usize, c: c_int) -> Result<u8, SiftError> {
    unsafe {
        pg_try(move || {
            let (dom, part) = (h.in_parts[h.dp.dominant as usize].part, h.in_parts[p].part);
            let same = |kind| part_codec_entry_matches(h.rel, dom, part, c, kind);
            let has_strings = |part: PartViewRef<'_>| {
                dict_range(sift_part_dicts(h.rel, &*part.open().raw().as_ptr()), c, SIFT_DICT_KIND_STR as u8).is_some()
            };
            let tables = u8::from(!same(SIFT_DICT_KIND_ZSTD as u8) || !same(SIFT_DICT_KIND_FSST as u8));
            tables
                | match (has_strings(dom), has_strings(part)) {
                    (true, false) => 4,
                    (false, true) => 2,
                    _ => 0,
                }
        })
    }
}

/// Whether part `p` stores the summaries that the output stores.
pub(crate) unsafe fn same_cubes(h: &CSiftHybridCtx<'_>, p: usize) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let (dom, inp) = (&h.in_parts[h.dp.dominant as usize], &h.in_parts[p]);
            let derived = |list: &crate::host::SiftDerivedListPart| {
                let own = list.preagg;
                sift_hybrid_same_cubes(h.derived_cubes, own.cast::<CPreaggPart>().as_ref())
            };
            (!h.has_preagg || sift_hybrid_same_cubes(dom.pp, inp.pp))
                && (h.derived.is_none() || inp.derived.is_some_and(derived))
        })
    }
}

/// Whether the rows of a granule have column updates to fold in.
pub(crate) unsafe fn folds_granule(hx: &CSiftHybridCtx<'_>, p: usize, g: u32) -> Result<bool, SiftError> {
    unsafe { pg_try(move || sift_f2c_hyb_fold_granule(hx.fold, hx.in_parts[p].d.part_gen, g)) }
}

/// The lowest and highest key of a granule, read from its rows.
pub(crate) unsafe fn granule_key_bounds(
    hx: &CSiftHybridCtx<'_>,
    p: usize,
    g: u32,
) -> Result<([u8; SIFT_KEY_BYTES_MAX], [u8; SIFT_KEY_BYTES_MAX]), SiftError> {
    unsafe { pg_try(move || sift_hybrid_granule_key_bounds(hx, &hx.in_parts[p], g)) }
}

fn check_tstride_bytes(sec: &[u8], ngranules: u32) -> Option<&'static str> {
    if sec.len() < 8 {
        return Some("the time strides are shorter than their header");
    }
    let h_ng = u32::from_ne_bytes(sec[0..4].try_into().ok()?);
    let h_tot = u32::from_ne_bytes(sec[4..8].try_into().ok()?);
    let head = ((8u64 + (u64::from(h_ng) + 1) * 4) + 7) & !7;
    if h_ng != ngranules || (sec.len() as u64) != head + u64::from(h_tot) * 16 {
        return Some("the time strides are not of the granules of the part");
    }
    let mut prev = 0u32;
    for g in 0..=u64::from(h_ng) {
        let at = 8 + (g as usize) * 4;
        let off = u32::from_ne_bytes(sec[at..at + 4].try_into().ok()?);
        if off < prev || off > h_tot || (g == 0 && off != 0) || (g == u64::from(h_ng) && off != h_tot) {
            return Some("the time strides of the granules do not ascend from 0 to their total");
        }
        prev = off;
    }
    None
}
fn same_optional_section(rel: &HostRel, a: PartViewRef<'_>, b: PartViewRef<'_>, tag: u16) -> Result<bool, SiftError> {
    match (a.section(tag), b.section(tag)) {
        (Some(a), Some(b)) => Ok(*a.read(rel)? == *b.read(rel)?),
        (None, None) => Ok(true),
        _ => Ok(false),
    }
}
unsafe fn input_section<'a>(rel: &HostRel, part: PartViewRef<'a>, tag: u16) -> Result<Option<&'a [u8]>, SiftError> {
    let Some(section) = part.section(tag) else { return Ok(None) };
    let bytes = section.read(rel)?;
    Ok(Some(unsafe { bytes.leak() }))
}

pub(crate) unsafe fn init_inputs<'a>(
    h: &mut CSiftHybridCtx<'a>,
    inputs: &crate::storage::compact::job::Inputs<'a>,
) -> Result<bool, SiftError> {
    unsafe {
        let sp = h.spec;
        let rel = h.rel.as_ptr();
        let nc = sp.ncols;
        let nsort_k = (sp.nsort as usize).min(SIFT_KEY_COLS_MAX);
        let mut kinds = [0i32; SIFT_KEY_COLS_MAX];
        let mut hints = [0u8; SIFT_KEY_COLS_MAX];
        let col_kinds = sift_pg_base::guard::opt_slice(sp.kinds, nc as usize);
        let col_hints = sift_pg_base::guard::opt_slice(sp.hints, nc as usize);
        for (k, &col) in sift_pg_base::guard::opt_slice(sp.sort_cols, nsort_k).iter().enumerate() {
            let sc = usize::from(col);
            kinds[k] = col_kinds[sc];
            if !col_hints.is_empty() {
                hints[k] = col_hints[sc];
            }
        }
        if !sift_f2_key_spec(
            &kinds[..nsort_k],
            &hints[..nsort_k],
            Some(&sp.sort_flags[..nsort_k]),
            &mut *(&raw mut h.km).cast(),
        ) {
            return Ok(false);
        }
        let spec_ksig = sift_f2_spec_key_sig(h.spec);
        let mut dom = None;
        let (mut best_l2, mut best_any) = (0u64, 0u64);
        for (i, &desc) in inputs.descs().enumerate() {
            if (desc.ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
                return Ok(false);
            }
            let view = match inputs.part(i) {
                Some(part) => part,
                None => {
                    let (part, cx) = sift_compact_open_input(h.rel, &desc, h.part_id as u32)?;
                    cx.into_raw();
                    part
                }
            };
            let part = view.open().raw().as_ptr();
            sift_f2c_hyb_set_io_seq(&mut *part);
            let ksig_ok = sift_rs_f2_part_key_sig(h.rel, view)? == spec_ksig;
            let hdr = view.hdr();
            if (hdr.flags & SIFT_PART_FLAG_UNKEYED) != 0 || c_int::from(hdr.ncols) != nc || !ksig_ok {
                return Ok(false);
            }
            let ng = view.ngranules();
            let dir = crate::storage::granule::part::read_exports::sift_r3_part_granule_dir(
                sift_pg_col::host::types::PartReader { rel: h.rel, part: view.open() },
            )?
            .into_raw()
            .cast();
            let read = |tag| input_section(h.rel, view, tag);
            let indexed = |tag, need: usize| -> Result<&[u8], SiftError> {
                let Some(bytes) = read(tag)? else { return Ok(&[]) };
                bytes.get(..need).ok_or_else(|| {
                    corrupt_err(format!("Section 0x{tag:04x} of the part lacks the {need} bytes its granules index."))
                })
            };
            let key = &*(&raw const h.km).cast();
            let marks = read(SEC_KEY_MARKS)?
                .and_then(|b| HeldKeyMarks::open(b, key, ng).ok())
                .filter(|m| m.get().is_some_and(|m| m.has_hi()))
                .unwrap_or_else(HeldKeyMarks::new_zeroed);
            let tix = indexed(SEC_TID_INDEX, ng as usize * 24)?;
            let zones = indexed(SEC_ZONES, nc as usize * ng as usize * 24)?;
            let ends = indexed(SEC_TID_OFFSETS, ng as usize * 4)?;
            let pp = open_preagg(h.rel, &*part)?.map(|p| &*p);
            let mut nrz = 0;
            let rz = pg_try(|| crate::host::sift_range_zone_read(rel, part.cast(), &mut nrz))?;
            let excs = read(SEC_VARIANT_EXC)?.unwrap_or_default();
            let (excs, remainder) = excs.as_chunks::<16>();
            if !remainder.is_empty() {
                return Err(corrupt_err("The variant exceptions of the part are not whole entries."));
            }
            let tstride_sec = read(SEC_GRANULE_TSTRIDE)?;
            if let Some(wrong) = tstride_sec.and_then(|s| check_tstride_bytes(s, ng)) {
                return Err(corrupt_err(format!(
                    "The time stride index of the part does not hold its granules: {wrong}."
                )));
            }
            h.has_tstride |= tstride_sec.is_some();
            h.any_tid_hash |= view.has(SEC_TID_HASH);
            let mut inp = HybridInput {
                d: desc,
                part: view,
                dir: sift_pg_base::guard::opt_slice(dir, ng as usize),
                dead: *inputs.dead(i),
                marks,
                zones: zones.as_chunks::<24>().0,
                tix: sift_pg_base::guard::opt_slice(tix.as_ptr().cast(), tix.len() / 24),
                tid_end: sift_pg_base::guard::opt_slice(ends.as_ptr().cast(), ends.len() / 4),
                pp,
                derived: None,
                derived_pa: &[],
                pa_blob: if pp.is_some() { read(SEC_PREAGG)?.unwrap_or_default() } else { &[] },
                cs_blob: read(SEC_COL_STATS)?.unwrap_or_default(),
                ms_blob: read(SEC_MERGEABLE_STATS)?.unwrap_or_default(),
                skip_blob: read(SEC_SKIP_INDEX)?.unwrap_or_default(),
                rz: sift_pg_base::guard::opt_slice(rz.cast(), nrz as usize),
                excs,
                tstride_sec,
                force_rewrite: view.has(SEC_ROW_PACK),
            };
            pg_try_void(|| sift_hybrid_lookup_open(h, &mut inp))?;
            if !inp.force_rewrite && (!sp.preagg || inp.pp.is_some()) && (h.derived.is_none() || inp.derived.is_some())
            {
                if desc.level >= SIFT_MAX_PART_LEVEL as u8 && desc.nrows > best_l2 {
                    best_l2 = desc.nrows;
                    dom = Some(i);
                }
                if desc.nrows > best_any && best_l2 == 0 {
                    best_any = desc.nrows;
                    dom = Some(i);
                }
            }
            h.in_parts.push(inp);
        }
        let dom_u = dom.unwrap_or_default();
        let inputs = &mut h.in_parts;
        if h.derived.is_some() {
            let Some(derived) = dom.and_then(|i| inputs[i].derived) else { return Ok(false) };
            h.derived_cubes = derived.preagg.cast::<CPreaggPart>().as_ref();
        }
        h.dp.dominant = dom_u as c_int;
        if inputs[dom_u].force_rewrite {
            return Ok(false);
        }
        let dom_part = inputs[dom_u].part;
        for (i, input) in inputs.iter_mut().enumerate() {
            if i != dom_u {
                if !same_optional_section(h.rel, dom_part, input.part, SEC_SCHEMA)?
                    || !same_optional_section(h.rel, dom_part, input.part, SEC_SCHEMA_DEFAULTS)?
                {
                    input.force_rewrite = true;
                }
            }
        }
        if sp.preagg {
            let Some(pp0) = inputs[dom_u].pp else { return Ok(false) };
            h.has_preagg = true;
            let extrema = pg_try(move || sift_col_meta_preagg_extrema(rel))?;
            sift_f2c_hyb_copy_preagg_plan(
                (&raw mut h.pa_plan).cast(),
                ptr::from_ref(pp0).cast(),
                sp.preagg_decl.cast(),
                nc,
                extrema,
            );
        }
        Ok(true)
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
