//! Thin C-ABI FFI shim driving `#![forbid(unsafe_code)]`
//! `sift_table_f2::col_delta::fold_engine` from `src/table/f2/col_delta/maint_pg.c`
//! and `gc.h`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_table_f2::col_delta::fold_engine::{self, FoldSession, GcPassHost, run_gc_pass};
use sift_table_f2::col_delta::watch_exec::cd_record_cut;

use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::sift_col_delta_recs_next;
use crate::f2_fsm_manifest_ffi::col_delta_types::{
    CSiftColDeltaPatch as FmPatch, SIFT_CDCOL_GROUP_REPLACE, sift_col_delta_decode_col,
};
use crate::ffi_guard;
use crate::r3_tbl2_ffi::cd_compact::{
    CSiftColDeltaHorizon, sift_col_delta_pass_begin, sift_col_delta_pass_class,
    sift_col_delta_pass_end,
};
use crate::r3_tbl2_ffi::cd_fold::CFoldDensity;
use crate::table_core::host_helpers::host_alloc;

use crate::abi::consts::SIFT_CDENT_FLAG_LEAF_ADDR;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::table_core::cd::fold_idx::{SiftRsFoldIdx, sift_rs_fold_idx_add};
use crate::table_core::cd::trail::{
    TrailReadBlkTryFn, sift_rs_trail_info, sift_rs_trail_page_meta, sift_rs_trail_read_page,
};
use crate::table_core::common::host_call;
use crate::table_core::common::host_err;
use crate::table_core::common::init_page_recs;

const SIFT_CDC_FOLD: c_int = 1;

/// C-ABI summary of one `SiftPartDesc` for `sift_rs_cdfo_fold_gens_collect`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartDensityIn {
    pub part_gen: u64,
    pub nbytes: u64,
    pub is_remote: bool,
}

#[allow(clippy::too_many_arguments)]
unsafe fn walk_folded_trail_recs(
    trail: *mut c_void,
    npages: c_int,
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: *const CSiftColDeltaHorizon,
    read_fn: TrailReadBlkTryFn,
    read_ctx: *mut c_void,
    why_out: *mut *const c_char,
    mut on_page: impl FnMut() -> Result<(), SiftError>,
    mut on_fold: impl FnMut(
        c_int,
        u32,
        &[u8],
        *const u8,
        *const u8,
        &SiftColDeltaEntryHdr,
    ) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    // SAFETY: allocates `SiftColDeltaPassRs` in Rust.
    let pass = unsafe { sift_col_delta_pass_begin(gens, ngens, live, nlive, hz, u32::MAX) };
    let res: Result<(), SiftError> = (|| {
        for i in 0..npages {
            on_page()?;
            let (mut pg, mut nrec, mut fs, mut why): (*const c_char, u32, u32, *const c_char) =
                (ptr::null(), 0, 0, ptr::null());
            // SAFETY: reads trail page `i`.
            host_call(|eb| unsafe {
                sift_rs_trail_read_page(
                    trail, i, read_fn, read_ctx, &mut pg, &mut nrec, &mut fs, &mut why, eb,
                )
            })?;
            if !why.is_null() {
                // SAFETY: `why_out` is writable.
                unsafe { *why_out = why };
                return Ok(());
            }
            // SAFETY: `pg` is an 8192-byte column-delta page.
            let (page_bytes, mut recs) = unsafe { init_page_recs(pg, false) };
            let mut rec_ptr: *const u8 = ptr::null();
            let mut h = SiftColDeltaEntryHdr::default();
            let mut left = nrec;
            let mut seq = fs;
            while left > 0
                && unsafe {
                    // SAFETY: advances record iterator over validated page.
                    sift_col_delta_recs_next(&mut recs, &mut rec_ptr, &mut h)
                }
            {
                left -= 1;
                let mut strip = false;
                let mut fx = 0u64;
                // SAFETY: classifies record via `r3_tbl2_ffi::cd_compact`.
                let cls =
                    unsafe { sift_col_delta_pass_class(pass, rec_ptr, seq, &mut strip, &mut fx) };
                if cls == SIFT_CDC_FOLD {
                    on_fold(i, seq, page_bytes, pg.cast::<u8>(), rec_ptr, &h)?;
                }
                seq = seq.wrapping_add(1);
            }
        }
        Ok(())
    })();
    // SAFETY: always frees `pass`.
    unsafe { sift_col_delta_pass_end(pass) };
    res
}

