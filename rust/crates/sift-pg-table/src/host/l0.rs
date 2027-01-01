use crate::types::{CChainStamp, CDvGran, CDvXmaxEntry, CPartDesc, CPendDelRec, CStageBy};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CSiftExtent;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
#[derive(Debug, Clone, Copy)]
pub struct PinnedRead<'a> {
    pub rel: &'a HostRel,
    pub pin: &'a crate::types::CSiftF2PartPin,
}
host_table! {
l0 L0Host;
rs_unsafe fn sift_cache_adopt_in_raw(cx: *mut sift_abi::HostMemCtx, parent: *mut sift_abi::HostMemCtx);
rs_unsafe fn sift_del_bulk(
    rel: &HostRel,
    part_id: u64,
    key_lo: *const u8,
    recs_in: *const CPendDelRec,
    n_in: c_int,
    fold: bool,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
) -> c_int;
rs_unsafe fn sift_del_route(
    p_0: &HostRel,
    p_1: u64,
    p_2: *const u8,
    p_3: *const CPendDelRec,
    p_4: c_int,
    p_5: *const sift_pg_base::abi::CSiftPartSpec,
) -> u32;
rs_unsafe fn sift_del_route_finish(
    p_0: &HostRel,
    p_1: u64,
    p_2: *const u8,
    p_3: *const sift_pg_base::abi::CSiftPartSpec,
    p_4: u32,
);
rs_unsafe fn sift_dv_consolidate(rel: &HostRel, part_id: u64, key_lo: *const u8) -> c_int;
rs_unsafe fn sift_dv_find(g: *const CDvGran, row: u16, dead: *mut bool) -> *const CDvXmaxEntry;
c_unsafe fn sift_dv_mask64(g: *const CDvGran, snap: *mut sift_abi::HostSnap, words128: *mut u64) -> u16;
rs_unsafe fn sift_dv_settle_due(d: *const CPartDesc, horizon: u64) -> bool;
rs_unsafe fn sift_dv_settle_part(
    rel: &HostRel,
    part_id: u32,
    d: *mut CPartDesc,
    horizon: u64,
    release: *mut *mut CSiftExtent,
    nrelease: *mut c_int,
);
rs_unsafe fn sift_f2_gbuf_bytes(gb: &crate::types::CSiftF2GranuleBuf) -> usize;
rs_unsafe fn sift_f2_gbuf_load_maint(rel: &HostRel, gb_p: *mut c_void) -> *mut c_void;
rs_unsafe fn sift_f2_gbuf_ref(gb: &crate::types::CSiftF2GranuleBuf);
rs_unsafe fn sift_f2_gbuf_row_of(gb: &crate::types::CSiftF2GranuleBuf, tid: u64) -> c_int;
rs_unsafe fn sift_f2_gbuf_unref(gb_p: *mut c_void);
rs_unsafe fn sift_f2_pin_cache_off(off: bool);
c_unsafe fn sift_l0_dir_pages(
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
    ctx: *mut c_void,
);
rs_unsafe fn sift_l0_lock_range(
    rel: &HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    e: *mut c_void,
) -> bool;
rs_unsafe fn sift_l0_slab_flush(
    rel: &HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
) -> bool;
rs_unsafe fn sift_l0_slab_is_dir(rel: &HostRel, part_id: u64, blk: u32) -> bool;
rs_unsafe fn sift_l0_slab_rows(p_0: &HostRel, p_1: u64, p_2: u32) -> u64;
c_unsafe fn sift_part_spec_stamp(spec: *mut sift_abi::handles::SiftAggSpec);
rs_unsafe fn sift_pdel_idx_free(px: *mut c_void);
rs_unsafe fn sift_pend_del_stamp(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    scope: c_int,
) -> CChainStamp;
rs_try fn sift_r3_del_manifest_find_entry_try(
    rel: &HostRel,
    part_id: u64,
    key_lo: *const u8,
    out: *mut c_void,
    found_out: *mut bool);
rs_unsafe fn sift_r3_dv_refresh_desc(rel: &HostRel,
    d: *mut CPartDesc,
    out_len: *mut u32) -> Result<(), sift_host::SiftError>;
rs_try fn sift_r3_gbuf_cell(
    rel: *mut HostRel,
    gb_p: *mut c_void,
    phys: c_int,
    kind: c_int,
    row: u16,
    cell: *mut c_void,
    out_decoded: *mut bool);
rs_try fn sift_r3_gbuf_decode(
    gb: &crate::types::CSiftF2GranuleBuf,
    phys: c_int,
    kind: c_int);
rs_unsafe fn sift_r3_gbuf_tids(gb: &crate::types::CSiftF2GranuleBuf) -> Result<&[u64], sift_host::SiftError>;
rs_try fn sift_r3_l0_pace_pay_try();
rs_unsafe fn slab_tids(rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &sift_pg_base::abi::CSiftPartSpec) -> Result<Vec<u64>, sift_host::SiftError>;
rs_unsafe fn sift_r3_pdel_idx_build(tids: *const u64,
    n: c_int,
    out: *mut *mut c_void) -> Result<(), sift_host::SiftError>;
rs_try fn sift_r3_pend_del_read_chain(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    settled: *mut u32,
    n_out: *mut c_int,
    pages_out: *mut *mut u32,
    npages_out: *mut c_int,
    snap: *mut sift_abi::HostSnap,
    do_trim: bool,
    released: *mut *mut u32,
    nreleased: *mut c_int,
    out: *mut *mut CPendDelRec);
rs_unsafe fn sift_r3_pin_dv_granule(
    rel: &HostRel,
    pin_p: *mut c_void,
    g: u32,
    out: *mut *const CDvGran) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_pin_granule_tids(rel: &HostRel,
    pin: &crate::types::CSiftF2PartPin,
    g: u32,
    out: &mut [u64]) -> Result<(), sift_host::SiftError>;
rs_try fn sift_r3_pin_open(
    rel: &HostRel,
    store: *mut crate::types::CSiftF2Store,
    d: *const CPartDesc,
    part_id: u32,
    force_uncached: bool,
    out: *mut *mut c_void);
rs_unsafe fn sift_r3_pin_tidx(read: PinnedRead<'_>) -> Result<&[sift_abi::ffi::CSiftTidIndexEntry], sift_host::SiftError>;
rs_try fn sift_r3_stage_add(
    rel: *mut HostRel,
    st: *mut crate::types::CTxnStage,
    key: *const u8,
    tid: u64,
    by: CStageBy,
    cells: *const u8,
    elem: *const *const u8);
rs_unsafe fn sift_r3_stage_add_batch(rel: *mut HostRel, st: *mut crate::types::CTxnStage, n: c_int, keys: *const [u8; sift_abi::format::SIFT_BOUND_BYTES],
    tids: *const u64,
    by: CStageBy,
    cells: *const u8,
    elem: *const *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_stage_cancel_tid(st: *mut crate::types::CTxnStage,
    tid: u64,
    out: *mut bool) -> Result<(), sift_host::SiftError>;
rs_try fn sift_r3_stage_delete(
    st: *mut crate::types::CTxnStage,
    key: *const u8,
    tid: u64,
    by: CStageBy);
rs_unsafe fn sift_r3_stage_delete_spec_abort(st: *mut crate::types::CTxnStage,
    key: *const u8,
    tid: u64) -> Result<(), sift_host::SiftError>;
rs_try fn sift_r3_stage_delete_update(
    st: *mut crate::types::CTxnStage,
    key: *const u8,
    old_tid: u64,
    new_tid: u64,
    by: CStageBy);
rs_unsafe fn sift_r3_stage_discard(rel: &HostRel) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_find_insert(
    rel: &HostRel,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    out: *mut bool) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_flush(rel: &HostRel) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_flush_host_pending(rel: &HostRel) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_flush_with_deletes(rel: &HostRel) -> Result<(), sift_host::SiftError>;
rs_try fn sift_r3_stage_get(rel: &sift_abi::HostRel, spec: *const sift_abi::handles::SiftAggSpec, out: *mut *mut crate::types::CTxnStage);
rs_unsafe fn sift_r3_stage_holds_in(
    rel: &HostRel,
    lo: u64,
    hi: u64,
    out: *mut bool) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_note_uncommitted_layout(rel: &HostRel) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_rows_among(rel: &HostRel, tids: &[u64], held: &mut [bool]) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_stage_bulk_budget() -> u64;
rs_unsafe fn sift_r3_stage_conflict_in(rel: &HostRel, pages: &[u32]) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_stage_delete_sub(st: *const crate::types::CTxnStage, tid: u64) -> u32;
rs_unsafe fn sift_stage_find_delete(
    rel: &HostRel,
    tid: u64,
    xmax: *mut u32,
    cmax: *mut u32,
    has_succ: *mut bool,
    succ: *mut u64,
) -> bool;
c_unsafe fn sift_stage_has_pending(rel: *mut HostRel) -> bool;
rs_unsafe fn sift_stage_host_dropped(st: *mut crate::types::CTxnStage, bytes: u64);
rs_unsafe fn sift_stage_host_staged(st: *mut crate::types::CTxnStage, bytes: u64);
rs_unsafe fn sift_stage_peek(rel: &HostRel) -> *const crate::types::CTxnStage;
c_unsafe fn sift_stage_rows(rel: *mut HostRel) -> u64;
rs_unsafe fn sift_stage_set_bulk(st: *mut crate::types::CTxnStage, flush_rows: u32, budget_bytes: u64);
}
