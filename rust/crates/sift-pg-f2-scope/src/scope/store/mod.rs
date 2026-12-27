pub mod abi;
pub mod absorb;
pub mod absorb_delta_rt;
pub mod absorb_rt;
pub mod added_rows;
pub mod added_rt;
pub mod am_rt;
pub mod bridge_rt;
pub mod bridge_skip;
pub mod build_cur;
pub mod build_fused_rt;
pub mod build_par_rt;
pub mod build_rt;
pub mod caches;
pub mod cfg;
pub mod chunk;
pub mod ckpt_diff_rt;
pub mod common;
pub mod cow;
pub mod ctree_flip;
pub mod ctree_open_rt;
pub mod cur_rt;
pub mod cur_twohop;
pub mod delta;
pub mod dim_infer;
pub mod dims;
pub mod dj_rt;
pub mod dv_rt;
pub mod ent_batch;
pub mod ent_cb_rt;
pub mod ent_rt;
pub mod fuse_refresh;
pub mod fuse_rt;
pub mod handoff_exec_rt;
pub mod handoff_rt;
pub mod hooks_exec;
pub mod hooks_exec2;
pub mod hot_cache;
pub mod hot_cache_mvcc;
pub mod impact_members;
pub mod impact_rt;
pub mod impact_slice;
pub mod io_api;
pub mod lineage;
pub mod list;
pub mod map_cells;
pub mod map_rows;
pub mod maps_rt;
pub mod mem_repl_rt;
pub mod mem_replace;
pub mod members_scan_rt;
pub mod mm_count_rt;
pub mod mm_rt;
pub mod named_parts;
pub mod open;
pub mod open_rt;
pub mod ops_api;
pub mod over;
pub mod pack_open;
pub mod pack_par;
pub mod pack_par_opt;
pub mod pack_par_small;
pub mod pair_pages_rt;
pub mod pairs_probe;
pub mod pairs_rt;
pub mod pg;
pub mod pg_leaf;
pub mod pg_spill_rt;
pub mod plan_synopsis;
pub mod prebuilt_lineage;
pub mod prebuilt_refresh;
pub mod query_rt;
pub mod refresh;
pub mod route_members;
pub mod route_reader;
pub mod route_rt;
pub(crate) mod rt;
pub mod scan_rt;
pub mod scan_storage;
pub mod scope_open_rt;
pub mod sibling;
pub mod sibling_preagg;
pub mod sibling_preagg_rt;
pub mod slot_abi;
pub mod slot_meta_rt;
pub mod slot_rt;
pub mod spill_handoff;
pub mod spool;
pub mod state;
pub mod stats_test;
pub mod storage_api;
pub mod storage_rt;
pub mod structs;
pub mod syn_rt;
pub mod tail_rt;
pub mod test_rt;
pub mod twohop_rt;
pub mod types;
pub mod unnamed;
pub mod v3_rt;
pub use common::*;
#[repr(u32)]
enum Phase {
    SpanIndex = 0,
    ScopeCowRead = 1,
    ExcludeAbsorbed = 2,
    AddHit = 3,
    Absorb = 4,
    FreshRows = 5,
    #[cfg(feature = "testing")]
    WithLiveRow = 6,
    Moved = 7,
    PartsMeta = 8,
    AbsorbedVerify = 9,
    VerifyPartRows = 10,
    PatchCounted = 11,
    GranCounted = 12,
    PlainMeasure = 13,
    CountedBloom = 14,
    AbsorbDeltas = 15,
    MovedRows = 16,
    DiffDeltas = 17,
    PlanDeltasUnread = 18,
    DiffPartsWithMode = 19,
    DiffPartitionParts = 20,
    DiffParts = 21,
    WithoutAbsorbed = 22,
    ReplaceRows = 23,
    Replacements = 24,
    ReplacePart = 25,
    SelectedRows = 26,
    ReadPart = 27,
    SlotEntry = 28,
    CountableCol = 29,
    ScopeAttrs = 30,
    FinishMapsPick = 31,
    MapKey = 32,
    MapsAppend = 33,
    LineageMapHolds = 34,
    LineagePlanRemap = 35,
    AttachPrepared = 36,
    LineageAttachRun = 37,
    InputAdd = 38,
    CaptureEntry = 39,
    InputAt = 40,
    WriteParts = 41,
    WriteOwners = 42,
    Snapshot = 43,
    Capture = 44,
    CursorFind = 45,
    Scan = 46,
    CkptDiffCb = 47,
    RefreshParts = 48,
    RefreshManifestPart = 49,
    AddV3Slots = 50,
    WriteBlock = 51,
    ReadBlock = 52,
    MemberAt = 53,
    KeyAt = 54,
    OrdinalAt = 55,
    LowerBound = 56,
    IndexLayout = 57,
    ClosePages = 58,
    View = 59,
    PairAttach = 60,
    PairShare = 61,
    NewPages = 62,
    PairPages = 63,
    FinishPages = 64,
    MapsHold = 65,
    PlanHandoffMap = 66,
    HandoffProduced = 67,
    PlanHandoffV3 = 68,
    CoalesceRuns = 69,
    CompactPlanHandoffMap = 70,
    IntDimCard = 71,
    StrDimScan = 72,
    DimsAppend = 73,
    SeedOldDict = 74,
    CanonPlanOf = 75,
    ReadHeaders = 77,
    BuildView = 78,
    Project = 79,
    SlotGranuleCols = 80,
    GranuleExclMode = 81,
    SlotGdesc = 82,
    ProjectWant = 83,
    DecodeSel = 84,
    ProjectDecodeSel = 85,
    AddedRows = 86,
    LoadPartitions = 87,
    NextGroup = 88,
    EmitKeys = 89,
    JoinVia = 90,
    ProbeVia = 91,
    ReadMembers = 92,
    MergePairs = 93,
    ScopeDeltaOnly = 94,
    ReapDeadBuilds = 95,
    MinBuildSerial = 96,
    BridgeBegin = 97,
    BuildExitCb = 98,
    BuildSubxactCb = 99,
    BuildBegin = 100,
    BuildEnd = 101,
    InferShapes = 102,
    Clustering = 103,
    InputBuildable = 104,
    PartRunsRows = 105,
    PartsRows = 106,
    BuildSerial = 107,
    MergeScope = 108,
    FuseClose = 109,
    ParBegin = 110,
    WriteObject = 111,
    OpenMergeReaders = 112,
    RangeDone = 113,
    FinishRanges = 114,
    CollectObjects = 115,
}
impl Phase {
    fn visit(self) {
        unsafe { crate::scope::store::pg::sift_f2s_phase_visit(self as u32) }
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_scope_store: sift_pg_base::FnTable<43> = sift_pg_base::FnTable([
    am_rt::sift_scope_am_current as *const ::core::ffi::c_void,
    am_rt::sift_scope_am_ref as *const ::core::ffi::c_void,
    am_rt::sift_scope_am_stamps as *const ::core::ffi::c_void,
    am_rt::sift_scope_f2_stamps as *const ::core::ffi::c_void,
    bridge_rt::sift_f2s_bridge_fence as *const ::core::ffi::c_void,
    bridge_rt::sift_f2s_bridge_finish as *const ::core::ffi::c_void,
    bridge_rt::sift_f2s_bridge_needed as *const ::core::ffi::c_void,
    bridge_skip::sift_rs_f2b_bridge_subxact_end as *const ::core::ffi::c_void,
    bridge_skip::sift_rs_f2b_bridge_unlink as *const ::core::ffi::c_void,
    bridge_skip::sift_rs_f2b_bridge_xact_end as *const ::core::ffi::c_void,
    build_fused_rt::sift_f2_scope_fuse_attach as *const ::core::ffi::c_void,
    build_fused_rt::sift_f2_scope_fuse_begin as *const ::core::ffi::c_void,
    build_fused_rt::sift_f2_scope_fuse_decide as *const ::core::ffi::c_void,
    cfg::api::sift_f2s_cfg_options as *const ::core::ffi::c_void,
    cfg::api::sift_f2s_index_attrs as *const ::core::ffi::c_void,
    cow::api::sift_f2_scope_open_part as *const ::core::ffi::c_void,
    cow::api::sift_handoff_finish as *const ::core::ffi::c_void,
    cow::api::sift_handoff_reader_open as *const ::core::ffi::c_void,
    cow::api::sift_scope_cow_dead_bytes as *const ::core::ffi::c_void,
    io_api::sift_f2s_key_members as *const ::core::ffi::c_void,
    io_api::sift_scope_xs_explain as *const ::core::ffi::c_void,
    list::meas_rt::sift_f2s_list_value_leaf as *const ::core::ffi::c_void,
    list::meas_rt::sift_f2s_lists_of as *const ::core::ffi::c_void,
    list::meas_rt::sift_f2s_lists_possible as *const ::core::ffi::c_void,
    unnamed::sift_rs_f2b_unnamed_subxact_end as *const ::core::ffi::c_void,
    unnamed::sift_rs_f2b_unnamed_xact_end as *const ::core::ffi::c_void,
    unnamed::sift_rs_f2b_xs_add as *const ::core::ffi::c_void,
    over::rt::sift_f2s_key_runs as *const ::core::ffi::c_void,
    over::rt::sift_f2s_overlay_rows as *const ::core::ffi::c_void,
    over::rt::sift_f2s_rowset_member_sink as *const ::core::ffi::c_void,
    scope_open_rt::sift_f2_scope_open_storage as *const ::core::ffi::c_void,
    scope_open_rt::sift_f2_scoped as *const ::core::ffi::c_void,
    scope_open_rt::sift_f2s_storage_cfg as *const ::core::ffi::c_void,
    sibling::sift_rs_f2b_journal_range_start as *const ::core::ffi::c_void,
    sibling::sift_rs_f2b_managed_journal_comment as *const ::core::ffi::c_void,
    sibling::sift_rs_f2b_pending_journal_add as *const ::core::ffi::c_void,
    sibling::sift_rs_f2b_pending_journal_forget as *const ::core::ffi::c_void,
    sibling::sift_rs_f2b_pending_journal_subxact as *const ::core::ffi::c_void,
    storage_api::sift_f2_scope_fuse_par_worker as *const ::core::ffi::c_void,
    storage_api::sift_f2_scope_move_chunk as *const ::core::ffi::c_void,
    storage_api::sift_scope_extent_open as *const ::core::ffi::c_void,
    storage_api::sift_scope_root_read as *const ::core::ffi::c_void,
    storage_api::sift_scope_storage_open as *const ::core::ffi::c_void,
]);
