//! Direct Rust orchestration replacing `src/col/f2/preagg/{cost_synopsis.c, quantile.c}`.

use crate::f2::preagg::pdl_pg::derived_am::sift_derived_part_id;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_seg_corrupt;
use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_check_interrupts;
use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_kll_close;
use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_synopsis_allowed;

mod shims;
use self::shims::*;
use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section;

use crate::f2::preagg::inline_compat::derived_part_share as sift_derived_part_share;
use crate::f2::preagg::inline_compat::part_gen_of as sift_part_gen_of;
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::inline_compat::preagg_part_cube_stats as sift_preagg_part_cube_stats;
use crate::f2::preagg::inline_compat::sift_f2d_f24_ext_write_allowed as sift_f24_cost_synopsis_write_allowed;
use crate::f2d_storage_ffi::f2_meta_plan_ffi::sift_col_meta_tail_apply;
use crate::f2d_storage_ffi::f2_meta_plan_ffi::sift_col_meta_tail_check_hdr;
use crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_stage_has_pending;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::record::SIFT_DERIVED_GLOBAL_GEN;
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_CUBES;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::kll::sift_kll_merge_wire;
use crate::r3_core_ffi::horizon::sift_horizon_read_unguard;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2_pc_ffi::preagg_v2_wire::{CPreaggGran, CPreaggPart};

use super::super::corr::{
    SiftPreaggCostSynopsisC, SiftPreaggCostSynopsisHdrC, sift_rs_preagg_synopsis_cube_wire_size,
    sift_rs_preagg_synopsis_from_family_meta, sift_rs_preagg_synopsis_to_family_meta,
};
use super::super::derived_abi::{SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord};
use super::super::derived_demand::sift_derived_same_base;
use super::super::derived_ledger_api::dir::{sift_derived_dir_read, sift_derived_ledger_read};
use super::super::derived_ledger_api::{
    CDerivedOutput, record_granule_span, record_is_slice, sift_derived_get,
    sift_derived_granule_record, sift_derived_record,
};
use super::super::derived_v4_api::sift_derived_quarantine_guard;
use super::super::meta::{
    SiftPreaggFamilyMeta, sift_preagg_family_meta_accum, sift_preagg_family_meta_decode,
    sift_preagg_family_meta_scale, sift_preagg_family_meta_serialize,
};
use super::super::overlay::{
    sift_preagg_quantile_global_covers, sift_preagg_quantile_granules, sift_preagg_quantile_record,
    sift_preagg_quantile_sketch_column,
};
use super::super::soa_read::{sift_preagg_soa_gran_inspect, sift_preagg_soa_gran_lead_keys};
use super::super::spec::sift_rs_preagg_synopsis_may_carry;
use super::CPreaggSoaSample;
use super::am_bridge::sift_preagg_family_meta_read;
use super::engine_v2::{
    sift_preagg_dist_span_read, sift_preagg_gran_read, sift_preagg_part_open,
    sift_preagg_part_open_embedded, sift_preagg_part_open_section,
};
use crate::r3_f2_pc_ffi::lookup_raw_map::CDerivedListHdr;

const SYNOPSIS_SAMPLE_PARTS: usize = 4;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PAG_WIRE_SOA;
const SIFT_PREAGG_SYNOPSIS_MAGIC: u32 = 1_346_589_529;
const SIFT_PREAGG_SYNOPSIS_VERSION: u16 = 3;
const SIFT_PSYN_HAS_CUBE_STATS: u16 = 1u16 << 0;
const SIFT_PREAGG_GLOBAL: u8 = 2;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_F24_PLANNER_COST_SYNOPSIS;
use crate::f2::preagg::common::SIFT_DERIVED_GRANULE_LINKS;
use crate::f2::preagg::common::SIFT_DERIVED_PART_ID;
use crate::f2::preagg::common::SIFT_DERIVED_PART_PARTIALS;
use crate::f2::preagg::common::SIFT_DERIVED_READY;
use crate::f2::preagg::common::SIFT_F21_PREAGG_GRANULE_DIR;
use crate::f2::preagg::common::SIFT_F21_PREAGG_GRANULE_RANGES;
use crate::f2::preagg::common::SIFT_F23_DERIVED_DIR_V3;
use crate::f2::preagg::common::SIFT_F25_DERIVED_EPOCH_TREE;

