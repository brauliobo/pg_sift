//! Format 2 granule pin window and thread-safe slot filter/view execution
//! (replaces `src/host_pg/f2_root_pg_pin_win.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::CVariantExcSummary;
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::common::{err_from_buf, pg_rs_call, pg_rs_call_out};
use crate::f2::storage::compact::hybrid::ops::CSiftZone;
use crate::f2::storage::source_root::{sift_f2rs_pin_win_note_zone, sift_f2rs_pin_win_slab_cap};
use crate::guard::{opt_slice, run_ffi};

pub(super) use sift_pg_agg_exec::par::pin_workers::SIFT_PIN_ACTIVE_WORDS;
const SIFT_PIN_WIN_SLOTS_MAX: usize = 64;
pub(super) const SIFT_PIN_RECORD_MAX: usize = 32 << 20;
const SIFT_PIN_ITEMS_MAX: usize = 1 << 22;
pub(super) const SIFT_GRANULE_READ_BATCH: usize = 8;
pub(super) use crate::f2::storage::abi::consts::{
    SIFT_CFILT_ALL_FALSE, SIFT_CFILT_BITS, SIFT_CFILT_UNSUPPORTED,
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPinSlot {
    pub view: CGranuleView,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub granule: u32,
    pub job: u32,
    pub nrows: u16,
    pub decided: *const bool,
    pub any_dead: bool,
    pub dead: [u64; 128],
    pub slab: *mut c_void,
    pub slab_cap: usize,
}

#[derive(Debug)]
pub(super) struct PinJob {
    pub(super) part: u32,
    pub(super) granule: u32,
    pub(super) decided: Vec<bool>,
    pub(super) zone_ok: bool,
    pub(super) zmin: i64,
    pub(super) zmax: i64,
    pub(super) znull: u32,
}

#[derive(Debug)]
pub(super) struct PinPartEntry {
    pub(super) c_part: *mut c_void,
    pub(super) pin: *mut CSiftF2PartPin,
    pub(super) part_gen: u64,
    pub(super) pp_cf: *const c_void,
    pub(super) host: *const c_void,
}

#[derive(Debug)]
pub struct PinWin {
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) rel: *mut HostRel,
    pub(super) snap: *mut sift_abi::HostSnap,
    pub(super) scan: *mut c_void,
    pub(super) replay: *const c_void,
    pub(super) replay_arg: *mut c_void,
    pub(super) tpreds: *const c_void,
    pub(super) ntpreds: c_int,
    pub(super) tcf: *mut c_void,
    pub(super) tcf_ok: *mut bool,
    pub(super) tpreds_ok: bool,
    pub(super) want: Vec<bool>,
    pub(super) part_ok: *const c_void,
    pub(super) part_arg: *mut c_void,
    pub(super) parts: Vec<PinPartEntry>,
    pub(super) jobs: Vec<PinJob>,
    pub(super) rows: u64,
    pub(super) refused: u32,
    pub(super) head: u32,
    pub(super) zone_leaf: c_int,
    pub(super) zones_ok: bool,
    pub(super) zmin: i64,
    pub(super) zmax: i64,
    pub(super) tid_job: u32,
    pub(super) tids: Vec<u64>,
    pub(super) nslots: u32,
    pub(super) slots: Box<[CPinSlot; SIFT_PIN_WIN_SLOTS_MAX]>,
}

pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_slot_decode_view_a;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_slot_err_serial;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_slot_mask_and;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_slot_part_preds;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_attach_part_try;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_check_gran_try;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_drain_batch_try;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_feed_try;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_gran_len;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_init_cx_try;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_json_has_kinds;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_memo_new_try;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_read_tids_try;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_release_part;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_replay_try;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_scan_cx_swap;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_table_preds_try;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_take_check_try;
pub(super) use crate::storage::root::scan::prims::sift_f2s3_pin_win_take_table_try;

