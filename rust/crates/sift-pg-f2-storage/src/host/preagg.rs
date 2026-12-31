use super::*;
use sift_abi::handles::{SiftF2Store, SiftProjPartSpec};
fn host() -> &'static PreaggHost {
    &super::host().preagg
}
sift_pg_base::host_table! {
PreaggHost;
rs_safe fn record_payload_range(rec: &SiftDerivedRecord) -> DerivedPayloadRange;
c_unsafe fn sift_preagg_gran_read(
    rel: *mut sift_abi::HostRel,
    pp: *const crate::f2::storage::preagg::v2_wire::CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut crate::f2::storage::preagg::v2_wire::CPreaggGran,
);
c_unsafe fn sift_preagg_part_open(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *mut crate::f2::storage::preagg::v2_wire::CPreaggPart;
c_unsafe fn sift_preagg_v2_add_granule(
    b: *mut crate::f2::storage::preagg::v2_stage::CPreaggBuild,
    g: u32,
    cols: *const SiftColIn,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    granule_bytes: u64,
) -> bool;
rs_unsafe fn sift_preagg_v2_finish_ng(
    b: *mut crate::f2::storage::preagg::v2_stage::CPreaggBuild,
    ng: u32,
    len: *mut u64,
) -> *mut c_void;
rs_unsafe fn sift_preagg_v2_grow(b: *mut crate::f2::storage::preagg::v2_stage::CPreaggBuild, new_ng: u32);
rs_unsafe fn sift_preagg_cell_merge(
    cd: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    out: *mut c_void,
    inp: *const c_void,
) -> bool;
c_unsafe fn sift_preagg_v2_begin(
    plan: *const SiftPreaggPlan,
    ngranules: u32,
    budget: *mut crate::f2::storage::preagg::v2_stage::CPreaggBudget,
) -> *mut crate::f2::storage::preagg::v2_stage::CPreaggBuild;
rs_unsafe fn sift_preagg_v2_cube_granule(
    cd: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    sketches: *const SiftPreaggSketchSpec,
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    plan: *const SiftPreaggPlan,
    budget: *mut crate::f2::storage::preagg::v2_stage::CPreaggBudget,
    cells: *mut crate::f2::storage::abi::SiftPartBuf,
    dist: *mut crate::f2::storage::abi::SiftPartBuf,
    ncells: *mut u32,
    cflags: *mut u8,
) -> bool;
rs_safe fn f2c_phase_visit(which: c_int);
rs_safe fn format_24_ext_write_allowed() -> bool;
c_unsafe fn sift_manifest_read_parts(a0: *mut sift_abi::HostRel, a1: *const sift_abi::handles::SiftPartitionEntry, a2: *mut core::ffi::c_int) -> *mut core::ffi::c_void;
c_unsafe fn sift_preagg_cube_declared(
    decl: *const SiftPreaggDecl,
    cd: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
) -> bool;
rs_unsafe fn sift_preagg_decl_dim(decl: *const SiftPreaggDecl, leaf: c_int) -> bool;
c_unsafe fn sift_preagg_decl_distinct(decl: *const SiftPreaggDecl, leaf: c_int) -> bool;
rs_unsafe fn sift_derived_progress_carried(build: *mut SiftDerivedBuildPrefix, rows: u64);
rs_unsafe fn sift_drop_add_tally(
    total: *mut crate::f2::storage::compact::core::SiftDropResult,
    part: *const crate::f2::storage::compact::core::SiftDropResult,
);
rs_unsafe fn sift_drop_flag_parts(
    parts: *const crate::f2::storage::abi::SiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
    expired: bool,
    out: *mut crate::f2::storage::abi::SiftPartDesc,
);
rs_unsafe fn sift_drop_newest_xid(
    parts: *const crate::f2::storage::abi::SiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
) -> u64;
rs_unsafe fn sift_drop_unique_granules(granules: *mut u32, n: c_int) -> c_int;
rs_unsafe fn sift_drop_vm_ranges(
    parts: *const crate::f2::storage::abi::SiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
    out: *mut SiftVmClearRange,
) -> c_int;
rs_unsafe fn sift_derived_range_has_dirty(bits: *const u64, start: u32, span: u32) -> bool;
rs_safe fn record_range_slice(r: &mut SiftDerivedRecord, sub_start: u32, sub_len: u32, prorate_rows: bool) -> bool;
rs_unsafe fn sift_derived_append(build: *mut c_void, record: *const SiftDerivedRecord);
rs_unsafe fn sift_derived_append_carried(build: *mut c_void, record: *const SiftDerivedRecord);
rs_unsafe fn sift_derived_carry_records(
    previous: *const SiftDerivedLedger,
    s: *const SiftDerivedSourcePart,
    pos: *mut c_int,
    build: *mut c_void,
);
c_unsafe fn sift_derived_get(
    ledger: *const SiftDerivedLedger,
    i: c_int,
    r: *mut SiftDerivedRecord,
) -> *mut SiftDerivedRecord;
rs_unsafe fn sift_derived_granule_record(
    ledger: *const SiftDerivedLedger,
    src_gen: u64,
    g: u32,
) -> *const SiftDerivedRecord;
c_unsafe fn sift_derived_lower(ledger: *const SiftDerivedLedger, target_gen: u64) -> c_int;
c_unsafe fn sift_derived_next_record(
    ledger: *const SiftDerivedLedger,
    target_gen: u64,
    pos: *mut c_int,
    record: *mut SiftDerivedRecord,
) -> bool;
c_unsafe fn sift_derived_record(ledger: *const SiftDerivedLedger, src_gen: u64) -> *const SiftDerivedRecord;
c_unsafe fn sift_preagg_distinct_unpack(
    ref_ptr: *const crate::f2::storage::preagg::types::SiftPreaggDistRef,
    bytes: *const u8,
    values: *mut i64,
    mult: *mut u32,
    cap: u32,
) -> u32;
rs_unsafe fn sift_preagg_distinct_remap(
    dist: *mut crate::f2::storage::abi::SiftPartBuf,
    ref_ptr: *const crate::f2::storage::preagg::types::SiftPreaggDistRef,
    bytes: *const u8,
    dict: *const SiftDictEnc,
) -> crate::f2::storage::preagg::types::SiftPreaggDistRef;
rs_unsafe fn sift_pag_plan_derived(
    rows: *const SiftRows,
    dicts: *const *const SiftDictEnc,
    plan: *mut SiftPreaggPlan,
    fk: c_int,
    month: c_int,
    nout: c_int,
    raw: *const c_int,
    row_card: *const u8,
) -> bool;
rs_unsafe fn pg_memctx_switch(cx: *mut sift_abi::HostMemCtx) -> *mut sift_abi::HostMemCtx;
c_unsafe fn sift_derived_cache_close(c: *mut sift_abi::HostLookupCache, lock: c_int);
rs_unsafe fn sift_derived_cache_entity(c: *mut sift_abi::HostLookupCache, fk: i64, out: *mut *const c_void) -> bool;
rs_unsafe fn sift_derived_cache_prefetch_entities(
    c: *mut sift_abi::HostLookupCache,
    fk: *const c_void,
    flag: *const c_void,
    nrows: c_int,
    selected: *const bool,
    granule_cx: *mut sift_abi::HostMemCtx,
);
c_unsafe fn sift_gran_deps_add_fk(buf: *mut SiftGranDepsBuf, fk: i64);
c_unsafe fn sift_gran_deps_add_map(buf: *mut SiftGranDepsBuf, map_hash: i64);
c_unsafe fn sift_gran_deps_finish(buf: *mut SiftGranDepsBuf, hdr: *mut SiftDerivedGranDeps) -> u64;
rs_safe fn sift_lookup_spec_sig(lk_attr: i16, key0: i16, key1: i16) -> u32;
rs_unsafe fn sift_map_key_hash(
    spec_sig: u32,
    p0: *const c_char,
    len0: u32,
    p1: *const c_char,
    len1: u32,
    p2: *const c_char,
    len2: u32,
) -> u64;
rs_unsafe fn sift_deps_sec_validate_header(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    expected_spec: u64,
) -> *const c_char;
rs_unsafe fn sift_derived_list_dirty_view(
    cache: *mut sift_abi::HostLookupCache,
    h: *const crate::f2::storage::lookup::raw_map::CDerivedListHdr,
) -> *const SiftLookupDirtyView;
c_unsafe fn sift_derived_list_mvcc_ok(dlp: *const SiftDerivedListPart, snap: *mut sift_abi::HostSnap) -> bool;
rs_unsafe fn sift_derived_list_prepare(
    index: *mut sift_abi::HostRel,
) -> crate::f2::storage::lookup::route::CDerivedListBuildView;
c_unsafe fn sift_derived_list_unlock(dlp: *const SiftDerivedListPart);
c_unsafe fn sift_derived_list_view_end(view: *mut crate::f2::storage::lookup::route::CDerivedListBuildView);
rs_unsafe fn sift_host_lookup_base_part_pruned(
    base: *const c_void,
    part: *const crate::f2::storage::abi::SiftPartDesc,
    part_id: u32,
    fk: c_int,
    dirty: *const SiftLookupDirtyView,
) -> bool;
rs_unsafe fn sift_host_lookup_begin_open(
    source: *const c_void,
    ncols: c_int,
    view: *mut crate::f2::storage::lookup::route::CDerivedListBuildView,
    cx: *mut sift_abi::HostMemCtx,
    owns_cache_out: *mut bool,
    schema_out: *mut *const c_void,
) -> *mut sift_abi::HostLookupCache;
rs_unsafe fn sift_host_lookup_cache_meta(
    cache: *mut sift_abi::HostLookupCache,
    out: *mut crate::f2::storage::lookup::build_read::CLookupCacheMeta,
);
rs_unsafe fn sift_host_lookup_cache_reset_scratch(cache: *mut sift_abi::HostLookupCache);
rs_unsafe fn sift_host_lookup_schema_date_col(schema: *const c_void, ncols: c_int, cols: *const SiftColIn) -> c_int;
rs_unsafe fn sift_host_lookup_spec_cache(spec: *const sift_abi::handles::SiftAggSpec, view: *mut crate::f2::storage::lookup::route::CDerivedListBuildView) -> *mut sift_abi::HostLookupCache;
rs_unsafe fn sift_host_lookup_spec_dirty_view(spec: *const sift_abi::handles::SiftAggSpec, view: *const crate::f2::storage::lookup::route::CDerivedListBuildView, h: *const crate::f2::storage::lookup::raw_map::CDerivedListHdr, fk_out: *mut c_int, cx: *mut sift_abi::HostMemCtx) -> *const SiftLookupDirtyView;
rs_unsafe fn sift_lookup_deps_note_written(index: *mut sift_abi::HostRel, has_rdep: bool);
c_unsafe fn sift_lookup_granule_current_rdep(src: *const SiftDerivedListPart, g: u32, cache: *mut sift_abi::HostLookupCache) -> bool;
rs_unsafe fn sift_lookup_rdep_dirty_granules(
    dlp: *const SiftDerivedListPart,
    ng: u32,
    dirty: *const SiftLookupDirtyView,
    dirty_bm_out: *mut *mut u8,
    nchanged_out: *mut u32,
) -> bool;
c_unsafe fn sift_derived_list_close(dlp: *mut SiftDerivedListPart);
rs_unsafe fn sift_derived_list_granule_dependent(dlp: *const SiftDerivedListPart, g: u32) -> bool;
c_unsafe fn sift_derived_list_load_deps(dlp: *mut SiftDerivedListPart);
c_unsafe fn sift_derived_list_matches_view(
    part: *const SiftDerivedListPart,
    view: *const crate::f2::storage::lookup::route::CDerivedListBuildView,
) -> bool;
rs_unsafe fn sift_derived_list_open(
    rel: *mut sift_abi::HostRel,
    part: *const crate::f2::storage::abi::structs::CSiftPart,
) -> *mut SiftDerivedListPart;
rs_unsafe fn sift_derived_list_open_plan(
    rel: *mut sift_abi::HostRel,
    part: *const crate::f2::storage::abi::structs::CSiftPart,
) -> *mut SiftDerivedListPart;
rs_unsafe fn sift_derived_list_raw_cube(
    dlp: *const SiftDerivedListPart,
) -> *mut crate::f2::storage::lookup::codecs::CLookupRawCubePart;
rs_unsafe fn sift_derived_list_refs_match(
    dlp: *const SiftDerivedListPart,
    g: u32,
    cache: *mut sift_abi::HostLookupCache,
    route_changed: *mut bool,
) -> bool;
rs_unsafe fn sift_lookup_route_validate_header(sec: *const c_void, len: u64) -> *const c_char;
rs_unsafe fn sift_plan_budget_charge(budget: *mut SiftPlanBudget, bytes: u64) -> bool;
rs_unsafe fn sift_derived_base_has_derived(base: *mut sift_abi::HostRel) -> bool;
c_unsafe fn sift_derived_request_for_base(base: *mut sift_abi::HostRel);
c_unsafe fn sift_derived_request_for_base_part(base: *mut sift_abi::HostRel, change: c_int, dirty: u64);
c_unsafe fn sift_derived_queue_change(base: *mut sift_abi::HostRel, change: c_int, sub: u32, rows: u64, journal: bool);
c_unsafe fn sift_derived_base_oid(heap: *mut sift_abi::HostRel, indexoid: u32) -> u32;
rs_safe fn sift_am_is_derived(am: u32) -> bool;
rs_unsafe fn sift_derived_has_preagg(base: *mut sift_abi::HostRel) -> bool;
rs_unsafe fn sift_host_derived_corrupt(index: *mut sift_abi::HostRel, msg: *const c_char) -> !;
rs_unsafe fn sift_host_derived_seg_corrupt(index: *mut sift_abi::HostRel, gen_v: u64, msg: *const c_char) -> !;
c_unsafe fn sift_derived_list_decode(
    section: *const c_void,
    len: u64,
    ncols: c_int,
    h: *mut SiftDerivedListHdr,
    dict: *mut c_void,
) -> *const c_char;
rs_unsafe fn sift_host_lookup_seg_corrupt(
    rel: *mut sift_abi::HostRel,
    gen_v: u64,
    fmt: *const c_char,
    detail: *const c_char,
) -> !;
rs_unsafe fn sift_host_lookup_unavailable_cache(source: *const CListLookupSource) -> !;
rs_unsafe fn sift_derived_cache_prefetch_fks(
    c: *mut CDerivedListCache,
    fks: *mut i64,
    nfks: c_int,
    scratch_cx: *mut sift_abi::HostMemCtx,
);
rs_unsafe fn sift_derived_str_hash(p: *const c_char, len: u32) -> u32;
rs_unsafe fn sift_host_lookup_begin_for_index(
    index: *mut sift_abi::HostRel,
    ncols: c_int,
    _decl: *const c_void,
    view: *mut crate::f2::storage::lookup::route::CDerivedListBuildView,
    int_card: *const u8,
    rows: *const c_void,
    cx: *mut sift_abi::HostMemCtx,
    owns_cache_out: *mut bool,
    schema_out: *mut *const CColSchema,
    row_card_out: *mut *mut u8,
) -> *mut CDerivedListCache;
c_unsafe fn sift_list_lookup_option(index: *mut sift_abi::HostRel) -> *const c_char;
rs_unsafe fn sift_derived_cache_probe(
    c: *mut CDerivedListCache,
    key: *const CPdlLookupKey,
    scratch: *mut CPdlLookupEntry,
) -> *mut CPdlLookupEntry;
rs_unsafe fn sift_f2c_current_mem_ctx() -> *mut sift_abi::HostMemCtx;
rs_unsafe fn sift_f2c_limit_preagg_off_max() -> u64;
rs_unsafe fn sift_r3_chunk_ctx(p: *const c_void) -> *mut core::ffi::c_void;
rs_unsafe fn sift_r3_memctx_delete(cx: *mut sift_abi::HostMemCtx);
rs_unsafe fn sift_r3_memctx_switch(cx: *mut sift_abi::HostMemCtx) -> *mut sift_abi::HostMemCtx;
rs_unsafe fn sift_derived_list_stamps_current(
    verdict: *mut SiftJournalVerdict,
    lookup: *const SiftDerivedListPart,
    snap: *mut sift_abi::HostSnap,
) -> bool;
c_unsafe fn sift_preagg_index_granularity(index: *mut sift_abi::HostRel) -> c_int;
#[cfg(feature = "testing")]
rs_unsafe fn sift_test_lookup_reverse_cubes(pa: *mut c_void, _ng: u32);
rs_unsafe fn sift_preagg_basic_plan(ncols: c_int, plan: *mut SiftPreaggPlan);
c_unsafe fn sift_preagg_v2_plan(
    rows: *const SiftRows,
    dicts: *const *const SiftDictEnc,
    gstart: *const c_int,
    ng: c_int,
    plan: *mut SiftPreaggPlan,
) -> bool;
c_unsafe fn sift_proj_columns_of_store(rel: *mut sift_abi::HostRel, store: *const SiftF2Store) -> SiftProjColumnsC;
rs_unsafe fn sift_proj_layout_width(
    s: *const crate::f2::storage::derived::core::SiftProjSpec,
    cols: *const crate::f2::storage::derived::core::SiftProjColumns,
) -> c_int;
c_unsafe fn sift_proj_part_spec(
    store: *const SiftF2Store,
    s: *const crate::f2::storage::derived::core::SiftProjSpec,
    cols: *const crate::f2::storage::derived::core::SiftProjColumns,
    out: *mut SiftProjPartSpec,
);
rs_unsafe fn sift_preagg_cube_nulls(
    cd: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    cells: *const c_char,
    n: u32,
    out: *mut SiftPreaggGranNulls,
);
c_unsafe fn sift_preagg_soa_gran_pack(
    cd: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    cells: *const c_void,
    ncells: u32,
    out: *mut crate::f2::storage::abi::SiftPartBuf,
);
rs_unsafe fn sift_preagg_soa_should_use(ncubes: c_int, ng: u32, first: *const *mut u32) -> bool;
c_unsafe fn sift_preagg_v2_assemble(
    ncubes: c_int,
    cube: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    sketches: *const [SiftPreaggSketchSpec;16],
    ng: u32,
    flags: u32,
    first: *const *mut u32,
    cells: *const crate::f2::storage::abi::SiftPartBuf,
    dist: *const crate::f2::storage::abi::SiftPartBuf,
    len: *mut u64,
) -> *mut c_void;
rs_unsafe fn sift_preagg_v2_assemble_packed(
    ncubes: c_int,
    cube: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    sketches: *const [SiftPreaggSketchSpec;16],
    ng: u32,
    flags: u32,
    use_soa: bool,
    wdir: *const *mut u32,
    packed: *mut crate::f2::storage::abi::SiftPartBuf,
    nulls: *mut SiftPreaggGranNulls,
    dist: *const crate::f2::storage::abi::SiftPartBuf,
    len: *mut u64,
) -> *mut c_void;
#[cfg(feature = "testing")]
rs_safe fn record_decode_blocks(decoded: u32, pruned: u32, stream_bytes: u64);
#[cfg(feature = "testing")]
rs_safe fn record_soa_decode_phase(
    c_cd: &crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    slice_kind: u8,
    ncells: usize,
);
c_unsafe fn sift_preagg_soa_gran_unpack_into(
    cd: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    wire: *const c_void,
    wlen: u64,
    cells_buf: *mut crate::f2::storage::abi::SiftPartBuf,
    ncells_out: *mut u32,
) -> bool;
c_unsafe fn sift_preagg_soa_gran_unpack_projected(
    cd: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    wire: *const c_void,
    wlen: u64,
    spec: *const crate::f2::storage::preagg::types::SiftPreaggReadSpec,
    cells_out: *mut *mut c_void,
    soa_out: *mut SiftPreaggSoaGran,
    ncells_out: *mut u32,
    pruned_all_out: *mut bool,
) -> bool;
rs_unsafe fn sift_preagg_copy_sketches(
    cd: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    group: *mut crate::f2::storage::preagg::types::SiftPreaggGroupHdr,
    sec: *const c_char,
    len: u64,
    data: *mut crate::f2::storage::abi::SiftPartBuf,
) -> bool;
rs_unsafe fn sift_preagg_same_cube(
    a: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    b: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
) -> bool;
rs_unsafe fn sift_preagg_v2_bytes_fit(
    ncubes: c_int,
    cube: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    ng: u32,
    cell_bytes: *const u64,
    dist_len: u64,
    ncells: u64,
) -> bool;
rs_unsafe fn sift_preagg_v2_cells_fit(
    ncubes: c_int,
    cube: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    ng: u32,
    cells: *const crate::f2::storage::abi::SiftPartBuf,
    dist: *const crate::f2::storage::abi::SiftPartBuf,
    ncells: u64,
) -> bool;
}