use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::common::sift_crc32c;

#[inline]
unsafe fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name) }
}

#[inline]
unsafe fn sift_col_meta_read(rel: *mut c_void) -> super::abi::CColMetaPageData {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::preagg::pod_cast(
            crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::sift_col_meta_read(rel),
        )
    }
}

#[inline]
unsafe fn sift_horizon_read_guard(rel: *mut c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_horizon_read_guard(rel) }
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CPreaggVisibleParts {
    clean: *const *const SiftPartDesc,
    cd_bloom: *mut u64,
    nclean: c_int,
    nparts: c_int,
}
const _: () = assert!(size_of::<CPreaggVisibleParts>() == 24);

/* ---- 1. Cost synopsis replacing col/f2/preagg/cost_synopsis.c ---- */

/// Opens a preagg summary for costing (`sift_preagg_summary_open`).
///
/// # Safety
/// `rel` and `part` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_summary_open(
    rel: *mut c_void,
    part: *const c_void,
) -> *const CPreaggPart {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let sec = sift_part_section(
            part,
            sift_f2_wire::tags::SiftSectionTag::SecDerivedList as u16,
        );
        if sec.is_null() {
            return sift_preagg_part_open(rel, part);
        }
        if sift_part_section_length(rel, part, sec) < size_of::<CDerivedListHdr>() as u64 {
            sift_host_derived_seg_corrupt(
                rel,
                sift_part_gen_of(part),
                c"The derived list header is truncated.".as_ptr(),
            );
        }
        let mut hdr = MaybeUninit::<CDerivedListHdr>::zeroed().assume_init();
        sift_part_read_section_bytes(
            rel,
            part,
            sec,
            0,
            size_of::<CDerivedListHdr>() as u64,
            (&raw mut hdr).cast(),
        );
        sift_preagg_part_open_embedded(
            rel,
            part,
            sift_f2_wire::tags::SiftSectionTag::SecDerivedList as u16,
            u64::from(hdr.preagg_off),
            u64::from(hdr.preagg_len),
            c_int::from(hdr.n_out),
        )
    }
}

/// Samples up to 4 SOA granules of cube `k` for costing (`sift_preagg_sample_soa_cube`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_sample_soa_cube(
    index: *mut c_void,
    pp: *const CPreaggPart,
    k: c_int,
    fallback: f64,
) -> CPreaggSoaSample {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cd = &(*pp).cube[k as usize];
        let sec = sift_part_section((*pp).part, (*pp).sec_tag);
        let ng = (*pp).hdr.ngranules;
        let nsample = ng.min(4);
        let mut out = CPreaggSoaSample {
            cells: fallback,
            blocks: 0,
            lead_keys: 0,
        };
        if sec.is_null() || (*pp).wire_layout != SIFT_PAG_WIRE_SOA || ng == 0 {
            return out;
        }
        let mut total_cells = 0u64;
        let mut blocks = 0u64;
        let mut lead_keys = 0u64;
        let mut sampled = 0u32;
        let mut lead_ok = true;
        for i in 0..nsample {
            let g = if nsample == 1 {
                0
            } else {
                ((u64::from(i) * u64::from(ng - 1)) / u64::from(nsample - 1)) as u32
            };
            if u64::from(cd.gran_dir_off) + (u64::from(g) + 2) * 4 > (*pp).sec_len {
                break;
            }
            let mut span = [0u32; 2];
            sift_part_read_section_bytes(
                index,
                (*pp).part,
                sec,
                (*pp).sec_base + u64::from(cd.gran_dir_off) + u64::from(g) * 4,
                8,
                span.as_mut_ptr().cast(),
            );
            if span[1] < span[0] {
                continue;
            }
            let wlen = u64::from(span[1] - span[0]);
            if wlen == 0 {
                sampled += 1;
                continue;
            }
            if u64::from(cd.cells_off) + u64::from(span[1]) > (*pp).sec_len {
                continue;
            }
            let wire = host_alloc_bytes(wlen as usize, false);
            sift_part_read_section_bytes(
                index,
                (*pp).part,
                sec,
                (*pp).sec_base + u64::from(cd.cells_off) + u64::from(span[0]),
                wlen,
                wire.cast(),
            );
            let mut nc = 0u32;
            if sift_preagg_soa_gran_inspect(
                cd,
                wire.cast(),
                wlen,
                ptr::null_mut(),
                &mut nc,
                ptr::null_mut(),
                ptr::null_mut(),
            ) {
                total_cells += u64::from(nc);
                sampled += 1;
                lead_ok = lead_ok
                    && sift_preagg_soa_gran_lead_keys(
                        cd,
                        wire.cast(),
                        wlen,
                        &mut blocks,
                        &mut lead_keys,
                    );
            }
            sift_host_free(wire.cast());
        }
        if sampled > 0 {
            out.cells = (total_cells as f64 / f64::from(sampled)) * f64::from(ng);
        }
        if lead_ok && blocks <= u64::from(u32::MAX) && lead_keys <= u64::from(u32::MAX) {
            out.blocks = blocks as u32;
            out.lead_keys = lead_keys as u32;
        }
        out
    }
}

