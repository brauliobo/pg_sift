use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::compact::hybrid::ops::CSiftZone;
use crate::f2::storage::root::scan::pin_win::CPinSlot;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{
    ColView, F2Scan, PartPreds, SiftArena, SiftCfiltPred, SiftColPred, SiftColSchema, SiftErr, SiftPendDelIndex,
    SiftPinPart, SiftPinReplayGranule, SiftStrMemo,
};
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::McxtRef;

pub(super) unsafe fn sift_f2s3_pin_win_check_gran_try(
    rel: &HostRel,
    schema: &SiftColSchema,
    pin: &mut CSiftF2PartPin,
    pp: &PartPreds,
    g: u32,
    want: &[bool],
    zone_leaf: c_int,
    nrows_out: &mut u16,
    data_len_out: &mut u32,
    ok_out: &mut bool,
    has_zone_out: &mut bool,
    z_out: &mut CSiftZone,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gd = &pin.granules()[g as usize];
        *nrows_out = gd.nrows;
        *data_len_out = gd.data_len;
        let mut eligible_out = false;
        f2e_pin_eligible(
            crate::host::input_ptr(ptr::from_ref(schema)),
            ptr::from_ref(pp).cast_mut(),
            g,
            want.as_ptr(),
            want.len() as c_int,
            &mut eligible_out,
        );
        *ok_out = eligible_out;
        *has_zone_out = false;
        if eligible_out && zone_leaf >= 0 {
            if let Some(zones) = crate::f2::storage::part::pin_scan::sift_rs_f2_pin_zones(rel, pin, zone_leaf)? {
                *has_zone_out = true;
                *z_out = *zones.as_ptr().cast::<CSiftZone>().add(g as usize);
            }
        }
        Ok(())
    }
}

pub(super) unsafe fn sift_f2s3_pin_win_take_table_try(
    cx: McxtRef<'_>,
    rel: &HostRel,
    schema: &SiftColSchema,
    pin: &mut CSiftF2PartPin,
    g: u32,
    window: &super::pin_win::PinWin<'_>,
    reuse: Option<&super::pin_win::PinPartEntry>,
    pp_out: &mut [u8],
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let ex = crate::f2::storage::part::pin_scan::sift_rs_f2_pin_exc(rel, pin)?;
        let (exc, nexc) = (if ex.is_empty() { ptr::null() } else { ex.as_ptr() }, ex.len() as c_int);
        let ntp = usize::try_from(window.ntpreds).unwrap_or(0);
        if !window.tpreds.is_null() {
            for k in 0..ntp {
                let col = *window.tpreds.byte_add(k * 32).cast::<c_int>();
                if crate::f2::storage::part::pin_scan::sift_f2_exc_has(exc, nexc, g, col) {
                    return Ok(false);
                }
            }
        }
        let filters = reuse.map_or(window.tcf, |p| p.pp_cf.cast_mut());
        sift_pg_base::guard::host_out(false, |output, eb| {
            f2e_pin_predicates(
                cx.as_ptr(),
                rel.as_ptr(),
                ptr::from_ref(schema).cast_mut(),
                ptr::from_mut(pin),
                window.tpreds.cast_mut(),
                filters,
                window.tcf_ok,
                pp_out.as_mut_ptr().cast(),
                crate::host::input_ptr(exc),
                window.ntpreds,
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
        let pin = *part_entry.c_part.cast::<*mut CSiftF2PartPin>();
        let gd = &(*pin).granules()[g as usize];
        let mut wmask = [false; 1024];
        let nc = want.len().min(wmask.len());
        wmask[..nc].copy_from_slice(&want[..nc]);
        let dec_ptr = if decided.is_empty() { ptr::null() } else { decided.as_ptr() };
        crate::guard::call_host(|eb| {
            f2e_pin_reserve(cx.as_ptr(), part_entry.c_part.cast(), dec_ptr, wmask.as_mut_ptr(), slot, new_slab_cap, eb)
        })?;
        let slab = slot.slab;
        crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into(
            sift_pg_col::host::types::PartReader::borrow(rel, (*pin).part_ptr())?,
            g,
            Some(&wmask[..usize::from((*(*pin).part_ptr()).hdr().ncols)]),
            gd,
            sift_pg_base::guard::opt_slice_mut(slab.cast(), gd.data_len as usize),
        )?;
        slot.view = crate::f2::storage::granule::core::sift_rs_granule_open_part(
            sift_pg_col::host::types::PartReader::borrow(rel, (*pin).part_ptr())?,
            sift_pg_base::guard::opt_slice(slab.cast::<u8>(), gd.data_len as usize),
            Some(gd),
        )?;
        crate::guard::call_host(|eb| f2e_pin_dicts(&raw mut slot.view, wmask.as_mut_ptr(), eb))?;
        slot.part = part_entry.c_part.cast();
        slot.granule = g;
        slot.job = jobno;
        slot.nrows = gd.nrows;
        slot.decided = dec_ptr;
        let dg = sift_pg_base::guard::result_out(core::ptr::null(), |out| {
            crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule(rel.as_ptr(), pin.cast(), g, out)
        })?;
        let mut ndead = 0u16;
        if !dg.is_null() {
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
pub(super) unsafe fn sift_f2s3_pin_win_read_tids_try(
    rel: &HostRel,
    part_entry: &super::pin_win::PinPartEntry,
    g: u32,
    tids_out: &mut [u64],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pin = *part_entry.c_part.cast::<*mut CSiftF2PartPin>();
        let part = (*pin).part_ptr();
        let gd = &(*pin).granules()[g as usize];
        let ncols = usize::from((*part).hdr().ncols).max(1);
        let none = vec![false; ncols];
        let rec = crate::f2::storage::common::pg_alloc_cur(usize::try_from(gd.data_len).unwrap_or(0).max(1), false)?;
        let rg = crate::f2::storage::common::PgFreePtr(rec.cast());
        crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into(
            sift_pg_col::host::types::PartReader::borrow(rel, part)?,
            g,
            Some(&none[..usize::from((*part).hdr().ncols)]),
            gd,
            sift_pg_base::guard::opt_slice_mut(rg.0.cast(), gd.data_len as usize),
        )?;
        let v = crate::f2::storage::granule::core::sift_rs_granule_open_part(
            sift_pg_col::host::types::PartReader::borrow(rel, part)?,
            sift_pg_base::guard::opt_slice(rg.0.cast::<u8>(), gd.data_len as usize),
            Some(gd),
        )?;
        crate::f2::storage::granule::core::sift_rs_granule_tids_head(&v, &mut tids_out[..usize::from(gd.nrows)])?;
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
    fn f2e_pin_eligible(schema: *mut sift_abi::handles::SiftColSchema, pp: *mut sift_abi::handles::PartPreds, granule: u32, want: *const bool, ncols: i32, eligible: *mut bool);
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
    fn f2e_pin_predicates(cx: *mut HostMemCtx, rel: *mut HostRel, schema: *mut sift_abi::handles::SiftColSchema, pin: *mut CSiftF2PartPin, preds: *mut c_void, filters: *mut c_void, valid: *const bool, pp: *mut c_void, exceptions: *mut c_void, count: i32, nexc: i32, reuse: bool, ready: *mut bool);
}
