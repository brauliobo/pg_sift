use super::open::StoredLayout;

use super::pg_leaf::{
    sift_pg_bms_add_member, sift_pg_col_meta_caps, sift_pg_col_meta_tail_apply, sift_pg_page_col_meta,
    sift_pg_part_section, sift_pg_rel_and_store_meta, sift_pg_seg_corrupt,
};
use super::plan_synopsis::{CPlanSynopsisBuildRaw, CPlanSynopsisKeyRow, CScopePlanSynopsis};
use super::{INVALID_BLOCK_NUMBER, SIFT_SCOPE_CHUNK_BYTES};
use crate::c::sift_host_alloc;
use crate::cube::object::root_at;
use crate::f2::consts::{
    SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP, SIFT_SMETA_CLUSTERED, SIFT_SMETA_EM_DAY_MASKS,
    SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_LIST_CUBE, SIFT_SMETA_LIST_MEAS, SIFT_SMETA_MAP_MEAS,
};
use crate::f2::cube::abi::{SiftScopeBaseBinsC, SiftScopeMetaC};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::opt_stream::opt_stream_verify;
use crate::f2::preagg::derived::abi::SiftDerivedLedger;
use crate::f2::scope::common::{
    SEC_SCOPE_DELTA_JOURNAL, SIFT_DERIVED_READY, SIFT_SDIM_ARR_FLAGS, SIFT_SMETA_DSETS, SIFT_SMETA_MULTI_TOPK,
};
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::chunk::tree_opt::sift_rs_f2b_ctree_read;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::delta::journal::verify_journal;
use crate::scope::store::over::core::CSiftMeasMask;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_PART_FLAG_SCOPE};
use sift_abi::{HostRel, PgBitmapset, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;
pub(crate) use sift_f2_scope_store::store_syn_rt_records::CScopeLayoutListCube;
use sift_f2_scope_store::store_syn_rt_records::{CScopeTopKDesc, SIFT_F25_SCOPE_SYNOPSIS};

use sift_f2_wire::synopses::{
    SIFT_SCOPE_LAYOUT_DIMS, SIFT_SCOPE_LAYOUT_ROLLUPS, SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS, SIFT_SCOPE_TOPK_RINGS_CAP,
    SIFT_SSYN_HAS_BASE_BINS, SIFT_SSYN_HAS_DSETS, SIFT_SSYN_HAS_EM_DAY_MASKS, SIFT_SSYN_HAS_ENTITY_MONTH,
    SiftScopeLayoutRollup,
};
use sift_pg_base::pg::mcxt::host_mcxt_delete;
const SIFT_META_TAIL_SYNOPSIS_MASK: u64 = (1u64 << 53) | (1u64 << 60) | (1u64 << 61);
pub(crate) use sift_pg_f2_storage::host::CScopeLayoutDim;
#[repr(C)]
pub(crate) struct CSiftF2ScopeLayout {
    pub summary_gen: u64,
    pub ring_cols: *mut sift_abi::PgBitmapset,
    pub topk: i32,
    pub member_col: i32,
    pub time_col: i32,
    pub has_entity_month: bool,
    pub has_em_day_masks: bool,
    pub has_dsets: bool,
    pub pad0: u8,
    pub nmeas: i32,
    pub meas_col: [i32; 128],
    pub meas_path: [i32; 128],
    pub meas_key: [[u8; 64]; 128],
    pub entity_month_pages: u32,
    pub float_meas: CSiftMeasMask,
    pub bin_meas: CSiftMeasMask,
    pub complete_map_meas: CSiftMeasMask,
    pub bin_cut: [[f64; 2]; 128],
    pub meas_scale: [u8; 128],
    pub ndims: i32,
    pub dims: [CScopeLayoutDim; SIFT_SCOPE_LAYOUT_DIMS],
    pub nrollups: i32,
    pub rollups: [SiftScopeLayoutRollup; SIFT_SCOPE_LAYOUT_ROLLUPS],
    pub nlist_cubes: u8,
    pub pad1: u8,
    pub list_cubes: [CScopeLayoutListCube; 4],
}
pub(crate) unsafe fn ctree_verify_part(
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL).is_null() {
            return verify_journal(rel, part);
        }
        let part_gen = (*part).hdr().part_gen;
        let mut m: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
        let opened = super::ctree_open_rt::open_summary_part(
            Some(rel),
            crate::scope::store::ctree_open_rt::SummaryPart::Borrowed(part),
            &mut m,
            0,
        )?;
        if !opened {
            return sift_pg_seg_corrupt(rel.as_ptr(), part_gen, c"The scope summary does not open.".as_ptr());
        }
        let r = &mut *m.chunk_reader.cast::<CScopeChunkReader>();
        r.verify = true;
        r.hot_hdr_raw = ptr::null_mut();
        for s in 0..(r.nlru as usize) {
            r.lru[s].used = 0;
        }
        for oc in &mut r.opt_cache {
            oc.checked = false;
        }
        let mut buf = vec![0u8; SIFT_SCOPE_CHUNK_BYTES];
        for off in (0..r.rawlen).step_by(SIFT_SCOPE_CHUNK_BYTES) {
            let st = sift_pg_base::pg::check_interrupts();
            if st.is_err() {
                let _ = sift_rs_f2a_scope_meta_close(&mut m);
                return st;
            }
            let n = (SIFT_SCOPE_CHUNK_BYTES as u64).min(r.rawlen - off);
            let st = sift_rs_f2b_ctree_read(r, off, &mut buf[..n as usize]);
            if st.is_err() {
                let _ = sift_rs_f2a_scope_meta_close(&mut m);
                return st;
            }
        }
        let verified =
            opt_stream_verify(m.dset_streams.get(), m.opt_dir.get(), SIFT_OPT_STREAM_MAGIC_DSET).and_then(|ok| {
                Ok(ok & opt_stream_verify(m.lazy_groups.get(), m.opt_dir.get(), SIFT_OPT_STREAM_MAGIC_GROUP)?)
            });
        if !matches!(verified, Ok(true)) {
            let _ = sift_rs_f2a_scope_meta_close(&mut m);
            verified?;
            return sift_pg_seg_corrupt(rel.as_ptr(), part_gen, c"Invalid scope optional stream directory.".as_ptr());
        }
        sift_rs_f2a_scope_meta_close(&mut m)
    }
}
pub(crate) unsafe fn syn_collect(
    index: Option<&HostRel>,
    ledger: Option<&SiftDerivedLedger>,
    raw: &mut CPlanSynopsisBuildRaw,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *raw = sift_pg_base::zero::FromZeros::new_zeroed();
        let Some(ledger) = ledger else {
            return Ok(());
        };
        if index.is_none() {
            return Ok(());
        }
        let (mut is_scope_am, mut minor, mut ext_ok, mut _f25) = (false, 0u16, false, false);
        sift_pg_col_meta_caps(
            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
            &mut is_scope_am,
            &mut minor,
            &mut ext_ok,
            &mut _f25,
        );
        if !is_scope_am || !ext_ok || minor < SIFT_F2_FMT_2_4 {
            return Ok(());
        }
        raw.eligible = true;
        sift_pg_base::guard::copy_opt(
            (&raw const ledger.header).cast::<u8>(),
            (&raw mut raw.link_hdr).cast::<u8>(),
            size_of::<sift_f2_wire::caps::SiftDerivedLinkHeader>(),
        );
        raw.covered_base_rows = ledger.header.total_linked_rows;
        raw.ready = ledger.header.derived_state == SIFT_DERIVED_READY;
        let mut root_rec = None;
        if raw.ready {
            for r in &ledger.records[..] {
                if r.link.src_gen == 1
                    && r.link.derived_gen != 0
                    && (u32::from(r.part.flags) & SIFT_PART_FLAG_SCOPE) != 0
                    && r.part.header_blk != INVALID_BLOCK_NUMBER
                {
                    root_rec = Some(r);
                    break;
                }
            }
        }
        let Some(root) = root_rec else {
            return Ok(());
        };
        let scratch = crate::f2::scope::store::common::mcxt_create_child(c"sift scope plan synopsis", true)?;
        let old_cx = sift_pg_base::pg::mcxt_current();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
        let mut meta = match super::dj_rt::open_desc_lazy(index, root.part.header_blk, root.part.part_gen) {
            Ok(m) => m,
            Err(e) => {
                drop(_mcxt);
                sift_pg_base::pg::mcxt::pg_mcxt_delete((scratch).cast());
                return Err(e);
            }
        };
        raw.has_root = true;
        raw.summary_gen = root.part.part_gen;
        raw.schema_hash = u64::from(meta.hdr.schema_hash);
        raw.total_granules = u64::from(meta.hdr.total_granules);
        raw.njournals = meta.hdr.njournals.min(3);
        sift_pg_base::guard::copy_opt(
            meta.hdr.stamps.as_ptr().cast::<u8>(),
            raw.stamps.as_mut_ptr().cast::<u8>(),
            size_of::<[sift_f2_wire::synopses::SiftScopeStampImage; 3]>(),
        );
        raw.topk = meta.hdr.topk;
        raw.time_leaf = meta.hdr.time_leaf;
        raw.has_entity_month = (meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && meta.entity_month.len() > 0;
        raw.has_em_day_masks = raw.has_entity_month && (meta.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
        raw.has_dsets = (meta.hdr.flags & SIFT_SMETA_DSETS) != 0;
        let map_meas_n = meta.map_meas.n;
        raw.has_map_meas = (meta.hdr.flags & SIFT_SMETA_MAP_MEAS) != 0 && map_meas_n > 0;
        raw.has_list_meas = (meta.hdr.flags & SIFT_SMETA_LIST_MEAS) != 0;
        raw.has_list_cube = (meta.hdr.flags & SIFT_SMETA_LIST_CUBE) != 0 && meta.list_cube.len() > 0;
        raw.has_base_bins = meta.has_base_bins;
        raw.clustered = (meta.hdr.flags & SIFT_SMETA_CLUSTERED) != 0;
        let bb = &*meta.base_bins.as_ptr().cast::<SiftScopeBaseBinsC>();
        let bins = bb.bin_meas.to_wire();
        let allowed = CSiftMeasMask::low_bits(SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS as u32);
        raw.base_bins_ok = !meta.has_base_bins || bins.andnot(allowed).is_empty();
        if meta.has_base_bins && raw.base_bins_ok {
            raw.base_bin_meas = bins.low32();
            for m in 0..SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS {
                if bins.test(m as u32) {
                    raw.base_bin_cut[m] = bb.bin_cut[m];
                }
            }
        }
        raw.nrings = if meta.hdr.time_leaf >= 0 { (meta.ntopk_rings.max(1)) as u8 } else { 0 };
        raw.ring_leaf = [-1, -1, -1];
        if (meta.hdr.flags & SIFT_SMETA_MULTI_TOPK) != 0 {
            let mut desc = CScopeTopKDesc::default();
            raw.multi_topk = true;
            sift_pg_base::guard::copy_opt(
                meta.hdr.reserved.as_ptr().cast::<u8>(),
                (&raw mut desc).cast::<u8>(),
                size_of::<CScopeTopKDesc>(),
            );
            let lim = usize::from(raw.nrings).min(usize::from(SIFT_SCOPE_TOPK_RINGS_CAP));
            for q in 1..lim {
                raw.ring_leaf[q - 1] = desc.extra_leaf[q - 1];
            }
        }
        raw.layout_ok = !raw.has_map_meas
            && !raw.has_list_cube
            && raw.base_bins_ok
            && usize::from(meta.ndims_meta) <= SIFT_SCOPE_LAYOUT_DIMS
            && usize::from(meta.nrollups_meta) <= SIFT_SCOPE_LAYOUT_ROLLUPS;
        if raw.layout_ok {
            raw.ndims = meta.ndims_meta as u8;
            for d in 0..usize::from(meta.ndims_meta) {
                if meta.dim_desc[d].kind == SIFT_SDIM_ARR_FLAGS || meta.dim_desc[d].leaf < 0 {
                    raw.layout_ok = false;
                    break;
                }
                raw.dim_leaf[d] = meta.dim_desc[d].leaf;
                raw.dim_kind[d] = meta.dim_desc[d].kind;
            }
        }
        if raw.layout_ok {
            raw.nrollups = meta.nrollups_meta;
            for r in 0..usize::from(meta.nrollups_meta) {
                raw.rollups[r].nd = meta.rollup_def[r].nd;
                let ncopy = raw.rollups[r].dim.len().min(meta.rollup_def[r].dim.len());
                raw.rollups[r].dim[..ncopy].copy_from_slice(&meta.rollup_def[r].dim[..ncopy]);
            }
        }
        let keys_res: Result<(), sift_host::SiftError> = (|| {
            if meta.hdr.nkeys > 0 {
                let bytes = (meta.hdr.nkeys as usize) * size_of::<CPlanSynopsisKeyRow>();
                let mut rows = ptr::null_mut();
                sift_pg_base::guard::call_host(|err| {
                    rows = sift_host_alloc(old_cx, ptr::null_mut(), bytes, 0, false, err).cast::<CPlanSynopsisKeyRow>();
                    if rows.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
                })?;
                let mut cnt = 0u32;
                for i in 0..meta.hdr.nkeys {
                    let rbuf = root_at(&*(&raw const meta), i)?;
                    *rows.add(cnt as usize) = CPlanSynopsisKeyRow {
                        scope_key: rbuf.scope_key,
                        row_count: rbuf.row_count,
                        granule_count: rbuf.l1_count,
                        member_count: rbuf.member_count,
                        time_min: rbuf.time_min,
                        time_max: rbuf.time_max,
                    };
                    cnt += 1;
                }
                raw.keys_ptr = rows;
                raw.nkeys = cnt;
            }
            Ok(())
        })();
        let close_res = sift_rs_f2a_scope_meta_close(&mut meta);
        drop(_mcxt);
        let del_res = host_mcxt_delete(scratch);
        keys_res?;
        close_res?;
        del_res
    }
}
pub(crate) unsafe fn syn_apply(
    page: &mut [u8; sift_f2_wire::page::BLCKSZ],
    syn: &CScopePlanSynopsis,
    syn_bytes: usize,
    has_syn: bool,
    crc_off: usize,
    crc_from: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let page = page.as_mut_ptr();
        if !has_syn {
            return {
                sift_pg_col_meta_tail_apply(
                    page,
                    SIFT_F25_SCOPE_SYNOPSIS,
                    SIFT_META_TAIL_SYNOPSIS_MASK,
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )
            };
        }
        let (m, mut out) = (&*sift_pg_page_col_meta(page.cast_const().cast()), *syn);
        out.hdr.derived_link_gen = m.derived_link_gen;
        out.hdr.derived_link_blk = m.derived_link_blk;
        out.hdr.nderived_links = m.nderived_links;
        out.hdr.covered_base_rows = m.total_rows;
        {
            sift_pg_col_meta_tail_apply(
                page,
                SIFT_F25_SCOPE_SYNOPSIS,
                SIFT_META_TAIL_SYNOPSIS_MASK,
                (&raw mut out).cast(),
                syn_bytes,
                crc_off,
                crc_from,
            )
        }
    }
}
pub(crate) fn syn_links_match(meta: &SiftColMetaPageData, link_gen: u64, link_blk: u32, nlinks: u32) -> bool {
    let m = meta;
    link_gen == m.derived_link_gen && link_blk == m.derived_link_blk && nlinks == m.nderived_links
}
pub(crate) fn syn_fill_layout_apply(
    rel: &HostRel,
    store: &CF2Store,
    time_leaf: i32,
    syn: &CScopePlanSynopsis,
    out: &mut StoredLayout,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut loc = CRelFileLocator::default();
        let (mut shash, mut thash, mut is_tbl, mut ncols) = (0u64, 0u32, false, 0i32);
        let mut cols_ptr = ptr::null();
        sift_pg_rel_and_store_meta(
            rel,
            ptr::from_ref(store).cast(),
            &mut loc,
            &mut shash,
            &mut thash,
            &mut is_tbl,
            &mut ncols,
            &mut cols_ptr,
        );
        let layout = &mut *ptr::from_mut(&mut out.dims).cast::<CSiftF2ScopeLayout>();
        if syn.hdr.link_hdr.base_relnumber != loc.rel_number
            || syn.hdr.link_hdr.base_spc_oid != loc.spc_oid
            || u64::from(syn.hdr.link_hdr.base_schema_hash) != shash
            || (is_tbl && syn.hdr.schema_hash != u64::from(thash))
        {
            return Ok(false);
        }
        layout.has_entity_month = (syn.hdr.flags & SIFT_SSYN_HAS_ENTITY_MONTH) != 0;
        layout.has_em_day_masks = (syn.hdr.flags & SIFT_SSYN_HAS_EM_DAY_MASKS) != 0;
        layout.has_dsets = (syn.hdr.flags & SIFT_SSYN_HAS_DSETS) != 0;
        layout.ndims = i32::from(syn.hdr.ndims);
        let cols = sift_pg_base::guard::opt_slice(cols_ptr, ncols.max(0) as usize);
        for d in 0..usize::from(syn.hdr.ndims) {
            let leaf = i32::from(syn.hdr.dim_leaf[d]);
            if leaf < 0 || leaf >= ncols {
                return Ok(false);
            }
            let col = &cols[leaf as usize];
            let ld = &mut layout.dims[d];
            *ld = CScopeLayoutDim {
                col: i32::from(col.attno),
                path: if (!col.path.is_null() && { *col.path != 0 }) || col.parent >= 0 { leaf + 1 } else { 0 },
                kind: syn.hdr.dim_kind[d],
                nflags: 0,
                flags: [[0; 64]; 3],
            };
        }
        layout.nrollups = i32::from(syn.hdr.nrollups);
        for r in 0..usize::from(syn.hdr.nrollups) {
            layout.rollups[r] = syn.hdr.rollups[r];
        }
        out.summary_gen = syn.hdr.summary_gen;
        out.topk = i32::from(syn.hdr.topk);
        let add_ring = |rings: &mut *mut PgBitmapset, lf: i32| -> Result<(), sift_host::SiftError> {
            let attno = i32::from(cols[lf as usize].attno);
            sift_pg_bms_add_member((*rings).cast(), attno, ptr::from_mut(rings).cast())
        };
        if syn.hdr.nrings > 0 && time_leaf >= 0 && time_leaf < ncols {
            add_ring(&mut out.rings, time_leaf)?;
        }
        let lim = usize::from(syn.hdr.nrings).min(usize::from(SIFT_SCOPE_TOPK_RINGS_CAP));
        for q in 1..lim {
            let lf = i32::from(syn.hdr.ring_leaf[q - 1]);
            if lf >= 0 && lf < ncols {
                add_ring(&mut out.rings, lf)?;
            }
        }
        layout.ring_cols = out.rings;
        if (syn.hdr.flags & SIFT_SSYN_HAS_BASE_BINS) != 0 {
            out.has_base_bins = true;
            let bins = CSiftMeasMask::from_u32(syn.hdr.base_bin_meas);
            out.base_bins.bin_meas.w = bins.w;
            for m in 0..SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS {
                if bins.test(m as u32) {
                    out.base_bins.bin_cut[m] = syn.hdr.base_bin_cut[m];
                }
            }
        }
        Ok(true)
    }
}