unsafe fn collect_sample_records(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    root_blk: u32,
    root_gen: u64,
    dir_flags: u64,
    samples: *mut SiftDerivedRecord,
    nsamples_out: *mut c_int,
    total_parts_out: *mut u32,
    is_global_out: *mut bool,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let lr = &*ledger;
        *nsamples_out = 0;
        *total_parts_out = 0;
        *is_global_out = false;
        if lr.n <= 0 {
            return false;
        }
        let out = lr.output.cast::<CDerivedOutput>();
        let have_records = !lr.records.is_null()
            || if !out.is_null() {
                !(*out).records.is_null()
            } else {
                !lr.input.is_null()
            };
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
        if !have_records {
            if root_blk != INVALID_BLOCK_NUMBER
                && (dir_flags
                    & (SIFT_F25_DERIVED_EPOCH_TREE
                        | SIFT_F23_DERIVED_DIR_V3
                        | SIFT_F21_PREAGG_GRANULE_DIR))
                    != 0
            {
                let cflags = dir_flags
                    | if lr.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
                        SIFT_F21_PREAGG_GRANULE_RANGES
                    } else {
                        0
                    };
                let mut tmp_meta =
                    MaybeUninit::<super::abi::CColMetaPageData>::zeroed().assume_init();
                let mut tmp_ledger = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
                tmp_meta.compat_flags = cflags;
                tmp_meta.derived_link_blk = root_blk;
                tmp_meta.nderived_links = lr.n as u32;
                tmp_meta.derived_link_gen = root_gen;
                sift_derived_dir_read(
                    index,
                    (&raw const tmp_meta).cast(),
                    &mut tmp_ledger,
                    true,
                    &mut item,
                );
                if item.link.derived_gen != 0 && item.part.header_blk != INVALID_BLOCK_NUMBER {
                    samples.add(0).write(item);
                    *nsamples_out = 1;
                    *total_parts_out = lr.n as u32;
                    *is_global_out = item.link.src_gen == SIFT_DERIVED_GLOBAL_GEN;
                    return true;
                }
            }
            return false;
        }
        sift_derived_get(ledger, lr.n - 1, &mut item);
        if item.link.src_gen == SIFT_DERIVED_GLOBAL_GEN
            && item.link.derived_gen != 0
            && item.part.header_blk != INVALID_BLOCK_NUMBER
        {
            samples.add(0).write(item);
            *nsamples_out = 1;
            *total_parts_out = 1;
            *is_global_out = true;
            return true;
        }
        let mut nsamples: c_int = 0;
        let mut total_parts = 0u32;
        if lr.n <= 64 {
            for i in 0..lr.n {
                sift_derived_get(ledger, i, &mut item);
                if item.link.derived_gen == 0 || item.part.header_blk == INVALID_BLOCK_NUMBER {
                    continue;
                }
                total_parts += 1;
                if (nsamples as usize) < SYNOPSIS_SAMPLE_PARTS {
                    samples.add(nsamples as usize).write(item);
                    nsamples += 1;
                }
            }
        } else {
            let n = lr.n;
            let step = (n / (SYNOPSIS_SAMPLE_PARTS as c_int)).max(1);
            for p in 0..(SYNOPSIS_SAMPLE_PARTS as c_int) {
                let idx = (p * step).min(n - 1);
                sift_derived_get(ledger, idx, &mut item);
                if item.link.derived_gen != 0 && item.part.header_blk != INVALID_BLOCK_NUMBER {
                    samples.add(nsamples as usize).write(item);
                    nsamples += 1;
                }
            }
            total_parts = n as u32;
        }
        *nsamples_out = nsamples;
        *total_parts_out = total_parts;
        let _ = sift_derived_dir_read;
        nsamples > 0
    }
}

