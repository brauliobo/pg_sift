#![allow(unused_imports, dead_code)]
//! Direct C-ABI entrypoints replacing `src/col/f2/compact/hybrid_write.c` (505 C LOC).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::{
    SIFT_BOUND_BYTES, SIFT_F2_FMT_2_4, SIFT_PAGE_PAYLOAD, SIFT_PART_EXT_PREAGG,
    SIFT_PART_EXT_TID_HASH, SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_BUILT,
    SIFT_PART_FLAG_UNFROZEN,
};
use sift_f2_wire::tags::SiftSectionTag;
use sift_f2_wire::transform_log::SIFT_XFORM_F_COL_LINEAGE;

use crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_part_flag;
use crate::f2_part_l0_ffi::vers_codec::sift_vers_v2_maybe_compact;
use crate::f2d_storage_ffi::abi::{
    CGranuleDesc, CPartBuf, CSecInput, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT,
    SIFT_SEC_FLAG_REQUIRED, pg_alloc, pg_free, sift_f2d_alloc_huge, sift_f2d_current_mcxt,
    sift_f2d_format_version, sift_f2d_limit_skip_off_max, sift_f2d_mcxt_delete,
    sift_f2d_mcxt_reset, sift_f2d_mcxt_switch, sift_f2d_meta_read_f2,
    sift_f2d_meta_upgrade_minor_try, sift_f2d_repalloc_huge, sift_f2d_xid_horizon_status,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftHybridCtx, CSiftHybridOutGran, CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftRowBuf,
};
use crate::f2d_storage_ffi::compact_corr_row_ffi::sift_corr_row_attach_draft;
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult;
use crate::f2d_storage_ffi::compact_sink_ffi::CSiftGranuleView;
use crate::f2d_storage_ffi::corrupt_err;
use crate::f2d_storage_ffi::granule_core_ffi::sift_xid_to_fxid;
use crate::f2d_storage_ffi::hybrid_emit_ffi::{
    CSiftHybridIn, sift_rs_hyb_emit_assemble_meta, sift_rs_hyb_emit_aux_secs,
};
use crate::f2d_storage_ffi::hybrid_exec_ffi::{
    sift_hybrid_build_dicts_section, sift_hybrid_tid_hash_single_pass,
};
use crate::f2d_storage_ffi::hybrid_ops_ffi::{
    CHybFillStep, sift_rs_hyb_choose_splits, sift_rs_hyb_emit_dir_layout, sift_rs_hyb_fill_plan,
    sift_rs_hyb_should_freeze,
};
use crate::f2d_storage_ffi::hybrid_splice_ffi::sift_hybrid_splice_preagg;
use crate::r3_col_ffi::kll_f2::{CSiftF2KllBuild, sift_f2_kll_free};
use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::sift_part_add_section;
use crate::r3_f2_gp_ffi::rowbuf_ffi::api::{
    sift_granule_key_range, sift_rowbuf_add_granule_rows, sift_rowbuf_new,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_rowbuf_free;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::hybrid_dict_api::sift_hybrid_remap_pass_granule;
use super::hybrid_encode_api::sift_hybrid_row_key_bytes;
use super::hybrid_point_api::sift_hybrid_rebuild_point_dir;
use super::pg_try::{SIFT_MAX_PART_LEVEL, part_zones_time_bounds, run_pg_call};
use super::plan_api::sift_hybrid_lookup_splice;
use super::xform_lineage_api::{
    sift_compact_granule_state_build_hybrid, sift_compact_lineage_build_hybrid,
    sift_transform_draft_capture_hybrid,
};
use super::xform_log_api::sift_transform_encode_inline;

use crate::f2::storage::abi::consts::PG_FROZEN_XID;
use crate::f2::storage::abi::consts::SIFT_F25_COL_LINEAGE_DIGEST;
use crate::f2::storage::abi::consts::SIFT_KEY_BYTES_MAX;

const SEC_SCHEMA: u16 = SiftSectionTag::SecSchema as u16;
const SEC_SCHEMA_DEFAULTS: u16 = SiftSectionTag::SecSchemaDefaults as u16;
const SEC_GRANULE_DIR: u16 = SiftSectionTag::SecGranuleDir as u16;
const SEC_GRANULES: u16 = SiftSectionTag::SecGranules as u16;
const SEC_DICTS: u16 = SiftSectionTag::SecDicts as u16;
const SEC_VERS: u16 = SiftSectionTag::SecVers as u16;
const SEC_TID_INDEX: u16 = SiftSectionTag::SecTidIndex as u16;
const SEC_TID_OFFSETS: u16 = SiftSectionTag::SecTidOffsets as u16;
const SEC_ZONES: u16 = SiftSectionTag::SecZones as u16;
const SEC_PREAGG: u16 = SiftSectionTag::SecPreagg as u16;
const SEC_DERIVED_LIST: u16 = SiftSectionTag::SecDerivedList as u16;
const SEC_TID_HASH: u16 = SiftSectionTag::SecTidHash as u16;
const SEC_RANGE_ZONES: u16 = SiftSectionTag::SecRangeZones as u16;
const SEC_VARIANT_EXC: u16 = SiftSectionTag::SecVariantExc as u16;
const SEC_POINT: u16 = SiftSectionTag::SecPoint as u16;
const SEC_TRANSFORM_EVENT: u16 = SiftSectionTag::SecTransformEvent as u16;
const SEC_COMPACT_LINEAGE: u16 = SiftSectionTag::SecCompactLineage as u16;
const SEC_GRANULE_STATE: u16 = SiftSectionTag::SecGranuleState as u16;

/// C-ABI mirror of `SiftGranuleKeyRange` (`src/col/f2/rowbuf/rowbuf.h`, 160 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftGranuleKeyRange {
    lo: [u8; SIFT_BOUND_BYTES],
    hi: [u8; SIFT_BOUND_BYTES],
    plo: [u8; SIFT_BOUND_BYTES],
    phi: [u8; SIFT_BOUND_BYTES],
}

