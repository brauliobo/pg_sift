//! Visibility map, column-delta, fallback flush, and test-hook host operations ported from `postgres/am/table/leaf.c`.

use super::SiftError;
use super::host::{CdEnv, F2CdFbCtx, FlushIndexes, VmPage};
use crate::types::CSiftF2Store;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftCell;
use sift_pg_base::cstr::opt_c_str;
use sift_pg_base::guard::opt_slice;
use sift_pg_sys::pg as pg_sys;
#[cfg(feature = "testing")]
use std::sync::OnceLock;

unsafe extern "C" {
    pub(super) fn sift_cf2_pg_point(arg_p0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    static mut sift_xlog_pages_written: u64;
    #[cfg(feature = "testing")]
    static sift_test_dsm_fail: *const c_char;
}

const TBL_VM_LOCK_BASE: u32 = 0xFFFF_F820;
const TBL_CD_MAX_PAYLOAD: usize = 3840;
const TRIG_UPD_AFT_OFF: usize = 18;
const TRIG_UPD_OLD_OFF: usize = 30;
const TRIG_UPD_NEW_OFF: usize = 31;
const RRI_SIZE: usize = 400;
const RRI_TAG: u32 = 388;
const RRI_NUM_INDICES_OFF: usize = 16;
const RRI_INDEX_DESCS_OFF: usize = 24;

#[repr(C)]
struct F2CdFbCtxData {
    es: *mut pg_sys::EState,
    rri: *mut pg_sys::ResultRelInfo,
    fs: *mut pg_sys::TupleTableSlot,
    vs: *mut pg_sys::TupleTableSlot,
}

static VM_REL_REG: AtomicBool = AtomicBool::new(false);

unsafe extern "C-unwind" fn f2_vmc_rel_cb(ph: c_int, is_commit: bool, is_top_level: bool, _a: *mut c_void) {
    if ph == pg_sys::RESOURCE_RELEASE_BEFORE_LOCKS && (is_top_level || !is_commit) {
        let _ = unsafe { crate::am::vm_clear_orphan::sift_tbl_vm_clear_release_cb(is_top_level) };
    }
}

#[cfg(feature = "testing")]
fn tbl_phase_visit_ids() -> &'static [usize; 5] {
    static IDS: OnceLock<[usize; 5]> = OnceLock::new();
    IDS.get_or_init(|| {
        sift_pg_base::pg::bounds::lookup_resource_ids(
            [
                (b"table.visibility.pending", b"pending_dead.visits"),
                (b"core.cache.point", b"granule_idle.visits"),
                (b"col.tid.locate", b"tid_index_visit.visits"),
                (b"core.maint.partition", b"table_vacuum.visits"),
                (b"core.maint.partition", b"settle_all.visits"),
            ],
            usize::MAX,
        )
    })
}

#[cfg(feature = "testing")]
fn cd_visit_ids() -> &'static [usize; 30] {
    static IDS: OnceLock<[usize; 30]> = OnceLock::new();
    IDS.get_or_init(|| {
        sift_pg_base::pg::bounds::lookup_resource_ids(
            [
                (b"table.delta.lookup", b"col_delta_index_pages.visits"),
                (b"table.delta.lookup", b"col_delta_point.visits"),
                (b"table.delta.maintenance", b"col_delta_fold_gens.visits"),
                (b"col.granule.refresh", b"fold_idx_part_digest.visits"),
                (b"col.granule.refresh", b"fold_idx_state.visits"),
                (b"col.granule.refresh", b"fold_state.visits"),
                (b"col.granule.refresh", b"fold_part_digest.visits"),
                (b"table.delta.maintenance", b"fold_value.visits"),
                (b"table.delta.maintenance", b"carry_plan.visits"),
                (b"table.delta.maintenance", b"fold_page.visits"),
                (b"col.derived.inputs", b"directory_format.visits"),
                (b"col.derived.inputs", b"directory_add.visits"),
                (b"table.delta.lookup", b"build_run.visits"),
                (b"table.delta.lookup", b"matches.visits"),
                (b"table.delta.lookup", b"visit_page.visits"),
                (b"table.delta.lookup", b"visit_page.records"),
                (b"table.delta.lookup", b"visit_page.batches_skipped"),
                (b"table.delta.lookup", b"visit_page.granule_records"),
                (b"col.stage.update", b"flush_part.visits"),
                (b"col.preagg.overlay", b"stage.visits"),
                (b"col.delta.snapshot", b"subxact.visits"),
                (b"col.preagg.overlay", b"flush.visits"),
                (b"table.delta.maintenance", b"replace_segment.visits"),
                (b"table.visibility.probe", b"pd_pages.visits"),
                (b"table.visibility.probe", b"pd_next.visits"),
                (b"table.delta.maintenance", b"fold_store_new.visits"),
                (b"table.delta.maintenance", b"fold_store_free.visits"),
                (b"table.delta.maintenance", b"fold_lower.visits"),
                (b"table.delta.maintenance", b"fold_split.visits"),
                (b"col.derived.inputs", b"directory_widen.visits"),
            ],
            usize::MAX,
        )
    })
}

