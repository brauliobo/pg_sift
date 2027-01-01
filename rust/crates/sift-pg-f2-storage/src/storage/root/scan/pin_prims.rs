use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::root::scan::pin_win::CPinSlot;
use crate::storage::abi::base::{CColPred, CVariantExcSummary};
use crate::storage::build::scan::types::CPartPreds;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{
    ColView, F2Scan, PartPreds, SiftArena, SiftCfiltPred, SiftColPred, SiftColSchema, SiftErr, SiftPendDelIndex,
    SiftPinPart, SiftPinReplayGranule, SiftStrMemo,
};
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::McxtRef;

pub(super) unsafe fn pin_eligible(schema: &SiftColSchema, pp: &PartPreds, g: u32, want: &[bool]) -> bool {
    let mut eligible = false;
    unsafe { f2e_pin_eligible(schema, pp, g, want.as_ptr(), want.len() as c_int, &mut eligible) };
    eligible
}

pub(super) unsafe fn sift_f2s3_pin_win_take_table_try(
    cx: McxtRef<'_>,
    rel: &HostRel,
    schema: &SiftColSchema,
    pin: &mut CSiftF2PartPin,
    g: u32,
    window: &super::pin_win::PinWin<'_>,
    reuse: Option<&super::pin_win::PinPartEntry>,
    pp_out: &mut CPartPreds,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let ex = crate::f2::storage::part::pin_scan::sift_rs_f2_pin_exc(rel, pin)?;
        if window.tpreds.iter().any(|pred| crate::storage::part::pin_scan::exc_find_idx(ex, g, pred.col).is_some()) {
            return Ok(false);
        }
        let nexc = ex.len() as c_int;
        let exc = if ex.is_empty() { ptr::null() } else { ex.as_ptr() };
        let filters = reuse.map_or(window.tcf, |p| p.pp_cf.cast_mut());
        sift_pg_base::guard::host_out(false, |output, eb| {
            f2e_pin_predicates(
                cx.as_ptr(),
                rel.as_ptr(),
                schema,
                pin,
                window.tpreds.as_ptr(),
                filters,
                window.tcf_ok,
                pp_out,
                exc,
                window.tpreds.len() as c_int,
                nexc,
                reuse.is_some(),
                output,
                eb,
            )
        })
    }
}

