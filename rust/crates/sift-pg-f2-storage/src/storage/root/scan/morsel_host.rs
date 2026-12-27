//! Rust-owned parallel scan morsel state and execution

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};

use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::common::pg_mcxt_reset;
use crate::f2::storage::l0::del_ops::pend::stamp::sift_pdel_idx_release;
use crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_release;

use crate::f2::storage::root::scan::par_host::CSiftParPartRef;
use crate::guard::run_ffi;
use crate::host::sift_par_cdview_attach;

use crate::f2::consts::SIFT_PAR_PART_L0_SLAB;
use crate::f2::storage::abi::consts::{SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED};

struct MorselCxRs {
    part_cx: *mut c_void,
    pin: *mut CSiftF2PartPin,
    pin_slot: [usize; 4], // SiftF2PinSlot, which clears `pin` through its address
    desc: SiftPartDesc,
    part_gen: u64,
    part_id: u64,
    px_part_id: u64,
    cx_buf: *mut c_void, // PG-allocated PartCx in s->cx
    open: bool,
    have_px: bool,
    staged_px: *const c_void,
    px: *mut c_void,
    view: *const c_void,
    cdview_read: *const c_void,
    cdview_arg: *mut c_void,
}

impl MorselCxRs {
    unsafe fn release_pin(&mut self) {
        let pin = self.pin;
        if !pin.is_null() {
            unsafe { f2e_morsel_detach(pin.cast(), self.pin_slot.as_mut_ptr().cast()) };
            unsafe { sift_f2_pin_release(pin.cast()) };
        }
    }
}

impl Drop for MorselCxRs {
    fn drop(&mut self) {
        unsafe {
            sift_pdel_idx_release(self.px.cast(), self.staged_px.cast());
            self.px = ptr::null_mut();
            self.release_pin();
        }
    }
}

unsafe extern "C" fn morsel_drop_cb(arg: *mut c_void) {
    if !arg.is_null() {
        unsafe { drop(Box::from_raw(arg.cast::<MorselCxRs>())) };
    }
}

pub(super) unsafe fn par_morsel_begin_rs(
    scan: *mut c_void,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    staged: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let m = Box::new(MorselCxRs {
                part_cx: ptr::null_mut(),
                pin: ptr::null_mut(),
                pin_slot: [0; 4],
                desc: zeroed(),
                part_gen: 0,
                part_id: 0,
                px_part_id: 0,
                cx_buf: ptr::null_mut(),
                open: false,
                have_px: false,
                staged_px: staged,
                px: ptr::null_mut(),
                view: ptr::null(),
                cdview_read: ptr::null(),
                cdview_arg: ptr::null_mut(),
            });
            let raw = Box::into_raw(m);
            let mut recheck_out = false;
            let mut part_cx_out = ptr::null_mut();
            let mut part_out = ptr::null_mut();
            if let Err(e) = crate::guard::host_try(|eb| {
                f2e_morsel_init(
                    scan,
                    sink.cast_mut(),
                    arg,
                    leaves,
                    nleaves,
                    raw.cast(),
                    morsel_drop_cb,
                    &mut recheck_out,
                    &mut part_cx_out,
                    &mut part_out,
                    eb,
                )
            }) {
                drop(Box::from_raw(raw));
                return Err(e);
            }
            if recheck_out {
                drop(Box::from_raw(raw));
                return Err(sift_host::SiftError::HostSqlState {
                    sqlstate: sift_col_am::am_orch::make_sqlstate(b'0', b'A', b'0', b'0', b'0') as u32,
                    msg: "a qual of the aggregate cannot be decided on the stored values".to_owned(),
                    detail: String::new(),
                    hint: "Run the statement with sift.enable_agg = off: the heap decides such a qual.".to_owned(),
                });
            }
            (*raw).part_cx = part_cx_out;
            (*raw).cx_buf = part_out;
            Ok(())
        })
    }
}

unsafe fn get_morsel(scan: *mut c_void) -> *mut MorselCxRs {
    let mut morsel = ptr::null_mut();
    unsafe { f2e_morsel_get(scan, &mut morsel) };
    morsel.cast()
}

pub(super) unsafe fn par_morsel_set_view_rs(scan: *mut c_void, view: *const u64) {
    unsafe {
        let m = get_morsel(scan);
        if !m.is_null() {
            (*m).view = view.cast();
        }
    }
}

pub(super) unsafe fn par_morsel_set_cdview_rs(
    scan: *mut c_void,
    read_fn: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        let m = get_morsel(scan);
        if !m.is_null() {
            (*m).cdview_read = read_fn;
            (*m).cdview_arg = arg;
        }
    }
}