/// C-ABI mirror of `SiftPartIn` (`src/col/f2/part/format.h`, 112 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CSiftPartIn {
    pub(super) part_id: u32,
    pub(super) _pad0: u32,
    pub(super) part_gen: u64,
    pub(super) level: u16,
    pub(super) ncols: u16,
    pub(super) flags: u32,
    pub(super) nrows: u64,
    pub(super) ngranules: u32,
    pub(super) granule_rows: u32,
    pub(super) min_xid: u64,
    pub(super) max_xid: u64,
    pub(super) sections: *const CSecInput,
    pub(super) nsections: c_int,
    pub(super) inline_extent_cap: c_int,
    pub(super) _pad1: u32,
    pub(super) bulk_tail: bool,
    pub(super) _pad2: [u8; 3],
    pub(super) fmt21_flags: u32,
    pub(super) _tail: [u8; 28],
}

const _: () = assert!(size_of::<CSiftGranuleKeyRange>() == 160);
const _: () = assert!(size_of::<CSiftPartIn>() == 112);

pub(super) struct HybFill {
    pub(super) hx: *const CSiftHybridCtx,
    pub(super) grans: *const CSiftHybridOutGran,
    pub(super) dir: *const CGranuleDesc,
    pub(super) res: *mut CSiftCompactResult,
    pub(super) ng: u32,
    pub(super) at: u32,
    pub(super) loaded_g: u32,
    pub(super) rec: *mut c_char,
    pub(super) own_rec: bool,
    pub(super) held_max: u64,
}

#[inline]
unsafe fn sift_part_read_granule(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
    gd_out: *mut CGranuleDesc,
) -> *mut c_char {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_part_read_granule(rel, part.cast(), g, gd_out.cast())
    }
}

#[inline]
unsafe fn sift_part_read_granule_cols(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
    want: *const bool,
    gd_out: *mut CGranuleDesc,
) -> *mut c_char {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_part_read_granule_cols(
            rel,
            part.cast(),
            g,
            want,
            gd_out.cast(),
        )
    }
}

#[inline]
unsafe fn sift_part_read_granule_into(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
    want: *const bool,
    gd: *const CGranuleDesc,
    dst: *mut c_char,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_part_read_granule_into(
            rel,
            part.cast(),
            g,
            want,
            gd.cast(),
            dst,
        )
    };
}

#[inline]
unsafe fn sift_granule_open(
    rel: *mut c_void,
    rec: *const c_char,
    len: u32,
    gd: *const CGranuleDesc,
) -> CSiftGranuleView {
    {
        let _r = unsafe {
            crate::r3_col_ffi::gran_tramps_b::sift_granule_open(rel, rec, len, gd.cast())
        };
        unsafe { core::ptr::read((&raw const _r).cast()) }
    }
}

use crate::f2::storage::compact::sink::sift_granule_open_part;

#[inline]
unsafe fn sift_f2_kll_begin(
    cx: *mut HostMemCtx,
    kll_spec: *const c_void,
    part_gen: u64,
) -> *mut CSiftF2KllBuild {
    unsafe { super::rust_deps::sift_f2_kll_begin(cx, kll_spec, part_gen).cast() }
}