pub(super) unsafe fn sift_f2s3_pin_win_feed_try(
    cx: McxtRef<'_>,
    rel: &HostRel,
    snap: Option<&HostSnap>,
    part_entry: &super::pin_win::PinPartEntry,
    g: u32,
    jobno: u32,
    want: &[bool],
    decided: &[bool],
    slot: &mut CPinSlot,
    new_slab_cap: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pin = part_entry.pin;
        let gd = &(*pin).granules()[g as usize];
        let mut wmask = [false; 1024];
        let nc = want.len().min(wmask.len());
        wmask[..nc].copy_from_slice(&want[..nc]);
        let dec_ptr = if decided.is_empty() { ptr::null() } else { decided.as_ptr() };
        crate::guard::call_host(|eb| {
            f2e_pin_reserve(cx.as_ptr(), part_entry.c_part.cast(), dec_ptr, wmask.as_mut_ptr(), slot, new_slab_cap, eb)
        })?;
        let part = &*(*pin).part_ptr();
        let reader = sift_pg_col::host::types::PartReader::borrow(rel, part)?;
        let slab = sift_pg_base::guard::opt_slice_mut(slot.slab.cast::<u8>(), gd.data_len as usize);
        let columns = &wmask[..usize::from(part.hdr().ncols)];
        crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into(
            reader,
            g,
            Some(columns),
            gd,
            slab,
        )?;
        slot.view = crate::f2::storage::granule::core::sift_rs_granule_open_part(reader, slab, Some(gd))?;
        crate::guard::call_host(|eb| f2e_pin_dicts(&raw mut slot.view, wmask.as_mut_ptr(), eb))?;
        slot.part = part_entry.c_part.cast();
        slot.granule = g;
        slot.job = jobno;
        slot.nrows = gd.nrows;
        slot.decided = dec_ptr;
        let mut ndead = 0u16;
        if let Some(dg) = crate::storage::l0::gbuf::dv::pin_dv_granule(rel, &*pin, g)? {
            crate::guard::call_host(|eb| {
                crate::f2::storage::l0::delvec::dv_exports::sift_r3_dv_mask64(
                    dg,
                    snap,
                    slot.dead.as_mut_ptr(),
                    &mut ndead,
                    eb,
                )
            })?;
        }
        slot.any_dead = ndead > 0;
        Ok(())
    }
}
pub(super) fn sift_f2s3_pin_win_gran_len(pin: &CSiftF2PartPin, g: u32) -> usize {
    let raw = pin.granules()[g as usize].data_len as usize;
    (raw + 7) & !7
}
pub(super) fn sift_f2s3_pin_slot_mask_and(dst: &mut [u64], mask: &[u64], nrows: u16) -> u32 {
    let nw = usize::from(nrows).div_ceil(64);
    let (mut cnt, tail_bits) = (0u32, usize::from(nrows) & 63);
    let last_mask = if tail_bits == 0 { u64::MAX } else { (1u64 << tail_bits) - 1 };
    for i in 0..nw {
        let mut w = dst[i] & mask[i];
        if i + 1 == nw {
            w &= last_mask;
        }
        dst[i] = w;
        cnt += w.count_ones();
    }
    cnt
}
unsafe extern "C" {
    pub(super) fn sift_f2s3_pin_win_init_cx_try(
        w_ptr: *mut c_void,
        drop_cb: unsafe extern "C" fn(*mut c_void),
        cx_out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
sift_pg_base::pg_extern! {
    pub(super) fn sift_f2s3_pin_win_release_part(c_part: *mut SiftPinPart);
    pub(super) fn sift_f2s3_pin_win_json_has_kinds(defs: *const sift_abi::ffi::CSiftColDef, leaves: *const c_int, nleaves: c_int) -> bool;
    pub(super) fn sift_f2s3_pin_win_scan_cx_swap(scan: *mut F2Scan, new_cx: *mut HostMemCtx) -> *mut HostMemCtx;
    pub(super) fn sift_f2s3_pin_slot_part_preds(c_part: *const SiftPinPart, npreds_out: *mut c_int, cf_out: *mut *const SiftCfiltPred, cf_stride_out: *mut usize);
    pub(super) fn sift_f2s3_pin_slot_err_serial(err: *mut SiftErr, k: c_int);
    pub(super) fn sift_f2s3_pin_slot_decode_view_a(c_part: *const SiftPinPart, view: *const CGranuleView, nrows_gran: u32, arena: *mut SiftArena, err: *mut SiftErr, memo: *const SiftStrMemo, leaf: c_int, codes: bool, rows: *const u16, nrows: c_int, out: *mut ColView) -> bool;
    fn f2e_pin_eligible(schema: *const SiftColSchema, pp: *const PartPreds, granule: u32, want: *const bool, ncols: i32, eligible: *mut bool);
    pub(super) fn sift_f2s3_pin_win_memo_new(arena: *mut SiftArena) -> *mut SiftStrMemo;
}
sift_pg_base::pg_status! {
    pub(super) fn sift_f2s3_pin_win_attach_part_try(cx: *mut HostMemCtx, schema: *const SiftColSchema, pin: *mut CSiftF2PartPin, pp: *const PartPreds, preds: *const SiftColPred, npreds: c_int, tids_unneeded: bool, host: *const c_void, c_part_out: *mut *mut SiftPinPart, part_gen_out: *mut u64, pp_cf_out: *mut *const SiftCfiltPred);
    pub(super) fn sift_f2s3_pin_win_take_check_try(s: *mut F2Scan, pin: *mut CSiftF2PartPin, pp: *const PartPreds, g: u32, decided: *const bool, px: *const SiftPendDelIndex, part_ok: *const c_void, part_arg: *mut c_void, ok_out: *mut bool, preds_out: *mut *const SiftColPred, npreds_out: *mut c_int, tids_unneeded_out: *mut bool);
    pub(super) fn sift_f2s3_pin_win_table_preds_try(cx: *mut HostMemCtx, schema: *const SiftColSchema, preds: *const SiftColPred, npreds: c_int, tcf_out: *mut *mut SiftCfiltPred, tcf_ok_out: *mut *mut bool, ok_out: *mut bool);
    pub(super) fn sift_f2s3_pin_win_replay_try(rel: *mut HostRel, snap: *mut HostSnap, scan: *mut F2Scan, replay: *const c_void, replay_arg: *mut c_void, c_part: *const SiftPinPart, g: u32, preloaded: *const SiftPinReplayGranule);
    pub(super) fn sift_f2s3_pin_win_drain_batch_try(rel: *mut HostRel, snap: *mut HostSnap, scan: *mut F2Scan, replay: *const c_void, replay_arg: *mut c_void, c_part: *const SiftPinPart, gids: *const u32, decideds: *const *const bool, n: c_int);
    fn f2e_pin_dicts(view: *mut CGranuleView, want: *const bool);
    fn f2e_pin_reserve(cx: *mut HostMemCtx, part: *mut sift_pg_col::host::types::CSiftPart, decided: *const bool, want: *mut bool, slot: *mut CPinSlot, capacity: usize);
    fn f2e_pin_predicates(cx: *mut HostMemCtx, rel: *mut HostRel, schema: *const SiftColSchema, pin: *const CSiftF2PartPin, preds: *const CColPred, filters: *mut c_void, valid: *const bool, pp: *mut CPartPreds, exceptions: *const CVariantExcSummary, count: i32, nexc: i32, reuse: bool, ready: *mut bool);
}