pub(super) unsafe fn par_morsel_run_rs(
    scan: *mut c_void,
    r_raw: *const c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let r = &*r_raw.cast::<CSiftParPartRef>();
            let m = &mut *get_morsel(scan);
            let mut e: SiftPartitionEntry = zeroed();
            e.part_id = r.part_id;
            e.l0_slab_blk = r.l0_slab_blk;
            e.pend_del_blk = r.pend_del_blk;
            e.flags = r.entry_flags;
            e.manifest_gen = r.manifest_gen;
            e.manifest_blk = r.manifest_blk;
            e.key_lo = r.key_lo;

            if !m.have_px || m.px_part_id != r.part_id {
                sift_pdel_idx_release(m.px.cast(), m.staged_px.cast());
                m.px = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    f2e_morsel_pending(
                        scan,
                        r.part_id,
                        r.pd_head,
                        m.staged_px.cast_mut(),
                        &mut m.px,
                        eb,
                    )
                })?;

                m.px_part_id = r.part_id;
                m.have_px = true;
            }
            if (r.hdr.flags & SIFT_PAR_PART_L0_SLAB) != 0 {
                return crate::guard::host_try(|eb| {
                    f2e_morsel_slab(scan, (&raw const e).cast_mut().cast(), m.px, r.l0_head, eb)
                });
            }
            if m.pin.is_null() || m.part_gen != r.desc.part_gen || m.part_id != r.part_id {
                let tail_backed = (r.entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
                let mut tv = CSiftPartTailView::none(tail_backed);
                tv.tail_blk = if tail_backed {
                    r.pend_del_blk
                } else {
                    INVALID_BLOCK_NUMBER
                };
                tv.l0_head = r.l0_head;
                tv.pd_head = r.pd_head;
                tv.col_delta = r.col_delta;
                tv.has_col_delta = (r.entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
                m.release_pin();
                pg_mcxt_reset(m.part_cx);
                if r.cd_view_off != 0 {
                    let base = if !m.view.is_null() {
                        m.view
                    } else if !m.cdview_read.is_null() {
                        let mut data_out = ptr::null_mut();
                        crate::guard::host_try(|eb| {
                            f2e_morsel_delta(
                                m.cdview_read.cast_mut(),
                                m.cdview_arg,
                                m.part_cx,
                                r.cd_view_off,
                                &mut data_out,
                                eb,
                            )
                        })?;
                        data_out
                    } else {
                        ptr::null()
                    };
                    let off = if !m.view.is_null() { r.cd_view_off } else { 0 };
                    sift_par_cdview_attach(base, off, (&raw mut tv).cast());
                }
                m.desc = r.desc;
                m.part_gen = r.desc.part_gen;
                m.part_id = r.part_id;
                let mut opened_out = false;
                crate::guard::host_try(|eb| {
                    f2e_morsel_open(
                        scan,
                        (&raw mut m.desc).cast(),
                        m.pin_slot.as_mut_ptr().cast(),
                        m.part_cx,
                        (&raw const e).cast_mut().cast(),
                        (&raw const tv).cast_mut().cast(),
                        m.cx_buf,
                        r.part_id as u32,
                        r.manifest_ver,
                        (&raw mut m.pin).cast(),
                        &mut opened_out,
                        eb,
                    )
                })?;
                m.open = opened_out;
            }

            crate::guard::host_try(|eb| {
                f2e_morsel_span(
                    scan,
                    m.pin.cast(),
                    m.cx_buf,
                    m.px,
                    r.g_base + first,
                    n,
                    m.open,
                    eb,
                )
            })
        })
    }
}

unsafe extern "C" {
    fn f2e_morsel_span(
        scan: *mut c_void,
        pin: *mut c_void,
        part: *mut c_void,
        pending: *mut c_void,
        first: u32,
        count: u32,
        opened: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_morsel_open(
        scan: *mut c_void,
        desc: *mut c_void,
        slot: *mut c_void,
        cx: *mut c_void,
        entry: *mut c_void,
        tail: *mut c_void,
        part: *mut c_void,
        part_id: u32,
        version: u64,
        held: *mut c_void,
        opened: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_morsel_delta(
        read: *mut c_void,
        arg: *mut c_void,
        cx: *mut c_void,
        offset: u32,
        data: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_morsel_slab(
        scan: *mut c_void,
        entry: *mut c_void,
        pending: *mut c_void,
        head: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_morsel_pending(
        scan: *mut c_void,
        part_id: u64,
        head: u32,
        staged: *mut c_void,
        pending: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_morsel_get(scan: *mut c_void, morsel: *mut *mut c_void);
    fn f2e_morsel_init(
        scan: *mut c_void,
        sink: *mut c_void,
        arg: *mut c_void,
        leaves: *const i32,
        n: i32,
        morsel: *mut c_void,
        drop_cb: unsafe extern "C" fn(*mut c_void),
        recheck: *mut bool,
        part_cx: *mut *mut c_void,
        part: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_morsel_detach(pin: *mut c_void, slot: *mut c_void);
}
