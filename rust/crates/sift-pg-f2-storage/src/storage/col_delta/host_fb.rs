use super::pg_op::{sift_col_options_skip_index, sift_col_options_time_slice, sift_col_track_on};
use crate::f2::manifest::col_delta::sift_col_delta_decode_col;
use crate::f2::manifest::col_delta_types::{CSiftColDeltaPatch, CSiftColDeltaStage};
use crate::f2::storage::abi::structs::CSiftF2Store;
use crate::f2::storage::col_delta::{
    CD_ATT_TID_REMAP, CD_COMPAT_NATIVE_MVCC, CMetaCommon, check_interrupts, run_pg, sift_cd_pg_col_info,
    sift_cd_pg_restore_close_try, sift_cd_pg_restore_open_try, sift_cd_pg_restore_step_try,
};
use crate::f2::storage::l0::ops::CStageBy;
use crate::f2::storage::l0::ops::stage::updates::take_update;
use crate::f2::storage::root::rel::rel::{sift_f2_rel, sift_part_spec_clone_options};
use crate::host::sift_col_shred_reset_keys;
use core::ffi::{CStr, c_char, c_int, c_void};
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
fn copy_columns<T: Copy>(cx: McxtRef<'_>, values: Option<&[T]>) -> Result<*mut T, SiftError> {
    match values {
        Some(values) => Ok(cx.alloc_slice(values)?.as_mut_ptr()),
        None => Ok(ptr::null_mut()),
    }
}
unsafe fn host_load_options_impl(rel: &HostRel, st_ref: &mut CSiftF2Store, cx: McxtRef<'_>) -> Result<(), SiftError> {
    unsafe {
        let (r_raw, f_raw, skip_s, tslice_s, track) = pg_try_call(|| {
            (
                crate::host::sift_col_rel_private(rel.as_ptr(), cx.as_ptr()),
                sift_f2_rel(rel.as_ptr()),
                sift_col_options_skip_index(rel.as_ptr()),
                sift_col_options_time_slice(rel.as_ptr()),
                sift_col_track_on(rel.as_ptr()),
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
        st_ref.ncols = f.ncols;
        let nc = f.ncols.max(0) as usize;
        st_ref.kinds = copy_columns(cx, (!f.kinds.is_null()).then(|| opt_slice(f.kinds, nc)))?;
        st_ref.hints = copy_columns(cx, (!f.hints.is_null()).then(|| opt_slice(f.hints, nc)))?;
        st_ref.scales = copy_columns(cx, (!f.scales.is_null()).then(|| opt_slice(f.scales, nc)))?;
        st_ref.parent = copy_columns(cx, (!f.parent.is_null()).then(|| opt_slice(f.parent, nc)))?;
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
        st_ref.key_leaf = copy_columns(cx, (!f.key_leaf.is_null()).then(|| opt_slice(f.key_leaf, nc)))?;
        st_ref.key_len = copy_columns(cx, (!f.key_len.is_null()).then(|| opt_slice(f.key_len, nc)))?;
        st_ref.key_attno = copy_columns(cx, (!f.key_attno.is_null()).then(|| opt_slice(f.key_attno, nc)))?;
        let key_name = cx.alloc_zeroed_slice::<*const c_char>(nc.max(1))?;
        let lengths = opt_slice(f.key_len, nc);
        for (i, &key) in opt_slice(f.key, nc).iter().enumerate() {
            if !key.is_null() {
                let n = usize::from(lengths[i]);
                let name = cx.alloc_zeroed_slice::<c_char>(n + 1)?;
                name[..n].copy_from_slice(opt_slice(key, n));
                key_name[i] = name.as_ptr();
            }
        }
        st_ref.key_name = key_name.as_mut_ptr();
        st_ref.has_keys = f.has_keys;
        st_ref.nkey = f.nkey;
        st_ref.key_cols = f.key_cols;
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
    run_pg(rel, || unsafe { host_load_options_impl(&*rel, &mut *s, McxtRef::from_raw(cx)) });
}
pub unsafe extern "C" fn sift_rs_cd_host_reset_shred(rel: *mut HostRel, _store: *const CSiftF2Store) {
    let mut shred = ptr::null_mut();
    unsafe {
        sift_cd_pg_col_info(rel, ptr::null(), 0, &mut shred, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        sift_col_shred_reset_keys(shred.cast());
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
    rc: *mut c_void,
}
impl Drop for RestoreGuard {
    fn drop(&mut self) {
        if !self.rc.is_null() {
            let _ = unsafe { sift_pg_base::host_result!(sift_cd_pg_restore_close_try(self.rc)) };
            self.rc = ptr::null_mut();
        }
    }
}
impl RestoreGuard {
    fn open(index: &HostRel) -> Result<Self, SiftError> {
        let mut rc = ptr::null_mut();
        unsafe {
            sift_pg_base::host_result!(sift_cd_pg_restore_open_try(index.as_ptr(), &mut rc))?;
        }
        Ok(Self { rc })
    }
    unsafe fn step(
        &self,
        st: &mut CTxnStage,
        new_tid: u64,
        old_tid: Option<u64>,
        by: CStageBy,
    ) -> Result<(), SiftError> {
        unsafe {
            sift_pg_base::host_result!(sift_cd_pg_restore_step_try(
                self.rc,
                ptr::from_mut(st).cast(),
                new_tid,
                old_tid.unwrap_or_default(),
                old_tid.is_some(),
                by
            ))
        }
    }
}
pub unsafe extern "C" fn sift_cdi_restore_updates(index: *mut HostRel, st: *mut CTxnStage) {
    run_pg(index, || unsafe {
        let restore = RestoreGuard::open(&*index)?;
        let st = st.as_mut().ok_or_else(|| SiftError::invariant("missing stage for column delta restore"))?;
        loop {
            check_interrupts()?;
            let Some((tid, by)) = take_update(st, None)? else { return Ok(()) };
            restore.step(st, tid, None, by)?;
        }
    });
}
pub unsafe fn sift_cdi_fallback(
    index: &HostRel,
    st: Option<&mut CTxnStage>,
    cd: &CSiftColDeltaStage,
    run: &[c_int],
) -> Result<(), SiftError> {
    unsafe {
        let restore = RestoreGuard::open(index)?;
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
