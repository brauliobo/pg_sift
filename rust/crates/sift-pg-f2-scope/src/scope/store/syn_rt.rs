use super::pack_open::sift_rs_f2b_scope_open_part;
use super::pg_leaf::{
    PartHdrPrefix, SiftPgColMetaTailApplyArgs, SiftPgRelAndStoreMetaArgs, sift_host_pg_mcxt_delete,
    sift_pg_bms_add_member, sift_pg_col_meta_caps, sift_pg_col_meta_tail_apply,
    sift_pg_mcxt_switch, sift_pg_page_col_meta, sift_pg_part_section, sift_pg_rel_and_store_meta,
    sift_pg_seg_corrupt,
};
use super::plan_synopsis::{CPlanSynopsisBuildRaw, CPlanSynopsisKeyRow, CScopePlanSynopsis};
use super::{INVALID_BLOCK_NUMBER, SIFT_SCOPE_CHUNK_BYTES};
use crate::c::{sift_host_alloc, sift_host_check_interrupts};
use crate::f2::consts::{
    SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP, SIFT_SMETA_CLUSTERED,
    SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_LIST_CUBE, SIFT_SMETA_LIST_MEAS,
    SIFT_SMETA_MAP_MEAS,
};
use crate::f2::cube::abi::{
    SiftScopeBaseBinsC, SiftScopeL2RootC, SiftScopeMetaC, sift_f2a_scope_root_at,
};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::opt_stream::sift_rs_f2a_opt_stream_verify;
use crate::f2::preagg::derived::abi::SiftDerivedLedger;
use crate::f2::scope::common::{
    SEC_SCOPE_DELTA_JOURNAL, SIFT_DERIVED_READY, SIFT_SDIM_ARR_FLAGS, SIFT_SMETA_DSETS,
    SIFT_SMETA_MULTI_TOPK,
};
use crate::scope::store::chunk::tree_opt::sift_rs_f2b_ctree_read;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::delta::journal::sift_rs_f2b_dj_verify;
use crate::scope::store::over::core::CSiftMeasMask;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_PART_FLAG_SCOPE};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::page::crc32c;
use sift_f2_wire::synopses::{
    SIFT_SCOPE_LAYOUT_DIMS, SIFT_SCOPE_LAYOUT_ROLLUPS, SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS,
    SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SSYN_HAS_BASE_BINS, SIFT_SSYN_HAS_DSETS,
    SIFT_SSYN_HAS_EM_DAY_MASKS, SIFT_SSYN_HAS_ENTITY_MONTH, SiftScopeLayoutRollup,
    SiftScopePlanSynopsisHdr,
};
const SIFT_F25_SCOPE_SYNOPSIS: u64 = 1u64 << 61;
const SIFT_META_TAIL_SYNOPSIS_MASK: u64 = (1u64 << 53) | (1u64 << 60) | (1u64 << 61);
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CScopeTopKDesc {
    ntopk_rings: u8,
    nulls_last_mask: u8,
    extra_leaf: [i16; 3],
}
pub(crate) use sift_pg_f2_storage::host::CScopeLayoutDim;
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CScopeLayoutListCube {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: u8,
    pub pad: u8,
    pub str_leaf: [u16; 3],
    pub val_leaf: [u16; 2],
    pub val_is_float: [u8; 2],
}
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
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL).is_null() {
            return sift_pg_base::guard::run_ffi(err, || sift_rs_f2b_dj_verify(rel, part));
        }
        let part_gen = { (*part.cast::<PartHdrPrefix>()).part_gen };
        let mut m: SiftScopeMetaC = { core::mem::zeroed() };
        let mut opened = false;
        crate::try_status!({
            sift_pg_base::guard::run_ffi(err, || {
                sift_rs_f2b_scope_open_part(rel, part, (&raw mut m).cast(), 0, &mut opened)
            })
        });
        if !opened {
            return {
                sift_pg_seg_corrupt(
                    rel,
                    part_gen,
                    c"The scope summary does not open.".as_ptr(),
                    err,
                )
            };
        }
        let r = { &mut *m.chunk_reader.cast::<CScopeChunkReader>() };
        r.verify = true;
        r.hot_hdr_raw = ptr::null_mut();
        for s in 0..(r.nlru as usize) {
            r.lru[s].used = 0;
        }
        for oc in &mut r.opt_cache {
            oc.checked = false;
        }
        let mut buf = vec![0u8; SIFT_SCOPE_CHUNK_BYTES];
        let mut off = 0u64;
        while off < r.rawlen {
            let st = { sift_host_check_interrupts(err) };
            if st != SiftStatus::Ok {
                let _ = { sift_rs_f2a_scope_meta_close(&mut m, err) };
                return st;
            }
            let n = (SIFT_SCOPE_CHUNK_BYTES as u64).min(r.rawlen - off);
            let st = {
                sift_pg_base::guard::run_ffi(err, || {
                    sift_rs_f2b_ctree_read(r, off, n, buf.as_mut_ptr().cast())
                })
            };
            if st != SiftStatus::Ok {
                let _ = { sift_rs_f2a_scope_meta_close(&mut m, err) };
                return st;
            }
            off += SIFT_SCOPE_CHUNK_BYTES as u64;
        }
        let (mut ok_dset, mut ok_grp) = (false, false);
        let (st1, st2) = if m.opt_dir.len > 0 {
            let s1 = {
                super::pg_leaf::sift_pg_opt_stream_verify_v2(
                    &m.dset_streams,
                    &m.opt_dir,
                    SIFT_OPT_STREAM_MAGIC_DSET,
                    &mut ok_dset,
                    err,
                )
            };
            let s2 = if s1 == SiftStatus::Ok {
                {
                    super::pg_leaf::sift_pg_opt_stream_verify_v2(
                        &m.lazy_groups,
                        &m.opt_dir,
                        SIFT_OPT_STREAM_MAGIC_GROUP,
                        &mut ok_grp,
                        err,
                    )
                }
            } else {
                s1
            };
            (s1, s2)
        } else {
            let s1 = {
                sift_rs_f2a_opt_stream_verify(
                    &m.dset_streams,
                    SIFT_OPT_STREAM_MAGIC_DSET,
                    &mut ok_dset,
                    err,
                )
            };
            let s2 = if s1 == SiftStatus::Ok {
                {
                    sift_rs_f2a_opt_stream_verify(
                        &m.lazy_groups,
                        SIFT_OPT_STREAM_MAGIC_GROUP,
                        &mut ok_grp,
                        err,
                    )
                }
            } else {
                s1
            };
            (s1, s2)
        };
        if st1 != SiftStatus::Ok || st2 != SiftStatus::Ok {
            let _ = { sift_rs_f2a_scope_meta_close(&mut m, err) };
            return if st1 != SiftStatus::Ok { st1 } else { st2 };
        }
        if !ok_dset || !ok_grp {
            let _ = { sift_rs_f2a_scope_meta_close(&mut m, err) };
            return {
                sift_pg_seg_corrupt(
                    rel,
                    part_gen,
                    c"Invalid scope optional stream directory.".as_ptr(),
                    err,
                )
            };
        }
        sift_rs_f2a_scope_meta_close(&mut m, err)
    }
}
pub(crate) unsafe fn syn_collect(
    index: *mut HostRel,
    ledger_ptr: *const SiftDerivedLedger,
    raw_out: *mut CPlanSynopsisBuildRaw,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            ptr::write_bytes(raw_out, 0, 1)
        };
        if index.is_null() || ledger_ptr.is_null() {
            return SiftStatus::Ok;
        }
        let (mut is_scope_am, mut minor, mut ext_ok, mut _f25) = (false, 0u16, false, false);
        {
            sift_pg_col_meta_caps(index, &mut is_scope_am, &mut minor, &mut ext_ok, &mut _f25)
        };
        if !is_scope_am || !ext_ok || minor < SIFT_F2_FMT_2_4 {
            return SiftStatus::Ok;
        }
        let (ledger, raw) = { (&*ledger_ptr, &mut *raw_out) };
        raw.eligible = true;
        {
            ptr::copy_nonoverlapping(
                (&raw const ledger.header).cast::<u8>(),
                (&raw mut raw.link_hdr).cast::<u8>(),
                size_of::<sift_f2_wire::caps::SiftDerivedLinkHeader>(),
            );
        }
        raw.covered_base_rows = ledger.header.total_linked_rows;
        raw.ready = ledger.header.derived_state == SIFT_DERIVED_READY;
        let mut root_rec = None;
        if raw.ready && !ledger.records.is_null() && ledger.n > 0 {
            let recs = { slice::from_raw_parts(ledger.records, ledger.n as usize) };
            for r in recs {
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
            return SiftStatus::Ok;
        };
        let scratch = match {
            crate::f2::scope::store::common::mcxt_create_child(
                c"sift scope plan synopsis",
                true,
                err,
            )
        } {
            Ok(c) => c,
            Err(st) => return st,
        };
        let old_cx = { sift_pg_mcxt_switch(scratch) };
        let mut meta = match {
            super::dj_rt::open_desc_lazy(index, root.part.header_blk, root.part.part_gen, err)
        } {
            Ok(m) => m,
            Err(st) => {
                let _ = { sift_pg_mcxt_switch(old_cx) };
                let _ = { sift_host_pg_mcxt_delete(scratch, err) };
                return st;
            }
        };
        raw.has_root = true;
        raw.summary_gen = root.part.part_gen;
        raw.schema_hash = u64::from(meta.hdr.schema_hash);
        raw.total_granules = u64::from(meta.hdr.total_granules);
        raw.njournals = meta.hdr.njournals.min(3);
        {
            ptr::copy_nonoverlapping(
                meta.hdr.stamps.as_ptr().cast::<u8>(),
                raw.stamps.as_mut_ptr().cast::<u8>(),
                size_of::<[sift_f2_wire::synopses::SiftScopeStampImage; 3]>(),
            );
        }
        raw.topk = meta.hdr.topk;
        raw.time_leaf = meta.hdr.time_leaf;
        raw.has_entity_month =
            (meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && meta.entity_month.len > 0;
        raw.has_em_day_masks =
            raw.has_entity_month && (meta.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
        raw.has_dsets = (meta.hdr.flags & SIFT_SMETA_DSETS) != 0;
        let map_meas_n = (meta.map_meas[0] & 0xffff) as u16;
        raw.has_map_meas = (meta.hdr.flags & SIFT_SMETA_MAP_MEAS) != 0 && map_meas_n > 0;
        raw.has_list_meas = (meta.hdr.flags & SIFT_SMETA_LIST_MEAS) != 0;
        raw.has_list_cube = (meta.hdr.flags & SIFT_SMETA_LIST_CUBE) != 0 && meta.list_cube.len > 0;
        raw.has_base_bins = meta.has_base_bins;
        raw.clustered = (meta.hdr.flags & SIFT_SMETA_CLUSTERED) != 0;
        let bb = { &*meta.base_bins.as_ptr().cast::<SiftScopeBaseBinsC>() };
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
        raw.nrings = if meta.hdr.time_leaf >= 0 {
            (meta.ntopk_rings.max(1)) as u8
        } else {
            0
        };
        raw.ring_leaf = [-1, -1, -1];
        if (meta.hdr.flags & SIFT_SMETA_MULTI_TOPK) != 0 {
            let mut desc = CScopeTopKDesc::default();
            raw.multi_topk = true;
            {
                ptr::copy_nonoverlapping(
                    meta.hdr.reserved.as_ptr().cast::<u8>(),
                    (&raw mut desc).cast::<u8>(),
                    size_of::<CScopeTopKDesc>(),
                );
            }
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
        if meta.hdr.nkeys > 0 {
            let bytes = (meta.hdr.nkeys as usize) * size_of::<CPlanSynopsisKeyRow>();
            let rows = { sift_host_alloc(old_cx, ptr::null_mut(), bytes, 0, false, err) }
                .cast::<CPlanSynopsisKeyRow>();
            if rows.is_null() {
                let _ = { sift_rs_f2a_scope_meta_close(&mut meta, err) };
                let _ = { sift_pg_mcxt_switch(old_cx) };
                let _ = { sift_host_pg_mcxt_delete(scratch, err) };
                return SiftStatus::ErrOom;
            }
            let mut cnt = 0u32;
            for i in 0..meta.hdr.nkeys {
                let mut rbuf = SiftScopeL2RootC::default();
                let st_r = { sift_f2a_scope_root_at((&raw const meta), i, &mut rbuf, err) };
                if st_r != SiftStatus::Ok {
                    let _ = { sift_rs_f2a_scope_meta_close(&mut meta, err) };
                    let _ = { sift_pg_mcxt_switch(old_cx) };
                    let _ = { sift_host_pg_mcxt_delete(scratch, err) };
                    return st_r;
                }
                {
                    *rows.add(cnt as usize) = CPlanSynopsisKeyRow {
                        scope_key: rbuf.scope_key,
                        row_count: rbuf.row_count,
                        granule_count: rbuf.l1_count,
                        member_count: rbuf.member_count,
                        time_min: rbuf.time_min,
                        time_max: rbuf.time_max,
                    };
                }
                cnt += 1;
            }
            raw.keys_ptr = rows;
            raw.nkeys = cnt;
        }
        let st_close = { sift_rs_f2a_scope_meta_close(&mut meta, err) };
        let _ = { sift_pg_mcxt_switch(old_cx) };
        let st_del = { sift_host_pg_mcxt_delete(scratch, err) };
        if st_close != SiftStatus::Ok {
            st_close
        } else {
            st_del
        }
    }
}
pub(crate) unsafe fn syn_apply(
    page: *mut u8,
    syn: *const CScopePlanSynopsis,
    syn_bytes: usize,
    has_syn: bool,
    crc_off: usize,
    crc_from: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !has_syn {
            return {
                sift_pg_col_meta_tail_apply(SiftPgColMetaTailApplyArgs {
                    page,
                    compat_bit: SIFT_F25_SCOPE_SYNOPSIS,
                    mask: SIFT_META_TAIL_SYNOPSIS_MASK,
                    data: ptr::null_mut(),
                    len: 0,
                    crc_off: 0,
                    crc_from: 0,
                    err,
                })
            };
        }
        let (m, mut out) = { (&*sift_pg_page_col_meta(page.cast_const().cast()), *syn) };
        out.hdr.derived_link_gen = m.derived_link_gen;
        out.hdr.derived_link_blk = m.derived_link_blk;
        out.hdr.nderived_links = m.nderived_links;
        out.hdr.covered_base_rows = m.total_rows;
        {
            sift_pg_col_meta_tail_apply(SiftPgColMetaTailApplyArgs {
                page,
                compat_bit: SIFT_F25_SCOPE_SYNOPSIS,
                mask: SIFT_META_TAIL_SYNOPSIS_MASK,
                data: (&raw mut out).cast(),
                len: syn_bytes,
                crc_off,
                crc_from,
                err,
            })
        }
    }
}
pub(crate) unsafe fn syn_links_match(
    meta: *const SiftColMetaPageData,
    link_gen: u64,
    link_blk: u32,
    nlinks: u32,
) -> bool {
    let m = unsafe { &*meta };
    link_gen == m.derived_link_gen && link_blk == m.derived_link_blk && nlinks == m.nderived_links
}
pub(crate) unsafe fn syn_crc_ok(
    tail: *const c_void,
    tail_len: usize,
    crc_from: usize,
    crc: u32,
) -> bool {
    if tail_len < crc_from {
        return false;
    }
    let bytes =
        unsafe { slice::from_raw_parts(tail.cast::<u8>().add(crc_from), tail_len - crc_from) };
    crc32c(bytes) == crc
}
pub(crate) unsafe fn syn_tail_check(
    meta: *const c_void,
    tail: *const c_void,
    tail_len: usize,
    hdr_size: usize,
    hdr_out: *mut SiftScopePlanSynopsisHdr,
) -> bool {
    unsafe {
        crate::host::sift_col_meta_tail_check_hdr(
            meta.cast(),
            SIFT_F25_SCOPE_SYNOPSIS,
            tail.cast(),
            tail_len,
            hdr_size,
            (hdr_out.cast::<c_void>()).cast(),
        )
    }
}
pub(crate) struct SynFillLayoutApplyArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) rel: *mut HostRel,
    pub(crate) _owner: *mut c_void,
    pub(crate) store: *const sift_abi::handles::SiftF2Store,
    pub(crate) time_leaf: i32,
    pub(crate) syn_ptr: *const CScopePlanSynopsis,
    pub(crate) dims_layout_ptr: *mut CSiftF2ScopeLayout,
    pub(crate) has_base_bins: &'a0 mut bool,
    pub(crate) base_bins_ptr: *mut SiftScopeBaseBinsC,
    pub(crate) summary_gen: &'a1 mut u64,
    pub(crate) topk: &'a2 mut i32,
    pub(crate) rings: &'a3 mut *mut c_void,
    pub(crate) ok_out: *mut bool,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