/// Builds a Block-0 cost synopsis for `index` (`sift_preagg_cost_synopsis_build`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_preagg_cost_synopsis_build(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    root_blk: u32,
    root_gen: u64,
    dir_flags: u64,
    out: *mut SiftPreaggCostSynopsisC,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        ptr::write_bytes(out, 0, 1);
        if index.is_null() || ledger.is_null() || !sift_host_preagg_synopsis_allowed(index) {
            return false;
        }
        let lr = &*ledger;
        (*out).hdr.magic = SIFT_PREAGG_SYNOPSIS_MAGIC;
        (*out).hdr.version = SIFT_PREAGG_SYNOPSIS_VERSION;
        (*out).hdr.link_hdr = lr.header;
        if lr.header.derived_state != SIFT_DERIVED_READY
            || lr.header.total_linked_rows == 0
            || lr.n <= 0
        {
            return true;
        }
        if lr.n > 64 {
            let mut cur = MaybeUninit::<SiftPreaggCostSynopsisC>::zeroed().assume_init();
            let mut has_cur = false;
            let mut may_carry = false;
            let mut tlen = 0usize;
            let meta = sift_col_meta_read_tail(
                index,
                (&raw mut cur).cast(),
                size_of::<SiftPreaggCostSynopsisC>(),
                &mut tlen,
            );
            if tlen > 0 {
                let mut dec = MaybeUninit::<SiftPreaggCostSynopsisC>::zeroed().assume_init();
                has_cur = sift_preagg_cost_synopsis_decode(
                    (&raw const meta).cast(),
                    (&raw const cur).cast(),
                    tlen,
                    &mut dec,
                );
                if has_cur {
                    cur = dec;
                }
            }
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_synopsis_may_carry(
                    lr.n,
                    has_cur,
                    cur.hdr.link_hdr.base_relnumber,
                    lr.header.base_relnumber,
                    cur.hdr.link_hdr.spec_hash,
                    lr.header.spec_hash,
                    cur.hdr.link_hdr.total_derived_bytes,
                    lr.header.total_derived_bytes,
                    &mut may_carry,
                    eb,
                )
            });
            if may_carry {
                *out = cur;
                (*out).hdr.link_hdr = lr.header;
                return true;
            }
        }
        let old = sift_f2c_current_mem_ctx().cast::<c_void>();
        let scratch = sift_mem_allocset_create(old, c"sift preagg cost synopsis".as_ptr());
        MemoryContextSwitchTo(scratch);
        let mut samples =
            MaybeUninit::<[SiftDerivedRecord; SYNOPSIS_SAMPLE_PARTS]>::zeroed().assume_init();
        let mut nsamples = 0;
        let mut total_parts = 0u32;
        let mut is_global = false;
        if collect_sample_records(
            index,
            ledger,
            root_blk,
            root_gen,
            dir_flags,
            samples.as_mut_ptr(),
            &mut nsamples,
            &mut total_parts,
            &mut is_global,
        ) {
            let part_id = sift_derived_part_id(index);
            let mut fm = MaybeUninit::<SiftPreaggFamilyMeta>::zeroed().assume_init();
            let mut fm_sampled = 0u32;
            let mut has_fm = false;
            for i in 0..(nsamples as usize) {
                let part = sift_part_open_desc(index, &samples[i].part, part_id);
                if part.is_null() {
                    continue;
                }
                if i == 0 {
                    let pp = sift_preagg_summary_open(index, part);
                    if !pp.is_null()
                        && (*pp).hdr.ncubes > 0
                        && ((*pp).hdr.ncubes as usize) <= SIFT_PREAGG_MAX_CUBES
                    {
                        (*out).hdr.ncubes = (*pp).hdr.ncubes;
                        (*out).hdr.sample_part_bytes = samples[0].part.nbytes;
                        (*out).hdr.flags |= u32::from(SIFT_PSYN_HAS_CUBE_STATS);
                        for k in 0..((*pp).hdr.ncubes as usize) {
                            let (st_bytes, st_est_cells) =
                                sift_preagg_part_cube_stats(pp, k as c_int);
                            let sample =
                                sift_preagg_sample_soa_cube(index, pp, k as c_int, st_est_cells);
                            (*out).cube[k].cube_bytes = st_bytes;
                            (*out).cube[k].cube_cells = (sample.cells + 0.5).max(0.0) as u64;
                            (*out).cube[k].soa_blocks = sample.blocks;
                            (*out).cube[k].lead_keys = sample.lead_keys;
                        }
                    }
                }
                let mut pm = MaybeUninit::<SiftPreaggFamilyMeta>::zeroed().assume_init();
                let mut got_pm = sift_preagg_family_meta_read(index, part, &mut pm);
                if !got_pm && is_global {
                    let mut pag_len = 0u64;
                    let pag_raw = sift_part_read_section(
                        index,
                        part,
                        sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
                        &mut pag_len,
                    );
                    if !pag_raw.is_null() {
                        let mut fm_len = 0u64;
                        let fm_raw = sift_preagg_family_meta_serialize(
                            pag_raw,
                            pag_len,
                            SIFT_PREAGG_GLOBAL,
                            0,
                            0,
                            0,
                            ptr::null(),
                            0,
                            &mut fm_len,
                        );
                        got_pm = !fm_raw.is_null()
                            && sift_preagg_family_meta_decode(fm_raw, fm_len, &mut pm);
                    }
                }
                if got_pm {
                    sift_preagg_family_meta_scale(&mut pm, sift_derived_part_share(&samples[i]));
                    sift_preagg_family_meta_accum(&mut fm, &pm);
                    has_fm = true;
                    fm_sampled += 1;
                }
            }
            if has_fm && !is_global && fm_sampled > 0 && total_parts > fm_sampled {
                sift_preagg_family_meta_scale(
                    &mut fm,
                    f64::from(total_parts) / f64::from(fm_sampled),
                );
            }
            if has_fm {
                pg_rs_call(ptr::null_mut(), |eb| {
                    sift_rs_preagg_synopsis_from_family_meta(&fm, is_global, out, eb)
                });
            }
        }
        MemoryContextSwitchTo(old);
        MemoryContextDelete(scratch);
        true
    }
}

