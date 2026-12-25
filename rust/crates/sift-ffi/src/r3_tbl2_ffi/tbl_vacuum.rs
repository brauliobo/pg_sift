//! Live C-ABI cutover for `src/table/f2/vac_stage.c` and
//! `src/table/f2/vacuum.c`, delegating orchestration to
//! `sift_table_am::f2_vac_orch`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_UNFROZEN};
use sift_abi::pg::FIRST_NORMAL_XID;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_am::f2_vac_orch::{
    F2VacFullHost, F2VacSettleHost, F2VacStageHost, SIFT_MAINT_WINDOW, SettlePartsList, VacRunInit,
    VacStageItemMeta, VacStagePartMeta, run_vac_full, run_vac_settle, run_vac_stage,
    select_granule_dead_rows, vac_relstats_dirty, vac_should_flush_l0,
};

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_tbl2_ffi::err_from_buf;

const SIFT_VAC_ROW_BYTES: u64 = 64;
const SIFT_VAC_EXPANSION: u64 = 8;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CVacIo {
    pub(crate) i0: i32,
    pub(crate) i1: i32,
    pub(crate) i2: i32,
    pub(crate) u0: u32,
    pub(crate) u1: u32,
    pub(crate) a: u64,
    pub(crate) b: u64,
    pub(crate) c: u64,
    pub(crate) b0: bool,
    pub(crate) b1: bool,
    pub(crate) cp: *const c_void,
    pub(crate) p: *mut c_void,
}

