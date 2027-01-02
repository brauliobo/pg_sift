use super::*;
use sift_abi::handles::SiftScopeMeta;
#[derive(Debug)]
pub struct ScopeHost {
    pub sift_f2_scope_meta_topk_in_reach:
        sift_pg_base::host_type!(rs_unsafe, (*const SiftScopeMetaC, *const i64, c_int, i64, c_int), bool),
    pub sift_agg_two_scope_eligible: sift_pg_base::host_type!(c_unsafe, (*const CSiftAggSpec), bool),
    pub sift_scope_am_stored_share:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *mut sift_abi::HostRel), f64),
    pub sift_f2s_bridge_attach: sift_pg_base::host_type!(rs_unsafe, (), ()),
    pub sift_f2s_bridge_begin: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, u64, *const u8, usize, i32, *const crate::f2::storage::abi::SiftPartDesc, i32),
        i32
    ),
    pub sift_f2s_bridge_finish: sift_pg_base::host_type!(c_unsafe, (i32, bool), ()),
    pub sift_f2s_bridge_fence: sift_pg_base::host_type!(c_safe, (Option<&sift_abi::HostRel>, u32, u32, u64), bool),
    pub sift_scope_part_blocks: sift_pg_base::host_type!(
        c_safe,
        (
            Option<&sift_abi::HostRel>,
            Option<&sift_pg_col::host::types::CSiftPart>,
            Option<&sift_pg_col::host::types::CSiftPart>,
            bool,
            Option<&mut i32>
        ),
        *mut sift_abi::ffi::CSiftExtent
    ),
    pub sift_f2_scope_current_nowait:
        sift_pg_base::host_type!(c_safe, (Option<&sift_abi::HostRel>, i32, Option<&mut bool>), bool),
    pub sift_f2s_bridge_needed: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_f2s_bridge_prune: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel), ()),
    pub sift_f2s_lineage_has_consumers: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel), bool),
    pub sift_f2_scope_fuse_size: sift_pg_base::host_type!(rs_unsafe, (*const CF2ScopeFuse), usize),
    pub sift_f2_scope_pending: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, u32), bool),
    pub sift_f2_scope_build:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, *mut sift_abi::HostRel, u32), ()),
    pub sift_f2_scope_prebuild:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, *mut sift_abi::HostRel, u32), ()),
    pub sift_list_lookup_source: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel), super::CListLookupSource),
    pub sift_list_lookup_ddl: sift_pg_base::host_type!(c_unsafe, (*const super::CListLookupSource), ()),
    pub sift_scope_hot_cache_forget: sift_pg_base::host_type!(c_unsafe, (*const sift_abi::ffi::CRelFileLocator), ()),
    pub sift_f2_scope_prebuildable: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_f2_scope_fuse_begin: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostRel, *mut sift_abi::HostRel, i32, i32),
        *mut CF2ScopeFuse
    ),
    pub sift_f2_scope_fuse_part: sift_pg_base::host_type!(
        c_unsafe,
        (*mut CF2ScopeFuse, i32, u64, *const crate::f2::storage::abi::SiftPartDesc),
        ()
    ),
    pub sift_f2_scope_fuse_flush: sift_pg_base::host_type!(c_unsafe, (*mut CF2ScopeFuse), ()),
    pub sift_f2_scope_fuse_decide: sift_pg_base::host_type!(
        c_unsafe,
        (*mut CF2ScopeFuse, *const crate::f2::storage::codec::p1::CBuildSharedCodecs, i32),
        bool
    ),
    pub sift_f2_scope_fuse_attach: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostRel, *mut sift_abi::HostRel, *mut c_void, *mut sift_pg_sys::pg::FileSet, i32),
        *mut CF2ScopeFuse
    ),
    pub sift_f2_scope_fuse_finish: sift_pg_base::host_type!(c_unsafe, (*mut CF2ScopeFuse, u8), u32),
    pub sift_f2_scope_fuse_end: sift_pg_base::host_type!(c_unsafe, (*mut CF2ScopeFuse), ()),
    pub sift_f2_scope_fuse_abort: sift_pg_base::host_type!(c_unsafe, (*mut CF2ScopeFuse), ()),
    pub sift_f2_scope_fuse_share: sift_pg_base::host_type!(
        c_unsafe,
        (*mut CF2ScopeFuse, *mut c_void, *mut sift_pg_sys::pg::FileSet, *mut sift_pg_sys::pg::ParallelContext),
        ()
    ),
    pub sift_f2_scope_fuse_par_leader: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut sift_abi::handles::SiftF2ScopeFuse,
            *mut sift_abi::PgSharedFileSet,
            *mut sift_abi::PgDsaArea,
            *const sift_abi::handles::SiftF2BuildRange,
            *const sift_abi::handles::SiftF2BuildRangeOut,
            i32,
            bool
        ),
        ()
    ),
    pub sift_f2_scope_fuse_par_worker:
        sift_pg_base::host_type!(c_unsafe, (*mut c_void, *mut sift_abi::PgSharedFileSet, *mut sift_abi::PgDsaArea), ()),
    pub sift_f2_scope_fuse_par_cleanup: sift_pg_base::host_type!(c_unsafe, (*mut c_void, *mut sift_abi::PgDsaArea), ()),
    pub sift_rs_f2b_ctree_verify: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, *const sift_pg_col::host::types::CSiftPart, *mut SiftErrBuf),
        SiftStatus
    ),
    pub sift_f2s_fresh_snapshot: sift_pg_base::host_type!(rs_unsafe, (), *mut sift_abi::HostSnap),
    pub sift_f2s_pair_edits: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            i32,
            *const SiftScopeMetaC,
            *mut sift_abi::HostSnap,
            *const i64,
            u32,
            *mut sift_pg_base::abi::engine::CSiftKeyMap,
            *mut *mut i64,
            *mut u32
        ),
        bool
    ),
    pub sift_f2s_pairs_unchanged: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, i32, *const SiftScopeMetaC, *mut sift_abi::HostSnap),
        bool
    ),
    pub sift_f2s_pairs_unchanged_stamps: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, i32, *const u8, u64, *mut sift_abi::HostSnap),
        bool
    ),
    pub sift_f2s_key_members: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut sift_abi::HostRel,
            *mut sift_abi::HostRel,
            *mut sift_abi::HostRel,
            i32,
            *mut sift_abi::HostSnap,
            *mut sift_pg_base::abi::engine::CSiftKeyMap,
            *const i64,
            u32,
            u32,
            bool,
            *mut CScopeMemberArrays
        ),
        ()
    ),
    pub sift_scope_plan_synopsis_read_meta: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, *mut CScopePlanSynopsis, *mut bool),
        sift_f2_manifest::wire::SiftColMetaPageData
    ),
    pub sift_f2s_commit_lineage_cas: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            *mut sift_abi::ffi::CSiftManifestScopeRef,
            *const sift_abi::ffi::CSiftManifestScopeRef,
            *mut c_void,
            i32
        ),
        ()
    ),
    pub sift_f2s_lineage_abort: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *mut c_void), ()),
    pub sift_f2s_lineage_attach_run: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            u64,
            *mut c_void,
            *const u8,
            usize,
            i32,
            *const c_void,
            i32,
            bool,
            u64,
            u64,
            bool,
            *const CSiftLineageFoldBuf,
            *mut c_void,
            *mut c_void,
            *mut *mut c_void,
            *mut i32
        ),
        ()
    ),
    pub sift_f2s_lineage_fold_add:
        sift_pg_base::host_type!(rs_unsafe, (*mut CSiftLineageFoldBuf, u64, u64, u32, u16, u16), ()),
    pub sift_f2s_scope_dependents: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel), *mut sift_abi::PgList),
    pub sift_f2s_unnamed_named: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel), ()),
    pub sift_f2_scope_request_refresh: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_scope_plan_synopsis_find_key: sift_pg_base::host_type!(
        rs_unsafe,
        (*const CScopePlanSynopsis, i64),
        *const sift_f2_wire::synopses::spsy::SiftScopePlanSynopsisKey
    ),
    pub sift_scope_plan_synopsis_may_have_key:
        sift_pg_base::host_type!(rs_unsafe, (*const CScopePlanSynopsis, i64), bool),
    pub sift_f2s_lineage_free: sift_pg_base::host_type!(rs_unsafe, (&mut CSiftLineageLog<'_>), ()),
    pub sift_rs_f2b_lineage_read: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &mut CSiftLineageLog<'_>), Result<bool, sift_host::SiftError>),
    pub sift_f2_scope_refresh: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel), i32),
    pub sift_f2_scope_refresh_merged: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel), i32),
    pub sift_f2_scope_build_member_router_storage: sift_pg_base::host_type!(
        rs_unsafe,
        (*const CSiftScopeStorage, i32, *mut sift_abi::HostSnap, *const i64, u32, *mut sift_abi::HostMemCtx),
        *mut CScopeRouter
    ),
    pub sift_f2_scope_build_router: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            i32,
            *mut sift_abi::HostSnap,
            *const i64,
            u32,
            *mut sift_pg_base::abi::engine::CSiftKeyMap,
            *const CSiftScopeSpan,
            *mut sift_abi::HostMemCtx
        ),
        *mut CScopeRouter
    ),
    pub sift_f2_scope_build_router_storage: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *const CSiftScopeStorage,
            i32,
            *mut sift_abi::HostSnap,
            *const i64,
            u32,
            *mut sift_pg_base::abi::engine::CSiftKeyMap,
            *const CSiftScopeSpan,
            *mut sift_abi::HostMemCtx
        ),
        *mut CScopeRouter
    ),
    pub sift_f2_scope_probe_members: sift_pg_base::host_type!(
        rs_unsafe,
        (*const CSiftScopeStorage, i32, *mut sift_abi::HostSnap, *const i64, u32, *const i64, u32, *mut bool),
        bool
    ),
    pub sift_f2s_release_made_quiet: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, *mut sift_abi::ffi::CSiftManifestScopeRef, i32),
        ()
    ),
    pub sift_f2_scope_layout_storage:
        sift_pg_base::host_type!(rs_unsafe, (*const CSiftScopeStorage, i32, *mut CScopeLayoutFull), bool),
    pub sift_f2_scope_keymap:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, i32), *mut sift_pg_base::abi::engine::CSiftKeyMap),
    pub sift_f2_scope_reads_any: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *const i16, i32), bool),
    pub sift_f2_scoped: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_f2s_write_sections: sift_pg_base::host_type!(
        rs_unsafe,
        (&sift_abi::HostRel, i32, &[sift_pg_col::host::types::CSecInput], u64, u32, Option<&mut sift_pg_base::abi::sift_types::CSiftPartDesc>, &mut sift_abi::ffi::CSiftManifestScopeRef),
        Result<(), sift_host::SiftError>
    ),
    pub sift_scope_storage_open:
        sift_pg_base::host_type!(c_unsafe, (*const CSiftScopeStorage, i32, *mut SiftScopeMeta, u32), bool),
}