#[inline]
unsafe fn sift_f2_kll_add_granule(
    kll: *mut CSiftF2KllBuild,
    v: *const CSiftGranuleView,
    kinds: *const i32,
    scales: *const u8,
) {
    unsafe { super::rust_deps::sift_f2_kll_add_granule(kll.cast(), v.cast(), kinds, scales) };
}

#[inline]
unsafe fn sift_f2_kll_add_section(
    kll: *mut CSiftF2KllBuild,
    secs: *mut CSecInput,
    nsec: *mut c_int,
) {
    unsafe { super::rust_deps::sift_f2_kll_add_section(kll.cast(), secs.cast(), nsec) };
}

#[inline]
pub(super) unsafe fn spec_int_keys(spec: *const CSiftPartSpec) -> c_int {
    // SAFETY: reads sort column kinds.
    unsafe {
        let sp = &*spec;
        let mut n = 0;
        while n < sp.nsort
            && *sp.kinds.add(usize::from(*sp.sort_cols.add(n as usize))) == (SIFT_CELL_INT as i32)
        {
            n += 1;
        }
        n
    }
}

#[inline]
pub(super) fn part_inline_sec_bytes(secs: &[CSecInput]) -> u64 {
    secs.iter()
        .map(|s| {
            if s.tag == SEC_GRANULES || s.tag == SEC_DICTS {
                0
            } else {
                s.len
            }
        })
        .sum()
}

pub(super) unsafe fn hyb_fill_drop_rec(f: *mut HybFill) {
    // SAFETY: frees owned granule buffer if present.
    unsafe {
        let fr = &mut *f;
        if fr.own_rec && !fr.rec.is_null() {
            pg_free(fr.rec.cast());
        }
        fr.rec = ptr::null_mut();
        fr.own_rec = false;
        fr.loaded_g = u32::MAX;
    }
}

