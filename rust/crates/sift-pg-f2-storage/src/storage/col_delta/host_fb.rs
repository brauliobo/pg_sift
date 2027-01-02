use super::pg_op::{sift_col_options_skip_index, sift_col_options_time_slice};
use crate::f2::manifest::col_delta::sift_col_delta_decode_col;
use crate::f2::manifest::col_delta_types::{CSiftColDeltaPatch, CSiftColDeltaStage};
use crate::f2::storage::abi::structs::CSiftF2Store;
use crate::f2::storage::col_delta::{
    CD_ATT_TID_REMAP, CD_COMPAT_NATIVE_MVCC, CMetaCommon, check_interrupts, run_pg, sift_cd_pg_col_info,
};
use crate::f2::storage::l0::ops::CStageBy;
use crate::f2::storage::l0::ops::stage::updates::take_update;
use crate::f2::storage::root::rel::rel::{sift_f2_rel, sift_part_spec_clone_options};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps as _, McxtRef, pg_try_call};
use sift_pg_table::types::CTxnStage;
pub unsafe extern "C" fn sift_rs_cd_host_filter_vis(
    vis_ctx: *mut sift_pg_table::leaf::CColHostVis,
    tidx: *const sift_pg_col::host::types::CTidIndexEntry,
    tids: *const u64,
    nrows: u16,
    sel_mask: *mut u64,
) -> u16 {
    unsafe {
        let hv = &*vis_ctx;
        let t = &*tidx;
        crate::f2::manifest::fm_entry::sift_vis_f2_granule_filter(
            &mut *hv.vis.cast(),
            &mut *hv.guard.cast(),
            t.tid_min,
            t.tid_max,
            opt_slice(tids, usize::from(nrows)),
            sift_pg_base::guard::opt_slice_mut(sel_mask, usize::from(nrows).div_ceil(64)),
        )
    }
}
pub unsafe extern "C" fn sift_rs_cd_host_needs_vet(_store: *const CSiftF2Store, meta: *const CMetaCommon) -> bool {
    unsafe { ((*meta).compat_flags & CD_COMPAT_NATIVE_MVCC) == 0 }
}
fn host_load_options_impl(rel: &HostRel, st_ref: &mut CSiftF2Store, cx: McxtRef<'_>) -> Result<(), SiftError> {
    unsafe {
        let (r_raw, f_raw, skip_s, tslice_s, track) = pg_try_call(|| {
            (
                crate::host::sift_col_rel_private(rel.as_ptr(), cx.as_ptr()),
                sift_f2_rel(rel.as_ptr()),
                sift_col_options_skip_index(rel.as_ptr()),
                sift_col_options_time_slice(rel.as_ptr()),
                (crate::host::bindings().f1.sift_col_track_on)(rel.as_ptr()),
            )
        })?;
        let mut schema = ptr::null();
        sift_cd_pg_col_info(
            ptr::null_mut(),
            r_raw.cast(),
            0,
            ptr::null_mut(),
            &mut schema,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let f = &*f_raw;
        let copy_text = |text: &CStr| cx.alloc_slice(text.to_bytes_with_nul()).map(|s| s.as_mut_ptr().cast::<c_char>());
        let empty = copy_text(c"")?;
        st_ref.opts.key_order = empty;
        st_ref.opts.paths = empty;
        st_ref.opts.compression = empty;
        st_ref.opts.scope = empty;
        st_ref.opts.connect = empty;
        st_ref.opts.preagg = empty;
        st_ref.opts.sketches = empty;
        st_ref.opts.skip_index = copy_text(if skip_s.is_null() { c"" } else { CStr::from_ptr(skip_s) })?;
        st_ref.opts.time_slice = copy_text(if tslice_s.is_null() { c"" } else { CStr::from_ptr(tslice_s) })?;
        st_ref.opts.auto_maint = true;
        st_ref.opts.vacuum_truncate = true;
        st_ref.opts.track_changes = track;
        st_ref.host_data = r_raw;
        st_ref.schema = schema.cast_mut();
        let nc = f.ncols();
        st_ref.ncols = nc as c_int;
        st_ref.kinds = if f.kinds().is_empty() { ptr::null_mut() } else { cx.alloc_slice(f.kinds())?.as_mut_ptr() };
        st_ref.hints = if f.hints().is_empty() { ptr::null_mut() } else { cx.alloc_slice(f.hints())?.as_mut_ptr() };
        st_ref.scales = if f.scales().is_empty() { ptr::null_mut() } else { cx.alloc_slice(f.scales())?.as_mut_ptr() };
        st_ref.parent = if f.parent().is_empty() { ptr::null_mut() } else { cx.alloc_slice(f.parent())?.as_mut_ptr() };
        st_ref.has_groups = f.has_groups;
        st_ref.time_unit = f.time_unit;
        st_ref.epoch_kind = f.epoch_kind;
        st_ref.epoch_mult = f.epoch_mult;
        let natts = st_ref.natts.max(0) as usize;
        let att_first = cx.alloc_zeroed_slice::<c_int>(natts + 1)?;
        att_first.fill(-1);
        let leaf_attno = cx.alloc_zeroed_slice::<i16>(nc.max(1))?;
        for i in (0..nc).rev() {
            let attno = (*schema).cols()[i].attno;
            let mut is_json = false;
            sift_cd_pg_col_info(
                ptr::null_mut(),
                r_raw.cast(),
                c_int::from(attno),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut is_json,
            );
            leaf_attno[i] = attno;
            if let Some(first) = att_first.get_mut(attno as usize) {
                *first = i as c_int;
            }
            st_ref.has_jsonb = st_ref.has_jsonb || is_json;
        }
        st_ref.att_first = att_first.as_mut_ptr();
        st_ref.leaf_attno = leaf_attno.as_mut_ptr();
        st_ref.key_leaf =
            if f.key_leaf().is_empty() { ptr::null_mut() } else { cx.alloc_slice(f.key_leaf())?.as_mut_ptr() };
        st_ref.key_len =
            if f.key_len().is_empty() { ptr::null_mut() } else { cx.alloc_slice(f.key_len())?.as_mut_ptr() };
        st_ref.key_attno =
            if f.key_attno().is_empty() { ptr::null_mut() } else { cx.alloc_slice(f.key_attno())?.as_mut_ptr() };
        let key_name = cx.alloc_zeroed_slice::<*const c_char>(nc.max(1))?;
        for (i, slot) in key_name.iter_mut().take(nc).enumerate() {
            if let Some((_, key)) = f.key_leaf_entry(i) {
                let name = cx.alloc_zeroed_slice::<u8>(key.len() + 1)?;
                name[..key.len()].copy_from_slice(key);
                *slot = name.as_ptr().cast();
            }
        }
        st_ref.key_name = key_name.as_mut_ptr();
        st_ref.has_keys = f.has_keys;
        st_ref.nkey = f.nkey() as c_int;
        st_ref.key_cols[..f.nkey()].copy_from_slice(f.key_cols());
        st_ref.spec = pg_try_call(|| sift_part_spec_clone_options(&f.spec, cx.as_ptr()))?;
        st_ref.spec.kinds = st_ref.kinds;
        st_ref.spec.hints = st_ref.hints;
        st_ref.spec.scales = st_ref.scales;
        st_ref.spec.sort_cols = st_ref.key_cols.as_mut_ptr();
        st_ref.spec.key_leaf = if st_ref.has_keys { st_ref.key_leaf } else { ptr::null_mut() };
        st_ref.spec.parent = if st_ref.has_groups { st_ref.parent } else { ptr::null_mut() };
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_cd_host_load_options(rel: *mut HostRel, s: *mut CSiftF2Store, cx: *mut HostMemCtx) {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_pg(Some(open), || host_load_options_impl(open, &mut *s, McxtRef::from_raw(cx)));
    }
}
pub unsafe extern "C" fn sift_rs_cd_host_reset_shred(rel: *mut HostRel, _store: *const CSiftF2Store) {
    let mut shred = ptr::null_mut();
    unsafe {
        sift_cd_pg_col_info(rel, ptr::null(), 0, &mut shred, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        (crate::host::bindings().root.sift_col_shred_reset_keys)(
            shred.cast::<sift_pg_col::host::types::SiftColShredAdapter>().as_mut(),
        );
    }
}
pub unsafe extern "C" fn sift_rs_cd_host_key_leaf(
    s: *const CSiftF2Store,
    attno: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    unsafe {
        if s.is_null() || key.is_null() || len < 0 {
            return -1;
        }
        let (st, want) = (&*s, sift_pg_base::guard::opt_slice(key.cast::<u8>(), len.max(0) as usize));
        for c in 0..st.ncols.max(0) as usize {
            if *st.key_leaf.add(c)
                && (*st.key_attno.add(c) as c_int) == attno
                && (*st.key_len.add(c) as usize) == want.len()
            {
                let kp = *st.key_name.add(c);
                if !kp.is_null() && sift_pg_base::guard::opt_slice(kp.cast::<u8>(), want.len()) == want {
                    return c as c_int;
                }
            }
        }
        -1
    }
}
fn record_new_tid(record: &[u8], h: &SiftColDeltaEntryHdr) -> Result<u64, SiftError> {
    let payload = record
        .get(core::mem::size_of::<SiftColDeltaEntryHdr>()..)
        .ok_or_else(|| SiftError::invariant("invalid staged column delta record"))?;
    let mut p = payload.as_ptr();
    let end = payload.as_ptr_range().end;
    let mut patch = CSiftColDeltaPatch::default();
    for _ in 0..h.ncols {
        p = unsafe { sift_col_delta_decode_col(p, end, &mut patch) };
        if p.is_null() {
            return Err(SiftError::invariant("invalid staged column delta record"));
        }
        if patch.attnum == CD_ATT_TID_REMAP {
            return Ok(patch.val_bits);
        }
    }
    Err(SiftError::invariant("staged column delta record missing TID remap"))
}
struct RestoreGuard {
    index: *mut HostRel,
    heap: sift_pg_sys::pg::Relation,
    f: *const crate::f2::storage::abi::structs::CSiftF2Rel,
    info: *mut sift_pg_sys::pg::IndexInfo,
    estate: *mut sift_pg_sys::pg::EState,
    econtext: *mut sift_pg_sys::pg::ExprContext,
    slot: *mut sift_pg_sys::pg::TupleTableSlot,
    cells: Vec<crate::f2::storage::root::rel::rel::CSiftCell>,
}
impl Drop for RestoreGuard {
    fn drop(&mut self) {
        sift_pg_base::kept::keep_err(unsafe {
            pg_try_call(|| {
                sift_pg_sys::pg::ExecDropSingleTupleTableSlot(self.slot);
                sift_pg_sys::pg::FreeExecutorState(self.estate);
                sift_pg_sys::pg::table_close(self.heap, sift_pg_sys::pg::AccessShareLock as c_int);
            })
        });
    }
}
impl RestoreGuard {
    fn open(index: &HostRel) -> Result<Self, SiftError> {
        unsafe {
            pg_try_call(|| {
                let idx_rel = index.as_ptr();
                let f = sift_f2_rel(idx_rel);
                let indrelid = (*(*idx_rel.cast::<sift_pg_sys::pg::RelationData>()).rd_index).indrelid;
                let heap = sift_pg_sys::pg::table_open(indrelid, sift_pg_sys::pg::AccessShareLock as c_int);
                let info = sift_pg_sys::pg::BuildIndexInfo(idx_rel.cast());
                let estate = sift_pg_sys::pg::CreateExecutorState();
                let econtext = sift_pg_sys::pg::GetPerTupleExprContext(estate);
                let slot = sift_pg_sys::pg::table_slot_create(heap, ptr::null_mut());
                let cells = vec![crate::f2::storage::root::rel::rel::CSiftCell::default(); (*f).ncols().max(1)];
                (*econtext).ecxt_scantuple = slot;
                Self { index: idx_rel, heap, f, info, estate, econtext, slot, cells }
            })
        }
    }
    fn step(&mut self, st: &mut CTxnStage, new_tid: u64, old_tid: Option<u64>, by: CStageBy) -> Result<(), SiftError> {
        unsafe {
            let fetched = pg_try_call(|| {
                let mut new_ip = sift_pg_sys::pg::ItemPointerData {
                    ip_blkid: sift_pg_sys::pg::BlockIdData { bi_hi: 0, bi_lo: 0 },
                    ip_posid: 0,
                };
                let blk = (new_tid >> 16) as u32;
                new_ip.ip_blkid.bi_hi = (blk >> 16) as u16;
                new_ip.ip_blkid.bi_lo = blk as u16;
                new_ip.ip_posid = (new_tid & 0xFFFF) as u16;
                let snap_any: sift_pg_sys::pg::Snapshot = &raw mut sift_pg_sys::pg::SnapshotAnyData;
                if !sift_pg_sys::pg::table_tuple_fetch_row_version(self.heap, &raw mut new_ip, snap_any, self.slot) {
                    return false;
                }
                let mut values = [0usize; 32];
                let mut isnull = [false; 32];
                sift_pg_sys::pg::FormIndexDatum(
                    self.info,
                    self.slot,
                    self.estate,
                    values.as_mut_ptr(),
                    isnull.as_mut_ptr(),
                );
                crate::storage::root::rel::rel::sift_f2_stage_row(
                    self.index,
                    values.as_ptr().cast(),
                    isnull.as_ptr(),
                    (&raw const new_ip).cast(),
                    by,
                );
                if let Some(old) = old_tid {
                    let mut old_ip = sift_pg_sys::pg::ItemPointerData {
                        ip_blkid: sift_pg_sys::pg::BlockIdData { bi_hi: 0, bi_lo: 0 },
                        ip_posid: 0,
                    };
                    let oblk = (old >> 16) as u32;
                    old_ip.ip_blkid.bi_hi = (oblk >> 16) as u16;
                    old_ip.ip_blkid.bi_lo = oblk as u16;
                    old_ip.ip_posid = (old & 0xFFFF) as u16;
                    let mut old_key = [0u8; sift_abi::format::SIFT_BOUND_BYTES];
                    crate::storage::root::rel::rel::sift_f2_key_of(
                        sift_pg_col::am::index_api::sift_col_rel(self.index).cast(),
                        self.f,
                        self.cells.as_mut_ptr(),
                        (&raw const old_ip).cast(),
                        values.as_ptr().cast(),
                        isnull.as_ptr(),
                        old_key.as_mut_ptr(),
                    );
                    crate::storage::l0::ops::stage::api::sift_stage_delete(st, &old_key, old, by);
                }
                let _ = sift_pg_sys::pg::ExecClearTuple(self.slot);
                sift_pg_sys::pg::ResetExprContext(self.econtext);
                true
            })?;
            if !fetched {
                return Err(SiftError::invariant("the new version of a row the transaction updated is in the heap"));
            }
            Ok(())
        }
    }
}
pub fn sift_cdi_restore_updates(index: &HostRel, st: &mut CTxnStage) {
    run_pg(Some(index), || {
        let mut restore = RestoreGuard::open(index)?;

        loop {
            check_interrupts()?;
            // SAFETY: `st` is a live transaction stage.
            let Some((tid, by)) = take_update(st, None)? else { return Ok(()) };
            restore.step(st, tid, None, by)?;
        }
    });
}
pub fn sift_cdi_fallback(
    index: &HostRel,
    st: Option<&mut CTxnStage>,
    cd: &CSiftColDeltaStage,
    run: &[c_int],
) -> Result<(), SiftError> {
    unsafe {
        let mut restore = RestoreGuard::open(index)?;
        let st = st.ok_or_else(|| SiftError::invariant("missing stage for column delta restore"))?;
        for &idx in run {
            check_interrupts()?;
            let item = &opt_slice(cd.items, cd.n.max(0) as usize)[idx as usize];
            if item.rec.is_null() {
                continue;
            }
            let h = ptr::read_unaligned(item.rec.cast::<SiftColDeltaEntryHdr>());
            let old_tid = (u64::from(h.tid_blk) << 16) | u64::from(h.tid_off);
            let new_tid = record_new_tid(opt_slice(item.rec, usize::from(h.rec_bytes)), &h)?;
            let by = CStageBy { xid: h.xmin, cid: h.cid, sub: item.subxid, ..Default::default() };
            restore.step(st, new_tid, Some(old_tid), by)?;
        }
        Ok(())
    }
}