#[inline]
pub fn point(in_name: *const c_char) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_cf2_pg_point(in_name.cast_mut().cast())) }
}

#[inline]
pub fn gate(in_phase: i32) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        sift_pg_base::pg::phase_test::test_phase_wait_id(in_phase).map_err(SiftError::from)
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = in_phase;
        Ok(())
    }
}

#[inline]
pub fn phase_visit_tbl(in_which: i32) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    if let Ok(idx) = usize::try_from(in_which)
        && let Some(&rid) = tbl_phase_visit_ids().get(idx)
        && rid < 4096
    {
        unsafe {
            sift_pg_base::pg::bounds::sift_backend_visits[rid] =
                sift_pg_base::pg::bounds::sift_backend_visits[rid].wrapping_add(1);
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = in_which;
    }
    Ok(())
}

#[inline]
pub fn cd_visit(in_id: u32) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    if let Some(&rid) = cd_visit_ids().get(in_id as usize)
        && rid < 4096
    {
        unsafe {
            sift_pg_base::pg::bounds::sift_backend_visits[rid] =
                sift_pg_base::pg::bounds::sift_backend_visits[rid].wrapping_add(1);
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = in_id;
    }
    Ok(())
}

#[inline]
pub fn cd_fault() -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        sift_pg_base::pg::pg_try_call(|| crate::host::sift_shm_manifest_test_postwal_fault())
    }
    #[cfg(not(feature = "testing"))]
    {
        Ok(())
    }
}

#[inline]
pub fn cd_crash(in_kind: u32) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        sift_pg_base::pg::pg_try_call(|| crate::host::sift_crash_point(if in_kind == 0 { 0 } else { 1 }))
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = in_kind;
        Ok(())
    }
}