/// Applies cost synopsis to metapage tail (`sift_preagg_cost_synopsis_apply`).
///
/// # Safety
/// `page` must be valid.
pub(crate) unsafe extern "C" fn sift_preagg_cost_synopsis_apply(
    page: *mut c_void,
    syn: *const SiftPreaggCostSynopsisC,
    has_syn: bool,
) {
    // SAFETY: delegates metapage tail write to PG leaf helper.
    unsafe {
        let valid = has_syn
            && !syn.is_null()
            && sift_f24_cost_synopsis_write_allowed()
            && usize::from((*syn).hdr.ncubes) <= SIFT_PREAGG_MAX_CUBES;
        let syn_bytes = if valid {
            size_of::<SiftPreaggCostSynopsisHdrC>()
                + usize::from((*syn).hdr.ncubes)
                    * size_of::<super::super::corr::SiftPreaggCostSynopsisCubeC>()
        } else {
            0
        };
        let mut out_syn = MaybeUninit::<SiftPreaggCostSynopsisC>::zeroed().assume_init();
        let tail_ptr = if valid && syn_bytes > 0 {
            ptr::copy_nonoverlapping(syn.cast::<u8>(), (&raw mut out_syn).cast::<u8>(), syn_bytes);
            // SIFT_COL_META(page) == (char*)page + SizeOfPageHeaderData (24).
            let m = &*page
                .cast::<u8>()
                .add(24)
                .cast::<super::abi::CColMetaPageData>();
            out_syn.hdr.derived_link_gen = m.derived_link_gen;
            out_syn.hdr.derived_link_blk = m.derived_link_blk;
            out_syn.hdr.nderived_links = m.nderived_links;
            (&raw const out_syn).cast::<c_void>()
        } else {
            ptr::null()
        };
        sift_col_meta_tail_apply(
            page.cast(),
            SIFT_F24_PLANNER_COST_SYNOPSIS,
            0,
            tail_ptr.cast_mut().cast(),
            if valid { syn_bytes } else { 0 },
            offset_of!(SiftPreaggCostSynopsisHdrC, crc32c),
            offset_of!(SiftPreaggCostSynopsisHdrC, derived_link_gen),
        );
    }
}

