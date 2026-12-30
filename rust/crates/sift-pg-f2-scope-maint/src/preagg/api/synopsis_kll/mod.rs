use super::super::corr::{
    SiftPreaggCostSynopsisC, SiftPreaggCostSynopsisHdrC, sift_rs_preagg_synopsis_cube_wire_size,
    sift_rs_preagg_synopsis_from_family_meta, sift_rs_preagg_synopsis_to_family_meta,
};
use super::super::derived_ledger_api::dir::{sift_derived_dir_read, sift_derived_ledger_read};
use super::super::derived_ledger_api::{
    CDerivedOutput, record_granule_span, record_is_slice, sift_derived_get,
    sift_derived_granule_record, sift_derived_record,
};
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
use super::engine_v2::{
    sift_preagg_dist_span_read, sift_preagg_gran_read, sift_preagg_part_open,
    sift_preagg_part_open_embedded, sift_preagg_part_open_section,
};
use crate::c::sift_host_free;
use crate::f2::preagg::api::am::{sift_f2c_current_mem_ctx, sift_part_read_section_bytes};
use crate::f2::preagg::api::engine_v2::sift_part_section_length;
use crate::f2::preagg::common::{pod_cast, sift_part_open_desc, sift_plan_cache_get};
use crate::f2::preagg::part::derived_part_share as sift_derived_part_share;
use crate::f2::preagg::part::part_gen_of as sift_part_gen_of;
use crate::f2::preagg::part::preagg_part_cube_stats as sift_preagg_part_cube_stats;
use crate::f2::preagg::part::sift_f2d_f24_ext_write_allowed as sift_f24_cost_synopsis_write_allowed;
use crate::f2::preagg::pdl::derived_am::sift_derived_part_id;
use crate::f2::preagg::pdl::derived_bind::sift_derived_identity;
use crate::f2::preagg::pdl::derived_run::sift_host_derived_seg_corrupt;
use crate::f2::preagg::pdl::preagg::{
    sift_host_preagg_check_interrupts, sift_host_preagg_kll_close, sift_host_preagg_kll_open,
    sift_host_preagg_synopsis_allowed,
};
use crate::host::{
    host_alloc_bytes, sift_col_meta_tail_apply, sift_col_meta_tail_check_hdr,
    sift_horizon_read_unguard, sift_part_read_section, sift_part_section, sift_stage_has_pending,
};
use crate::host::{sift_plan_ensure_hydrated, sift_plan_has_l0};
use crate::kll::sift_kll_merge_wire;
use crate::preagg::api::am::sift_preagg_family_meta_read;
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::demand::sift_derived_same_base;
use crate::preagg::derived::v4_api::sift_derived_quarantine_guard;
use crate::shared::{CDerivedListHdr, CPreaggGran, CPreaggPart, SiftPartDesc};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::handles::{SiftColMetaPageData, SiftKll};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::record::SIFT_DERIVED_GLOBAL_GEN;
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_CUBES;
use sift_pg_base::pg::frame::global as pg_global;
const SYNOPSIS_SAMPLE_PARTS: usize = 4;
use crate::f2::consts::SIFT_PAG_WIRE_SOA;
const SIFT_PREAGG_SYNOPSIS_MAGIC: u32 = 1_346_589_529;
const SIFT_PREAGG_SYNOPSIS_VERSION: u16 = 3;
use crate::f2::consts::{
    SIFT_F24_PLANNER_COST_SYNOPSIS, SIFT_PREAGG_GLOBAL, SIFT_PSYN_HAS_CUBE_STATS,
};
use crate::f2::preagg::api::am::sift_col_meta_read;
use crate::f2::preagg::common::{
    MemoryContextDelete, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_ID,
    SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_READY, SIFT_F21_PREAGG_GRANULE_DIR,
    SIFT_F21_PREAGG_GRANULE_RANGES, SIFT_F23_DERIVED_DIR_V3, SIFT_F25_DERIVED_EPOCH_TREE,
    sift_crc32c,
};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
pub(crate) use crate::host::sift_horizon_read_guard;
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_summary_open(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *const CPreaggPart {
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
                sift_part_gen_of(&*part),
                c"The derived list header is truncated.".as_ptr(),
            );
        }
        let mut hdr = <CDerivedListHdr as sift_pg_base::zero::FromZeros>::new_zeroed();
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
pub unsafe extern "C" fn sift_preagg_sample_soa_cube(
    index: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    k: c_int,
    fallback: f64,
) -> CPreaggSoaSample {
    unsafe {
        let pp = &*pp;
        let cd = &pp.cube[k as usize];
        let sec = sift_part_section(pp.part, pp.sec_tag);
        let ng = pp.hdr.ngranules;
        let nsample = ng.min(4);
        let mut out = CPreaggSoaSample {
            cells: fallback,
            blocks: 0,
            lead_keys: 0,
        };
        if sec.is_null() || pp.wire_layout != SIFT_PAG_WIRE_SOA || ng == 0 {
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
            if u64::from(cd.gran_dir_off) + (u64::from(g) + 2) * 4 > pp.sec_len {
                break;
            }
            let mut span = [0u32; 2];
            sift_part_read_section_bytes(
                index,
                pp.part,
                sec,
                pp.sec_base + u64::from(cd.gran_dir_off) + u64::from(g) * 4,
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
            if u64::from(cd.cells_off) + u64::from(span[1]) > pp.sec_len {
                continue;
            }
            let wire = host_alloc_bytes(wlen as usize, false);
            sift_part_read_section_bytes(
                index,
                pp.part,
                sec,
                pp.sec_base + u64::from(cd.cells_off) + u64::from(span[0]),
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
            sift_host_free(wire);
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
    index: *mut sift_abi::HostRel,
    ledger: *const SiftDerivedLedger,
    root_blk: u32,
    root_gen: u64,
    dir_flags: u64,
    samples: *mut SiftDerivedRecord,
    nsamples_out: &mut c_int,
    total_parts_out: &mut u32,
    is_global_out: &mut bool,
) -> bool {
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
        let mut item = <SiftDerivedRecord as sift_pg_base::zero::FromZeros>::new_zeroed();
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
                    <super::abi::CColMetaPageData as sift_pg_base::zero::FromZeros>::new_zeroed();
                let mut tmp_ledger =
                    <SiftDerivedLedger as sift_pg_base::zero::FromZeros>::new_zeroed();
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
pub(crate) unsafe fn sift_preagg_cost_synopsis_build(
    index: *mut sift_abi::HostRel,
    ledger: *const SiftDerivedLedger,
    root_blk: u32,
    root_gen: u64,
    dir_flags: u64,
    out: &mut SiftPreaggCostSynopsisC,
) -> bool {
    unsafe {
        *out = sift_pg_base::zero::FromZeros::new_zeroed();
        if index.is_null() || ledger.is_null() || !sift_host_preagg_synopsis_allowed(index) {
            return false;
        }
        let lr = &*ledger;
        let out_ref = &mut *out;
        out_ref.hdr.magic = SIFT_PREAGG_SYNOPSIS_MAGIC;
        out_ref.hdr.version = SIFT_PREAGG_SYNOPSIS_VERSION;
        out_ref.hdr.link_hdr = lr.header;
        if lr.header.derived_state != SIFT_DERIVED_READY
            || lr.header.total_linked_rows == 0
            || lr.n <= 0
        {
            return true;
        }
        if lr.n > 64 {
            let mut cur = <SiftPreaggCostSynopsisC as sift_pg_base::zero::FromZeros>::new_zeroed();
            let mut has_cur = false;
            let mut may_carry = false;
            let mut tlen = 0usize;
            let meta: super::abi::CColMetaPageData =
                pod_cast(crate::host::sift_col_meta_read_tail(
                    index,
                    (&raw mut cur).cast(),
                    size_of::<SiftPreaggCostSynopsisC>(),
                    &mut tlen,
                ));
            if tlen > 0 {
                let mut dec =
                    <SiftPreaggCostSynopsisC as sift_pg_base::zero::FromZeros>::new_zeroed();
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
            pg_global::result(|| {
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
                )
            });
            if may_carry {
                *out = cur;
                (*out).hdr.link_hdr = lr.header;
                return true;
            }
        }
        let old = sift_f2c_current_mem_ctx().cast::<u8>();
        let scratch = sift_mem_allocset_create(old.cast(), c"sift preagg cost synopsis".as_ptr());
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch.cast());
        let mut samples =
            <[SiftDerivedRecord; SYNOPSIS_SAMPLE_PARTS] as sift_pg_base::zero::FromZeros>::new_zeroed();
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
            let mut fm = <SiftPreaggFamilyMeta as sift_pg_base::zero::FromZeros>::new_zeroed();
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
                        let out_ref = &mut *out;
                        out_ref.hdr.ncubes = (*pp).hdr.ncubes;
                        out_ref.hdr.sample_part_bytes = samples[0].part.nbytes;
                        out_ref.hdr.flags |= u32::from(SIFT_PSYN_HAS_CUBE_STATS);
                        for k in 0..((*pp).hdr.ncubes as usize) {
                            let (st_bytes, st_est_cells) =
                                sift_preagg_part_cube_stats(pp, k as c_int);
                            let sample =
                                sift_preagg_sample_soa_cube(index, pp, k as c_int, st_est_cells);
                            out_ref.cube[k].cube_bytes = st_bytes;
                            out_ref.cube[k].cube_cells = (sample.cells + 0.5).max(0.0) as u64;
                            out_ref.cube[k].soa_blocks = sample.blocks;
                            out_ref.cube[k].lead_keys = sample.lead_keys;
                        }
                    }
                }
                let mut pm = <SiftPreaggFamilyMeta as sift_pg_base::zero::FromZeros>::new_zeroed();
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
                            SIFT_PREAGG_GLOBAL as u8,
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
                pg_global::result(|| sift_rs_preagg_synopsis_from_family_meta(&fm, is_global, out));
            }
        }
        drop(_mcxt);
        MemoryContextDelete(scratch.cast());
        true
    }
}
pub(crate) unsafe fn sift_preagg_cost_synopsis_apply(
    page: *mut u8,
    syn: *const SiftPreaggCostSynopsisC,
    has_syn: bool,
) {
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
        let mut out_syn = <SiftPreaggCostSynopsisC as sift_pg_base::zero::FromZeros>::new_zeroed();
        let tail_ptr: *const u8 = if valid && syn_bytes > 0 {
            sift_pg_base::guard::copy_opt(
                syn.cast::<u8>(),
                (&raw mut out_syn).cast::<u8>(),
                syn_bytes,
            );
            #[repr(C)]
            struct CColMetaPage {
                _hdr: [u8; 24],
                meta: super::abi::CColMetaPageData,
            }
            const _: () = assert!(offset_of!(CColMetaPage, meta) == 24);
            let m = &(*page.cast::<CColMetaPage>()).meta;
            out_syn.hdr.derived_link_gen = m.derived_link_gen;
            out_syn.hdr.derived_link_blk = m.derived_link_blk;
            out_syn.hdr.nderived_links = m.nderived_links;
            (&raw const out_syn).cast()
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
pub unsafe extern "C" fn sift_preagg_cost_synopsis_decode(
    meta: *const SiftColMetaPageData,
    tail: *const c_void,
    tail_len: usize,
    out: *mut SiftPreaggCostSynopsisC,
) -> bool {
    unsafe {
        let out = &mut *out;
        *out = sift_pg_base::zero::FromZeros::new_zeroed();
        let m = &*meta.cast::<super::abi::CColMetaPageData>();
        let mut hdr: SiftPreaggCostSynopsisHdrC = sift_pg_base::zero::FromZeros::new_zeroed();
        if !sift_col_meta_tail_check_hdr(
            core::ptr::from_ref(m).cast(),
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
        pg_global::result(|| {
            sift_rs_preagg_synopsis_cube_wire_size(
                hdr.version,
                hdr.ncubes,
                tail_len,
                &mut cube_size,
            )
        });
        let crc_from = offset_of!(SiftPreaggCostSynopsisHdrC, derived_link_gen);
        let links_ok = hdr.derived_link_gen == m.derived_link_gen
            && hdr.derived_link_blk == m.derived_link_blk
            && hdr.nderived_links == m.nderived_links;
        let crc_ok = tail_len >= crc_from
            && sift_crc32c(tail.byte_add(crc_from).cast(), tail_len - crc_from) == hdr.crc32c;
        if cube_size == 0 || !links_ok || !crc_ok {
            return false;
        }
        out.hdr = hdr;
        let base = tail
            .cast::<u8>()
            .add(size_of::<SiftPreaggCostSynopsisHdrC>());
        for k in 0..usize::from(hdr.ncubes) {
            sift_pg_base::guard::copy_opt(
                base.add(k * cube_size),
                (&raw mut out.cube[k]).cast::<u8>(),
                cube_size,
            );
        }
        true
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cost_synopsis_read_meta(
    index: *mut sift_abi::HostRel,
    syn_out: *mut SiftPreaggCostSynopsisC,
    has_syn_out: *mut bool,
) -> super::abi::CColMetaPageData {
    unsafe {
        let mut raw_syn = <SiftPreaggCostSynopsisC as sift_pg_base::zero::FromZeros>::new_zeroed();
        let mut tlen = 0usize;
        let meta: super::abi::CColMetaPageData = pod_cast(crate::host::sift_col_meta_read_tail(
            index,
            (&raw mut raw_syn).cast(),
            size_of::<SiftPreaggCostSynopsisC>(),
            &mut tlen,
        ));
        let mut ok = false;
        if !syn_out.is_null() && tlen > 0 {
            ok = sift_preagg_cost_synopsis_decode(
                (&raw const meta).cast(),
                (&raw const raw_syn).cast(),
                tlen,
                syn_out,
            );
        }
        sift_pg_base::guard::write_opt(has_syn_out, ok);
        meta
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cost_synopsis_to_family_meta(
    syn: *const SiftPreaggCostSynopsisC,
    out: *mut SiftPreaggFamilyMeta,
) {
    unsafe {
        pg_global::result(|| sift_rs_preagg_synopsis_to_family_meta(syn, out));
    }
}
/* ---- 2. Quantile KLL sketch folding replacing col/f2/preagg/quantile.c ---- */
unsafe fn kll_fold_part(
    index: *mut sift_abi::HostRel,
    record: *const SiftDerivedRecord,
    leaf: c_int,
    sketch: *mut c_void,
) -> bool {
    unsafe {
        let record_ref = &*record;
        let part = sift_part_open_desc(index, &record_ref.part, SIFT_DERIVED_PART_ID);
        let sliced = record_is_slice(&*record);
        let tag = if sliced && (record_ref.link.flags & SIFT_DERIVED_PART_PARTIALS) != 0 {
            sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16
        } else {
            sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16
        };
        let pp = sift_preagg_part_open_section(index, part, tag);
        if pp.is_null() {
            return false;
        }
        let pp_ref = &*pp;
        let at =
            sift_preagg_quantile_sketch_column(&pp_ref.cube[0], pp_ref.sketches[0].as_ptr(), leaf);
        let mut g0 = 0u32;
        let mut g1 = 0u32;
        if at < 0 || !sift_preagg_quantile_granules(record, pp_ref.hdr.ngranules, &mut g0, &mut g1)
        {
            return false;
        }
        let cd = &pp_ref.cube[0];
        let csz = cd.cell_size();
        let sk_base = cd.refs_offset();
        for g in g0..g1 {
            let mut gran = <CPreaggGran as sift_pg_base::zero::FromZeros>::new_zeroed();
            sift_host_preagg_check_interrupts();
            sift_preagg_gran_read(index, pp, 0, g, &mut gran);
            for c in 0..gran.ncells {
                let grp = gran.cells.cast::<u8>().add((c as usize) * csz);
                let sref = grp.add(sk_base + (at as usize) * 8).cast::<u32>();
                let off = *sref;
                let slen = *sref.add(1);
                if slen != 0 {
                    let blob =
                        sift_preagg_dist_span_read(index, pp, u64::from(off), u64::from(slen));
                    let ok = sift_kll_merge_wire(sketch.cast(), blob, slen);
                    sift_host_free(blob);
                    if !ok {
                        sift_host_free(gran.cells);
                        return false;
                    }
                }
            }
            sift_pg_base::guard::free_opt(gran.cells);
        }
        true
    }
}
#[repr(C)]
struct QuantileFoldCtx {
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    binding: *const c_void,
    leaf: c_int,
    snap: *mut sift_abi::HostSnap,
    sketch: *mut c_void,
    ok: bool,
}
unsafe extern "C" fn quantile_fold_cb(arg: *mut c_void) {
    unsafe {
        let ctx = &mut *arg.cast::<QuantileFoldCtx>();
        let guarded = sift_horizon_read_guard(ctx.index);
        let mut ok = false;
        'done: {
            let binding = &*ctx.binding.cast::<super::abi::CDerivedBase>();
            let cx = sift_f2c_current_mem_ctx();
            let mut plan =
                sift_plan_cache_get::<sift_abi::handles::SiftPlanSnapshot>(binding.rel, cx);
            if ctx.heap != binding.rel && sift_stage_has_pending(binding.rel) {
                break 'done;
            }
            sift_plan_ensure_hydrated(binding.rel, (&raw mut plan).cast(), cx);
            if sift_plan_has_l0(binding.rel, (&raw mut plan).cast(), cx) {
                break 'done;
            }
            let identity = sift_derived_identity(binding, ctx.index);
            let meta = sift_col_meta_read(ctx.index);
            let visible: CPreaggVisibleParts =
                pod_cast(crate::host::sift_agg_preagg_visible_parts(
                    ctx.heap,
                    binding.rel.cast(),
                    ctx.snap,
                    (&raw mut plan).cast(),
                    u64::MAX,
                ));
            if visible.nclean != visible.nparts {
                break 'done;
            }
            let clean = visible.clean;
            let nclean = visible.nclean;
            let mut ledger = <SiftDerivedLedger as sift_pg_base::zero::FromZeros>::new_zeroed();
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
                loop {
                    if g >= ng {
                        break;
                    }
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
                loop {
                    if g >= ng {
                        break;
                    }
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_index_kll(
    heap: *mut sift_abi::HostRel,
    indexoid: u32,
    att: i16,
    snap: *mut sift_abi::HostSnap,
    sketch: *mut SiftKll,
) -> bool {
    unsafe {
        let mut base = ptr::null_mut();
        let mut index = ptr::null_mut();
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
            sketch: sketch.cast(),
            ok: false,
        };
        let ok = sift_derived_quarantine_guard(
            index,
            quantile_fold_cb,
            (&raw mut qctx).cast(),
            sift_f2c_current_mem_ctx(),
            c"could not be read for quantile".as_ptr(),
        ) && qctx.ok;
        sift_host_preagg_kll_close(heap, base.cast(), index, ok);
        ok
    }
}
