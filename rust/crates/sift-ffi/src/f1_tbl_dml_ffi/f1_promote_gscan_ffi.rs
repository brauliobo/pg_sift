//! Live C-ABI FFI shims for Format 1 `promote_sealed` / `bulk_copy` / `verify`
//! (`aux_pg.c`) and `SiftTblGroupScan` unit navigation (`gscan_reader_pg.c`),
//! backed by `#![forbid(unsafe_code)]` `sift-table-f1::promote_gscan_engine`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_f1::promote_gscan_engine::{
    F1AuxHost, F1DirSegMeta, F1GScanNav, F1GScanNavHost, SealedPageRecs, plan_bulk_copy_segments,
    plan_verify_segments, run_promote_sealed,
};

use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;
use crate::guard::host_try;
use crate::guard::{opt_slice, opt_slice_mut};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1DirSegMeta {
    pub gen_id: u64,
    pub flags: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub format: u32,
    pub kind: u8,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1RecMeta {
    pub off: u16,
    pub flags: u16,
    pub xmin: u32,
    pub cmin: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF1AuxIo {
    pub i0: c_int,
    pub u0: u32,
    pub u1: u32,
    pub u2: u32,
    pub u3: u32,
    pub b0: bool,
    pub b1: bool,
    pub _pad: [u8; 2],
    pub p0: *mut c_void,
}

impl Default for CF1AuxIo {
    fn default() -> Self {
        Self {
            i0: 0,
            u0: 0,
            u1: 0,
            u2: 0,
            u3: 0,
            b0: false,
            b1: false,
            _pad: [0; 2],
            p0: ptr::null_mut(),
        }
    }
}

use crate::f1_tbl_dml_ffi::f1_aux_bulk::aux_io_impl;
use crate::f1_tbl_dml_ffi::f1_gscan_exec::gscan_nav_io_impl;
use crate::r3_f1_ct_ffi::tbl_mvcc::sift_tbl_xid_aborted;

const AOP_FLAG_LOAD: c_int = 1;
const AOP_READ_PAGE: c_int = 2;
const AOP_BEGIN_SEG: c_int = 3;
const AOP_EMIT_ROW: c_int = 4;
const AOP_FINISH_SEG: c_int = 5;

const GOP_COL_BEGIN: c_int = 1;
const GOP_COL_NEXT: c_int = 2;
const GOP_UNIT_START: c_int = 3;
const GOP_UNIT_GONE: c_int = 4;
const GOP_ROWVER: c_int = 5;

struct PgAuxHost {
    ctx: *mut c_void,
}

impl PgAuxHost {
    fn call(&self, op: c_int, mut io: CF1AuxIo) -> Result<CF1AuxIo, SiftError> {
        aux_io_impl(self.ctx, op, &mut io)?;
        Ok(io)
    }
}

impl F1AuxHost for PgAuxHost {
    type Err = SiftError;

    fn flag_and_load_sealed(&mut self, seg_idx: usize) -> Result<u32, Self::Err> {
        Ok(self
            .call(
                AOP_FLAG_LOAD,
                CF1AuxIo {
                    i0: seg_idx as c_int,
                    ..Default::default()
                },
            )?
            .u0)
    }

    fn read_sealed_page_recs(
        &mut self,
        seg_idx: usize,
        page_idx: u32,
    ) -> Result<Option<SealedPageRecs>, Self::Err> {
        let mut recs = [CF1RecMeta::default(); 291];
        let r = self.call(
            AOP_READ_PAGE,
            CF1AuxIo {
                i0: seg_idx as c_int,
                u0: page_idx,
                p0: recs.as_mut_ptr().cast(),
                ..Default::default()
            },
        )?;
        if !r.b0 {
            return Ok(None);
        }
        let n = (r.u2 as usize).min(recs.len());
        Ok(Some((
            r.u1,
            recs[..n]
                .iter()
                .map(|m| (m.off, m.flags, m.xmin, m.cmin))
                .collect(),
        )))
    }

    fn xid_aborted(&mut self, xid: u32) -> bool {
        sift_tbl_xid_aborted(xid)
    }

    fn promote_begin_seg(
        &mut self,
        seg_idx: usize,
        npages: u32,
        unfrozen: bool,
    ) -> Result<(), Self::Err> {
        self.call(
            AOP_BEGIN_SEG,
            CF1AuxIo {
                i0: seg_idx as c_int,
                u0: npages,
                b0: unfrozen,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn promote_emit_row(
        &mut self,
        seg_idx: usize,
        vblock: u32,
        off: u16,
        frozen: bool,
        xmin: u32,
        cmin: u32,
        new_sb: Option<u32>,
    ) -> Result<(), Self::Err> {
        self.call(
            AOP_EMIT_ROW,
            CF1AuxIo {
                i0: seg_idx as c_int,
                u0: vblock,
                u1: (u32::from(off) << 16) | new_sb.unwrap_or(0xFFFF).min(0xFFFF),
                u2: xmin,
                u3: cmin,
                b0: frozen,
                b1: new_sb.is_some(),
                p0: new_sb.unwrap_or(0) as usize as *mut c_void,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn promote_finish_seg(&mut self, seg_idx: usize) -> Result<(), Self::Err> {
        self.call(
            AOP_FINISH_SEG,
            CF1AuxIo {
                i0: seg_idx as c_int,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn check_interrupts(&mut self) -> Result<(), Self::Err> {
        // SAFETY: checks PG interrupts inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
        Ok(())
    }
}

fn dir_metas_from_c(raw: &[CF1DirSegMeta]) -> Vec<F1DirSegMeta> {
    raw.iter()
        .enumerate()
        .map(|(index, e)| F1DirSegMeta {
            index,
            gen_id: e.gen_id,
            kind: e.kind,
            flags: e.flags,
            sb_lo: e.sb_lo,
            sb_hi: e.sb_hi,
            format: e.format,
        })
        .collect()
}

/// Runs `promote_sealed` in safe Rust (`aux_pg.c`).
///
/// # Safety
/// `segs` must cover `nsegs` readable entries; `promoted_out` and `err` must be writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_promote_sealed(
    ctx: *mut c_void,
    segs: *const CF1DirSegMeta,
    nsegs: c_int,
    oldest: u32,
    vacuum: bool,
    pressure: bool,
    promoted_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides `nsegs` readable entries.
        let metas = dir_metas_from_c(unsafe { opt_slice(segs, nsegs.max(0) as usize) });
        let mut host = PgAuxHost { ctx };
        let n = run_promote_sealed(&mut host, &metas, oldest, vacuum, pressure)?;
        if !promoted_out.is_null() {
            // SAFETY: writable output.
            unsafe { *promoted_out = n };
        }
        Ok(())
    })
}

/// Plans immutable segment indices sorted by `sb_lo` (`bulk_copy` / `verify` in `aux_pg.c`).
///
/// # Safety
/// `segs` and `idx_out` must cover `nsegs` entries.
pub(crate) unsafe fn sift_rs_f1_plan_imm_segs(
    segs: *const CF1DirSegMeta,
    nsegs: c_int,
    sort_by_sb: bool,
    idx_out: *mut c_int,
) -> c_int {
    let n = nsegs.max(0) as usize;
    // SAFETY: caller provides valid arrays of length `n`.
    let (raw, out) = unsafe { (opt_slice(segs, n), opt_slice_mut(idx_out, n)) };
    let metas = dir_metas_from_c(raw);
    if sort_by_sb {
        let planned = plan_bulk_copy_segments(&metas);
        for (d, s) in out.iter_mut().zip(&planned) {
            *d = *s as c_int;
        }
        planned.len() as c_int
    } else {
        let planned = plan_verify_segments(&metas);
        for (d, &(idx, _)) in out.iter_mut().zip(&planned) {
            *d = idx as c_int;
        }
        planned.len() as c_int
    }
}

// ============================================================================
// 2. Group-Scan Unit Navigation (`gscan_reader_pg.c`)
// ============================================================================

struct PgGScanNavHost {
    g: *mut c_void,
    rv_out: *mut c_void,
}

impl PgGScanNavHost {
    fn call(&self, op: c_int, src: i32, a: u32, b: u32) -> Result<(u32, bool), SiftError> {
        gscan_nav_io_impl(self.g, op, src, a, b, self.rv_out)
    }
}

impl F1GScanNavHost for PgGScanNavHost {
    type Err = SiftError;

    fn col_begin(&mut self, src: i32, sb_lo: u32, sb_hi: u32) -> Result<(), Self::Err> {
        self.call(GOP_COL_BEGIN, src, sb_lo, sb_hi).map(|_| ())
    }

    fn col_next(&mut self, src: i32) -> Result<Option<u32>, Self::Err> {
        let (sb, ok) = self.call(GOP_COL_NEXT, src, 0, 0)?;
        Ok(ok.then_some(sb))
    }

    fn unit_start(&mut self, src: i32) -> Result<u32, Self::Err> {
        Ok(self.call(GOP_UNIT_START, src, 0, 0)?.0)
    }

    fn unit_gone_err(&mut self, ordinal: u32, sb: u32) -> Self::Err {
        match self.call(GOP_UNIT_GONE, 0, ordinal, sb) {
            Ok(_) => SiftError::prereq("sift_table: unit is gone", ""),
            Err(e) => e,
        }
    }

    fn read_rowver(&mut self, idx: u32) -> Result<(), Self::Err> {
        self.call(GOP_ROWVER, 0, idx, 0).map(|_| ())
    }
}

pub(crate) fn sift_rs_f1_gnav_new(nsrc: c_int) -> *mut c_void {
    Box::into_raw(Box::new(F1GScanNav::new(nsrc))).cast::<c_void>()
}

/// # Safety
/// `nav` must be null or returned by `sift_rs_f1_gnav_new`.
pub(crate) unsafe fn sift_rs_f1_gnav_free(nav: *mut c_void) {
    if !nav.is_null() {
        // SAFETY: created via `Box::into_raw`.
        let _ = unsafe { Box::from_raw(nav.cast::<F1GScanNav>()) };
    }
}

/// # Safety
/// `nav` must be valid.
pub(crate) unsafe fn sift_rs_f1_gnav_range(nav: *mut c_void, sb_lo: u32, sb_hi: u32) {
    if !nav.is_null() {
        // SAFETY: valid `F1GScanNav`.
        unsafe { &mut *nav.cast::<F1GScanNav>() }.set_range(sb_lo, sb_hi);
    }
}

/// # Safety
/// `nav` must be valid.
pub(crate) unsafe fn sift_rs_f1_gnav_last_idx(nav: *const c_void) -> u32 {
    if nav.is_null() {
        return 0;
    }
    // SAFETY: valid `F1GScanNav`.
    unsafe { &*nav.cast::<F1GScanNav>() }.last_row_idx()
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_gnav_step(
    nav: *mut c_void,
    g: *mut c_void,
    mode: c_int, // 0=seek_end, 1=next, 2=prev
    rv_out: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `nav` is a valid `F1GScanNav`.
        let st = unsafe { &mut *nav.cast::<F1GScanNav>() };
        let mut host = PgGScanNavHost { g, rv_out };
        let found = match mode {
            0 => {
                st.seek_end(&mut host)?;
                true
            }
            1 => st.step_next(&mut host)?,
            _ => st.step_prev(&mut host)?,
        };
        if !found_out.is_null() {
            // SAFETY: writable pointer.
            unsafe { *found_out = found };
        }
        Ok(())
    })
}