/// Decodes a cost synopsis from metapage tail (`sift_preagg_cost_synopsis_decode`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cost_synopsis_decode(
    meta: *const c_void,
    tail: *const c_void,
    tail_len: usize,
    out: *mut SiftPreaggCostSynopsisC,
) -> bool {
    // SAFETY: `meta`, `tail`, and `out` are valid.
    unsafe {
        ptr::write_bytes(out, 0, 1);
        let m = &*meta.cast::<super::abi::CColMetaPageData>();
        let mut hdr = MaybeUninit::<SiftPreaggCostSynopsisHdrC>::zeroed().assume_init();
        if !sift_col_meta_tail_check_hdr(
            (m as *const super::abi::CColMetaPageData).cast(),
            SIFT_F24_PLANNER_COST_SYNOPSIS,
            tail.cast(),
            tail_len,
            size_of::<SiftPreaggCostSynopsisHdrC>(),
            (&raw mut hdr).cast(),
        ) || hdr.magic != SIFT_PREAGG_SYNOPSIS_MAGIC
            || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
        {
            return false;
        }
        let mut cube_size = 0usize;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_synopsis_cube_wire_size(
                hdr.version,
                hdr.ncubes,
                tail_len,
                &mut cube_size,
                eb,
            )
        });
        let crc_from = offset_of!(SiftPreaggCostSynopsisHdrC, derived_link_gen);
        let links_ok = hdr.derived_link_gen == m.derived_link_gen
            && hdr.derived_link_blk == m.derived_link_blk
            && hdr.nderived_links == m.nderived_links;
        let crc_ok = tail_len >= crc_from
            && sift_crc32c(tail.cast::<u8>().add(crc_from).cast(), tail_len - crc_from)
                == hdr.crc32c;
        if cube_size == 0 || !links_ok || !crc_ok {
            return false;
        }
        (*out).hdr = hdr;
        let base = tail
            .cast::<u8>()
            .add(size_of::<SiftPreaggCostSynopsisHdrC>());
        for k in 0..usize::from(hdr.ncubes) {
            ptr::copy_nonoverlapping(
                base.add(k * cube_size),
                (&raw mut (*out).cube[k]).cast::<u8>(),
                cube_size,
            );
        }
        true
    }
}