impl Default for CVacIo {
    fn default() -> Self {
        Self {
            i0: 0,
            i1: 0,
            i2: 0,
            u0: 0,
            u1: 0,
            a: 0,
            b: 0,
            c: 0,
            b0: false,
            b1: false,
            cp: ptr::null(),
            p: ptr::null_mut(),
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CVacPartMeta {
    pub(crate) level: u8,
    pub(crate) has_dv: bool,
    pub(crate) needs_compact: bool,
    pub(crate) _pad: u8,
    pub(crate) flags: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CVacSettlePart {
    pub(crate) part_gen: u64,
    pub(crate) needs_compact: bool,
}

use crate::r3_tbl2_ffi::pg_leaf::vac::{
    vac_compact_chunks_try as sift_r3_vac_compact_chunks_try,
    vac_compact_dead_due as sift_r3_vac_compact_dead_due,
    vac_cutoff_allowable as sift_r3_vac_cutoff_allowable,
    vac_dead_tids_try as sift_r3_vac_dead_tids_try, vac_io_try as sift_r3_vac_io_try,
    vac_part_info as sift_r3_vac_part_info,
};

struct VacPartInfo {
    level: u8,
    flags: u32,
    ext_flags: u32,
    nrows: u64,
    ndead: u64,
    nbytes: u64,
    min_xid: u64,
}

unsafe fn read_vac_part_info(d: *const c_void) -> VacPartInfo {
    let mut info = VacPartInfo {
        level: 0,
        flags: 0,
        ext_flags: 0,
        nrows: 0,
        ndead: 0,
        nbytes: 0,
        min_xid: 0,
    };
    // SAFETY: reads fields of `SiftPartDesc`.
    unsafe {
        sift_r3_vac_part_info(
            d,
            &mut info.level,
            &mut info.flags,
            &mut info.ext_flags,
            &mut info.nrows,
            &mut info.ndead,
            &mut info.nbytes,
            &mut info.min_xid,
        );
    }
    info
}

struct PgVacHost {
    ctx: *mut c_void,
}

impl PgVacHost {
    fn io(&mut self, op: c_int, io: &mut CVacIo) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `ctx` is valid for the duration of the FFI call;
        // `sift_r3_vac_io_try` catches all PostgreSQL errors via `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_vac_io_try(self.ctx, op, io, &mut eb) };
        if st == SiftStatus::Ok {
            Ok(())
        } else {
            Err(err_from_buf(st, &eb))
        }
    }
}

impl F2VacStageHost for PgVacHost {
    type Err = SiftError;

    fn stage_preflight(&mut self) -> Result<i32, SiftError> {
        let mut io = CVacIo::default();
        self.io(1, &mut io)?;
        Ok(io.i0)
    }

    fn stage_classify_next(
        &mut self,
        metas: &mut Vec<VacStagePartMeta>,
    ) -> Result<bool, SiftError> {
        let mut buf = [CVacPartMeta::default(); 256];
        let mut io = CVacIo {
            i0: buf.len() as i32,
            p: buf.as_mut_ptr().cast(),
            ..CVacIo::default()
        };
        self.io(2, &mut io)?;
        metas.clear();
        if !io.b0 {
            return Ok(false);
        }
        let n = io.i1.max(0) as usize;
        for m in &buf[..n.min(buf.len())] {
            metas.push(VacStagePartMeta {
                level: m.level,
                flags: m.flags,
                has_dv: m.has_dv,
                needs_compact: m.needs_compact,
            });
        }
        Ok(true)
    }

    fn stage_classify_apply(
        &mut self,
        keep_flags: &[bool],
        maint: bool,
        compat: bool,
        finish: bool,
    ) -> Result<u32, SiftError> {
        let mut io = CVacIo {
            i0: if finish { -1 } else { keep_flags.len() as i32 },
            b0: maint,
            b1: compat,
            cp: if finish {
                ptr::null()
            } else {
                keep_flags.as_ptr().cast()
            },
            ..CVacIo::default()
        };
        self.io(3, &mut io)?;
        Ok(io.u0)
    }

    fn stage_batch_begin(&mut self) -> Result<(u64, u64), SiftError> {
        let mut io = CVacIo::default();
        self.io(4, &mut io)?;
        Ok((io.a, io.b))
    }

    fn stage_ord_next(&mut self) -> Result<Option<VacStageItemMeta>, SiftError> {
        let mut io = CVacIo::default();
        self.io(5, &mut io)?;
        if !io.b0 {
            return Ok(None);
        }
        Ok(Some(VacStageItemMeta {
            same_gen: io.b1,
            nbytes: io.a,
            part_mem: io.b,
        }))
    }

    fn stage_grp_write(&mut self) -> Result<(), SiftError> {
        let mut io = CVacIo::default();
        self.io(6, &mut io)
    }

    fn stage_flush_window(
        &mut self,
        bytes: u64,
        count: i32,
        rem: &mut u64,
        final_win: bool,
    ) -> Result<(), SiftError> {
        let mut io = CVacIo {
            i0: count,
            a: bytes,
            b: *rem,
            b0: final_win,
            ..CVacIo::default()
        };
        self.io(7, &mut io)?;
        *rem = io.b;
        Ok(())
    }

    fn stage_batch_publish(
        &mut self,
        left: &mut u64,
        rem: u64,
        plan: &mut bool,
    ) -> Result<(), SiftError> {
        let mut io = CVacIo {
            a: *left,
            b: rem,
            b0: *plan,
            ..CVacIo::default()
        };
        self.io(8, &mut io)?;
        *left = io.a;
        *plan = io.b0;
        Ok(())
    }

    fn stage_batch_end(&mut self) -> Result<i32, SiftError> {
        let mut io = CVacIo::default();
        self.io(9, &mut io)?;
        Ok(io.i0)
    }
}

impl F2VacSettleHost for PgVacHost {
    type Err = SiftError;

    fn settle_delay(&mut self) -> Result<bool, SiftError> {
        let mut io = CVacIo::default();
        self.io(11, &mut io)?;
        Ok(io.b0)
    }

    fn settle_try_stage(
        &mut self,
        left: &mut u64,
        plan: &mut bool,
        def: &mut bool,
    ) -> Result<bool, SiftError> {
        let mut io = CVacIo {
            a: *left,
            b0: *plan,
            b1: *def,
            ..CVacIo::default()
        };
        self.io(12, &mut io)?;
        *left = io.a;
        *plan = io.b0;
        *def = io.b1;
        Ok(io.i0 != 0)
    }

    fn settle_lock(&mut self) -> Result<(), SiftError> {
        let mut io = CVacIo::default();
        self.io(13, &mut io)
    }

    fn settle_unlock(&mut self) -> Result<(), SiftError> {
        let mut io = CVacIo::default();
        self.io(14, &mut io)
    }

    fn settle_cmp_planned(&mut self, left: &mut u64) -> Result<(), SiftError> {
        let mut io = CVacIo {
            a: *left,
            ..CVacIo::default()
        };
        self.io(15, &mut io)?;
        *left = io.a;
        Ok(())
    }

    fn settle_read_parts(&mut self) -> Result<Option<SettlePartsList>, SiftError> {
        let mut io = CVacIo::default();
        self.io(16, &mut io)?;
        if io.i1 < 0 {
            return Ok(None);
        }
        let np = io.i1 as usize;
        let has_cd = io.b0;
        let mut parts = Vec::with_capacity(np);
        if np > 0 && !io.cp.is_null() {
            // SAFETY: `io.cp` points to `np` `CVacSettlePart` items allocated in C context.
            let slice = unsafe { core::slice::from_raw_parts(io.cp.cast::<CVacSettlePart>(), np) };
            for p in slice {
                parts.push((p.part_gen, p.needs_compact));
            }
        }
        Ok(Some((has_cd, parts)))
    }

    fn settle_seal_and_compact(
        &mut self,
        noncompact: &[u64],
        compact: &[u64],
        has_col_delta: bool,
        left: &mut u64,
    ) -> Result<(), SiftError> {
        let mut io = CVacIo {
            i0: noncompact.len() as i32,
            i1: compact.len() as i32,
            a: *left,
            b0: has_col_delta,
            cp: noncompact.as_ptr().cast(),
            p: compact.as_ptr().cast_mut().cast(),
            ..CVacIo::default()
        };
        self.io(17, &mut io)?;
        *left = io.a;
        Ok(())
    }

    fn settle_pace_pay(&mut self) -> Result<(), SiftError> {
        let mut io = CVacIo::default();
        self.io(18, &mut io)
    }
}

impl F2VacFullHost for PgVacHost {
    type Err = SiftError;

    fn vac_begin(&mut self) -> Result<VacRunInit, SiftError> {
        let mut io = CVacIo::default();
        self.io(20, &mut io)?;
        Ok(VacRunInit {
            nparts: io.i0,
            old_fx: io.a,
            rewrite_budget: io.b,
            use_window: io.b0,
            skip_indexes: io.b1,
        })
    }

    fn vac_step_spent(&mut self) -> Result<bool, SiftError> {
        let mut io = CVacIo::default();
        self.io(21, &mut io)?;
        Ok(io.b0)
    }

    fn vac_collect_part(&mut self, part_idx: i32) -> Result<(), SiftError> {
        let mut io = CVacIo {
            i0: part_idx,
            ..CVacIo::default()
        };
        self.io(22, &mut io)
    }

    fn vac_flush_orphans(&mut self) -> Result<(bool, bool), SiftError> {
        let mut io = CVacIo::default();
        self.io(23, &mut io)?;
        Ok((io.b0, io.b1))
    }

    fn vac_part_oldest(&mut self, part_idx: i32) -> Result<u64, SiftError> {
        let mut io = CVacIo {
            i0: part_idx,
            ..CVacIo::default()
        };
        self.io(24, &mut io)?;
        Ok(io.a)
    }

    fn vac_settle_window(&mut self, part_idxs: &[i32]) -> Result<Option<Vec<bool>>, SiftError> {
        let mut defs = [false; SIFT_MAINT_WINDOW];
        let mut io = CVacIo {
            i0: part_idxs.len() as i32,
            cp: part_idxs.as_ptr().cast(),
            p: defs.as_mut_ptr().cast(),
            ..CVacIo::default()
        };
        self.io(25, &mut io)?;
        if !io.b0 {
            return Ok(None);
        }
        Ok(Some(defs[..part_idxs.len()].to_vec()))
    }

    fn vac_settle_one(&mut self, part_idx: i32, rl: &mut u64) -> Result<bool, SiftError> {
        let mut io = CVacIo {
            i0: part_idx,
            a: *rl,
            ..CVacIo::default()
        };
        self.io(26, &mut io)?;
        *rl = io.a;
        Ok(io.b0)
    }

    fn vac_progress_vacuumed(&mut self, done: i32, total: i32) -> Result<(), SiftError> {
        let mut io = CVacIo {
            i0: done,
            i1: total,
            ..CVacIo::default()
        };
        self.io(27, &mut io)
    }

    fn vac_checkpoint(&mut self, pub_fx: u64) -> Result<(), SiftError> {
        let mut io = CVacIo {
            a: pub_fx,
            ..CVacIo::default()
        };
        self.io(28, &mut io)
    }

    fn vac_say_deferred(&mut self) -> Result<(), SiftError> {
        let mut io = CVacIo::default();
        self.io(29, &mut io)
    }

    fn vac_post_settle(&mut self, idef: bool, asw: bool) -> Result<bool, SiftError> {
        let mut io = CVacIo {
            b0: idef,
            b1: asw,
            ..CVacIo::default()
        };
        self.io(30, &mut io)?;
        Ok(io.b0)
    }

    fn vac_read_end(&mut self) -> Result<(), SiftError> {
        let mut io = CVacIo::default();
        self.io(31, &mut io)
    }

    fn vac_truncate_report(&mut self, rdef: bool) -> Result<bool, SiftError> {
        let mut io = CVacIo {
            b0: rdef,
            ..CVacIo::default()
        };
        self.io(32, &mut io)?;
        Ok(io.b0)
    }

    fn vac_fini(&mut self, vok: bool) -> Result<(), SiftError> {
        let mut io = CVacIo {
            b0: vok,
            ..CVacIo::default()
        };
        self.io(33, &mut io)
    }
}

/// Entrypoint for `sift_vac_needs_compaction`.
///
/// # Safety
/// `d` must be a valid `*const SiftPartDesc`.
pub(crate) unsafe fn sift_rs_vac_needs_compaction(
    d: *const c_void,
    target: u64,
    dead_scale: f64,
    keep_dead: bool,
) -> bool {
    // SAFETY: reads fields of `SiftPartDesc`.
    let info = unsafe { read_vac_part_info(d) };
    if (info.ext_flags & u32::from(SIFT_PART_EXT_REMOTE)) != 0 {
        return false;
    }
    // SAFETY: pure threshold check.
    info.level == 0
        || (!keep_dead
            && unsafe { sift_r3_vac_compact_dead_due(info.ndead, info.nrows, dead_scale) })
        || ((info.flags & SIFT_PART_FLAG_UNFROZEN) != 0 && info.min_xid < target)
}

/// Entrypoint for `sift_vac_part_mem`.
///
/// # Safety
/// `d` must be a valid `*const SiftPartDesc`.
pub(crate) unsafe fn sift_rs_vac_part_mem(d: *const c_void) -> u64 {
    // SAFETY: reads fields of `SiftPartDesc`.
    let info = unsafe { read_vac_part_info(d) };
    info.nrows
        .saturating_mul(SIFT_VAC_ROW_BYTES)
        .max(info.nbytes.saturating_mul(SIFT_VAC_EXPANSION))
}

/// Entrypoint for `sift_vac_cutoff_fx`.
pub(crate) fn sift_rs_vac_cutoff_fx(next: u64, xid: u32) -> u64 {
    let epoch = (next >> 32) as u32;
    let next_xid = next as u32;
    if epoch == 0 && xid > next_xid {
        return u64::from(FIRST_NORMAL_XID);
    }
    // SAFETY: invokes PG `FullTransactionIdFromAllowableAt`.
    unsafe { sift_r3_vac_cutoff_allowable(next, xid) }
}

/// Entrypoint for `sift_vac_stage` orchestration.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_vac_stage_run(
    ctx: *mut c_void,
    left: *mut u64,
    plan: *mut bool,
    deferred: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut host = PgVacHost { ctx };
        // SAFETY: caller guarantees valid non-null out pointers.
        let mut l = unsafe { *left };
        // SAFETY: caller guarantees valid non-null out pointers.
        let mut p = unsafe { *plan };
        // SAFETY: caller guarantees valid non-null out pointers.
        let mut d = unsafe { *deferred };
        let res = run_vac_stage(&mut host, &mut l, &mut p, &mut d)?;
        // SAFETY: caller guarantees valid non-null out pointers.
        unsafe {
            *left = l;
            *plan = p;
            *deferred = d;
            *out = res;
        }
        Ok(())
    })
}

