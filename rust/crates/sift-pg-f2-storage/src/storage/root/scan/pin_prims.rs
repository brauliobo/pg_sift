use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::compact::hybrid::ops::CSiftZone;
use crate::f2::storage::root::scan::pin_win::CPinSlot;
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
pub(super) struct SiftF2s3PinWinCheckGranTryArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(super) rel: *mut HostRel,
    pub(super) schema: *const c_void,
    pub(super) pin: *mut CSiftF2PartPin,
    pub(super) pp: *const c_void,
    pub(super) g: u32,
    pub(super) want: *const bool,
    pub(super) ncols: c_int,
    pub(super) zone_leaf: c_int,
    pub(super) nrows_out: &'a0 mut u16,
    pub(super) data_len_out: &'a1 mut u32,
    pub(super) ok_out: &'a2 mut bool,
    pub(super) has_zone_out: &'a3 mut bool,
    pub(super) z_out: &'a4 mut CSiftZone,
}
pub(super) unsafe fn sift_f2s3_pin_win_check_gran_try(
    SiftF2s3PinWinCheckGranTryArgs {
        rel,
        schema,
        pin,
        pp,
        g,
        want,
        ncols,
        zone_leaf,
        nrows_out,
        data_len_out,
        ok_out,
        has_zone_out,
        z_out,
    }: SiftF2s3PinWinCheckGranTryArgs<'_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gd = &*(*pin).gdir.add(g as usize);
        *nrows_out = gd.nrows;
        *data_len_out = gd.data_len;
        let mut eligible_out = false;
        f2e_pin_eligible(
            schema.cast_mut(),
            pp.cast_mut(),
            g,
            want,
            ncols,
            &mut eligible_out,
        );
        *ok_out = eligible_out;
        *has_zone_out = false;
        if eligible_out && zone_leaf >= 0 {
            let zptr = crate::f2::storage::part::pin_scan::pin_zones(rel, pin.cast(), zone_leaf)?;
            if !zptr.is_null() {
                *has_zone_out = true;
                *z_out = *zptr.cast::<CSiftZone>().add(g as usize);
            }
        }
        Ok(())
    }
}
pub(super) struct SiftF2s3PinWinTakeTableTryArgs<'a0> {
    pub(super) cx: *mut HostMemCtx,
    pub(super) rel: *mut HostRel,
    pub(super) schema: *const c_void,
    pub(super) _host: *const c_void,
    pub(super) pin: *const CSiftF2PartPin,
    pub(super) g: u32,
    pub(super) tpreds: *const c_void,
    pub(super) ntpreds: c_int,
    pub(super) tcf: *const c_void,
    pub(super) tcf_ok: *const bool,
    pub(super) last_same: bool,
    pub(super) last_cf: *const c_void,
    pub(super) pp_out: *mut c_void,
    pub(super) ok_out: &'a0 mut bool,
}
pub(super) unsafe fn sift_f2s3_pin_win_take_table_try(
    SiftF2s3PinWinTakeTableTryArgs {
        cx,
        rel,
        schema,
        _host,
        pin,
        g,
        tpreds,
        ntpreds,
        tcf,
        tcf_ok,
        last_same,
        last_cf,
        pp_out,
        ok_out,
    }: SiftF2s3PinWinTakeTableTryArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut exc = core::ptr::null();
        let mut nexc: c_int = 0;
        crate::f2::storage::part::pin_scan::sift_rs_f2_pin_exc(
            rel,
            pin.cast_mut().cast(),
            &mut nexc,
            &mut exc,
        )?;
        let ntp = usize::try_from(ntpreds).unwrap_or(0);
        for k in 0..ntp {
            let col = *tpreds.byte_add(k * 32).cast::<c_int>();
            if crate::f2::storage::part::pin_scan::sift_f2_exc_has(exc, nexc, g, col) {
                *ok_out = false;
                return Ok(());
            }
        }
        let ready = sift_pg_base::guard::host_out(false, |output, eb| {
            f2e_pin_predicates(
                cx,
                rel,
                schema.cast_mut(),
                pin.cast_mut(),
                tpreds.cast_mut(),
                if last_same { last_cf } else { tcf }.cast_mut(),
                tcf_ok,
                pp_out,
                exc.cast_mut().cast(),
                ntpreds,
                nexc,
                last_same,
                output,
                eb,
            )
        })?;
        *ok_out = ready;
        Ok(())
    }
}
pub(super) struct SiftF2s3PinWinFeedTryArgs<'a0> {
    pub(super) cx: *mut HostMemCtx,
    pub(super) rel: *mut HostRel,
    pub(super) snap: *mut HostSnap,
    pub(super) c_part: *const c_void,
    pub(super) g: u32,
    pub(super) jobno: u32,
    pub(super) want: *const bool,
    pub(super) ncols: c_int,
    pub(super) decided: *const bool,
    pub(super) slot: &'a0 mut CPinSlot,
    pub(super) new_slab_cap: usize,
}
pub(super) unsafe fn sift_f2s3_pin_win_feed_try(
    SiftF2s3PinWinFeedTryArgs {
        cx,
        rel,
        snap,
        c_part,
        g,
        jobno,
        want,
        ncols,
        decided,
        slot,
        new_slab_cap,
    }: SiftF2s3PinWinFeedTryArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pin = *c_part.cast::<*mut CSiftF2PartPin>();
        let gd = &*(*pin).gdir.add(g as usize);
        let mut wmask = [false; 1024];
        let nc = usize::try_from(ncols).unwrap_or(0).min(wmask.len());
        core::ptr::copy_nonoverlapping(want, wmask.as_mut_ptr(), nc);
        host_result!(f2e_pin_reserve(
            cx,
            c_part.cast_mut().cast(),
            decided,
            wmask.as_mut_ptr(),
            slot,
            new_slab_cap
        ))?;
        let slab = (*slot).slab;
        crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into(
            rel,
            (*pin).part,
            g,
            wmask.as_ptr(),
            gd,
            slab.cast(),
        )?;
        crate::f2::storage::granule::core::sift_rs_granule_open_part(
            rel,
            (*pin).part,
            slab.cast(),
            gd.data_len,
            gd,
            &mut (*slot).view,
        )?;
        host_result!(f2e_pin_dicts(&raw mut (*slot).view, wmask.as_mut_ptr()))?;
        (*slot).part = c_part.cast();
        (*slot).granule = g;
        (*slot).job = jobno;
        (*slot).nrows = gd.nrows;
        (*slot).decided = decided;
        let dg = sift_pg_base::guard::result_out(core::ptr::null(), |out| {
            crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule(rel, pin.cast(), g, out)
        })?;
        let mut ndead = 0u16;
        if !dg.is_null() {
            host_result!(
                crate::f2::storage::l0::delvec::dv_exports::sift_r3_dv_mask64(
                    dg,
                    snap,
                    (*slot).dead.as_mut_ptr(),
                    &mut ndead
                )
            )?;
        }
        (*slot).any_dead = ndead > 0;
        Ok(())
    }
}
pub(super) unsafe fn sift_f2s3_pin_win_read_tids_try(
    rel: *mut HostRel,
    c_part: *const c_void,
    g: u32,
    tids_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pin = *c_part.cast::<*mut CSiftF2PartPin>();
        let part = (*pin).part;
        let gd = &*(*pin).gdir.add(g as usize);
        let ncols = usize::from((*part).hdr.ncols).max(1);
        let none = vec![false; ncols];
        let rec = crate::f2::storage::common::pg_alloc_cur(
            usize::try_from(gd.data_len).unwrap_or(0).max(1),
            false,
        )?;
        let rg = crate::f2::storage::common::PgFreePtr(rec.cast());
        crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into(
            rel,
            part,
            g,
            none.as_ptr(),
            gd,
            rg.0.cast(),
        )?;
        let mut v: CGranuleView = FromZeros::new_zeroed();
        crate::f2::storage::granule::core::sift_rs_granule_open_part(
            rel,
            part,
            rg.0.cast(),
            gd.data_len,
            gd,
            &mut v,
        )?;
        crate::f2::storage::granule::core::sift_rs_granule_tids_head(
            &v,
            c_int::from(gd.nrows),
            tids_out,
        )?;
        Ok(())
    }
}
pub(super) unsafe fn sift_f2s3_pin_win_gran_len(pin: *const CSiftF2PartPin, g: u32) -> usize {
    let raw = unsafe { (*(*pin).gdir.add(g as usize)).data_len as usize };
    (raw + 7) & !7
}
pub(super) unsafe fn sift_f2s3_pin_slot_mask_and(
    dst: *mut u64,
    mask: *const u64,
    nrows: u16,
) -> u32 {
    let nw = usize::from(nrows).div_ceil(64);
    let (mut cnt, tail_bits) = (0u32, usize::from(nrows) & 63);
    let last_mask = if tail_bits == 0 {
        u64::MAX
    } else {
        (1u64 << tail_bits) - 1
    };
    for i in 0..nw {
        unsafe {
            let mut w = (*dst.add(i)) & (*mask.add(i));
            if i + 1 == nw {
                w &= last_mask;
            }
            *dst.add(i) = w;
            cnt += w.count_ones();
        }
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
    pub(super) fn sift_f2s3_pin_win_release_part(c_part: *mut c_void);
    pub(super) fn sift_f2s3_pin_win_memo_new(arena: *mut c_void) -> *mut c_void;
    pub(super) fn sift_f2s3_pin_win_attach_part_try(
        cx: *mut HostMemCtx,
        schema: *const c_void,
        pin: *mut CSiftF2PartPin,
        pp: *const c_void,
        preds: *const c_void,
        npreds: c_int,
        tids_unneeded: bool,
        host: *const c_void,
        c_part_out: *mut *mut c_void,
        part_gen_out: *mut u64,
        pp_cf_out: *mut *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_pin_win_take_check_try(
        s: *mut c_void,
        pin: *mut CSiftF2PartPin,
        pp: *const c_void,
        g: u32,
        decided: *const bool,
        px: *const c_void,
        part_ok: *const c_void,
        part_arg: *mut c_void,
        ok_out: *mut bool,
        preds_out: *mut *const c_void,
        npreds_out: *mut c_int,
        tids_unneeded_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_pin_win_table_preds_try(
        cx: *mut HostMemCtx,
        schema: *const c_void,
        preds: *const c_void,
        npreds: c_int,
        tcf_out: *mut *mut c_void,
        tcf_ok_out: *mut *mut bool,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_pin_win_replay_try(
        rel: *mut HostRel,
        snap: *mut HostSnap,
        scan: *mut c_void,
        replay: *const c_void,
        replay_arg: *mut c_void,
        c_part: *const c_void,
        g: u32,
        preloaded: *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_pin_win_drain_batch_try(
        rel: *mut HostRel,
        snap: *mut HostSnap,
        scan: *mut c_void,
        replay: *const c_void,
        replay_arg: *mut c_void,
        c_part: *const c_void,
        gids: *const u32,
        decideds: *const *const bool,
        n: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_pin_win_json_has_kinds(
        defs: *const c_void,
        leaves: *const c_int,
        nleaves: c_int,
    ) -> bool;
    pub(super) fn sift_f2s3_pin_win_scan_cx_swap(
        scan: *mut c_void,
        new_cx: *mut HostMemCtx,
    ) -> *mut HostMemCtx;
    pub(super) fn sift_f2s3_pin_slot_part_preds(
        c_part: *const c_void,
        npreds_out: *mut c_int,
        cf_out: *mut *const c_void,
        cf_stride_out: *mut usize,
    );
    pub(super) fn sift_f2s3_pin_slot_err_serial(err: *mut c_void, k: c_int);
    pub(super) fn sift_f2s3_pin_slot_decode_view_a(
        c_part: *const c_void,
        view: *const CGranuleView,
        nrows_gran: u32,
        arena: *mut c_void,
        err: *mut c_void,
        memo: *const c_void,
        leaf: c_int,
        codes: bool,
        rows: *const u16,
        nrows: c_int,
        out: *mut c_void,
    ) -> bool;
    fn f2e_pin_dicts(
        view: *mut CGranuleView,
        want: *const bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_pin_reserve(
        cx: *mut HostMemCtx,
        part: *mut sift_pg_col::host::types::CSiftPart,
        decided: *const bool,
        want: *mut bool,
        slot: *mut CPinSlot,
        capacity: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_pin_predicates(
        cx: *mut HostMemCtx,
        rel: *mut HostRel,
        schema: *mut c_void,
        pin: *mut CSiftF2PartPin,
        preds: *mut c_void,
        filters: *mut c_void,
        valid: *const bool,
        pp: *mut c_void,
        exceptions: *mut c_void,
        count: i32,
        nexc: i32,
        reuse: bool,
        ready: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_pin_eligible(
        schema: *mut c_void,
        pp: *mut c_void,
        granule: u32,
        want: *const bool,
        ncols: i32,
        eligible: *mut bool,
    );
}