unsafe extern "C" fn pin_win_drop_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` was created via `Box::into_raw` in `sift_pin_win_new`.
    let w = unsafe { Box::from_raw(arg.cast::<PinWin>()) };
    for p in &w.parts {
        unsafe { sift_f2s3_pin_win_release_part(p.c_part) };
    }
}

pub unsafe extern "C" fn sift_pin_win_new(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    leaves: *const c_int,
    nleaves: c_int,
    nslots: u32,
    part_ok: *const c_void,
    part_arg: *mut c_void,
) -> *mut PinWin {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            run_ffi(eb, || {
                let nl = usize::try_from(nleaves).unwrap_or(0);
                let lsl = opt_slice(leaves, nl);
                let ncols = lsl.iter().copied().max().map_or(0, |m| (m + 1).max(0)) as usize;
                let mut want = vec![false; ncols.max(1)];
                for &lf in lsl {
                    if lf >= 0 {
                        want[lf as usize] = true;
                    }
                }
                let slots = Box::new([core::mem::zeroed::<CPinSlot>(); SIFT_PIN_WIN_SLOTS_MAX]);
                let raw = Box::into_raw(Box::new(PinWin {
                    cx: ptr::null_mut(),
                    rel,
                    snap,
                    scan: ptr::null_mut(),
                    replay: ptr::null(),
                    replay_arg: ptr::null_mut(),
                    tpreds: ptr::null(),
                    ntpreds: 0,
                    tcf: ptr::null_mut(),
                    tcf_ok: ptr::null_mut(),
                    tpreds_ok: false,
                    want,
                    part_ok,
                    part_arg,
                    parts: Vec::with_capacity(64),
                    jobs: Vec::with_capacity(64),
                    rows: 0,
                    refused: 0,
                    head: 0,
                    zone_leaf: -1,
                    zones_ok: true,
                    zmin: i64::MAX,
                    zmax: i64::MIN,
                    tid_job: u32::MAX,
                    tids: Vec::new(),
                    nslots,
                    slots,
                }));
                let mut cx = ptr::null_mut();
                let mut ceb = SiftErrBuf::zeroed();
                let st =
                    sift_f2s3_pin_win_init_cx_try(raw.cast(), pin_win_drop_cb, &mut cx, &mut ceb);
                if st != SiftStatus::Ok {
                    drop(Box::from_raw(raw));
                    return Err(err_from_buf(st, &ceb));
                }
                (*raw).cx = cx;
                *out = raw;
                Ok(())
            })
        })
    }
}

pub unsafe extern "C" fn sift_pin_win_items(w: *const c_void) -> u32 {
    unsafe { (*w.cast::<PinWin>()).jobs.len() as u32 }
}

pub unsafe extern "C" fn sift_pin_win_refused(w: *const c_void) -> u32 {
    unsafe { (*w.cast::<PinWin>()).refused }
}

pub unsafe extern "C" fn sift_pin_win_rows(w: *const c_void) -> u64 {
    unsafe { (*w.cast::<PinWin>()).rows }
}

pub unsafe extern "C" fn sift_pin_win_slot(w: *const c_void, item: u32) -> *const c_void {
    let wr = unsafe { &*w.cast::<PinWin>() };
    (&raw const wr.slots[(item % wr.nslots) as usize]).cast()
}

pub unsafe extern "C" fn sift_pin_slot_nrows(sl: *const c_void) -> u32 {
    unsafe { u32::from((*sl.cast::<CPinSlot>()).nrows) }
}

pub unsafe extern "C" fn sift_pin_slot_job(sl: *const c_void) -> u32 {
    unsafe { (*sl.cast::<CPinSlot>()).job }
}

pub unsafe extern "C" fn sift_pin_memo_new(a: *mut c_void) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_f2s3_pin_win_memo_new_try(a, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_pin_win_serial_head(w: *mut c_void, n: u32) {
    unsafe { (*w.cast::<PinWin>()).head = n };
}

pub unsafe extern "C" fn sift_pin_win_track_zone(w: *mut c_void, leaf: c_int) {
    unsafe { (*w.cast::<PinWin>()).zone_leaf = leaf };
}

pub unsafe extern "C" fn sift_pin_win_job_zone(
    w: *const c_void,
    job: u32,
    min: *mut i64,
    max: *mut i64,
    has_null: *mut bool,
) -> bool {
    let wr = unsafe { &*w.cast::<PinWin>() };
    let j = &wr.jobs[job as usize];
    unsafe {
        *min = j.zmin;
        *max = j.zmax;
        *has_null = j.znull > 0;
    }
    j.zone_ok
}

pub unsafe extern "C" fn sift_pin_win_zone_range(
    w: *const c_void,
    min: *mut i64,
    max: *mut i64,
) -> bool {
    let wr = unsafe { &*w.cast::<PinWin>() };
    unsafe {
        *min = wr.zmin;
        *max = wr.zmax;
    }
    wr.zones_ok && !wr.jobs.is_empty()
}

#[allow(clippy::too_many_arguments)]
unsafe fn list_granule(
    w: &mut PinWin,
    rel: *mut HostRel,
    schema: *const c_void,
    pin: *mut CSiftF2PartPin,
    pp: *const c_void,
    preds: *const c_void,
    npreds: c_int,
    tids_unneeded: bool,
    host: *const c_void,
    g: u32,
    decided: *const bool,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut nrows = 0u16;
        let mut data_len = 0u32;
        let mut ok = false;
        let mut has_zone = false;
        let mut z = CSiftZone {
            lo_bits: 0,
            hi_bits: 0,
            nnull: 0,
            flags: SIFT_ZONE_NONE,
        };
        let mut eb = SiftErrBuf::zeroed();

        sift_f2s3_pin_win_check_gran_try(
            rel,
            schema,
            pin,
            pp,
            g,
            w.want.as_ptr(),
            w.want.len() as c_int,
            w.zone_leaf,
            &mut nrows,
            &mut data_len,
            &mut ok,
            &mut has_zone,
            &mut z,
        )?;
        if !ok || (data_len as usize) > SIFT_PIN_RECORD_MAX || w.jobs.len() >= SIFT_PIN_ITEMS_MAX {
            return Ok(false);
        }
        let mut c_part = ptr::null_mut();
        let mut part_gen = 0u64;
        let mut pp_cf = ptr::null();
        let st = sift_f2s3_pin_win_attach_part_try(
            w.cx,
            schema,
            pin,
            pp,
            preds,
            npreds,
            tids_unneeded,
            host,
            &mut c_part,
            &mut part_gen,
            &mut pp_cf,
            &mut eb,
        );
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let part_idx = if let Some(last) = w.parts.last()
            && last.pp_cf == pp_cf
            && last.host == host
            && last.part_gen == part_gen
        {
            sift_f2s3_pin_win_release_part(c_part);
            (w.parts.len() - 1) as u32
        } else {
            let idx = w.parts.len() as u32;
            w.parts.push(PinPartEntry {
                c_part,
                pin,
                part_gen,
                pp_cf,
                host,
            });
            idx
        };
        let dec = if !decided.is_null() && npreds > 0 {
            opt_slice(decided, npreds as usize).to_vec()
        } else {
            Vec::new()
        };
        let mut zone_ok = false;
        let mut zmin = 0i64;
        let mut zmax = 0i64;
        let mut znull = 0u32;
        if w.zone_leaf >= 0 {
            let z_valid = has_zone && (z.flags & SIFT_ZONE_NONE) == 0;
            zone_ok = sift_f2rs_pin_win_note_zone(
                z_valid,
                if z_valid { z.lo_bits as i64 } else { 0 },
                if z_valid { z.hi_bits as i64 } else { 0 },
                &mut w.zones_ok,
                &mut w.zmin,
                &mut w.zmax,
            );
            if zone_ok {
                zmin = z.lo_bits as i64;
                zmax = z.hi_bits as i64;
                znull = z.nnull;
            }
        }
        w.jobs.push(PinJob {
            part: part_idx,
            granule: g,
            decided: dec,
            zone_ok,
            zmin,
            zmax,
            znull,
        });
        w.rows += u64::from(nrows);
        let _ = size_of::<CVariantExcSummary>;
        Ok(true)
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_win_take(
    w: *mut PinWin,
    rel: *mut HostRel,
    s: *mut c_void,
    schema: *const c_void,
    pin: *mut CSiftF2PartPin,
    pp: *const c_void,
    g: u32,
    decided: *const bool,
    px: *const c_void,
    _snap: *mut c_void,
) -> bool {
    let wr = unsafe { &mut *w };
    if wr.head > 0 {
        wr.head -= 1;
        return false;
    }
    wr.refused += 1;
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let mut ok = false;
                let mut preds = ptr::null();
                let mut npreds: c_int = 0;
                let mut tids_unneeded = false;
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_pin_win_take_check_try(
                    s,
                    pin,
                    pp,
                    g,
                    decided,
                    px,
                    wr.part_ok,
                    wr.part_arg,
                    &mut ok,
                    &mut preds,
                    &mut npreds,
                    &mut tids_unneeded,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                if !ok {
                    return Ok(());
                }
                if !list_granule(
                    wr,
                    rel,
                    schema,
                    pin,
                    pp,
                    preds,
                    npreds,
                    tids_unneeded,
                    ptr::null(),
                    g,
                    decided,
                )? {
                    return Ok(());
                }
                wr.scan = s;
                wr.refused -= 1;
                *out = true;
                Ok(())
            })
        })
    }
}

pub unsafe extern "C" fn sift_pin_win_table_preds(
    w: *mut PinWin,
    schema: *const c_void,
    preds: *const c_void,
    npreds: c_int,
) {
    let wr = unsafe { &mut *w };
    wr.tpreds = preds;
    wr.ntpreds = npreds;
    unsafe {
        pg_rs_call(wr.rel, |eb| {
            sift_f2s3_pin_win_table_preds_try(
                wr.cx,
                schema,
                preds,
                npreds,
                &mut wr.tcf,
                &mut wr.tcf_ok,
                &mut wr.tpreds_ok,
                eb,
            )
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_pin_win_take_table(
    w: *mut PinWin,
    rel: *mut HostRel,
    schema: *const c_void,
    host: *const c_void,
    pin: *mut CSiftF2PartPin,
    g: u32,
    eligible: bool,
    replay: *const c_void,
    replay_arg: *mut c_void,
) -> bool {
    let wr = unsafe { &mut *w };
    if wr.head > 0 {
        wr.head -= 1;
        return false;
    }
    wr.refused += 1;
    if !eligible || !wr.tpreds_ok {
        return false;
    }
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let mut pp_buf = [0u8; 256];
                let mut ok = false;
                let (last_same, last_cf) = wr.parts.last().map_or((false, ptr::null()), |p| {
                    (p.host == host && p.pin == pin, p.pp_cf)
                });
                sift_f2s3_pin_win_take_table_try(
                    wr.cx,
                    rel,
                    schema,
                    host,
                    pin,
                    g,
                    wr.tpreds,
                    wr.ntpreds,
                    wr.tcf,
                    wr.tcf_ok,
                    last_same,
                    last_cf,
                    pp_buf.as_mut_ptr().cast(),
                    &mut ok,
                )?;
                if !ok
                    || !list_granule(
                        wr,
                        rel,
                        schema,
                        pin,
                        pp_buf.as_ptr().cast(),
                        wr.tpreds,
                        wr.ntpreds,
                        false,
                        host,
                        g,
                        ptr::null(),
                    )?
                {
                    return Ok(());
                }
                wr.replay = replay;
                wr.replay_arg = replay_arg;
                wr.refused -= 1;
                *out = true;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_win_feed(w: *mut PinWin, item: u32, jobno: u32) -> bool {
    let wr = unsafe { &mut *w };
    if (jobno as usize) >= wr.jobs.len() {
        return false;
    }
    unsafe {
        pg_rs_call_out(wr.rel, false, |out, eb| {
            run_ffi(eb, || {
                let job = &wr.jobs[jobno as usize];
                let pt = &wr.parts[job.part as usize];
                let sl_idx = (item % wr.nslots) as usize;
                let need = sift_f2s3_pin_win_gran_len(pt.pin, job.granule);
                let new_cap = if wr.slots[sl_idx].slab_cap < need {
                    sift_f2rs_pin_win_slab_cap(wr.slots[sl_idx].slab_cap, need)
                } else {
                    0
                };
                let dec_ptr = if job.decided.is_empty() {
                    ptr::null()
                } else {
                    job.decided.as_ptr()
                };
                sift_f2s3_pin_win_feed_try(
                    wr.cx,
                    wr.rel,
                    wr.snap,
                    pt.c_part,
                    job.granule,
                    jobno,
                    wr.want.as_ptr(),
                    wr.want.len() as c_int,
                    dec_ptr,
                    &mut wr.slots[sl_idx],
                    new_cap,
                )?;
                *out = true;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_win_release(_w: *mut PinWin, _item: u32) {}

pub use super::pin_slot::*;

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl7C([*const core::ffi::c_void; 7]);
unsafe impl Sync for SiftFnTbl7C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_7_pin_win: SiftFnTbl7C = SiftFnTbl7C([
    sift_pin_win_new as *const core::ffi::c_void,
    sift_pin_win_items as *const core::ffi::c_void,
    sift_pin_win_refused as *const core::ffi::c_void,
    sift_pin_win_slot as *const core::ffi::c_void,
    sift_pin_memo_new as *const core::ffi::c_void,
    sift_pin_win_table_preds as *const core::ffi::c_void,
    sift_pin_win_take_table as *const core::ffi::c_void,
]);