/// Entrypoint for `sift_vac_settle` orchestration.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_vac_settle_run(
    ctx: *mut c_void,
    keep_dead: bool,
    left: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut host = PgVacHost { ctx };
        // SAFETY: caller guarantees valid non-null pointers.
        let mut l = unsafe { *left };
        let def = run_vac_settle(&mut host, keep_dead, &mut l)?;
        // SAFETY: caller guarantees valid non-null pointers.
        unsafe {
            *left = l;
            *out = def;
        }
        Ok(())
    })
}

/// Entrypoint for full F2 VACUUM orchestration.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_vacuum_run(
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut host = PgVacHost { ctx };
        run_vac_full(&mut host)
    })
}

/// Pure helper: selects dead row indices inside one granule.
///
/// # Safety
/// Slices and callbacks must be valid for the call.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2_vac_select_dead(
    nrows: u16,
    frz: bool,
    sgl: bool,
    sab: bool,
    dv_rows: *const u16,
    dv_xmaxs: *const u32,
    ndv: c_int,
    row_xmins: *const u32,
    old_x: u32,
    did_commit: extern "C" fn(*mut c_void, u32) -> bool,
    xmin_aborted: extern "C" fn(*mut c_void, u32) -> bool,
    cb_ctx: *mut c_void,
    out_rows: *mut u16,
) -> u32 {
    let nd = ndv.max(0) as usize;
    // SAFETY: caller passes valid buffers sized `nd` and `nrows`.
    let dvr = unsafe { opt_slice(dv_rows, nd) };
    // SAFETY: caller passes valid buffers sized `nd` and `nrows`.
    let dvx = unsafe { opt_slice(dv_xmaxs, nd) };
    // SAFETY: caller passes valid buffers sized `nrows` when needed.
    let xmins = unsafe { opt_slice(row_xmins, usize::from(nrows)) };
    let dead = select_granule_dead_rows(
        nrows,
        frz,
        sgl,
        sab,
        dvr,
        dvx,
        xmins,
        old_x,
        |x| did_commit(cb_ctx, x),
        |x| xmin_aborted(cb_ctx, x),
    );
    // SAFETY: caller allocates `out_rows` with capacity >= `nrows`.
    let dst = unsafe { opt_slice_mut(out_rows, dead.len()) };
    dst.copy_from_slice(&dead);
    dead.len() as u32
}

