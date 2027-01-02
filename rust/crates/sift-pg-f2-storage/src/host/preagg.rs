use super::*;
use core::ptr::NonNull;
use sift_abi::handles::{SiftBlockSort, SiftF2Store, SiftProjPartSpec};
use sift_host::SiftError;
/// What a derived index keeps outside its meta page.
#[derive(Debug)]
pub enum DerivedEntry<'a> {
    DirectoryPage(u32),
    /// A payload part. Each one comes once, however many records link to it.
    Payload {
        part_id: u32,
        part: &'a crate::f2::storage::abi::SiftPartDesc,
    },
}
#[derive(Debug)]
pub struct PreaggHost {
    pub visit_derived: sift_pg_base::host_type!(rs_safe, (&sift_abi::HostRel, &sift_f2_manifest::wire::SiftColMetaPageData, &mut dyn FnMut(DerivedEntry<'_>) -> Result<(), SiftError>), Result<(), SiftError>),
    pub count_derived_payloads: sift_pg_base::host_type!(rs_safe, (&sift_abi::HostRel), Result<c_int, SiftError>),
    pub read_ready_ledger: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, *const CDerivedBase, &mut SiftDerivedLedger, bool), Result<bool, SiftError>),
    pub sift_preagg_gran_read: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut sift_abi::HostRel,
            *const crate::f2::storage::preagg::v2_wire::CPreaggPart,
            c_int,
            u32,
            *mut crate::f2::storage::preagg::v2_wire::CPreaggGran
        ),
        ()
    ),
    pub sift_preagg_part_open: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostRel, *const sift_pg_col::host::types::CSiftPart),
        *mut crate::f2::storage::preagg::v2_wire::CPreaggPart
    ),
    pub sift_preagg_v2_add_granule: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut crate::f2::storage::preagg::v2_stage::CPreaggBuild,
            u32,
            *const SiftColIn,
            c_int,
            *const *const SiftDictEnc,
            u64
        ),
        bool
    ),
    pub sift_preagg_v2_finish_ng: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut crate::f2::storage::preagg::v2_stage::CPreaggBuild, u32, *mut u64),
        *mut c_void
    ),
    pub sift_preagg_v2_grow:
        sift_pg_base::host_type!(rs_unsafe, (*mut crate::f2::storage::preagg::v2_stage::CPreaggBuild, u32), ()),
    pub sift_preagg_cell_merge: sift_pg_base::host_type!(
        rs_unsafe,
        (*const crate::f2::storage::preagg::types::SiftPreaggCubeDesc, *mut c_void, *const c_void),
        bool
    ),
    pub sift_preagg_v2_begin: sift_pg_base::host_type!(
        c_safe,
        (&SiftPreaggPlan, u32, Option<&mut crate::f2::storage::preagg::v2_stage::CPreaggBudget>),
        *mut crate::f2::storage::preagg::v2_stage::CPreaggBuild
    ),
    pub sift_preagg_v2_cube_granule: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
            *const SiftPreaggSketchSpec,
            *const SiftColIn,
            c_int,
            c_int,
            *const *const SiftDictEnc,
            *const bool,
            *const SiftPreaggPlan,
            *mut crate::f2::storage::preagg::v2_stage::CPreaggBudget,
            *mut crate::f2::storage::abi::SiftPartBuf,
            *mut crate::f2::storage::abi::SiftPartBuf,
            *mut u32,
            *mut u8
        ),
        bool
    ),
    pub f2c_phase_visit: sift_pg_base::host_type!(rs_safe, (c_int), ()),
    pub format_24_ext_write_allowed: sift_pg_base::host_type!(rs_safe, (), bool),
    pub sift_manifest_read_parts: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostRel, *const sift_abi::handles::SiftPartitionEntry, *mut core::ffi::c_int),
        *mut core::ffi::c_void
    ),
    pub sift_preagg_cube_declared: sift_pg_base::host_type!(
        c_safe,
        (Option<&SiftPreaggDecl>, &crate::f2::storage::preagg::types::SiftPreaggCubeDesc),
        bool
    ),
    pub sift_preagg_decl_dim: sift_pg_base::host_type!(rs_unsafe, (*const SiftPreaggDecl, c_int), bool),
    pub sift_preagg_decl_distinct: sift_pg_base::host_type!(c_safe, (Option<&SiftPreaggDecl>, c_int), bool),
    pub sift_progress_build_reused: sift_pg_base::host_type!(rs_safe, (u64, u64), ()),
    pub sift_derived_sort_put: sift_pg_base::host_type!(rs_unsafe, (NonNull<SiftBlockSort>, &SiftDerivedRecord), Result<(), SiftError>),
    pub sift_preagg_distinct_unpack: sift_pg_base::host_type!(
        c_unsafe,
        (*const crate::f2::storage::preagg::types::SiftPreaggDistRef, *const u8, *mut i64, *mut u32, u32),
        u32
    ),
    pub sift_preagg_distinct_remap: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut crate::f2::storage::abi::SiftPartBuf,
            *const crate::f2::storage::preagg::types::SiftPreaggDistRef,
            *const u8,
            *const SiftDictEnc
        ),
        crate::f2::storage::preagg::types::SiftPreaggDistRef
    ),
    pub sift_pag_plan_derived: sift_pg_base::host_type!(
        rs_unsafe,
        (*const SiftRows, *const *const SiftDictEnc, *mut SiftPreaggPlan, c_int, c_int, c_int, *const c_int, *const u8),
        bool
    ),
    pub pg_memctx_switch: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostMemCtx), *mut sift_abi::HostMemCtx),
    pub sift_derived_cache_close: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostLookupCache, c_int), ()),
    pub sift_derived_cache_entity:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostLookupCache, i64, *mut *const c_void), bool),
    pub sift_derived_cache_prefetch_entities: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostLookupCache, *const c_void, *const c_void, c_int, *const bool, *mut sift_abi::HostMemCtx),
        ()
    ),
    pub sift_gran_deps_add_fk: sift_pg_base::host_type!(c_safe, (&mut SiftGranDepsBuf, i64), ()),
    pub sift_gran_deps_add_map: sift_pg_base::host_type!(c_safe, (&mut SiftGranDepsBuf, i64), ()),
    pub sift_gran_deps_finish: sift_pg_base::host_type!(c_safe, (&mut SiftGranDepsBuf, &mut SiftDerivedGranDeps), u64),
    pub sift_lookup_spec_sig: sift_pg_base::host_type!(rs_safe, (i16, i16, i16), u32),
    pub sift_map_key_hash:
        sift_pg_base::host_type!(rs_unsafe, (u32, *const c_char, u32, *const c_char, u32, *const c_char, u32), u64),
    pub sift_derived_list_dirty_view: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostLookupCache, *const crate::f2::storage::lookup::raw_map::CDerivedListHdr),
        *const SiftLookupDirtyView
    ),
    pub sift_derived_list_mvcc_ok: sift_pg_base::host_type!(c_safe, (&SiftDerivedListPart, &sift_abi::HostSnap), bool),
    pub sift_derived_list_prepare: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel),
        crate::f2::storage::lookup::route::CDerivedListBuildView
    ),
    pub sift_derived_list_unlock: sift_pg_base::host_type!(c_safe, (&SiftDerivedListPart), ()),
    pub sift_derived_list_view_end:
        sift_pg_base::host_type!(c_safe, (Option<&mut crate::f2::storage::lookup::route::CDerivedListBuildView>), ()),
    pub sift_host_lookup_base_part_pruned: sift_pg_base::host_type!(
        rs_unsafe,
        (*const c_void, *const crate::f2::storage::abi::SiftPartDesc, u32, c_int, *const SiftLookupDirtyView),
        bool
    ),
    pub sift_host_lookup_begin_open: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *const c_void,
            c_int,
            *mut crate::f2::storage::lookup::route::CDerivedListBuildView,
            *mut sift_abi::HostMemCtx,
            *mut bool,
            *mut *const c_void
        ),
        *mut sift_abi::HostLookupCache
    ),
    pub sift_host_lookup_cache_meta: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostLookupCache, *mut crate::f2::storage::lookup::build_read::CLookupCacheMeta),
        ()
    ),
    pub sift_host_lookup_cache_reset_scratch: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostLookupCache), ()),
    pub sift_host_lookup_schema_date_col:
        sift_pg_base::host_type!(rs_unsafe, (*const c_void, c_int, *const SiftColIn), c_int),
    pub sift_host_lookup_spec_cache: sift_pg_base::host_type!(
        rs_unsafe,
        (*const sift_abi::handles::SiftAggSpec, *mut crate::f2::storage::lookup::route::CDerivedListBuildView),
        *mut sift_abi::HostLookupCache
    ),
    pub sift_host_lookup_spec_dirty_view: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *const sift_abi::handles::SiftAggSpec,
            *const crate::f2::storage::lookup::route::CDerivedListBuildView,
            *const crate::f2::storage::lookup::raw_map::CDerivedListHdr,
            *mut c_int,
            *mut sift_abi::HostMemCtx
        ),
        *const SiftLookupDirtyView
    ),
    pub sift_lookup_deps_note_written: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, bool), ()),
    pub sift_lookup_granule_current_rdep:
        sift_pg_base::host_type!(c_safe, (&SiftDerivedListPart, u32, &sift_abi::HostLookupCache), bool),
    pub sift_lookup_rdep_dirty_granules: sift_pg_base::host_type!(
        rs_unsafe,
        (&SiftDerivedListPart, u32, *const SiftLookupDirtyView, &mut [u8]),
        Option<u32>
    ),
    pub sift_derived_list_close: sift_pg_base::host_type!(c_safe, (&mut SiftDerivedListPart), ()),
    pub sift_derived_list_granule_dependent: sift_pg_base::host_type!(rs_unsafe, (&SiftDerivedListPart, u32), bool),
    pub sift_derived_list_load_deps: sift_pg_base::host_type!(c_safe, (Option<&SiftDerivedListPart>), ()),
    pub sift_derived_list_matches_view: sift_pg_base::host_type!(
        c_safe,
        (&SiftDerivedListPart, &crate::f2::storage::lookup::route::CDerivedListBuildView),
        bool
    ),
    pub sift_derived_list_open: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, *const crate::f2::storage::abi::structs::CSiftPart),
        *mut SiftDerivedListPart
    ),
    pub sift_derived_list_open_plan: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, *const crate::f2::storage::abi::structs::CSiftPart),
        *mut SiftDerivedListPart
    ),
    pub sift_derived_list_raw_cube: sift_pg_base::host_type!(
        rs_unsafe,
        (*const SiftDerivedListPart),
        *mut crate::f2::storage::lookup::codecs::CLookupRawCubePart
    ),
    pub sift_derived_list_refs_match: sift_pg_base::host_type!(
        rs_safe,
        (&SiftDerivedListPart, u32, &sift_abi::HostLookupCache, Option<&mut bool>),
        bool
    ),
    pub sift_lookup_route_validate_header: sift_pg_base::host_type!(rs_unsafe, (*const c_void, u64), *const c_char),
    pub sift_derived_base_has_derived: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_derived_request_for_base: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel), ()),
    pub sift_derived_request_for_base_part: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel, c_int, u64), ()),
    pub sift_derived_queue_change: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel, c_int, u32, u64, bool), ()),
    pub sift_derived_base_oid: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel, u32), u32),
    pub sift_am_is_derived: sift_pg_base::host_type!(rs_safe, (u32), bool),
    pub sift_derived_has_preagg: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_host_derived_corrupt: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *const c_char), !),
    pub sift_host_derived_seg_corrupt:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, u64, *const c_char), !),
    pub sift_derived_list_decode: sift_pg_base::host_type!(
        c_unsafe,
        (*const c_void, u64, c_int, *mut SiftDerivedListHdr, *mut c_void),
        *const c_char
    ),
    pub sift_host_lookup_seg_corrupt:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, u64, *const c_char, *const c_char), !),
    pub sift_host_lookup_unavailable_cache: sift_pg_base::host_type!(rs_unsafe, (*const CListLookupSource), !),
    pub sift_derived_cache_prefetch_fks:
        sift_pg_base::host_type!(rs_unsafe, (*mut CDerivedListCache, *mut i64, c_int, *mut sift_abi::HostMemCtx), ()),
    pub sift_derived_str_hash: sift_pg_base::host_type!(rs_unsafe, (*const c_char, u32), u32),
    pub sift_host_lookup_begin_for_index: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            c_int,
            *const c_void,
            *mut crate::f2::storage::lookup::route::CDerivedListBuildView,
            *const u8,
            *const c_void,
            *mut sift_abi::HostMemCtx,
            *mut bool,
            *mut *const CColSchema,
            *mut *mut u8
        ),
        *mut CDerivedListCache
    ),
    pub sift_list_lookup_option: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel), *const c_char),
    pub sift_list_lookup_journal_alter: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel, u64), ()),
    pub sift_list_lookup_reset: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel, u64), ()),
    pub sift_preagg_decl_parse: sift_pg_base::host_type!(
        c_safe,
        (
            Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
            Option<&sift_pg_base::abi::shared_types::CSiftColSchema<sift_pg_base::abi::sift_types::SiftColDef>>,
            bool,
            &mut SiftPreaggDecl,
            &mut bool
        ),
        *const c_char
    ),
    pub sift_preagg_buckets_parse: sift_pg_base::host_type!(
        c_safe,
        (
            Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
            Option<&sift_pg_base::abi::shared_types::CSiftColSchema<sift_pg_base::abi::sift_types::SiftColDef>>,
            bool,
            &mut SiftPreaggDecl
        ),
        *const c_char
    ),
    pub sift_preagg_decl_any: sift_pg_base::host_type!(c_safe, (&SiftPreaggDecl), bool),
    pub sift_derived_kind: sift_pg_base::host_type!(c_safe, (u32), c_int),
    pub sift_f2s_overlay_rows: sift_pg_base::host_type!(c_safe, (u64), u64),
    pub sift_f2_scoped: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_f2_scope_validate: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel, &sift_abi::HostRel), bool),
    pub sift_derived_cache_probe: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut CDerivedListCache, *const CPdlLookupKey, *mut CPdlLookupEntry),
        *mut CPdlLookupEntry
    ),
    pub sift_f2c_current_mem_ctx: sift_pg_base::host_type!(rs_unsafe, (), *mut sift_abi::HostMemCtx),
    pub sift_f2c_limit_preagg_off_max: sift_pg_base::host_type!(rs_unsafe, (), u64),
    pub sift_r3_chunk_ctx: sift_pg_base::host_type!(rs_unsafe, (*const c_void), *mut core::ffi::c_void),
    pub sift_r3_memctx_delete: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostMemCtx), ()),
    pub sift_r3_memctx_switch:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostMemCtx), *mut sift_abi::HostMemCtx),
    pub sift_derived_list_stamps_current: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut SiftJournalVerdict, *const SiftDerivedListPart, *mut sift_abi::HostSnap),
        bool
    ),
    pub sift_preagg_index_granularity: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel), c_int),
    #[cfg(feature = "testing")]
    pub sift_test_lookup_reverse_cubes: sift_pg_base::host_type!(rs_unsafe, (*mut c_void, u32), ()),
    pub sift_preagg_basic_plan: sift_pg_base::host_type!(rs_unsafe, (c_int, *mut SiftPreaggPlan), ()),
    pub sift_preagg_v2_plan: sift_pg_base::host_type!(
        c_unsafe,
        (*const SiftRows, *const *const SiftDictEnc, *const c_int, c_int, *mut SiftPreaggPlan),
        bool
    ),
    pub sift_proj_columns_of_store:
        sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel, &SiftF2Store), SiftProjColumnsC),
    pub sift_proj_layout_width: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *const crate::f2::storage::derived::core::SiftProjSpec,
            *const crate::f2::storage::derived::core::SiftProjColumns
        ),
        c_int
    ),
    pub sift_proj_part_spec: sift_pg_base::host_type!(
        c_safe,
        (
            &SiftF2Store,
            &crate::f2::storage::derived::core::SiftProjSpec,
            &crate::f2::storage::derived::core::SiftProjColumns,
            &mut SiftProjPartSpec
        ),
        ()
    ),
    pub sift_preagg_cube_nulls: sift_pg_base::host_type!(
        rs_unsafe,
        (*const crate::f2::storage::preagg::types::SiftPreaggCubeDesc, *const c_char, u32, *mut SiftPreaggGranNulls),
        ()
    ),
    pub sift_preagg_soa_gran_pack: sift_pg_base::host_type!(
        c_unsafe,
        (
            *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
            *const c_void,
            u32,
            *mut crate::f2::storage::abi::SiftPartBuf
        ),
        ()
    ),
    pub sift_preagg_soa_should_use: sift_pg_base::host_type!(rs_unsafe, (c_int, u32, *const *mut u32), bool),
    pub sift_preagg_v2_assemble: sift_pg_base::host_type!(
        c_unsafe,
        (
            c_int,
            *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
            *const [SiftPreaggSketchSpec; 16],
            u32,
            u32,
            *const *mut u32,
            *const crate::f2::storage::abi::SiftPartBuf,
            *const crate::f2::storage::abi::SiftPartBuf,
            *mut u64
        ),
        *mut c_void
    ),
    pub sift_preagg_v2_assemble_packed: sift_pg_base::host_type!(
        rs_unsafe,
        (
            c_int,
            *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
            *const [SiftPreaggSketchSpec; 16],
            u32,
            u32,
            bool,
            *const *mut u32,
            *mut crate::f2::storage::abi::SiftPartBuf,
            *mut SiftPreaggGranNulls,
            *const crate::f2::storage::abi::SiftPartBuf,
            *mut u64
        ),
        *mut c_void
    ),
    #[cfg(feature = "testing")]
    pub record_decode_blocks: sift_pg_base::host_type!(rs_safe, (u32, u32, u64), ()),
    #[cfg(feature = "testing")]
    pub record_soa_decode_phase:
        sift_pg_base::host_type!(rs_safe, (&crate::f2::storage::preagg::types::SiftPreaggCubeDesc, u8, usize), ()),
    pub sift_preagg_soa_gran_unpack_into: sift_pg_base::host_type!(
        c_unsafe,
        (
            *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
            *const c_void,
            u64,
            *mut crate::f2::storage::abi::SiftPartBuf,
            *mut u32
        ),
        bool
    ),
    pub sift_preagg_soa_gran_unpack_projected: sift_pg_base::host_type!(
        c_unsafe,
        (
            *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
            *const c_void,
            u64,
            *const crate::f2::storage::preagg::types::SiftPreaggReadSpec,
            *mut *mut c_void,
            *mut SiftPreaggSoaGran,
            *mut u32,
            *mut bool
        ),
        bool
    ),
    pub sift_preagg_copy_sketches: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
            *mut crate::f2::storage::preagg::types::SiftPreaggGroupHdr,
            *const c_char,
            u64,
            *mut crate::f2::storage::abi::SiftPartBuf
        ),
        bool
    ),
    pub sift_preagg_same_cube: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
            *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc
        ),
        bool
    ),
    pub sift_preagg_v2_bytes_fit: sift_pg_base::host_type!(
        rs_unsafe,
        (c_int, *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc, u32, *const u64, u64, u64),
        bool
    ),
    pub sift_preagg_v2_cells_fit: sift_pg_base::host_type!(
        rs_unsafe,
        (
            c_int,
            *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
            u32,
            *const crate::f2::storage::abi::SiftPartBuf,
            *const crate::f2::storage::abi::SiftPartBuf,
            u64
        ),
        bool
    ),
    #[cfg(feature = "testing")]
    pub sift_derived_ledger_read:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *const u8, *mut u8, bool), ()),
    #[cfg(feature = "testing")]
    pub sift_derived_part_id: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel), u32),
    #[cfg(feature = "testing")]
    pub sift_derived_ledger_write:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *const u8, *const u8, *mut u8), ()),
}