/// Runs the entire `sift_r3_cdfo_fold_gens_collect_try` pass loop in Rust (`maint_pg.c`).
///
/// # Safety
/// All non-null pointers must be valid per caller contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdfo_fold_gens_collect(
    trail: *mut c_void,
    parts: *const CPartDensityIn,
    nparts: c_int,
    hz: *const CSiftColDeltaHorizon,
    read_fn: TrailReadBlkTryFn,
    read_ctx: *mut c_void,
    rank_out: *mut *mut CFoldDensity,
    nrank_out: *mut c_int,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let np = nparts.max(0) as usize;
        // SAFETY: `parts` has `np` readable items; outputs are writable.
        let part_in: Vec<(u64, u64, bool)> = unsafe {
            *why_out = ptr::null();
            *rank_out = ptr::null_mut();
            *nrank_out = 0;
            opt_slice(parts, np)
                .iter()
                .map(|p| (p.part_gen, p.nbytes, p.is_remote))
                .collect()
        };
        let (live, mut rank) = fold_engine::init_fold_density(&part_in);
        let mut npages: c_int = 0;
        // SAFETY: queries trail page count.
        unsafe {
            sift_rs_trail_info(
                trail,
                &mut npages,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            walk_folded_trail_recs(
                trail,
                npages,
                live.as_ptr(),
                live.len() as c_int,
                live.as_ptr(),
                live.len() as c_int,
                hz,
                read_fn,
                read_ctx,
                why_out,
                || Ok(()),
                |_i, _seq, _pg, _base, _rec, h| {
                    let is_remap = (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0 && h.ncols == 1;
                    fold_engine::record_fold_density(
                        &live,
                        &mut rank,
                        h.part_gen,
                        is_remap,
                        u64::from(h.rec_bytes),
                    );
                    Ok(())
                },
            )?;
            if !(*why_out).is_null() {
                return Ok(());
            }
            let buf = host_alloc(
                ptr::null_mut(),
                np.max(1) * size_of::<CFoldDensity>(),
                8,
                true,
            )
            .cast::<CFoldDensity>();
            if buf.is_null() {
                return Err(SiftError::Oom {
                    msg: "out of memory allocating fold density array".to_owned(),
                    hint: String::new(),
                });
            }
            for (d, s) in opt_slice_mut(buf, np).iter_mut().zip(rank.iter().take(np)) {
                *d = CFoldDensity {
                    part_gen: s.part_gen,
                    bytes: s.bytes,
                    patches: s.patches,
                    remaps: s.remaps,
                };
            }
            *rank_out = buf;
            *nrank_out = np as c_int;
        }
        Ok(())
    })
}

/// Callback invoked during `sift_rs_fold_open_scan` for pacing/group-leaf marking.
pub type FoldOpenHookFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    is_pace: bool,
    patch: *const FmPatch,
    attnum: i16,
    leaf_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Runs the entire `fo_open` trail-classification and fold-index build loop in Rust (`maint_pg.c`).
///
/// # Safety
/// All non-null pointers must be valid per caller contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_fold_open_scan(
    trail: *mut c_void,
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: *const CSiftColDeltaHorizon,
    idx: *mut SiftRsFoldIdx,
    folded_leaf: *mut bool,
    ncols: c_int,
    read_fn: TrailReadBlkTryFn,
    read_ctx: *mut c_void,
    hook_fn: FoldOpenHookFn,
    hook_ctx: *mut c_void,
    has_folds_out: *mut bool,
    delta_cut_out: *mut u64,
    nrecords_out: *mut u32,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `gens` has `ngens` sorted items; `folded_leaf` has `ncols` items.
        let (gen_slice, leaf_slice) = unsafe {
            *why_out = ptr::null();
            (
                opt_slice(gens, ngens.max(0) as usize),
                opt_slice_mut(folded_leaf, ncols.max(0) as usize),
            )
        };
        let mut sess = FoldSession::new(gen_slice, leaf_slice.len());
        let (mut npages, mut total_nrec, mut head_gen): (c_int, u32, u64) = (0, 0, 0);
        // SAFETY: queries trail metadata and walks folded records.
        unsafe {
            sift_rs_trail_info(
                trail,
                &mut npages,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut total_nrec,
                &mut head_gen,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            walk_folded_trail_recs(
                trail,
                npages,
                gens,
                ngens,
                live,
                nlive,
                hz,
                read_fn,
                read_ctx,
                why_out,
                || {
                    let mut dummy_leaf: c_int = -1;
                    let mut eb = SiftErrBuf::zeroed();
                    let st = hook_fn(hook_ctx, true, ptr::null(), 0, &mut dummy_leaf, &mut eb);
                    if st != SiftStatus::Ok {
                        Err(host_err(st, &eb))
                    } else {
                        Ok(())
                    }
                },
                |i, seq, page_bytes, base, rec_ptr, h| {
                    let end = rec_ptr.add(usize::from(h.rec_bytes));
                    let end_off = (end as usize).saturating_sub(base as usize);
                    sess.note_fold_cut(cd_record_cut(page_bytes, end_off));
                    let gidx = sess.gen_index(h.part_gen) as c_int;
                    sift_rs_fold_idx_add(idx, gidx, i, seq, h.part_gen, h.granule_id, h.ncols);
                    let mut p = rec_ptr.add(size_of::<SiftColDeltaEntryHdr>());
                    let mut eb = SiftErrBuf::zeroed();
                    for _ in 0..h.ncols {
                        let mut pt = FmPatch::default();
                        p = sift_col_delta_decode_col(p, end, &mut pt);
                        if p.is_null() {
                            break;
                        }
                        let mut lf: c_int = -1;
                        let st = if (pt.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
                            hook_fn(hook_ctx, false, &pt, pt.attnum, &mut lf, &mut eb)
                        } else {
                            hook_fn(hook_ctx, false, ptr::null(), pt.attnum, &mut lf, &mut eb)
                        };
                        if st != SiftStatus::Ok {
                            return Err(host_err(st, &eb));
                        }
                        if lf >= 0 && (lf as usize) < leaf_slice.len() {
                            leaf_slice[lf as usize] = true;
                        }
                    }
                    Ok(())
                },
            )?;
            if !(*why_out).is_null() {
                return Ok(());
            }
            let mut last_nrec = 0u32;
            if npages > 0 {
                sift_rs_trail_page_meta(trail, npages - 1, &mut last_nrec);
            }
            sess.finalize_open(npages.max(0) as usize, total_nrec, head_gen, last_nrec);
            *has_folds_out = sess.has_folds;
            *delta_cut_out = sess.delta_cut;
            *nrecords_out = sess.nrecords;
        }
        Ok(())
    })
}

