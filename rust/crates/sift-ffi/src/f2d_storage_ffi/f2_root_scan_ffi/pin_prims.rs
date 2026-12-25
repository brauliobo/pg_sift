//! Thin `F2rCall` opcode wrappers for `pin_win` and `pin_slot` (ops 121..138).

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi_structs::CSiftF2PartPin;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_scan_ffi::pin_win::CPinSlot;
use crate::f2d_storage_ffi::granule_abi::CGranuleView;
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftZone;

pub(super) unsafe fn sift_f2s3_pin_win_init_cx_try(
    w_ptr: *mut c_void,
    drop_cb: unsafe extern "C" fn(*mut c_void),
    cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = w_ptr;
    c.p[1] = drop_cb as *mut c_void;
    let st = unsafe { c.e(121, err) };
    unsafe { *cx_out = c.p[2] };
    st
}

pub(super) unsafe fn sift_f2s3_pin_win_release_part(c_part: *mut c_void) {
    let mut c = F2rCall::new();
    c.p[0] = c_part;
    unsafe { c.e_void(122) };
}

pub(super) unsafe fn sift_f2s3_pin_win_memo_new_try(
    arena: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = arena;
    let st = unsafe { c.e(123, err) };
    unsafe { *out = c.p[1] };
    st
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_f2s3_pin_win_attach_part_try(
    cx: *mut c_void,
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
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = cx;
    c.p[1] = schema.cast_mut();
    c.p[2] = pin.cast();
    c.p[3] = pp.cast_mut();
    c.p[4] = preds.cast_mut();
    c.i[0] = i64::from(npreds);
    c.b[0] = tids_unneeded;
    c.p[5] = host.cast_mut();
    let st = unsafe { c.e(124, err) };
    unsafe {
        *c_part_out = c.p[6];
        *part_gen_out = c.u[0];
        *pp_cf_out = c.p[7];
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_f2s3_pin_win_check_gran_try(
    rel: *mut c_void,
    schema: *const c_void,
    pin: *mut CSiftF2PartPin,
    pp: *const c_void,
    g: u32,
    want: *const bool,
    ncols: c_int,
    zone_leaf: c_int,
    nrows_out: *mut u16,
    data_len_out: *mut u32,
    ok_out: *mut bool,
    has_zone_out: *mut bool,
    z_out: *mut CSiftZone,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let gd = &*(*pin).gdir.add(g as usize);
            *nrows_out = gd.nrows;
            *data_len_out = gd.data_len;
            let mut c = F2rCall::new();
            c.p[1] = schema.cast_mut();
            c.p[3] = pp.cast_mut();
            c.u[0] = u64::from(g);
            c.p[4] = want.cast_mut().cast();
            c.i[0] = i64::from(ncols);
            crate::guard::host_try(|eb| c.e(125, eb))?;
            *ok_out = c.b[0];
            *has_zone_out = false;
            if c.b[0] && zone_leaf >= 0 {
                let mut zptr = core::ptr::null();
                crate::guard::host_try(|eb| {
                    crate::f2d_storage_ffi::part_pin_scan_ffi::sift_rs_f2_pin_zones(
                        rel,
                        pin.cast(),
                        zone_leaf,
                        &mut zptr,
                        eb,
                    )
                })?;
                if !zptr.is_null() {
                    *has_zone_out = true;
                    *z_out = *zptr.cast::<CSiftZone>().add(g as usize);
                }
            }
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_f2s3_pin_win_take_check_try(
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
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = s;
    c.p[1] = pin.cast();
    c.p[2] = pp.cast_mut();
    c.u[0] = u64::from(g);
    c.p[3] = decided.cast_mut().cast();
    c.p[4] = px.cast_mut();
    c.p[5] = part_ok.cast_mut();
    c.p[6] = part_arg;
    let st = unsafe { c.e(126, err) };
    unsafe {
        *ok_out = c.b[0];
        *preds_out = c.p[7];
        *npreds_out = c.i[0] as c_int;
        *tids_unneeded_out = c.b[1];
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_f2s3_pin_win_table_preds_try(
    cx: *mut c_void,
    schema: *const c_void,
    preds: *const c_void,
    npreds: c_int,
    tcf_out: *mut *mut c_void,
    tcf_ok_out: *mut *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = cx;
    c.p[1] = schema.cast_mut();
    c.p[2] = preds.cast_mut();
    c.i[0] = i64::from(npreds);
    let st = unsafe { c.e(127, err) };
    unsafe {
        *tcf_out = c.p[3];
        *tcf_ok_out = c.p[4].cast();
        *ok_out = c.b[0];
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_f2s3_pin_win_take_table_try(
    cx: *mut c_void,
    rel: *mut c_void,
    schema: *const c_void,
    _host: *const c_void,
    pin: *const CSiftF2PartPin,
    g: u32,
    tpreds: *const c_void,
    ntpreds: c_int,
    tcf: *const c_void,
    tcf_ok: *const bool,
    last_same: bool,
    last_cf: *const c_void,
    pp_out: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut exc = core::ptr::null();
            let mut nexc: c_int = 0;
            crate::guard::host_try(|eb| {
                crate::f2d_storage_ffi::part_pin_scan_ffi::sift_rs_f2_pin_exc(
                    rel,
                    pin.cast_mut().cast(),
                    &mut nexc,
                    &mut exc,
                    eb,
                )
            })?;
            let ntp = usize::try_from(ntpreds).unwrap_or(0);
            for k in 0..ntp {
                let col = *tpreds.cast::<u8>().add(k * 32).cast::<c_int>();
                if crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has(exc, nexc, g, col) {
                    *ok_out = false;
                    return Ok(());
                }
            }
            let mut c = F2rCall::new();
            c.p[0] = cx;
            c.p[1] = rel;
            c.p[2] = schema.cast_mut();
            c.p[3] = pin.cast_mut().cast();
            c.p[4] = tpreds.cast_mut();
            c.p[5] = if last_same { last_cf } else { tcf }.cast_mut();
            c.p[6] = tcf_ok.cast_mut().cast();
            c.p[7] = pp_out;
            c.u[0] = u64::from(g);
            c.u[1] = exc as usize as u64;
            c.i[0] = i64::from(ntpreds);
            c.i[1] = i64::from(nexc);
            c.b[0] = last_same;
            crate::guard::host_try(|eb| c.e(128, eb))?;
            *ok_out = c.b[1];
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_f2s3_pin_win_feed_try(
    cx: *mut c_void,
    rel: *mut c_void,
    snap: *mut c_void,
    c_part: *const c_void,
    g: u32,
    jobno: u32,
    want: *const bool,
    ncols: c_int,
    decided: *const bool,
    slot: *mut CPinSlot,
    new_slab_cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let pin = *c_part.cast::<*mut CSiftF2PartPin>();
            let gd = &*(*pin).gdir.add(g as usize);
            let mut wmask = [false; 1024];
            let nc = usize::try_from(ncols).unwrap_or(0).min(wmask.len());
            core::ptr::copy_nonoverlapping(want, wmask.as_mut_ptr(), nc);
            let mut c = F2rCall::new();
            c.i[0] = 0;
            c.p[0] = cx;
            c.p[1] = c_part.cast_mut();
            c.p[2] = decided.cast_mut().cast();
            c.p[3] = wmask.as_mut_ptr().cast();
            c.p[4] = slot.cast();
            c.u[0] = new_slab_cap as u64;
            crate::guard::host_try(|eb| c.e(129, eb))?;
            let slab = (*slot).slab;
            crate::guard::host_try(|eb| {
                crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_read_granule_into(
                    rel,
                    (*pin).part.cast(),
                    g,
                    wmask.as_ptr(),
                    gd,
                    slab.cast(),
                    eb,
                )
            })?;
            crate::guard::host_try(|eb| {
                crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_open_part(
                    rel,
                    (*pin).part.cast(),
                    slab.cast(),
                    gd.data_len,
                    gd,
                    &mut (*slot).view,
                    eb,
                )
            })?;
            let mut dc = F2rCall::new();
            dc.i[0] = 1;
            dc.p[0] = (&raw mut (*slot).view).cast();
            dc.p[1] = wmask.as_mut_ptr().cast();
            crate::guard::host_try(|eb| dc.e(129, eb))?;
            (*slot).part = c_part;
            (*slot).granule = g;
            (*slot).job = jobno;
            (*slot).nrows = gd.nrows;
            (*slot).decided = decided;
            let mut dg = core::ptr::null();
            crate::guard::host_try(|eb| {
                crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_r3_pin_dv_granule(
                    rel,
                    pin.cast(),
                    g,
                    &mut dg,
                    eb,
                )
            })?;
            let mut ndead = 0u16;
            if !dg.is_null() {
                crate::guard::host_try(|eb| {
                    crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_r3_dv_mask64(
                        dg,
                        snap,
                        (*slot).dead.as_mut_ptr(),
                        &mut ndead,
                        eb,
                    )
                })?;
            }
            (*slot).any_dead = ndead > 0;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_pin_win_read_tids_try(
    rel: *mut c_void,
    c_part: *const c_void,
    g: u32,
    tids_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let pin = *c_part.cast::<*mut CSiftF2PartPin>();
            let part = (*pin).part;
            let gd = &*(*pin).gdir.add(g as usize);
            let ncols = usize::from((*part).hdr.ncols).max(1);
            let none = vec![false; ncols];
            let rec = crate::r3_f2_pc_ffi::pg_alloc_cur(
                usize::try_from(gd.data_len).unwrap_or(0).max(1),
                false,
            )?;
            struct FreeRec(*mut c_void);
            impl Drop for FreeRec {
                fn drop(&mut self) {
                    unsafe { crate::f2d_storage_ffi::abi::pg_free(self.0) };
                }
            }
            let rg = FreeRec(rec.cast());
            crate::guard::host_try(|eb| {
                crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_read_granule_into(
                    rel,
                    part.cast(),
                    g,
                    none.as_ptr(),
                    gd,
                    rg.0.cast(),
                    eb,
                )
            })?;
            let mut v: CGranuleView = core::mem::zeroed();
            crate::guard::host_try(|eb| {
                crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_open_part(
                    rel,
                    part.cast(),
                    rg.0.cast(),
                    gd.data_len,
                    gd,
                    &mut v,
                    eb,
                )
            })?;
            crate::guard::host_try(|eb| {
                crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_tids_head(
                    &v,
                    c_int::from(gd.nrows),
                    tids_out,
                    eb,
                )
            })?;
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_f2s3_pin_win_replay_try(
    rel: *mut c_void,
    snap: *mut c_void,
    scan: *mut c_void,
    replay: *const c_void,
    replay_arg: *mut c_void,
    c_part: *const c_void,
    g: u32,
    preloaded: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = snap;
    c.p[2] = scan;
    c.p[3] = replay.cast_mut();
    c.p[4] = replay_arg;
    c.p[5] = c_part.cast_mut();
    c.u[0] = u64::from(g);
    c.p[6] = preloaded.cast_mut();
    unsafe { c.e(131, err) }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_f2s3_pin_win_drain_batch_try(
    rel: *mut c_void,
    snap: *mut c_void,
    scan: *mut c_void,
    replay: *const c_void,
    replay_arg: *mut c_void,
    c_part: *const c_void,
    gids: *const u32,
    decideds: *const *const bool,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.set_ptrs(&[
        rel,
        snap,
        scan,
        replay.cast_mut(),
        replay_arg,
        c_part.cast_mut(),
        gids.cast_mut().cast(),
        decideds.cast_mut().cast(),
    ]);
    c.i[0] = i64::from(n);
    unsafe { c.e(132, err) }
}

pub(super) unsafe fn sift_f2s3_pin_win_gran_len(pin: *const CSiftF2PartPin, g: u32) -> usize {
    let raw = unsafe { (*(*pin).gdir.add(g as usize)).data_len as usize };
    (raw + 7) & !7
}

pub(super) unsafe fn sift_f2s3_pin_win_json_has_kinds(
    defs: *const c_void,
    leaves: *const c_int,
    nleaves: c_int,
) -> bool {
    let mut c = F2rCall::new();
    c.p[0] = defs.cast_mut();
    c.p[1] = leaves.cast_mut().cast();
    c.i[0] = i64::from(nleaves);
    unsafe { c.e_void(133) };
    c.b[0]
}

pub(super) unsafe fn sift_f2s3_pin_win_scan_cx_swap(
    scan: *mut c_void,
    new_cx: *mut c_void,
) -> *mut c_void {
    let mut c = F2rCall::new();
    c.p[0] = scan;
    c.p[1] = new_cx;
    unsafe { c.e_void(134) };
    c.p[2]
}

pub(super) unsafe fn sift_f2s3_pin_slot_part_preds(
    c_part: *const c_void,
    npreds_out: *mut c_int,
    cf_out: *mut *const c_void,
    cf_stride_out: *mut usize,
) {
    let mut c = F2rCall::new();
    c.p[0] = c_part.cast_mut();
    unsafe {
        c.e_void(135);
        *npreds_out = c.i[0] as c_int;
        *cf_out = c.p[1];
        *cf_stride_out = c.u[0] as usize;
    }
}

pub(super) unsafe fn sift_f2s3_pin_slot_mask_and(
    dst: *mut u64,
    mask: *const u64,
    nrows: u16,
) -> u32 {
    let nw = usize::from(nrows).div_ceil(64);
    let mut cnt = 0u32;
    let tail_bits = usize::from(nrows) & 63;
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

pub(super) unsafe fn sift_f2s3_pin_slot_err_serial(err: *mut c_void, k: c_int) {
    let mut c = F2rCall::new();
    c.p[0] = err;
    c.i[0] = i64::from(k);
    unsafe { c.e_void(137) };
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_f2s3_pin_slot_decode_view_a(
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
) -> bool {
    let mut c = F2rCall::new();
    c.p[0] = c_part.cast_mut();
    c.p[1] = view.cast_mut().cast();
    c.u[0] = u64::from(nrows_gran);
    c.p[2] = arena;
    c.p[3] = err;
    c.p[4] = memo.cast_mut();
    c.i[0] = i64::from(leaf);
    c.b[0] = codes;
    c.p[5] = rows.cast_mut().cast();
    c.i[1] = i64::from(nrows);
    c.p[6] = out;
    unsafe { c.e_void(138) };
    c.b[1]
}