pub(crate) unsafe fn syn_fill_layout_apply(
    SynFillLayoutApplyArgs {
        rel,
        _owner,
        store,
        time_leaf,
        syn_ptr,
        dims_layout_ptr,
        has_base_bins,
        base_bins_ptr,
        summary_gen,
        topk,
        rings,
        ok_out,
        err,
    }: SynFillLayoutApplyArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        {
            *ok_out = false
        };
        let mut loc = CRelFileLocator::default();
        let (mut shash, mut thash, mut is_tbl, mut ncols) = (0u64, 0u32, false, 0i32);
        let mut cols_ptr = ptr::null();
        {
            sift_pg_rel_and_store_meta(SiftPgRelAndStoreMetaArgs {
                rel,
                store: store.cast(),
                loc_out: &mut loc,
                schema_hash_out: &mut shash,
                tbl_schema_hash_out: &mut thash,
                is_table_out: &mut is_tbl,
                ncols_out: &mut ncols,
                cols_out: &mut cols_ptr,
            });
        }
        let (syn, layout) = { (&*syn_ptr, &mut *dims_layout_ptr) };
        if syn.hdr.link_hdr.base_relnumber != loc.rel_number
            || syn.hdr.link_hdr.base_spc_oid != loc.spc_oid
            || u64::from(syn.hdr.link_hdr.base_schema_hash) != shash
            || (is_tbl && syn.hdr.schema_hash != u64::from(thash))
        {
            return SiftStatus::Ok;
        }
        layout.has_entity_month = (syn.hdr.flags & SIFT_SSYN_HAS_ENTITY_MONTH) != 0;
        layout.has_em_day_masks = (syn.hdr.flags & SIFT_SSYN_HAS_EM_DAY_MASKS) != 0;
        layout.has_dsets = (syn.hdr.flags & SIFT_SSYN_HAS_DSETS) != 0;
        layout.ndims = i32::from(syn.hdr.ndims);
        let cols = { slice::from_raw_parts(cols_ptr, ncols.max(0) as usize) };
        for d in 0..usize::from(syn.hdr.ndims) {
            let leaf = i32::from(syn.hdr.dim_leaf[d]);
            if leaf < 0 || leaf >= ncols {
                return SiftStatus::Ok;
            }
            let col = &cols[leaf as usize];
            let ld = &mut layout.dims[d];
            *ld = CScopeLayoutDim {
                col: i32::from(col.attno),
                path: if (!col.path.is_null() && { *col.path != 0 }) || col.parent >= 0 {
                    leaf + 1
                } else {
                    0
                },
                kind: syn.hdr.dim_kind[d],
                nflags: 0,
                flags: [[0; 64]; 3],
            };
        }
        layout.nrollups = i32::from(syn.hdr.nrollups);
        for r in 0..usize::from(syn.hdr.nrollups) {
            layout.rollups[r] = syn.hdr.rollups[r];
        }
        {
            *summary_gen = syn.hdr.summary_gen;
            *topk = i32::from(syn.hdr.topk);
        }
        if syn.hdr.nrings > 0 && time_leaf >= 0 && time_leaf < ncols {
            let attno = i32::from(cols[time_leaf as usize].attno);
            crate::try_status!({ sift_pg_bms_add_member((*rings).cast(), attno, rings, err) });
        }
        let lim = usize::from(syn.hdr.nrings).min(usize::from(SIFT_SCOPE_TOPK_RINGS_CAP));
        for q in 1..lim {
            let lf = i32::from(syn.hdr.ring_leaf[q - 1]);
            if lf >= 0 && lf < ncols {
                let attno = i32::from(cols[lf as usize].attno);
                crate::try_status!({ sift_pg_bms_add_member((*rings).cast(), attno, rings, err) });
            }
        }
        {
            layout.ring_cols = (*rings).cast();
            if (syn.hdr.flags & SIFT_SSYN_HAS_BASE_BINS) != 0 {
                *has_base_bins = true;
                let bb = &mut *base_bins_ptr;
                let bins = CSiftMeasMask::from_u32(syn.hdr.base_bin_meas);
                bb.bin_meas.w = bins.w;
                for m in 0..SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS {
                    if bins.test(m as u32) {
                        bb.bin_cut[m] = syn.hdr.base_bin_cut[m];
                    }
                }
            }
            *ok_out = true;
        }
        SiftStatus::Ok
    }
}