pg_try! {
    vm_lock_share(in_relation: *mut sift_abi::HostRel, in_stripe: u32) -> bool => {
        if !VM_REL_REG.swap(true, Ordering::Relaxed) {
            pg_sys::RegisterResourceReleaseCallback(Some(f2_vmc_rel_cb), ptr::null_mut());
        }
        let rel: pg_sys::Relation = in_relation.cast();
        let blk = TBL_VM_LOCK_BASE.wrapping_add(in_stripe);
        let tag = pg_sys::LOCKTAG {
            locktag_field1: (*rel).rd_lockInfo.lockRelId.dbId,
            locktag_field2: (*rel).rd_lockInfo.lockRelId.relId,
            locktag_field3: blk,
            locktag_field4: 0,
            locktag_type: pg_sys::LOCKTAG_PAGE as u8,
            locktag_lockmethodid: 1,
        };
        let need = !pg_sys::LockHeldByMe(&tag, pg_sys::ShareLock as i32, false);
        if need {
            pg_sys::LockPage(rel, blk, pg_sys::ShareLock as i32);
        }
        need
    };
    vm_clear_one(in_relation: *mut sift_abi::HostRel, in_block: u32) => {
        let rel: pg_sys::Relation = in_relation.cast();
        let mut vmbuf: pg_sys::Buffer = 0;
        let smgr = pg_sys::RelationGetSmgr(rel);
        (*smgr).smgr_cached_nblocks[pg_sys::VISIBILITYMAP_FORKNUM.0 as usize] = pg_sys::InvalidBlockNumber;
        if pg_sys::visibilitymap_get_status(rel, in_block, &mut vmbuf) != 0 {
            let _ = crate::host::sift_vm_apply_clear(in_relation, vmbuf, in_block);
        }
        if vmbuf != 0 {
            pg_sys::ReleaseBuffer(vmbuf);
        }
    };
    vm_forget(in_relation: *mut sift_abi::HostRel) => {
        let smgr = pg_sys::RelationGetSmgr(in_relation.cast());
        (*smgr).smgr_cached_nblocks[pg_sys::VISIBILITYMAP_FORKNUM.0 as usize] = pg_sys::InvalidBlockNumber;
    };
    vm_clear_words(
        in_relation: *mut sift_abi::HostRel,
        in_block: u32,
        in_buffer: *mut i32,
        in_words: *const u64,
    ) -> bool => {
        pg_sys::CHECK_FOR_INTERRUPTS();
        let _ = pg_sys::visibilitymap_get_status(in_relation.cast(), in_block, in_buffer);
        let ok = *in_buffer != 0;
        if ok {
            crate::host::sift_vm_apply_clear_words(in_relation, *in_buffer, in_words);
        }
        ok
    };
    vm_release(in_buffer: *mut i32) => {
        if *in_buffer != 0 {
            pg_sys::ReleaseBuffer(*in_buffer);
        }
    };
    vm_page(in_relation: *mut sift_abi::HostRel, in_block: u32) -> VmPage => {
        let mut buffer = 0i32;
        let _ = pg_sys::visibilitymap_get_status(in_relation.cast(), in_block, &mut buffer);
        let ok = buffer != 0;
        let page = if ok { pg_sys::BufferGetPage(buffer).cast::<u8>() } else { ptr::null_mut() };
        VmPage { buffer, page, ok }
    };
    vm_try_lock(in_relation: *mut sift_abi::HostRel, in_stripe: u32) -> bool => {
        sift_pg_base::pg::externs::ConditionalLockPage(in_relation, TBL_VM_LOCK_BASE.wrapping_add(in_stripe), pg_sys::ExclusiveLock as i32)
    };
    vm_unlock(in_relation: *mut sift_abi::HostRel, in_stripe: u32) => {
        sift_pg_base::pg::externs::UnlockPage(in_relation, TBL_VM_LOCK_BASE.wrapping_add(in_stripe), pg_sys::ExclusiveLock as i32);
    };
    vm_set(
        in_relation: *mut sift_abi::HostRel,
        in_block: u32,
        in_flags: u8,
        in_horizon: u32,
        in_idx: *const u16,
        in_bits: *const u64,
        in_count: i32,
    ) => {
        let mut vb = 0i32;
        pg_sys::visibilitymap_pin(in_relation.cast(), in_block, &mut vb);
        let _ = crate::host::sift_vm_apply_set(in_relation, vb, in_flags, in_horizon, in_idx, in_bits, in_count);
        pg_sys::ReleaseBuffer(vb);
    };
    vm_count(in_relation: *mut sift_abi::HostRel) -> u64 => {
        let (mut av, mut af) = (0u32, 0u32);
        pg_sys::visibilitymap_count(in_relation.cast(), &mut av, &mut af);
        (u64::from(af) << 32) | u64::from(av)
    };
    vm_warn(in_relation: *mut sift_abi::HostRel) => {
        let rel: pg_sys::Relation = in_relation.cast();
        let name = opt_c_str((*(*rel).rd_rel).relname.data.as_ptr()).and_then(|c| c.to_str().ok()).unwrap_or("");
        let msg = sift_pg_base::cstr::cstring_lossy(format!(
            "the visibility map of \"{name}\" is left as it was: the parts take more memory than this VACUUM has"
        ));
        if pg_sys::errstart(pg_sys::WARNING, ptr::null()) {
            pg_sys::errmsg(c"%s".as_ptr(), msg.as_ptr());
            pg_sys::errhint(c"Raise maintenance_work_mem.".as_ptr());
            pg_sys::errfinish(c"host_vm.rs".as_ptr(), 0, c"vm_warn".as_ptr());
        }
    };
    cd_env() -> CdEnv => {
        CdEnv {
            compl: (*pg_sys::TransamVariables).xactCompletionCount,
            pages: sift_xlog_pages_written,
            nest: pg_sys::GetCurrentTransactionNestLevel() as u32,
            holdoff: pg_sys::InterruptHoldoffCount,
            serial: pg_sys::XactIsoLevel == pg_sys::XACT_SERIALIZABLE,
            xmin: i64::from(pg_sys::TransactionXmin),
        }
    };
    cd_flag(in_name: *const c_char) -> bool => {
        #[cfg(feature = "testing")]
        {
            match (opt_c_str(sift_test_dsm_fail), opt_c_str(in_name)) {
                (Some(hay), Some(needle)) => {
                    let (h, n) = (hay.to_bytes(), needle.to_bytes());
                    !n.is_empty() && h.windows(n.len()).any(|w| w == n)
                }
                _ => false,
            }
        }
        #[cfg(not(feature = "testing"))]
        {
            let _ = in_name;
            false
        }
    };
    cd_pack(
        in_relation: *mut sift_abi::HostRel,
        in_slot: *mut sift_abi::HostSlot,
        in_number: i32,
        in_store: *const CSiftF2Store,
        in_fits: bool,
        out_cell: *mut CSiftCell,
    ) -> bool => {
        let rel: pg_sys::Relation = in_relation.cast();
        let desc = (*rel).rd_att;
        let idx = (in_number - 1) as usize;
        let att = pg_sys::TupleDescAttr(desc, idx);
        let d = opt_slice((*in_slot.cast::<pg_sys::TupleTableSlot>()).tts_values, (*desc).natts.max(0) as usize)[idx];
        let too_big = (*att).attlen <= 0 && if (*att).attlen == -1 {
            pg_sys::toast_raw_datum_size(d) > TBL_CD_MAX_PAYLOAD
        } else {
            opt_c_str(d as *const c_char).map_or(0, |c| c.to_bytes().len()) + 1 > TBL_CD_MAX_PAYLOAD
        };
        if in_fits && !too_big {
            crate::host::sift_f2_cell_of_datum(in_store, att.cast(), d as u64, pg_sys::CurrentMemoryContext.cast(), false, out_cell);
        }
        too_big
    };
    update_triggers(in_relation: *mut sift_abi::HostRel) -> bool => {
        let rel: pg_sys::Relation = in_relation.cast();
        !(*rel).trigdesc.is_null() && {
            let td = opt_slice((*rel).trigdesc.cast::<u8>(), TRIG_UPD_NEW_OFF + 1);
            td[TRIG_UPD_AFT_OFF] != 0 || td[TRIG_UPD_OLD_OFF] != 0 || td[TRIG_UPD_NEW_OFF] != 0
        }
    };
    flush_open(
        in_relation: *mut sift_abi::HostRel,
        in_fetched: *mut sift_abi::HostSlot,
        in_virtual: *mut sift_abi::HostSlot,
    ) -> *mut F2CdFbCtx => {
        let fb = pg_sys::palloc0(size_of::<F2CdFbCtxData>()).cast::<F2CdFbCtxData>();
        (*fb).es = pg_sys::CreateExecutorState();
        let rri = pg_sys::palloc0(RRI_SIZE).cast::<pg_sys::ResultRelInfo>();
        ptr::write_unaligned(rri.cast::<u32>(), RRI_TAG);
        (*fb).rri = rri;
        (*fb).fs = in_fetched.cast();
        (*fb).vs = in_virtual.cast();
        pg_sys::InitResultRelInfo(rri, in_relation.cast(), 1, ptr::null_mut(), 0);
        pg_sys::ExecOpenIndices(rri, false);
        fb.cast()
    };
    flush_insert(in_ctx: *mut F2CdFbCtx) => {
        let fb = &*in_ctx.cast::<F2CdFbCtxData>();
        let base = opt_slice(fb.rri.cast::<u8>(), RRI_SIZE);
        let nidx = ptr::read_unaligned(base[RRI_NUM_INDICES_OFF..].as_ptr().cast::<c_int>());
        if nidx > 0 {
            let list = sift_pg_sys::version::exec_insert_index_tuples_plain(fb.rri, fb.vs, fb.es);
            pg_sys::list_free(list);
        }
    };
    flush_indexes(in_ctx: *mut F2CdFbCtx) -> FlushIndexes => {
        let fb = &*in_ctx.cast::<F2CdFbCtxData>();
        let base = opt_slice(fb.rri.cast::<u8>(), RRI_SIZE);
        FlushIndexes {
            indexes: ptr::read_unaligned(base[RRI_INDEX_DESCS_OFF..].as_ptr().cast::<*mut *mut sift_abi::HostRel>()),
            count: ptr::read_unaligned(base[RRI_NUM_INDICES_OFF..].as_ptr().cast::<c_int>()) as u32,
        }
    };
    flush_close(in_ctx: *mut F2CdFbCtx) => {
        let fb = &*in_ctx.cast::<F2CdFbCtxData>();
        pg_sys::ExecCloseIndices(fb.rri);
        pg_sys::FreeExecutorState(fb.es);
    };
}

#[inline]
pub fn cd_error(in_relation: *mut sift_abi::HostRel, in_kind: u32, in_msg: *const c_char) -> Result<(), SiftError> {
    let msg = unsafe { opt_c_str(in_msg) }.and_then(|c| c.to_str().ok()).unwrap_or("");
    let err = match in_kind {
        0 => SiftError::corrupt_index(msg.to_owned()),
        1 => SiftError::corrupt_other_data(msg.to_owned()),
        2 => SiftError::invariant(msg.to_owned()),
        3 => {
            let rel: pg_sys::Relation = in_relation.cast();
            let name = unsafe { opt_c_str((*(*rel).rd_rel).relname.data.as_ptr()) }
                .and_then(|c| c.to_str().ok())
                .unwrap_or("");
            SiftError::host_sqlstate(
                pg_sys::ERRCODE_T_R_SERIALIZATION_FAILURE as u32,
                format!("sift table \"{name}\": {msg}"),
            )
        }
        4 => SiftError::host_sqlstate(pg_sys::ERRCODE_NO_DATA_FOUND as u32, msg.to_owned()),
        _ => SiftError::host_sqlstate(pg_sys::ERRCODE_DISK_FULL as u32, format!("sift test: {msg}")),
    };
    Err(err)
}
