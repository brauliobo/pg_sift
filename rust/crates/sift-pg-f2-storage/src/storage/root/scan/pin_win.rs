use crate::f2::storage::abi::base::CVariantExcSummary;
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::common::{err_from_buf, pg_rs_call, pg_rs_call_out};
use crate::f2::storage::compact::hybrid::ops::CSiftZone;
use crate::f2::storage::source_root::sift_f2rs_pin_win_note_zone;
use crate::guard::{opt_slice, run_ffi};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
pub(super) use sift_pg_base::abi::agg_types::SIFT_PIN_ACTIVE_WORDS;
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
pub(super) use crate::storage::root::scan::prims::{
    SiftF2s3PinWinCheckGranTryArgs, SiftF2s3PinWinFeedTryArgs, SiftF2s3PinWinTakeTableTryArgs,
    sift_f2s3_pin_slot_decode_view_a, sift_f2s3_pin_slot_err_serial, sift_f2s3_pin_slot_mask_and,
    sift_f2s3_pin_slot_part_preds, sift_f2s3_pin_win_attach_part_try,
    sift_f2s3_pin_win_check_gran_try, sift_f2s3_pin_win_drain_batch_try,
    sift_f2s3_pin_win_feed_try, sift_f2s3_pin_win_gran_len, sift_f2s3_pin_win_init_cx_try,
    sift_f2s3_pin_win_json_has_kinds, sift_f2s3_pin_win_read_tids_try,
    sift_f2s3_pin_win_release_part, sift_f2s3_pin_win_replay_try, sift_f2s3_pin_win_scan_cx_swap,
    sift_f2s3_pin_win_table_preds_try, sift_f2s3_pin_win_take_check_try,
    sift_f2s3_pin_win_take_table_try,
};
unsafe extern "C" fn pin_win_drop_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    let w = unsafe { Box::from_raw(arg.cast::<PinWin>()) };
    for p in &w.parts {
        unsafe { sift_f2s3_pin_win_release_part(p.c_part.cast()) };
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
                let mut ceb = SiftErrBuf::default();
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
pub unsafe fn sift_pin_win_rows(w: *const c_void) -> u64 {
    unsafe { (*w.cast::<PinWin>()).rows }
}
pub unsafe extern "C" fn sift_pin_win_slot(w: *const c_void, item: u32) -> *const c_void {
    let wr = unsafe { &*w.cast::<PinWin>() };
    (&raw const wr.slots[(item % wr.nslots) as usize]).cast()
}
pub unsafe fn sift_pin_slot_nrows(sl: *const c_void) -> u32 {
    unsafe { u32::from((*sl.cast::<CPinSlot>()).nrows) }
}
pub unsafe fn sift_pin_slot_job(sl: *const c_void) -> u32 {
    unsafe { (*sl.cast::<CPinSlot>()).job }
}
pub unsafe extern "C" fn sift_pin_memo_new(a: *mut c_void) -> *mut c_void {
    unsafe { crate::storage::root::scan::pin_prims::sift_f2s3_pin_win_memo_new(a.cast()).cast() }
}
pub unsafe fn sift_pin_win_serial_head(w: *mut c_void, n: u32) {
    unsafe { (*w.cast::<PinWin>()).head = n };
}
pub unsafe fn sift_pin_win_track_zone(w: *mut c_void, leaf: c_int) {
    unsafe { (*w.cast::<PinWin>()).zone_leaf = leaf };
}
pub unsafe fn sift_pin_win_job_zone(
    w: *const c_void,
    job: u32,
    min: *mut i64,
    max: *mut i64,
    has_null: *mut bool,
) -> bool {
    unsafe {
        let wr = &*w.cast::<PinWin>();
        let j = &wr.jobs[job as usize];
        *min = j.zmin;
        *max = j.zmax;
        *has_null = j.znull > 0;
        j.zone_ok
    }
}
pub unsafe fn sift_pin_win_zone_range(w: *const c_void, min: *mut i64, max: *mut i64) -> bool {
    unsafe {
        let wr = &*w.cast::<PinWin>();
        *min = wr.zmin;
        *max = wr.zmax;
        wr.zones_ok && !wr.jobs.is_empty()
    }
}
struct ListGranuleArgs<'a0> {
    w: &'a0 mut PinWin,
    rel: *mut HostRel,
    schema: *const sift_abi::handles::SiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: *const c_void,
    preds: *const c_void,
    npreds: c_int,
    tids_unneeded: bool,
    host: *const c_void,
    g: u32,
    decided: *const bool,
}
unsafe fn list_granule(
    ListGranuleArgs {
        w,
        rel,
        schema,
        pin,
        pp,
        preds,
        npreds,
        tids_unneeded,
        host,
        g,
        decided,
    }: ListGranuleArgs<'_>,
) -> Result<bool, sift_host::SiftError> {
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
        let mut eb = SiftErrBuf::default();
        sift_f2s3_pin_win_check_gran_try(SiftF2s3PinWinCheckGranTryArgs {
            rel,
            schema,
            pin,
            pp,
            g,
            want: w.want.as_ptr(),
            ncols: w.want.len() as c_int,
            zone_leaf: w.zone_leaf,
            nrows_out: &mut nrows,
            data_len_out: &mut data_len,
            ok_out: &mut ok,
            has_zone_out: &mut has_zone,
            z_out: &mut z,
        })?;
        if !ok || (data_len as usize) > SIFT_PIN_RECORD_MAX || w.jobs.len() >= SIFT_PIN_ITEMS_MAX {
            return Ok(false);
        }
        let mut c_part = ptr::null_mut();
        let mut part_gen = 0u64;
        let mut pp_cf = ptr::null();
        let st = sift_f2s3_pin_win_attach_part_try(
            w.cx,
            schema.cast(),
            pin,
            pp.cast(),
            preds.cast(),
            npreds,
            tids_unneeded,
            host,
            &mut c_part,
            &mut part_gen,
            &mut pp_cf,
            &mut eb,
        );
        sift_pg_base::pg::error::check_status(st, &eb)?;
        let part_idx = if let Some(last) = w.parts.last()
            && last.pp_cf == pp_cf.cast()
            && last.host == host
            && last.part_gen == part_gen
        {
            sift_f2s3_pin_win_release_part(c_part);
            (w.parts.len() - 1) as u32
        } else {
            let idx = w.parts.len() as u32;
            w.parts.push(PinPartEntry {
                c_part: c_part.cast(),
                pin,
                part_gen,
                pp_cf: pp_cf.cast(),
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
pub unsafe extern "C" fn sift_pin_win_take(
    w: *mut PinWin,
    rel: *mut HostRel,
    s: *mut sift_abi::handles::F2Scan,
    schema: *const sift_abi::handles::SiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: *const sift_abi::handles::PartPreds,
    g: u32,
    decided: *const bool,
    px: *const sift_abi::handles::SiftPendDelIndex,
    _snap: *mut sift_abi::HostSnap,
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
                let mut ceb = SiftErrBuf::default();
                let st = sift_f2s3_pin_win_take_check_try(
                    s.cast(),
                    pin,
                    pp.cast(),
                    g,
                    decided,
                    px.cast(),
                    wr.part_ok,
                    wr.part_arg,
                    &mut ok,
                    &mut preds,
                    &mut npreds,
                    &mut tids_unneeded,
                    &mut ceb,
                );
                sift_pg_base::pg::error::check_status(st, &ceb)?;
                if !ok {
                    return Ok(());
                }
                if !list_granule(ListGranuleArgs {
                    w: wr,
                    rel,
                    schema: schema.cast(),
                    pin,
                    pp: pp.cast(),
                    preds: preds.cast(),
                    npreds,
                    tids_unneeded,
                    host: ptr::null(),
                    g,
                    decided,
                })? {
                    return Ok(());
                }
                wr.scan = s.cast();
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
                schema.cast(),
                preds.cast(),
                npreds,
                (&raw mut wr.tcf).cast(),
                &mut wr.tcf_ok,
                &mut wr.tpreds_ok,
                eb,
            )
        });
    }
}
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
    unsafe {
        let wr = &mut *w;
        if wr.head > 0 {
            wr.head -= 1;
            return false;
        }
        wr.refused += 1;
        if !eligible || !wr.tpreds_ok {
            return false;
        }
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let mut pp_buf = [0u8; 256];
                let mut ok = false;
                let (last_same, last_cf) = wr.parts.last().map_or((false, ptr::null()), |p| {
                    (p.host == host && p.pin == pin, p.pp_cf)
                });
                sift_f2s3_pin_win_take_table_try(SiftF2s3PinWinTakeTableTryArgs {
                    cx: wr.cx,
                    rel,
                    schema: schema.cast(),
                    _host: host,
                    pin,
                    g,
                    tpreds: wr.tpreds,
                    ntpreds: wr.ntpreds,
                    tcf: wr.tcf,
                    tcf_ok: wr.tcf_ok,
                    last_same,
                    last_cf,
                    pp_out: pp_buf.as_mut_ptr().cast(),
                    ok_out: &mut ok,
                })?;
                let (wr_tpreds, wr_ntpreds) = (wr.tpreds, wr.ntpreds);
                if !ok
                    || !list_granule(ListGranuleArgs {
                        w: wr,
                        rel,
                        schema: schema.cast(),
                        pin,
                        pp: pp_buf.as_ptr().cast(),
                        preds: wr_tpreds,
                        npreds: wr_ntpreds,
                        tids_unneeded: false,
                        host,
                        g,
                        decided: ptr::null(),
                    })?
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
    unsafe {
        let wr = &mut *w;
        if (jobno as usize) >= wr.jobs.len() {
            return false;
        }
        pg_rs_call_out(wr.rel, false, |out, eb| {
            run_ffi(eb, || {
                let job = &wr.jobs[jobno as usize];
                let pt = &wr.parts[job.part as usize];
                let sl_idx = (item % wr.nslots) as usize;
                let need = sift_f2s3_pin_win_gran_len(pt.pin, job.granule);
                let new_cap = if wr.slots[sl_idx].slab_cap < need {
                    sift_f2_agg::f2_root::par_pin_state::pin_win_next_slab_cap(
                        wr.slots[sl_idx].slab_cap,
                        need,
                    )
                } else {
                    0
                };
                let dec_ptr = if job.decided.is_empty() {
                    ptr::null()
                } else {
                    job.decided.as_ptr()
                };
                sift_f2s3_pin_win_feed_try(SiftF2s3PinWinFeedTryArgs {
                    cx: wr.cx,
                    rel: wr.rel,
                    snap: wr.snap,
                    c_part: pt.c_part,
                    g: job.granule,
                    jobno,
                    want: wr.want.as_ptr(),
                    ncols: wr.want.len() as c_int,
                    decided: dec_ptr,
                    slot: &mut wr.slots[sl_idx],
                    new_slab_cap: new_cap,
                })?;
                *out = true;
                Ok(())
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_win_release(_w: *mut PinWin, _item: u32) {}
pub use super::pin_slot::*;
#[unsafe(no_mangle)]
pub static sift_fn_tbl_7_pin_win: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    sift_pin_win_new as *const (),
    sift_pin_win_items as *const (),
    sift_pin_win_refused as *const (),
    sift_pin_win_slot as *const (),
    sift_pin_memo_new as *const (),
    sift_pin_win_table_preds as *const (),
    sift_pin_win_take_table as *const (),
]);
