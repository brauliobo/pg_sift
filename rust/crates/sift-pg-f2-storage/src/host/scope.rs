use super::*;
use sift_abi::handles::SiftScopeMeta;
fn host() -> &'static ScopeHost {
    &super::host().scope
}
sift_pg_base::host_table! {
ScopeHost;
rs_unsafe fn sift_f2_scope_meta_topk_in_reach(
    meta: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: c_int,
    hi: i64,
    want: c_int,
) -> bool;
c_unsafe fn sift_agg_two_scope_eligible(inner_spec: *const CSiftAggSpec) -> bool;
rs_unsafe fn sift_scope_am_stored_share(base: *mut sift_abi::HostRel, summary: *mut sift_abi::HostRel) -> f64;
rs_unsafe fn sift_f2s_bridge_attach();
rs_unsafe fn sift_f2s_bridge_begin(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    inputs: *const u8,
    stride: usize,
    nold: i32,
    outputs: *const crate::f2::storage::abi::SiftPartDesc,
    nnew: i32,
) -> i32;
c_unsafe fn sift_f2s_bridge_finish(slot: i32, committed: bool);
c_unsafe fn sift_f2s_bridge_needed(rel: *mut sift_abi::HostRel) -> bool;
rs_unsafe fn sift_f2s_bridge_prune(rel: *mut sift_abi::HostRel);
rs_unsafe fn sift_f2s_lineage_has_consumers(base: *mut sift_abi::HostRel) -> bool;
rs_unsafe fn sift_f2_scope_fuse_size(fz: *const CF2ScopeFuse) -> usize;
c_unsafe fn sift_f2_scope_pending(rel: *mut sift_abi::HostRel, done: u32) -> bool;
c_unsafe fn sift_f2_scope_build(heap: *mut sift_abi::HostRel, rel: *mut sift_abi::HostRel, done: u32);
c_unsafe fn sift_f2_scope_prebuild(heap: *mut sift_abi::HostRel, rel: *mut sift_abi::HostRel, done: u32);
c_unsafe fn sift_list_lookup_source(index: *mut sift_abi::HostRel) -> super::CListLookupSource;
c_unsafe fn sift_list_lookup_ddl(source: *const super::CListLookupSource);
c_unsafe fn sift_scope_hot_cache_forget(locator: *const sift_abi::ffi::CRelFileLocator);
c_unsafe fn sift_f2_scope_prebuildable(rel: *mut sift_abi::HostRel) -> bool;
c_unsafe fn sift_f2_scope_fuse_begin(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    nranges: i32,
    max_participants: i32,
) -> *mut CF2ScopeFuse;
c_unsafe fn sift_f2_scope_fuse_part(
    fz: *mut CF2ScopeFuse,
    range: i32,
    part_id: u64,
    desc: *const crate::f2::storage::abi::SiftPartDesc,
);
c_unsafe fn sift_f2_scope_fuse_flush(fz: *mut CF2ScopeFuse);
c_unsafe fn sift_f2_scope_fuse_decide(
    fz: *mut CF2ScopeFuse,
    codecs: *const crate::f2::storage::codec::p1::CBuildSharedCodecs,
    nparticipants: i32,
) -> bool;
c_unsafe fn sift_f2_scope_fuse_attach(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    at: *mut c_void,
    fs: *mut sift_pg_sys::pg::FileSet,
    who: i32,
) -> *mut CF2ScopeFuse;
c_unsafe fn sift_f2_scope_fuse_finish(fz: *mut CF2ScopeFuse, flags: u8) -> u32;
c_unsafe fn sift_f2_scope_fuse_end(fz: *mut CF2ScopeFuse);
c_unsafe fn sift_f2_scope_fuse_abort(fz: *mut CF2ScopeFuse);
c_unsafe fn sift_f2_scope_fuse_share(
    fz: *mut CF2ScopeFuse,
    at: *mut c_void,
    fs: *mut sift_pg_sys::pg::FileSet,
    pcxt: *mut sift_pg_sys::pg::ParallelContext,
);
c_unsafe fn sift_f2_scope_fuse_par_leader(
    fz: *mut sift_abi::handles::SiftF2ScopeFuse,
    sfs: *mut sift_abi::PgSharedFileSet,
    dsa: *mut sift_abi::PgDsaArea,
    ranges: *const sift_abi::handles::SiftF2BuildRange,
    range_out: *const sift_abi::handles::SiftF2BuildRangeOut,
    nranges: i32,
    concurrent: bool,
);
c_unsafe fn sift_f2_scope_fuse_par_worker(
    fuse_shm: *mut c_void,
    sfs: *mut sift_abi::PgSharedFileSet,
    dsa: *mut sift_abi::PgDsaArea,
);
c_unsafe fn sift_f2_scope_fuse_par_cleanup(fuse_shm: *mut c_void, dsa: *mut sift_abi::PgDsaArea);
rs_unsafe fn sift_rs_f2b_ctree_verify(rel: *mut sift_abi::HostRel, part: *const sift_pg_col::host::types::CSiftPart, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_f2s_fresh_snapshot() -> *mut sift_abi::HostSnap;
rs_unsafe fn sift_f2s_pair_edits(
    rel: *mut sift_abi::HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    out: *mut *mut i64,
    nout: *mut u32,
) -> bool;
rs_unsafe fn sift_f2s_pairs_unchanged(
    rel: *mut sift_abi::HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
) -> bool;
rs_unsafe fn sift_f2s_pairs_unchanged_stamps(
    rel: *mut sift_abi::HostRel,
    ord: i32,
    stamps: *const u8,
    summary_gen: u64,
    snap: *mut sift_abi::HostSnap,
) -> bool;
c_unsafe fn sift_f2s_key_members(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    keys: *const i64,
    nkeys: u32,
    member_type: u32,
    by_key: bool,
    out: *mut CScopeMemberArrays,
);
rs_unsafe fn sift_scope_plan_synopsis_read_meta(
    index: *mut sift_abi::HostRel,
    syn_out: *mut CScopePlanSynopsis,
    has_syn_out: *mut bool,
) -> sift_f2_manifest::wire::SiftColMetaPageData;
rs_unsafe fn sift_f2s_commit_lineage_cas(
    rel: *mut sift_abi::HostRel,
    new_ref: *mut sift_abi::ffi::CSiftManifestScopeRef,
    old_ref: *const sift_abi::ffi::CSiftManifestScopeRef,
    rel_ext: *mut c_void,
    nrel: i32,
);
rs_unsafe fn sift_f2s_lineage_abort(rel: *mut sift_abi::HostRel, prep: *mut c_void);
rs_unsafe fn sift_f2s_lineage_attach_run(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    draft: *mut c_void,
    inputs: *const u8,
    stride: usize,
    nold: i32,
    outputs: *const c_void,
    nnew: i32,
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    folded_deltas: bool,
    fold_buf: *const CSiftLineageFoldBuf,
    prep: *mut c_void,
    edit: *mut c_void,
    rel_ext: *mut *mut c_void,
    nrel: *mut i32,
);
rs_unsafe fn sift_f2s_lineage_fold_add(
    buf: *mut CSiftLineageFoldBuf,
    old_gen: u64,
    tid: u64,
    old_granule: u32,
    old_row: u16,
    flags: u16,
);
rs_unsafe fn sift_f2s_scope_dependents(rel: *mut sift_abi::HostRel) -> *mut sift_abi::PgList;
rs_unsafe fn sift_f2s_unnamed_named(rel: *mut sift_abi::HostRel);
c_unsafe fn sift_f2_scope_request_refresh(rel: *mut sift_abi::HostRel) -> bool;
rs_unsafe fn sift_scope_plan_synopsis_find_key(
    syn: *const CScopePlanSynopsis,
    scope_key: i64,
) -> *const sift_f2_wire::synopses::spsy::SiftScopePlanSynopsisKey;
rs_unsafe fn sift_scope_plan_synopsis_may_have_key(syn: *const CScopePlanSynopsis, scope_key: i64) -> bool;
rs_unsafe fn sift_f2s_lineage_free(log: *mut CSiftLineageLog);
rs_unsafe fn sift_rs_f2b_lineage_read(
    rel: *mut sift_abi::HostRel,
    log: *mut CSiftLineageLog,
    ok_out: *mut bool) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_f2_scope_refresh(rel: *mut sift_abi::HostRel) -> i32;
rs_unsafe fn sift_f2_scope_refresh_merged(rel: *mut sift_abi::HostRel) -> i32;
rs_unsafe fn sift_f2_scope_build_member_router_storage(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    members: *const i64,
    nmembers: u32,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CScopeRouter;
rs_unsafe fn sift_f2_scope_build_router(
    rel: *mut sift_abi::HostRel,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    span: *const CSiftScopeSpan,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CScopeRouter;
rs_unsafe fn sift_f2_scope_build_router_storage(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    span_ptr: *const CSiftScopeSpan,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CScopeRouter;
rs_unsafe fn sift_f2_scope_probe_members(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: u32,
    members: *const i64,
    nmembers: u32,
    keep: *mut bool,
) -> bool;
rs_unsafe fn sift_f2s_release_made_quiet(
    rel: *mut sift_abi::HostRel,
    refs: *mut sift_abi::ffi::CSiftManifestScopeRef,
    nrefs: i32,
);
rs_unsafe fn sift_f2_scope_layout_storage(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    out_ptr: *mut CScopeLayoutFull,
) -> bool;
rs_unsafe fn sift_f2_scope_keymap(rel: *mut sift_abi::HostRel, ord: i32) -> *mut sift_pg_base::abi::engine::CSiftKeyMap;
rs_unsafe fn sift_f2_scope_reads_any(rel: *mut sift_abi::HostRel, leaves: *const i16, n: i32) -> bool;
c_unsafe fn sift_f2_scoped(rel: *mut sift_abi::HostRel) -> bool;
rs_unsafe fn sift_f2s_write_sections(rel: *mut sift_abi::HostRel, ord: i32, sec: *const c_void, nsec: i32, gen_id: u64, nkeys: u32, part: *mut sift_abi::handles::SiftPart) -> sift_abi::ffi::CSiftManifestScopeRef;
c_unsafe fn sift_scope_storage_open(
    storage: *const CSiftScopeStorage,
    ord: i32,
    meta: *mut SiftScopeMeta,
    flags: u32,
) -> bool;
}
