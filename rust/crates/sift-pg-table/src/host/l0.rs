//! Calls from the table code into the l0 layer.

#[cfg(feature = "host-pg")]
use crate::types::{
    CChainStamp, CDvGran, CDvXmaxEntry, CPartDesc, CPendDelRec, CRowBuf, CStageBy, CStageDel,
};
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::ffi::CSiftExtent;
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};

use super::host;

host_table! {
l0 L0Host;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cache_adopt_in_raw(cx: *mut c_void, parent: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_del_bulk(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    recs_in: *const CPendDelRec,
    n_in: c_int,
    fold: bool,
    spec: *const c_void,
) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_del_route(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const u8,
    p_3: *const CPendDelRec,
    p_4: c_int,
    p_5: *const c_void,
) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_del_route_finish(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const u8,
    p_3: *const c_void,
    p_4: u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dv_consolidate(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dv_find(
    g: *const CDvGran,
    row: u16,
    dead: *mut bool,
) -> *const CDvXmaxEntry;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dv_mask64(
    g: *const CDvGran,
    snap: *mut c_void,
    words128: *mut u64,
) -> u16;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dv_settle_due(d: *const CPartDesc, horizon: u64) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dv_settle_part(
    rel: *mut c_void,
    part_id: u32,
    d: *mut CPartDesc,
    horizon: u64,
    release: *mut *mut CSiftExtent,
    nrelease: *mut c_int,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_gbuf_bytes(gb_p: *const c_void) -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_gbuf_load_maint(
    rel: *mut c_void,
    gb_p: *mut c_void,
) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_gbuf_ref(gb_p: *mut c_void) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_gbuf_row_of(gb_p: *mut c_void, tid: u64) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_gbuf_unref(gb_p: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_pin_cache_off(off: bool);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_l0_dir_pages(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
    ctx: *mut c_void,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_l0_lock_range(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    e: *mut c_void,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_l0_slab_flush(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_l0_slab_is_dir(rel: *mut c_void, part_id: u64, blk: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_l0_slab_rows(p_0: *mut c_void, p_1: u64, p_2: u32) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_spec_stamp(spec: *mut c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_pdel_idx_free(px: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_pend_del_stamp(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    scope: c_int,
) -> CChainStamp;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_del_manifest_find_entry_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    out: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_dv_refresh_desc(
    rel: *mut c_void,
    d: *mut CPartDesc,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_gbuf_cell(
    rel: *mut c_void,
    gb_p: *mut c_void,
    phys: c_int,
    kind: c_int,
    row: u16,
    cell: *mut c_void,
    out_decoded: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_gbuf_decode(
    gb_p: *mut c_void,
    phys: c_int,
    kind: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_gbuf_tids(
    gb_p: *mut c_void,
    out: *mut *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_l0_pace_pay_try(err: *mut SiftErrBuf) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_l0_slab_read_full(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    rb: *mut c_void,
    spec: *const c_void,
    snap: *mut c_void,
    tid: u64,
    want_cols: *const bool,
    pages: *mut *mut u32,
    npages: *mut c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_pdel_idx_build(
    tids: *const u64,
    n: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_pend_del_read_chain(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    settled: *mut u32,
    n_out: *mut c_int,
    pages_out: *mut *mut u32,
    npages_out: *mut c_int,
    snap: *mut c_void,
    do_trim: bool,
    released: *mut *mut u32,
    nreleased: *mut c_int,
    out: *mut *mut CPendDelRec,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_pin_dv_granule(
    rel: *mut c_void,
    pin_p: *mut c_void,
    g: u32,
    out: *mut *const CDvGran,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_pin_granule_tids(
    rel: *mut c_void,
    pin_p: *mut c_void,
    g: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_pin_open(
    rel: *mut c_void,
    store: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
    force_uncached: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_pin_tidx(
    rel: *mut c_void,
    pin_p: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_rb_ctx_delete(cx: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_rb_ctx_reset(cx: *mut c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_row_key(
    spec: *const c_void,
    cells: *const c_void,
    tid: u64,
    has_tid: bool,
    key: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_rowbuf_new_named(
    spec: *const c_void,
    name: *const c_char,
    out: *mut *mut CRowBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_add(
    rel: *mut c_void,
    st: *mut c_void,
    key: *const u8,
    tid: u64,
    by: CStageBy,
    cells: *const u8,
    elem: *const *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_add_batch(
    rel: *mut c_void,
    st: *mut c_void,
    n: c_int,
    keys: *const [u8; sift_abi::format::SIFT_BOUND_BYTES],
    tids: *const u64,
    by: CStageBy,
    cells: *const u8,
    elem: *const *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_cancel_tid(
    st: *mut c_void,
    tid: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_delete(
    st: *mut c_void,
    key: *const u8,
    tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_delete_spec_abort(
    st: *mut c_void,
    key: *const u8,
    tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_delete_update(
    st: *mut c_void,
    key: *const u8,
    old_tid: u64,
    new_tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_discard(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_find_insert(
    rel: *mut c_void,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_flush(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_flush_host_pending(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_flush_with_deletes(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_get(
    rel: *mut c_void,
    spec: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_holds_in(
    rel: *mut c_void,
    lo: u64,
    hi: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_note_uncommitted_layout(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_stage_rows_among(
    rel: *mut c_void,
    tids: *const u64,
    n: c_int,
    held: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rowbuf_free(rb: *mut CRowBuf);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rowbuf_set_tid(rb: *mut CRowBuf, r: c_int, tid: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_stage_bulk_budget() -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_stage_conflict_in(
    rel: *mut c_void,
    pages: *mut u32,
    n: c_int,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_stage_delete_sub(st: *const c_void, tid: u64) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_stage_find_delete(
    rel: *mut c_void,
    tid: u64,
    xmax: *mut u32,
    cmax: *mut u32,
    has_succ: *mut bool,
    succ: *mut u64,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_stage_has_pending(rel: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_stage_host_dropped(st: *mut c_void, bytes: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_stage_host_staged(st: *mut c_void, bytes: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_stage_peek(rel: *mut c_void) -> *const c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_stage_rows(rel: *mut c_void) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_stage_set_bulk(st: *mut c_void, flush_rows: u32, budget_bytes: u64);
#[cfg(feature = "host-pg")]
rs_safe fn st_dels(st: *const c_void) -> *mut CStageDel;
}
