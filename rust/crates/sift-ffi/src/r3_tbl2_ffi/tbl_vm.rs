//! Live C-ABI cutover for `src/table/f2/vm/vm.c`, backed by `sift-table-am::vm_sweep`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_am::vm_plan::{SIFT_VM_WORDS_PER_PAGE, VmGapRange};
use sift_table_am::vm_sweep::{
    SIFT_VM_LOCK_SLOTS, VmMetaSnap, VmOrphanPrep, VmOrphanSeen, VmOrphanSweepState, VmPartDescInfo,
    VmPartitionSnap, VmSweepHost, vm_horizon_xid, vm_orphan_prep, vm_vacuum_opts,
};

use crate::c_host::sift_host_check_interrupts;
use crate::f1_tbl_dml_ffi::f2_lock_vm_vac::CItemPointerData;
use crate::flip4_table_f2::vm_clear_orphan::{
    CSiftVmOrphanSeen, sift_tbl_vm_orphan_clear, sift_tbl_vm_orphan_read,
};
use crate::flip4_table_f2::vm_recycle::{
    sift_tbl_vm_recycle_drain_runs, sift_tbl_vm_recycle_gen, sift_tbl_vm_recycle_resv_floor,
};
use crate::guard::{host_try, opt_slice};
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_tbl2_ffi::{tbl_pg_ptr, tbl_pg_val};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVmOrphanSeen {
    pub orphans: u32,
    pub swept: bool,
    pub made: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CVmClearRange {
    lo: u32,
    hi: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CVmMetaSnap {
    pub(crate) next_vblock: u64,
    pub(crate) ro_compat_flags: u64,
    pub(crate) next_xid: u64,
    pub(crate) state_flags: u32,
    pub(crate) pad: u32,
    pub(crate) changes: [u64; SIFT_VM_LOCK_SLOTS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CVmPartMeta {
    pub(crate) tid_min: u64,
    pub(crate) tid_max: u64,
    pub(crate) max_xid: u64,
    pub(crate) dv_max_xid: u64,
    pub(crate) flags: u32,
    pub(crate) part_id: u32,
    pub(crate) ext_flags: u8,
    pub(crate) has_dv: bool,
    pub(crate) pad: [u8; 6],
    pub(crate) part_ptr: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CVmPartSnap {
    pub(crate) found: bool,
    pub(crate) has_col_delta: bool,
    pub(crate) col_delta_ok: bool,
    pub(crate) pad: [u8; 5],
    pub(crate) col_delta_newest: u64,
    pub(crate) part_desc_bytes: usize,
    pub(crate) parts: *const CVmPartMeta,
    pub(crate) nparts: c_int,
    pub(crate) pad2: c_int,
    pub(crate) l0_tids: *const u64,
    pub(crate) nl0: c_int,
    pub(crate) pad3: c_int,
    pub(crate) pd_tids: *const u64,
    pub(crate) npd: c_int,
    pub(crate) pad4: c_int,
}

fn part_desc(p: &CVmPartMeta) -> VmPartDescInfo {
    VmPartDescInfo {
        tid_min: p.tid_min,
        tid_max: p.tid_max,
        max_xid: p.max_xid,
        dv_max_xid: p.dv_max_xid,
        flags: p.flags,
        ext_flags: p.ext_flags,
        has_dv: p.has_dv,
        part_id: p.part_id,
        part_handle: p.part_ptr as usize,
    }
}

impl Default for CVmPartSnap {
    fn default() -> Self {
        Self {
            found: false,
            has_col_delta: false,
            col_delta_ok: false,
            pad: [0; 5],
            col_delta_newest: 0,
            part_desc_bytes: 0,
            parts: ptr::null(),
            nparts: 0,
            pad2: 0,
            l0_tids: ptr::null(),
            nl0: 0,
            pad3: 0,
            pd_tids: ptr::null(),
            npd: 0,
            pad4: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CVmIo {
    pub(crate) a: u64,
    pub(crate) b: u64,
    pub(crate) c: u64,
    pub(crate) u0: u32,
    pub(crate) u1: u32,
    pub(crate) u2: u32,
    pub(crate) u3: u32,
    pub(crate) i0: i32,
    pub(crate) i1: i32,
    pub(crate) b0: bool,
    pub(crate) b1: bool,
    pub(crate) b2: bool,
    pub(crate) b3: bool,
    pub(crate) fl: u8,
    pub(crate) pad: [u8; 3],
    pub(crate) sz: usize,
    pub(crate) p0: *mut c_void,
    pub(crate) p1: *mut c_void,
    pub(crate) p2: *mut c_void,
    pub(crate) p3: *mut c_void,
    pub(crate) cp0: *const c_void,
    pub(crate) cp1: *const c_void,
    pub(crate) seen: CVmOrphanSeen,
}

impl Default for CVmIo {
    fn default() -> Self {
        Self {
            a: 0,
            b: 0,
            c: 0,
            u0: 0,
            u1: 0,
            u2: 0,
            u3: 0,
            i0: 0,
            i1: 0,
            b0: false,
            b1: false,
            b2: false,
            b3: false,
            fl: 0,
            pad: [0; 3],
            sz: 0,
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            p3: ptr::null_mut(),
            cp0: ptr::null(),
            cp1: ptr::null(),
            seen: CVmOrphanSeen::default(),
        }
    }
}

use crate::r3_tbl2_ffi::pg_leaf::vm::{
    vm_ctx_end as sift_r3_vm_ctx_end, vm_io_try as sift_r3_vm_io_try,
};

unsafe extern "C" fn tid_emit_trampoline(ctx: *mut c_void, tid: u64) {
    // SAFETY: `ctx` points to active `&mut &mut dyn FnMut(u64)`.
    let cb = unsafe { &mut *(ctx.cast::<&mut dyn FnMut(u64)>()) };
    cb(tid);
}

unsafe extern "C" fn reap_check_trampoline(
    ctx: *const c_void,
    ip: *const CItemPointerData,
) -> bool {
    if ctx.is_null() || ip.is_null() {
        return false;
    }
    // SAFETY: `ctx` points to `&VmOrphanSweepState` and `ip` is a valid PG `ItemPointer`.
    let (sw, blk, off) = unsafe {
        let p = &*ip;
        (
            &*(ctx.cast::<VmOrphanSweepState>()),
            (u32::from(p.bi_hi) << 16) | u32::from(p.bi_lo),
            p.ip_posid,
        )
    };
    sw.is_reaped(blk, off)
}

struct PgVmHost {
    rel: *mut c_void,
    ctx: *mut c_void,
    indexes: *mut *mut c_void,
    nindexes: c_int,
    stats: *mut *mut c_void,
    bstrategy: *mut c_void,
}

impl PgVmHost {
    fn io(&self, op: c_int, mut io: CVmIo) -> Result<CVmIo, SiftError> {
        // SAFETY: `sift_r3_vm_io_try` runs inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_vm_io_try(self.rel, self.ctx, op, &mut io, eb) })?;
        Ok(io)
    }

    fn new(
        rel: *mut c_void,
        indexes: *mut *mut c_void,
        nindexes: c_int,
        stats: *mut *mut c_void,
        bstrategy: *mut c_void,
    ) -> Result<Self, SiftError> {
        let mut h = Self {
            rel,
            ctx: ptr::null_mut(),
            indexes,
            nindexes,
            stats,
            bstrategy,
        };
        h.ctx = h.io(1, CVmIo::default())?.p0;
        Ok(h)
    }

    fn env_flags(&self) -> Result<(bool, bool, bool, bool, usize), SiftError> {
        let r = self.io(3, CVmIo::default())?;
        Ok((r.b0, r.b1, r.b2, r.b3, r.sz))
    }

    fn misc_op(&self, sub: c_int, arg: u64) -> Result<(u64, bool), SiftError> {
        let r = self.io(
            5,
            CVmIo {
                i0: sub,
                a: arg,
                ..Default::default()
            },
        )?;
        Ok((r.b, r.b0))
    }
}

impl Drop for PgVmHost {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            // SAFETY: deletes temporary PG plan `MemoryContext` owned by `self`.
            unsafe { sift_r3_vm_ctx_end(self.ctx) };
            self.ctx = ptr::null_mut();
        }
    }
}

impl VmSweepHost for PgVmHost {
    type Err = SiftError;

    fn vm_active(&mut self) -> Result<bool, Self::Err> {
        Ok(self.env_flags()?.0)
    }
    fn is_temp_or_recovery(&mut self) -> Result<bool, Self::Err> {
        Ok(self.env_flags()?.1)
    }
    fn has_indexes(&mut self) -> Result<bool, Self::Err> {
        Ok(self.env_flags()?.2)
    }
    fn step_spent(&mut self) -> Result<bool, Self::Err> {
        Ok(self.env_flags()?.3)
    }
    fn ttl_rearm_rocompat(&mut self) -> Result<(), Self::Err> {
        let _ = self.misc_op(1, 0)?;
        Ok(())
    }
    fn recycle_gen(&mut self) -> Result<u64, Self::Err> {
        // SAFETY: reads SHM recycle pool pop_gen directly in Rust.
        Ok(unsafe { sift_tbl_vm_recycle_gen(self.rel) })
    }
    fn orphan_read(&mut self) -> Result<VmOrphanSeen, Self::Err> {
        // SAFETY: reads SHM orphan counter directly in Rust.
        let s = unsafe { sift_tbl_vm_orphan_read(self.rel) };
        Ok(VmOrphanSeen {
            orphans: s.orphans,
            swept: s.swept,
            made: s.made,
        })
    }
    fn orphan_clear(&mut self, seen: VmOrphanSeen) -> Result<bool, Self::Err> {
        let cs = CSiftVmOrphanSeen {
            orphans: seen.orphans,
            swept: seen.swept,
            made: seen.made,
        };
        // SAFETY: clears SHM orphan counter directly in Rust.
        Ok(unsafe { sift_tbl_vm_orphan_clear(self.rel, cs) })
    }
    fn mark_orphans(&mut self) -> Result<(), Self::Err> {
        let _ = self.misc_op(3, 0)?;
        Ok(())
    }
    fn read_meta_snap(&mut self) -> Result<VmMetaSnap, Self::Err> {
        let mut raw = CVmMetaSnap::default();
        let _ = self.io(
            4,
            CVmIo {
                p0: (&raw mut raw).cast(),
                ..Default::default()
            },
        )?;
        Ok(VmMetaSnap {
            next_vblock: raw.next_vblock,
            ro_compat_flags: raw.ro_compat_flags,
            state_flags: raw.state_flags,
            next_xid: raw.next_xid,
            changes: raw.changes,
        })
    }
    fn recycle_drain_runs(&mut self) -> Result<(), Self::Err> {
        // SAFETY: drains SHM recycle runs directly in Rust.
        unsafe { sift_tbl_vm_recycle_drain_runs(self.rel) };
        Ok(())
    }
    fn lease_floor(&mut self, limit: u64) -> Result<Option<u64>, Self::Err> {
        let (floor, ok) = self.misc_op(5, limit)?;
        Ok(ok.then_some(floor))
    }
    fn recycle_resv_floor(&mut self, mut floor: u64) -> Result<u64, Self::Err> {
        // SAFETY: clamps reservation floor directly in Rust.
        unsafe { sift_tbl_vm_recycle_resv_floor(self.rel, &mut floor) };
        Ok(floor)
    }
    fn lease_vblock_cursor(&mut self) -> Result<u64, Self::Err> {
        Ok(self.misc_op(7, 0)?.0)
    }
    fn maint_budget_half(&mut self) -> Result<usize, Self::Err> {
        Ok(self.env_flags()?.4)
    }
    fn vacuum_delay_point(&mut self) -> Result<(), Self::Err> {
        let _ = self.misc_op(8, 0)?;
        Ok(())
    }
    fn check_interrupts(&mut self) -> Result<(), Self::Err> {
        // SAFETY: checks PG interrupts inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
        Ok(())
    }
    fn plan_reset_arena(&mut self) -> Result<(), Self::Err> {
        let _ = self.io(2, CVmIo::default())?;
        Ok(())
    }
    fn manifest_count(&mut self) -> Result<usize, Self::Err> {
        Ok(self.io(8, CVmIo::default())?.i0.max(0) as usize)
    }
    fn read_partition_snap(&mut self, idx: usize) -> Result<VmPartitionSnap, Self::Err> {
        let mut raw = CVmPartSnap::default();
        let _ = self.io(
            9,
            CVmIo {
                i0: idx as c_int,
                p0: (&raw mut raw).cast(),
                ..Default::default()
            },
        )?;
        // SAFETY: slices are populated by `op == 9` and valid for this call.
        let (parts_s, l0_s, pd_s) = unsafe {
            (
                opt_slice(raw.parts, raw.nparts.max(0) as usize),
                opt_slice(raw.l0_tids, raw.nl0.max(0) as usize),
                opt_slice(raw.pd_tids, raw.npd.max(0) as usize),
            )
        };
        Ok(VmPartitionSnap {
            found: raw.found,
            has_col_delta: raw.has_col_delta,
            col_delta_ok: raw.col_delta_ok,
            col_delta_newest: raw.col_delta_newest,
            part_desc_bytes: raw.part_desc_bytes,
            l0_tids: l0_s.to_vec(),
            pd_tids: pd_s.to_vec(),
            parts: parts_s.iter().map(part_desc).collect(),
        })
    }
    fn read_vm_page(
        &mut self,
        base: u64,
        vi: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
        fr: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
    ) -> Result<(), Self::Err> {
        let _ = self.io(
            10,
            CVmIo {
                a: base,
                p0: vi.as_mut_ptr().cast(),
                p1: fr.as_mut_ptr().cast(),
                ..Default::default()
            },
        )?;
        Ok(())
    }
    fn scan_part_tids(
        &mut self,
        part_handle: usize,
        part_id: u32,
        lo_vb: u64,
        hi_vb_excl: u64,
        cb: &mut dyn FnMut(u64),
    ) -> Result<(), Self::Err> {
        let mut cb_ref: &mut dyn FnMut(u64) = cb;
        let _ = self.io(
            11,
            CVmIo {
                a: lo_vb,
                b: hi_vb_excl,
                u0: part_id,
                cp0: part_handle as *const c_void,
                p0: tid_emit_trampoline as *const () as *mut c_void,
                p1: (&raw mut cb_ref).cast(),
                ..Default::default()
            },
        )?;
        Ok(())
    }
    fn try_lock_stripes(
        &mut self,
        want_mask: u32,
        changes: &[u64; SIFT_VM_LOCK_SLOTS],
    ) -> Result<u32, Self::Err> {
        Ok(self
            .io(
                12,
                CVmIo {
                    u0: want_mask,
                    cp0: changes.as_ptr().cast(),
                    ..Default::default()
                },
            )?
            .u1)
    }
    fn apply_vm_set_and_unlock(
        &mut self,
        base: u64,
        flags: u8,
        horizon: u32,
        idx: &[u16],
        bits: &[u64],
        locked_mask: u32,
    ) -> Result<(), Self::Err> {
        let _ = self.io(
            13,
            CVmIo {
                a: base,
                fl: flags,
                u0: horizon,
                u1: locked_mask,
                i0: idx.len() as c_int,
                cp0: idx.as_ptr().cast(),
                cp1: bits.as_ptr().cast(),
                ..Default::default()
            },
        )?;
        Ok(())
    }
    fn reap_indexes_tid_limit(&mut self) -> Result<u64, Self::Err> {
        Ok(self.misc_op(9, self.nindexes.max(0) as u64)?.0)
    }
    fn reap_indexes(&mut self, limit: u64, sweep: &VmOrphanSweepState) -> Result<bool, Self::Err> {
        Ok(self
            .io(
                14,
                CVmIo {
                    a: limit,
                    i0: self.nindexes,
                    p0: self.indexes.cast(),
                    p1: self.stats.cast(),
                    p2: self.bstrategy,
                    cp0: reap_check_trampoline as *const () as *const c_void,
                    cp1: (sweep as *const VmOrphanSweepState).cast(),
                    ..Default::default()
                },
            )?
            .b0)
    }
    fn warn_incomplete(&mut self) -> Result<(), Self::Err> {
        let _ = self.io(
            15,
            CVmIo {
                i0: 1,
                ..Default::default()
            },
        )?;
        Ok(())
    }
    fn visibilitymap_count(&mut self) -> Result<(u32, u32), Self::Err> {
        let r = self.io(
            15,
            CVmIo {
                i0: 2,
                ..Default::default()
            },
        )?;
        Ok((r.u0, r.u1))
    }
    fn store_counts(
        &mut self,
        counts: bool,
        all_visible: u32,
        all_frozen: u32,
        total: u64,
        set_flags: u32,
        clear_flags: u32,
    ) -> Result<(), Self::Err> {
        let _ = self.io(
            15,
            CVmIo {
                i0: 3,
                b0: counts,
                u0: all_visible,
                u1: all_frozen,
                a: total,
                u2: set_flags,
                u3: clear_flags,
                ..Default::default()
            },
        )?;
        Ok(())
    }
    fn recycle_sweep(
        &mut self,
        limit: u64,
        pop_gen_start: u64,
        occ: &[VmGapRange],
    ) -> Result<(), Self::Err> {
        let c_occ: Vec<CVmClearRange> = occ
            .iter()
            .map(|r| CVmClearRange { lo: r.lo, hi: r.hi })
            .collect();
        let _ = self.io(
            16,
            CVmIo {
                a: limit,
                b: pop_gen_start,
                i0: c_occ.len() as c_int,
                cp0: c_occ.as_ptr().cast(),
                ..Default::default()
            },
        )?;
        Ok(())
    }
}

/// Direct C-ABI entrypoint `sift_vm_horizon_xid`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_vm_horizon_xid(fx: CFullTransactionId, next: CFullTransactionId) -> u32 {
    vm_horizon_xid(fx.value, next.value)
}

/// Direct C-ABI entrypoint `sift_tbl_vm_orphan_prep`.
///
/// # Safety
/// `rel` and `seen` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_orphan_prep(
    rel: *mut c_void,
    oldest: CFullTransactionId,
    seen: *mut c_void,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_ptr(rel, || {
            let mut host =
                PgVmHost::new(rel, ptr::null_mut(), 0, ptr::null_mut(), ptr::null_mut())?;
            let (seen_out, prep_opt) = vm_orphan_prep(&mut host, oldest.value)?;
            if !seen.is_null() {
                *seen.cast::<CVmOrphanSeen>() = CVmOrphanSeen {
                    orphans: seen_out.orphans,
                    swept: seen_out.swept,
                    made: seen_out.made,
                };
            }
            Ok(match prep_opt {
                Some(prep) => Box::into_raw(Box::new(prep)).cast::<c_void>(),
                None => ptr::null_mut(),
            })
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_orphan_prep_reaped`.
///
/// # Safety
/// `itemptr` must be valid; `prep` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_orphan_prep_reaped(
    itemptr: *mut c_void,
    prep: *const c_void,
) -> bool {
    if itemptr.is_null() || prep.is_null() {
        return false;
    }
    // SAFETY: `prep` was allocated by `sift_tbl_vm_orphan_prep`; `itemptr` is PG `ItemPointer`.
    let (p, ip) = unsafe {
        (
            &*(prep.cast::<VmOrphanPrep>()),
            &*(itemptr.cast::<CItemPointerData>()),
        )
    };
    let blk = (u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo);
    p.sweep.is_reaped(blk, ip.ip_posid)
}

/// Direct C-ABI entrypoint `sift_tbl_vm_orphan_prep_complete`.
///
/// # Safety
/// `prep` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_orphan_prep_complete(prep: *const c_void) -> bool {
    if prep.is_null() {
        return false;
    }
    // SAFETY: `prep` was allocated by `sift_tbl_vm_orphan_prep`.
    unsafe { (*(prep.cast::<VmOrphanPrep>())).complete }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_orphan_prep_free`.
///
/// # Safety
/// `prep` may be null or allocated by `sift_tbl_vm_orphan_prep`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_orphan_prep_free(prep: *mut c_void) {
    if !prep.is_null() {
        // SAFETY: `prep` was created via `Box::into_raw` in `sift_tbl_vm_orphan_prep`.
        let _ = unsafe { Box::from_raw(prep.cast::<VmOrphanPrep>()) };
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_vacuum_opts`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_vm_vacuum_opts(
    rel: *mut c_void,
    oldest: CFullTransactionId,
    freeze: CFullTransactionId,
    indexes: *mut *mut c_void,
    nindexes: c_int,
    stats: *mut *mut c_void,
    bstrategy: *mut c_void,
    already_swept: bool,
    seen: CVmOrphanSeen,
    skip_indexes: bool,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let seen_v = VmOrphanSeen {
                orphans: seen.orphans,
                swept: seen.swept,
                made: seen.made,
            };
            let mut host = PgVmHost::new(rel, indexes, nindexes, stats, bstrategy)?;
            vm_vacuum_opts(
                &mut host,
                oldest.value,
                freeze.value,
                nindexes.max(0) as usize,
                already_swept,
                seen_v,
                skip_indexes,
            )
        })
    }
}