/// Pure helper: evaluates `vac_relstats_dirty`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_f2_vac_relstats_dirty(
    relpages: i32,
    reltuples: f32,
    relallvisible: i32,
    relallfrozen: i32,
    relfrozenxid: u32,
    nb: u32,
    live: f64,
    av: u32,
    af: u32,
    check_allfrozen: bool,
    fx: u32,
    oldest_mxid: u32,
    mxid_precedes: bool,
) -> bool {
    vac_relstats_dirty(
        relpages,
        reltuples,
        relallvisible,
        relallfrozen,
        relfrozenxid,
        nb,
        live,
        av,
        af,
        check_allfrozen,
        fx,
        oldest_mxid,
        mxid_precedes,
    )
}

/// Pure helper: evaluates `vac_should_flush_l0`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_vac_should_flush_l0(
    has_l0: bool,
    aggressive: bool,
    has_pd: bool,
    slab_old_lt_old_fx: bool,
    slab_old_lt_raw_o: bool,
    slab_rows: u64,
    flush_rows_thresh: u64,
) -> bool {
    vac_should_flush_l0(
        has_l0,
        aggressive,
        has_pd,
        slab_old_lt_old_fx,
        slab_old_lt_raw_o,
        slab_rows,
        flush_rows_thresh,
    )
}

/// Entrypoint for `sift_tbl_f2_vacuum_dead_tids`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_vacuum_dead_tids(
    vc: *mut c_void,
    tids: *const u64,
    ntids: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: batches dead TIDs and invokes `index_bulk_delete` inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_vac_dead_tids_try(vc, tids, ntids, eb)) }
}

/// Entrypoint for `sift_vac_compact_chunks`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vac_compact_chunks(
    rel: *mut c_void,
    store: *mut c_void,
    entry: *const c_void,
    parts: *const c_void,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
    keep_dead: bool,
    oldest_fx: u64,
    rewrite_left: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: executes age-ordered chunk compaction inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_vac_compact_chunks_try(
                rel,
                store,
                entry,
                parts,
                np,
                gens,
                ngens,
                keep_dead,
                oldest_fx,
                rewrite_left,
                eb,
            )
        })
    }
}
