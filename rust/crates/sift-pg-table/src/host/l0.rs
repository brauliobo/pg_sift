use crate::types::{CChainStamp, CDvGran, CDvXmaxEntry, CPartDesc, CPendDelRec, CStageBy};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::HostRel;
use sift_pg_base::abi::sift_types::CSiftCell;
#[derive(Debug, Clone, Copy)]
pub struct PinnedRead<'a> {
    pub rel: &'a HostRel,
    pub pin: &'a crate::types::CSiftF2PartPin,
}
host_table! {
l0 L0Host;
rs_unsafe fn sift_cache_adopt_in_raw(cx:&sift_abi::HostMemCtx,parent:&sift_abi::HostMemCtx);
rs_unsafe fn sift_del_bulk(rel:&HostRel,part_id:u64,key_lo:&sift_f2_manifest::BoundBytes,recs:&[CPendDelRec],fold:bool,spec:&sift_pg_base::abi::CSiftPartSpec)->c_int;
rs_unsafe fn sift_del_route(rel:&HostRel,part_id:u64,key:&sift_f2_manifest::BoundBytes,recs:&[CPendDelRec],spec:&sift_pg_base::abi::CSiftPartSpec)->u32;
rs_unsafe fn sift_del_route_finish(rel:&HostRel,part_id:u64,key:&sift_f2_manifest::BoundBytes,spec:&sift_pg_base::abi::CSiftPartSpec,blocked:u32);
rs_unsafe fn sift_dv_consolidate(rel: &HostRel, part_id: u64, key_lo:&sift_f2_manifest::BoundBytes)->c_int;
rs_unsafe fn sift_dv_find(g:&CDvGran,row:u16)->Option<CDvXmaxEntry>;
c_unsafe fn sift_dv_mask64(g: *const CDvGran, snap: *mut sift_abi::HostSnap, words128: *mut u64) -> u16;
rs_safe fn sift_dv_settle_due(d:&CPartDesc, horizon: u64) -> bool;
rs_unsafe fn sift_dv_settle_part(
    rel: &HostRel,
    part_id: u32,
    d:&mut CPartDesc,horizon:u64,
release:&mut sift_pg_core::sys::root::extent::SiftExtVec,
);
rs_unsafe fn sift_f2_gbuf_bytes(gb: &crate::types::CSiftF2GranuleBuf) -> usize;
rs_unsafe fn sift_f2_gbuf_load_maint(rel:&HostRel,gb:&crate::types::CSiftF2GranuleBuf);
rs_unsafe fn sift_f2_gbuf_ref(gb: &crate::types::CSiftF2GranuleBuf);
rs_unsafe fn sift_f2_gbuf_row_of(gb: &crate::types::CSiftF2GranuleBuf, tid: u64) -> c_int;
rs_unsafe fn sift_f2_gbuf_unref(gb:&crate::types::CSiftF2GranuleBuf);
rs_unsafe fn sift_f2_pin_cache_off(off: bool);
c_unsafe fn sift_l0_dir_pages(
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
    ctx: *mut c_void,
);
rs_safe fn sift_l0_lock_range(
    rel: &HostRel,
    part_id: u64,
    key_lo: &sift_f2_manifest::BoundBytes,
    key_hi: Option<&sift_f2_manifest::BoundBytes>,
) -> Result<sift_f2_manifest::SiftPartitionEntry, sift_host::SiftError>;
rs_unsafe fn sift_l0_slab_flush(
    rel: &HostRel,
    part_id: u64,
    key_lo: &sift_f2_manifest::BoundBytes,
    spec: &sift_pg_base::abi::CSiftPartSpec,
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
rs_safe fn sift_r3_del_manifest_find_entry_try(rel:&HostRel,part_id:u64,key:Option<&sift_f2_manifest::BoundBytes>)->Result<(bool,crate::types::CSiftPartitionEntry),sift_host::SiftError>;
rs_unsafe fn sift_r3_dv_refresh_desc(rel: &HostRel,
d:&mut CPartDesc)->Result<u32,sift_host::SiftError>;
rs_unsafe fn sift_r3_gbuf_cell(rel:&HostRel,gb:&mut crate::types::CSiftF2GranuleBuf,phys:c_int,kind:c_int,row:u16,c:&mut crate::types::CF2Cell)->Result<bool,sift_host::SiftError>;
rs_safe fn sift_r3_gbuf_decode(
    gb: &crate::types::CSiftF2GranuleBuf,
    phys: c_int,
    kind:c_int)->Result<(),sift_host::SiftError>;
rs_unsafe fn sift_r3_gbuf_tids(gb: &crate::types::CSiftF2GranuleBuf) -> Result<&[u64], sift_host::SiftError>;
rs_safe fn l0_pace_pay() -> Result<(), sift_host::SiftError>;
rs_unsafe fn slab_tids(rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: &sift_pg_base::abi::CSiftPartSpec) -> Result<Vec<u64>, sift_host::SiftError>;
rs_safe fn sift_r3_pdel_idx_build(tids:&[u64])->Result<*mut crate::types::CSiftPendDelIndex,sift_host::SiftError>;
rs_safe fn sift_r3_pend_del_read_chain(rel:&HostRel,part_id:u64,head:u32)->Result<(Vec<CPendDelRec>,Vec<u32>),sift_host::SiftError>;
rs_unsafe fn sift_r3_pin_dv_granule(rel:&sift_abi::HostRel,pin:&crate::types::CSiftF2PartPin,g:u32)->Result<*const CDvGran,sift_host::SiftError>;
rs_unsafe fn sift_r3_pin_granule_tids(rel: &HostRel,
    pin: &crate::types::CSiftF2PartPin,
    g: u32,
    out: &mut [u64]) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_pin_open(rel:&HostRel,store:&crate::types::CSiftF2Store,d:&CPartDesc,part_id:u32,force_uncached:bool)->Result<core::ptr::NonNull<crate::types::CSiftF2PartPin>,sift_host::SiftError>;
rs_unsafe fn sift_r3_pin_tidx(read: PinnedRead<'_>) -> Result<&[sift_abi::ffi::CSiftTidIndexEntry], sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_add(rel:&HostRel,st:&mut crate::types::CTxnStage,key:&sift_f2_l0::rows::RowKey,tid:u64,by:CStageBy,cells:&[CSiftCell],elems:&[Option<core::ptr::NonNull<CSiftCell>>])->Result<(),sift_host::SiftError>;
rs_safe fn sift_r3_stage_cancel_tid(st: &mut crate::types::CTxnStage,tid:u64) -> Result<bool,sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_delete(st: &mut crate::types::CTxnStage,key: &sift_f2_l0::rows::RowKey,tid:u64,by:CStageBy) -> Result<(),sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_delete_spec_abort(st: &mut crate::types::CTxnStage,key: &sift_f2_l0::rows::RowKey,tid:u64) -> Result<(),sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_delete_update(st: &mut crate::types::CTxnStage,key: &sift_f2_l0::rows::RowKey,old_tid:u64,new_tid:u64,by:CStageBy) -> Result<(),sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_discard(rel: &HostRel) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_find_insert(rel: &HostRel,tid:u64) -> Result<Option<(u32,u32)>,sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_flush(rel: &HostRel) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_flush_host_pending(rel: &HostRel) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_flush_with_deletes(rel: &HostRel) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_get(rel: &HostRel, spec: &sift_pg_base::abi::CSiftPartSpec) -> Result<core::ptr::NonNull<crate::types::CTxnStage>,sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_holds_in(rel:&HostRel,lo:u64,hi:u64) -> Result<bool,sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_note_uncommitted_layout(rel: &HostRel) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_stage_rows_among(rel: &HostRel, tids: &[u64], held: &mut [bool]) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_stage_bulk_budget() -> u64;
rs_unsafe fn sift_r3_stage_conflict_in(rel: &HostRel, pages: &[u32]) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_stage_find_delete(rel:&HostRel,tid:u64) -> Option<sift_f2_l0::staged_deletes::StagedDelete>;
c_unsafe fn sift_stage_has_pending(rel: *mut HostRel) -> bool;
rs_unsafe fn sift_stage_host_dropped(st: &mut crate::types::CTxnStage, bytes: u64);
rs_unsafe fn sift_stage_host_staged(st: &mut crate::types::CTxnStage, bytes: u64);
rs_unsafe fn sift_stage_peek(rel: &HostRel) -> Option<&crate::types::CTxnStage>;
c_unsafe fn sift_stage_rows(rel: *mut HostRel) -> u64;
rs_unsafe fn sift_stage_set_bulk(st: &mut crate::types::CTxnStage, flush_rows: u32, budget_bytes: u64);
}