/// Unified argument packet for the single `SIFT_HOST_TRY` GC dispatcher in `maint_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGcOpArg {
    pub flag: bool,
    pub u32_a: u32,
    pub u32_b: u32,
    pub u64_a: u64,
    pub i32_a: c_int,
    pub i32_b: c_int,
}

pub type GcOpFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: c_int,
    arg: *mut CGcOpArg,
    err: *mut SiftErrBuf,
) -> SiftStatus;

struct PgGcHost {
    ctx: *mut c_void,
    op_fn: GcOpFn,
}

impl PgGcHost {
    #[inline]
    fn call(&self, op: c_int, arg: &mut CGcOpArg) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `op_fn` wraps all PG calls in `SIFT_HOST_TRY`.
        let st = unsafe { (self.op_fn)(self.ctx, op, arg, &mut eb) };
        if st == SiftStatus::Ok {
            Ok(())
        } else {
            Err(host_err(st, &eb))
        }
    }
}

impl GcPassHost for PgGcHost {
    fn try_lock_compact(&mut self) -> Result<bool, SiftError> {
        let mut a = CGcOpArg::default();
        self.call(1, &mut a)?;
        Ok(a.flag)
    }
    fn lock_change(&mut self) -> Result<(), SiftError> {
        self.call(2, &mut CGcOpArg::default())
    }
    fn unlock_both(&mut self) {
        let _ = self.call(3, &mut CGcOpArg::default());
    }
    fn open_trail(&mut self) -> Result<bool, SiftError> {
        let mut a = CGcOpArg::default();
        self.call(4, &mut a)?;
        Ok(a.flag)
    }
    fn close_trail(&mut self) {
        let _ = self.call(5, &mut CGcOpArg::default());
    }
    fn build_plan(&mut self) -> Result<(u32, u64, u32), SiftError> {
        let mut a = CGcOpArg::default();
        self.call(6, &mut a)?;
        Ok((a.u32_a, a.u64_a, a.u32_b))
    }
    fn free_plan(&mut self) {
        let _ = self.call(7, &mut CGcOpArg::default());
    }
    fn commit_drop_chain(&mut self) -> Result<(), SiftError> {
        self.call(8, &mut CGcOpArg::default())
    }
    fn replace_full(&mut self) -> Result<(), SiftError> {
        self.call(9, &mut CGcOpArg::default())
    }
    fn prepare_shrink_segment(&mut self) -> Result<Option<(i32, i32)>, SiftError> {
        let mut a = CGcOpArg::default();
        self.call(10, &mut a)?;
        Ok(if a.flag {
            Some((a.i32_a, a.i32_b))
        } else {
            None
        })
    }
    fn replace_shrunk(&mut self) -> Result<(), SiftError> {
        self.call(11, &mut CGcOpArg::default())
    }
    fn xlog_pages_written(&self) -> u64 {
        let mut a = CGcOpArg::default();
        let _ = self.call(12, &mut a);
        a.u64_a
    }
}

/// Runs the full `sift_col_delta_gc` + `shrink_chain` state machine in `#![forbid(unsafe_code)]` Rust.
///
/// # Safety
/// `gone_out`, `bytes_out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdfo_gc_run(
    ctx: *mut c_void,
    op_fn: GcOpFn,
    gone_out: *mut bool,
    bytes_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut host = PgGcHost { ctx, op_fn };
        let (gone, bytes) = run_gc_pass(&mut host)?;
        // SAFETY: `gone_out` and `bytes_out` are writable.
        unsafe {
            *gone_out = gone;
            *bytes_out = bytes;
        }
        Ok(())
    })
}