pub(super) unsafe extern "C" fn hyb_fill_cb(arg: *mut c_void, off: u64, n: u64, out: *mut c_void) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call` and PG C calls.
    unsafe {
        let f = arg.cast::<HybFill>();
        let fr = &mut *f;
        let hx = &*fr.hx;
        let mut reset = false;
        let mut steps: *mut CHybFillStep = ptr::null_mut();
        let mut nsteps = 0u32;
        pg_rs_call(hx.rel, |eb| {
            sift_rs_hyb_fill_plan(
                fr.dir,
                fr.ng,
                &mut fr.at,
                off,
                n,
                &mut reset,
                &mut steps,
                &mut nsteps,
                eb,
            )
        });
        if reset {
            hyb_fill_drop_rec(f);
        }
        let out_b = out.cast::<u8>();
        for i in 0..nsteps as usize {
            let st = &*steps.add(i);
            if st.copy_len > 0 {
                if fr.rec.is_null() || fr.loaded_g != st.gran_idx {
                    let og = &*fr.grans.add(st.gran_idx as usize);
                    hyb_fill_drop_rec(f);
                    if !og.rec.is_null() {
                        fr.rec = og.rec;
                        fr.own_rec = false;
                    } else if og.remapped {
                        let mut gd: CGranuleDesc = zeroed();
                        let _ = sift_hybrid_remap_pass_granule(
                            fr.hx,
                            c_int::from(og.src_part),
                            og.src_g,
                            &mut gd,
                            ptr::null_mut(),
                            &mut fr.rec,
                            fr.res,
                        );
                        fr.own_rec = true;
                    } else {
                        let mut gd: CGranuleDesc = zeroed();
                        fr.rec = sift_part_read_granule(
                            hx.rel,
                            (*hx.in_parts.add(usize::from(og.src_part))).part.cast(),
                            og.src_g,
                            &mut gd,
                        );
                        fr.own_rec = true;
                    }
                    fr.loaded_g = st.gran_idx;
                    fr.held_max = fr
                        .held_max
                        .max(u64::from((*fr.dir.add(st.gran_idx as usize)).data_len));
                }
                ptr::copy_nonoverlapping(
                    fr.rec.cast::<u8>().add(st.in_rec_off),
                    out_b.add(st.out_off),
                    st.copy_len,
                );
            }
            if st.zero_len > 0 {
                ptr::write_bytes(out_b.add(st.out_off + st.copy_len), 0, st.zero_len);
            }
        }
        if !steps.is_null() {
            pg_free(steps.cast());
        }
    }
}

/// # Safety
/// `hx`, `gd`, and `res` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_pass_freeze_gd(
    hx: *const CSiftHybridCtx,
    gd: *mut CGranuleDesc,
    res: *mut CSiftCompactResult,
) {
    // SAFETY: freezes single-xact granule descriptors past horizon.
    unsafe {
        let h = &*hx;
        let g = &mut *gd;
        let mut st = 0;
        if (g.flags & SIFT_GDESC_ALL_FROZEN) == 0
            && (g.flags & SIFT_GDESC_SINGLE_XACT) != 0
            && !h.hc.is_null()
        {
            st = sift_f2d_xid_horizon_status(h.hc, g.min_xid as u32);
        }
        if sift_rs_hyb_should_freeze(u32::from(g.flags), !h.hc.is_null(), st) {
            let orig = g.max_xid;
            g.flags = (g.flags & !SIFT_GDESC_SINGLE_XACT) | SIFT_GDESC_ALL_FROZEN;
            g.single_cmin = 0;
            let fx = sift_xid_to_fxid(PG_FROZEN_XID);
            g.min_xid = fx;
            g.max_xid = fx;
            (*res).frozen += u64::from(g.nrows);
            (*res).stripped = (*res).stripped.max(orig);
        }
    }
}

unsafe fn granule_range(
    hx: *const CSiftHybridCtx,
    og: *const CSiftHybridOutGran,
    kr: *mut CSiftGranuleKeyRange,
) {
    // SAFETY: decodes integer key range for one output granule.
    unsafe {
        let h = &*hx;
        let sp = &*h.spec;
        let nint = spec_int_keys(h.spec);
        let want = pg_alloc(ptr::null_mut(), sp.ncols.max(1) as usize, true).cast::<bool>();
        for k in 0..nint as usize {
            *want.add(usize::from(*sp.sort_cols.add(k))) = true;
        }
        let ogr = &*og;
        let mut gd = ogr.gd;
        let rec = if !ogr.rec.is_null() {
            ogr.rec
        } else {
            sift_part_read_granule_cols(
                h.rel,
                (*h.in_parts.add(usize::from(ogr.src_part))).part.cast(),
                ogr.src_g,
                want,
                &mut gd,
            )
        };
        let v = sift_granule_open(h.rel, rec, gd.data_len, &gd);
        sift_granule_key_range(h.spec.cast(), (&raw const v).cast(), kr.cast());
        if rec != ogr.rec {
            pg_free(rec.cast());
        }
        pg_free(want.cast());
    }
}

pub(super) unsafe fn part_key_bounds(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    lo: *mut u8,
    hi: *mut u8,
) {
    // SAFETY: computes min/max integer partition key bounds across boundary granules.
    unsafe {
        ptr::write_bytes(lo, 0, SIFT_BOUND_BYTES);
        ptr::write_bytes(hi, 0, SIFT_BOUND_BYTES);
        if spec_int_keys((*hx).spec) == 0 || ng == 0 {
            return;
        }
        let mut first: CSiftGranuleKeyRange = zeroed();
        granule_range(hx, grans, &mut first);
        ptr::copy_nonoverlapping(first.lo.as_ptr(), lo, SIFT_BOUND_BYTES);
        let mut kr = first;
        let mut g = 1u32;
        while g < ng && kr.phi == first.plo {
            granule_range(hx, grans.add(g as usize), &mut kr);
            let lo_sl = core::slice::from_raw_parts(lo, SIFT_BOUND_BYTES);
            if kr.lo.as_slice() < lo_sl {
                ptr::copy_nonoverlapping(kr.lo.as_ptr(), lo, SIFT_BOUND_BYTES);
            }
            g += 1;
        }
        let mut last: CSiftGranuleKeyRange = zeroed();
        granule_range(hx, grans.add((ng - 1) as usize), &mut last);
        ptr::copy_nonoverlapping(last.hi.as_ptr(), hi, SIFT_BOUND_BYTES);
        kr = last;
        let mut g2 = ng - 1;
        while g2 > 0 && kr.plo == last.phi {
            granule_range(hx, grans.add((g2 - 1) as usize), &mut kr);
            let hi_sl = core::slice::from_raw_parts(hi, SIFT_BOUND_BYTES);
            if kr.hi.as_slice() > hi_sl {
                ptr::copy_nonoverlapping(kr.hi.as_ptr(), hi, SIFT_BOUND_BYTES);
            }
            g2 -= 1;
        }
    }
}

/// # Safety
/// `hx`, `in_part`, `lo`, and `hi` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_granule_key_bounds(
    hx: *const CSiftHybridCtx,
    in_part: *const CSiftHybridIn,
    g: u32,
    lo: *mut u8,
    hi: *mut u8,
) {
    // SAFETY: reads one granule's sort columns and computes min/max encoded key bytes.
    unsafe {
        let h = &*hx;
        let inp = &*in_part;
        let gd = &*inp.dir.add(g as usize);
        let mut eb = sift_abi::SiftErrBuf::default();
        let rec = sift_f2d_alloc_huge(ptr::null_mut(), gd.data_len as usize, false, &mut eb)
            .cast::<c_char>();
        let rb = sift_rowbuf_new(h.spec.cast()).cast::<CSiftRowBuf>();
        let sp = &*h.spec;
        let want = pg_alloc(ptr::null_mut(), sp.ncols.max(1) as usize, true).cast::<bool>();
        for k in 0..sp.nsort.max(0) as usize {
            *want.add(usize::from(*sp.sort_cols.add(k))) = true;
        }
        sift_part_read_granule_into(h.rel, inp.part.cast(), g, ptr::null(), gd, rec);
        let v = sift_granule_open_part(h.rel, inp.part.cast(), rec, gd.data_len, gd);
        sift_rowbuf_add_granule_rows(
            rb.cast(),
            (&raw const v).cast(),
            h.spec.cast(),
            0,
            c_int::from(gd.nrows),
            want,
        );
        let kb = usize::from(h.km_spec_key_bytes);
        if (*rb).n > 0 {
            sift_hybrid_row_key_bytes(hx, rb, 0, lo, ptr::null_mut());
            ptr::copy_nonoverlapping(lo, hi, kb);
            let mut tmp = [0u8; SIFT_KEY_BYTES_MAX];
            for r in 1..(*rb).n {
                sift_hybrid_row_key_bytes(hx, rb, r, tmp.as_mut_ptr(), ptr::null_mut());
                let lo_sl = core::slice::from_raw_parts(lo, kb);
                let hi_sl = core::slice::from_raw_parts(hi, kb);
                if &tmp[..kb] < lo_sl {
                    ptr::copy_nonoverlapping(tmp.as_ptr(), lo, kb);
                }
                if &tmp[..kb] > hi_sl {
                    ptr::copy_nonoverlapping(tmp.as_ptr(), hi, kb);
                }
            }
        } else {
            ptr::write_bytes(hi, 0xFF, kb);
        }
        sift_rowbuf_free(rb.cast());
        pg_free(want.cast());
        pg_free(rec.cast());
    }
}

pub(super) unsafe fn add_kll_section(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    part_gen: u64,
    secs: *mut CSecInput,
    nsec: *mut c_int,
) {
    // SAFETY: accumulates KLL quantiles across `ng` granules in scratch MemoryContext.
    unsafe {
        let h = &*hx;
        let sp = &*h.spec;
        let cur = sift_f2d_current_mcxt();
        let kll = sift_f2_kll_begin(cur, sp.kll, part_gen);
        let want = pg_alloc(ptr::null_mut(), sp.ncols.max(1) as usize, true).cast::<bool>();
        let scratch = sift_mem_allocset_create(cur, c"sift hybrid quantiles".as_ptr());
        let old = sift_f2d_mcxt_switch(scratch);
        for slot in 0..(*kll).n.max(0) as usize {
            *want.add(usize::from(*(*kll).col.add(slot))) = true;
        }
        for g in 0..ng as usize {
            let og = &*grans.add(g);
            let part = if og.is_pass {
                (*h.in_parts.add(usize::from(og.src_part)))
                    .part
                    .cast::<CSiftPart>()
            } else {
                ptr::null()
            };
            let mut gd = og.gd;
            let rec = if !part.is_null() {
                sift_part_read_granule_cols(h.rel, part, og.src_g, want, &mut gd)
            } else {
                og.rec
            };
            let v = sift_granule_open_part(h.rel, part, rec, gd.data_len, &gd);
            sift_f2_kll_add_granule(kll, &v, sp.kinds, sp.scales);
            sift_f2d_mcxt_reset(scratch);
        }
        sift_f2d_mcxt_switch(old);
        sift_f2d_mcxt_delete(scratch);
        pg_free(want.cast());
        sift_f2_kll_add_section(kll, secs, nsec);
        sift_f2_kll_free(kll);
    }
}

#[inline]
pub(crate) unsafe fn sift_mem_allocset_create(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
) -> *mut HostMemCtx {
    // SAFETY: forwards opaque PG MemoryContext pointer across `HostMemCtx` alias.
    unsafe {
        crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent.cast(), name).cast()
    }
}
