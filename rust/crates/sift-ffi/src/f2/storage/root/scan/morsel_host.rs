//! Rust-owned parallel scan morsel state and execution
//! (replaces `MorselCx`, `par_morsel_*`, and `op 96..98` in `f2_root_pg_ext.c`).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};

use crate::f2_fsm_manifest_ffi::CSiftPartTailView;
use crate::f2d_storage_ffi::abi_structs::CSiftF2PartPin;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_scan_ffi::par_host::CSiftParPartRef;
use crate::guard::{host_try, run_ffi};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_release;
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_release;
use crate::r3_f2_pc_ffi::pg_mcxt_reset;
use crate::r3_tbl2_ffi::cd_api::sift_par_cdview_attach;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_PAR_PART_L0_SLAB;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_TAIL_BACKED;

struct MorselCxRs {
    part_cx: *mut c_void,
    pin: *mut CSiftF2PartPin,
    pin_slot: [usize; 4], // SiftF2PinSlot (3 pointers max)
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
        if !self.pin.is_null() {
            let mut c = F2rCall::new();
            c.i[0] = 4;
            c.p[0] = self.pin.cast();
            c.p[1] = self.pin_slot.as_mut_ptr().cast();
            unsafe { c.e_void(98) };
            unsafe { sift_f2_pin_release(self.pin.cast()) };
            self.pin = ptr::null_mut();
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
            let mut c = F2rCall::new();
            c.p[0] = scan;
            c.p[1] = sink.cast_mut();
            c.p[2] = arg;
            c.p[3] = leaves.cast_mut().cast();
            c.i[0] = i64::from(nleaves);
            c.p[4] = raw.cast();
            c.p[5] = morsel_drop_cb as *mut c_void;
            if let Err(e) = host_try(|eb| c.e(96, eb)) {
                drop(Box::from_raw(raw));
                return Err(e);
            }
            if c.b[0] {
                drop(Box::from_raw(raw));
                return Err(sift_host::SiftError::HostSqlState {
                    sqlstate: sift_col_am::am_orch::make_sqlstate(b'0', b'A', b'0', b'0', b'0') as u32,
                    msg: "a qual of the aggregate cannot be decided on the stored values".to_owned(),
                    detail: String::new(),
                    hint: "Run the statement with sift.enable_agg = off: the heap decides such a qual.".to_owned(),
                });
            }
            (*raw).part_cx = c.p[6];
            (*raw).cx_buf = c.p[7];
            Ok(())
        })
    }
}

unsafe fn get_morsel(scan: *mut c_void) -> *mut MorselCxRs {
    let mut c = F2rCall::new();
    c.p[0] = scan;
    unsafe { c.e_void(97) };
    c.p[1].cast()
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

            let mut c = F2rCall::new();
            c.i[0] = 0;
            c.p[0] = scan;
            c.u[0] = r.part_id;
            c.u[1] = u64::from(r.pd_head);
            c.p[1] = m.staged_px.cast_mut();
            c.b[0] = !m.have_px || m.px_part_id != r.part_id;
            if c.b[0] {
                sift_pdel_idx_release(m.px.cast(), m.staged_px.cast());
                m.px = ptr::null_mut();
            }
            host_try(|eb| c.e(98, eb))?;
            if c.b[0] {
                m.px = c.p[2];
                m.px_part_id = r.part_id;
                m.have_px = true;
            }
            if (r.hdr.flags & SIFT_PAR_PART_L0_SLAB) != 0 {
                let mut sc = F2rCall::new();
                sc.i[0] = 1;
                sc.p[0] = scan;
                sc.p[1] = (&raw const e).cast_mut().cast();
                sc.p[2] = m.px;
                sc.u[0] = u64::from(r.l0_head);
                return host_try(|eb| sc.e(98, eb));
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
                        let mut rc = F2rCall::new();
                        rc.i[0] = 5;
                        rc.p[0] = m.cdview_read.cast_mut();
                        rc.p[1] = m.cdview_arg;
                        rc.p[2] = m.part_cx;
                        rc.u[0] = u64::from(r.cd_view_off);
                        host_try(|eb| rc.e(98, eb))?;
                        rc.p[3]
                    } else {
                        ptr::null()
                    };
                    let off = if !m.view.is_null() { r.cd_view_off } else { 0 };
                    sift_par_cdview_attach(base, off, (&raw mut tv).cast());
                }
                m.desc = r.desc;
                m.part_gen = r.desc.part_gen;
                m.part_id = r.part_id;
                let mut oc = F2rCall::new();
                oc.i[0] = 2;
                oc.p[0] = scan;
                oc.p[1] = (&raw mut m.desc).cast();
                oc.p[2] = m.pin_slot.as_mut_ptr().cast();
                oc.p[3] = m.part_cx;
                oc.p[4] = (&raw const e).cast_mut().cast();
                oc.p[5] = (&raw const tv).cast_mut().cast();
                oc.p[6] = m.cx_buf;
                oc.u[0] = r.part_id;
                oc.u[1] = r.manifest_ver;
                host_try(|eb| oc.e(98, eb))?;
                m.pin = oc.p[7].cast();
                m.open = oc.b[0];
            }
            let mut rc = F2rCall::new();
            rc.i[0] = 3;
            rc.p[0] = scan;
            rc.p[1] = m.pin.cast();
            rc.p[2] = m.cx_buf;
            rc.p[3] = m.px;
            rc.u[0] = u64::from(r.g_base + first);
            rc.u[1] = u64::from(n);
            rc.b[0] = m.open;
            host_try(|eb| rc.e(98, eb))
        })
    }
}