/// Reads metapage + optional cost synopsis (`sift_preagg_cost_synopsis_read_meta`).
///
/// # Safety
/// `index` must be a valid `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cost_synopsis_read_meta(
    index: *mut c_void,
    syn_out: *mut SiftPreaggCostSynopsisC,
    has_syn_out: *mut bool,
) -> super::abi::CColMetaPageData {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut raw_syn = MaybeUninit::<SiftPreaggCostSynopsisC>::zeroed().assume_init();
        let mut tlen = 0usize;
        let meta = sift_col_meta_read_tail(
            index,
            (&raw mut raw_syn).cast(),
            size_of::<SiftPreaggCostSynopsisC>(),
            &mut tlen,
        );
        let mut ok = false;
        if !syn_out.is_null() && tlen > 0 {
            ok = sift_preagg_cost_synopsis_decode(
                (&raw const meta).cast(),
                (&raw const raw_syn).cast(),
                tlen,
                syn_out,
            );
        }
        if !has_syn_out.is_null() {
            *has_syn_out = ok;
        }
        meta
    }
}

/// Converts a cost synopsis into `SiftPreaggFamilyMeta` (`sift_preagg_cost_synopsis_to_family_meta`).
///
/// # Safety
/// `syn` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cost_synopsis_to_family_meta(
    syn: *const SiftPreaggCostSynopsisC,
    out: *mut SiftPreaggFamilyMeta,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_synopsis_to_family_meta`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_synopsis_to_family_meta(syn, out, eb)
        });
    }
}

/* ---- 2. Quantile KLL sketch folding replacing col/f2/preagg/quantile.c ---- */

unsafe fn kll_fold_part(
    index: *mut c_void,
    record: *const SiftDerivedRecord,
    leaf: c_int,
    sketch: *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let part = sift_part_open_desc(index, &(*record).part, SIFT_DERIVED_PART_ID);
        let sliced = record_is_slice(&*record);
        let tag = if sliced && ((*record).link.flags & SIFT_DERIVED_PART_PARTIALS) != 0 {
            sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16
        } else {
            sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16
        };
        let pp = sift_preagg_part_open_section(index, part, tag);
        if pp.is_null() {
            return false;
        }
        let at = sift_preagg_quantile_sketch_column(
            &(*pp).cube[0],
            (*pp).sketches[0].as_ptr().cast(),
            leaf,
        );
        let mut g0 = 0u32;
        let mut g1 = 0u32;
        if at < 0 || !sift_preagg_quantile_granules(record, (*pp).hdr.ngranules, &mut g0, &mut g1) {
            return false;
        }
        let cd = &(*pp).cube[0];
        let csz = cd.cell_size() as usize;
        let sk_base = cd.refs_offset();
        for g in g0..g1 {
            let mut gran = MaybeUninit::<CPreaggGran>::zeroed().assume_init();
            sift_host_preagg_check_interrupts();
            sift_preagg_gran_read(index, pp, 0, g, &mut gran);
            for c in 0..gran.ncells {
                let grp = gran.cells.cast::<u8>().add((c as usize) * csz);
                // SiftPreaggSketchRef is 8 bytes: { off: u32, len: u32 }
                let sref = grp.add(sk_base + (at as usize) * 8).cast::<u32>();
                let off = *sref;
                let slen = *sref.add(1);
                if slen != 0 {
                    let blob =
                        sift_preagg_dist_span_read(index, pp, u64::from(off), u64::from(slen));
                    let ok = sift_kll_merge_wire(sketch.cast(), blob, slen);
                    sift_host_free(blob.cast());
                    if !ok {
                        sift_host_free(gran.cells);
                        return false;
                    }
                }
            }
            if !gran.cells.is_null() {
                sift_host_free(gran.cells);
            }
        }
        true
    }
}

#[repr(C)]
struct QuantileFoldCtx {
    heap: *mut c_void,
    index: *mut c_void,
    binding: *const c_void,
    leaf: c_int,
    snap: *mut c_void,
    sketch: *mut c_void,
    ok: bool,
}

unsafe extern "C" fn quantile_fold_cb(arg: *mut c_void) {
    // SAFETY: runs inside `sift_derived_quarantine_guard` with zero live `Drop` locals.
    unsafe {
        let ctx = &mut *arg.cast::<QuantileFoldCtx>();
        let guarded = sift_horizon_read_guard(ctx.index);
        let mut ok = false;
        'done: {
            let binding = &*ctx.binding.cast::<super::abi::CDerivedBase>();
            let cx = sift_f2c_current_mem_ctx().cast();
            let mut plan = sift_plan_cache_get(binding.rel, cx);
            if ctx.heap != binding.rel && sift_stage_has_pending(binding.rel) {
                break 'done;
            }
            sift_plan_ensure_hydrated(binding.rel, &mut plan, cx);
            if sift_plan_has_l0(binding.rel, &mut plan, cx) {
                break 'done;
            }
            let identity = sift_derived_identity(binding, ctx.index);
            let meta = sift_col_meta_read(ctx.index);
            let visible =
                sift_agg_preagg_visible_parts(ctx.heap, binding.rel, ctx.snap, &mut plan, u64::MAX);
            if visible.nclean != visible.nparts {
                break 'done;
            }
            let clean = visible.clean;
            let nclean = visible.nclean;
            let mut ledger = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
            sift_derived_ledger_read(ctx.index, (&raw const meta).cast(), &mut ledger, false);
            if ledger.header.derived_state != SIFT_DERIVED_READY
                || !sift_derived_same_base(&ledger.header, &identity)
            {
                break 'done;
            }
            let granular = ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
            let mut members: c_int = 0;
            for i in 0..(nclean as usize) {
                let pd = &**clean.add(i);
                let ng = if granular { pd.ngranules } else { 1 };
                let mut g = 0u32;
                while g < ng {
                    let rec = sift_derived_granule_record(&ledger, pd.part_gen, g);
                    if !sift_preagg_quantile_record(rec, granular, &mut g, &mut members) {
                        break 'done;
                    }
                }
            }
            let global = sift_derived_record(&ledger, SIFT_DERIVED_GLOBAL_GEN);
            if sift_preagg_quantile_global_covers(
                global,
                members,
                nclean,
                ledger.header.total_linked_rows,
            ) {
                ok = kll_fold_part(ctx.index, global, ctx.leaf, ctx.sketch);
                break 'done;
            }
            for i in 0..(nclean as usize) {
                let pd = &**clean.add(i);
                let ng = if granular { pd.ngranules } else { 1 };
                let mut g = 0u32;
                while g < ng {
                    let rec = sift_derived_granule_record(&ledger, pd.part_gen, g);
                    if !kll_fold_part(ctx.index, rec, ctx.leaf, ctx.sketch) {
                        break 'done;
                    }
                    g += if granular {
                        record_granule_span(&*rec)
                    } else {
                        1
                    };
                }
            }
            ok = true;
        }
        ctx.ok = ok;
        sift_horizon_read_unguard(ctx.index, guarded);
    }
}

/// Folds KLL sketches from a derived preagg index (`sift_preagg_index_kll`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_index_kll(
    heap: *mut c_void,
    indexoid: u32,
    att: i16,
    snap: *mut c_void,
    sketch: *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut base: *mut c_void = ptr::null_mut();
        let mut index: *mut c_void = ptr::null_mut();
        let mut binding_buf = [0u8; 64];
        let mut leaf: c_int = -1;
        if !sift_host_preagg_kll_open(
            heap,
            indexoid,
            att,
            &mut base,
            &mut index,
            binding_buf.as_mut_ptr().cast(),
            &mut leaf,
        ) {
            return false;
        }
        let mut qctx = QuantileFoldCtx {
            heap,
            index,
            binding: binding_buf.as_ptr().cast(),
            leaf,
            snap,
            sketch,
            ok: false,
        };
        let ok = sift_derived_quarantine_guard(
            index,
            quantile_fold_cb,
            (&raw mut qctx).cast(),
            sift_f2c_current_mem_ctx().cast(),
            c"could not be read for quantile".as_ptr(),
        ) && qctx.ok;
        sift_host_preagg_kll_close(heap, base, index, ok);
        ok
    }
}
