//! `ffi_guard!`-protected C-ABI export backing `sift_derived_dir_read`
//! in `src/col/f2/derived/ledger_dir.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_derived::host_io::dir_read::{
    DecodedDirRoot, DerivedRecSink, read_cursor_node_io, read_dir_io,
};
use sift_f2_derived::host_io::ledger_queries::{
    RetireDiffSink, compute_finish_source, compute_full_part_dirty_rows, eval_reclaim_pre_coarse,
    eval_tail_cut_final, granule_record_pos_io, is_fresh_tail, ledgers_payloads_identical_io,
    ledgers_same_records_io, lower_bound_io, records_unsettled_carry_ok, retirement_diff_io,
};
use sift_host::SiftError;

use crate::c_host::CAbiHost;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::ffi_guard;
use crate::guard::opt_slice_mut;

use super::derived_abi::{
    DerivedBranchEntry, DirShape, SiftConnStamp, SiftDerivedLedger, SiftDerivedRecord,
    SiftDerivedResumeCursor,
};
use super::derived_epochs::{SiftDerivedEpoch, SiftDerivedWatermark};
use super::derived_io_ffi::{
    CPageHost, CRecReader, SiftDerivedIoHostC, SiftRecGetTryFn, err_from_buf,
};
use super::derived_ledger_ffi::from_wire_epoch;

pub type SiftRecPutTryFn =
    unsafe extern "C" fn(*mut c_void, *const u8, *mut SiftErrBuf) -> SiftStatus;

struct CRecSink {
    ctx: *mut c_void,
    put_fn: Option<SiftRecPutTryFn>,
    records_ptr: *mut SiftDerivedRecord,
    pos: usize,
}

impl DerivedRecSink for CRecSink {
    fn put_raw(&mut self, raw: &[u8; 384]) -> Result<(), SiftError> {
        if let Some(f) = self.put_fn {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: `put_fn` wraps spool write in `SIFT_HOST_TRY`.
            let rc = unsafe { f(self.ctx, raw.as_ptr(), &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        } else if !self.records_ptr.is_null() {
            // SAFETY: `records_ptr` has capacity `nrecords` elements.
            unsafe {
                ptr::copy_nonoverlapping(
                    raw.as_ptr(),
                    self.records_ptr.add(self.pos).cast::<u8>(),
                    384,
                );
            }
            self.pos += 1;
        }
        Ok(())
    }
}

unsafe fn apply_decoded_root(led: &mut SiftDerivedLedger, root: &DecodedDirRoot) {
    // SAFETY: `SiftDerivedLinkHeader` is 48-byte POD.
    unsafe {
        ptr::copy_nonoverlapping(
            root.link_header_bytes.as_ptr(),
            ptr::from_mut(&mut led.header).cast::<u8>(),
            48,
        );
    }
    led.keyed = root.keyed;
    led.v3 = root.v3;
    led.v4 = root.v4;
    led.root_blk = root.root_blk;
    let f = &root.fields;
    led.has_dv = f.has_dv;
    led.lookup_certified = f.lookup_certified;
    led.has_diag = f.has_diag;
    led.total_slack_bytes = f.total_slack_bytes;
    led.diag_flags = f.diag_flags;
    led.diag_dirty_granules = f.diag_dirty_granules;
    led.next_slice_id = f.next_slice_id;
    led.corr_ack_seq = f.corr_ack_seq;
    led.epoch_digest = root.epoch_digest;
    led.epoch_levels = root.epoch_levels;
    led.epoch_pages = root.epoch_pages;
    led.validated = SiftDerivedWatermark {
        part_gen: f.validated.version,
        head: f.validated.head,
        count: f.validated.count,
    };
    led.resume = SiftDerivedResumeCursor {
        src_gen: f.resume.src_gen,
        granule: f.resume.granule,
        flags: f.resume.flags,
    };
    for i in 0..2 {
        led.certified_lookup[i] = SiftConnStamp {
            lineage: f.certified_lookup[i].lineage,
            xmin: f.certified_lookup[i].xmin,
            reserved: f.certified_lookup[i].reserved,
        };
    }
}

unsafe fn alloc_copy_slice<T: Copy>(src: &[T], min_one: bool) -> *mut T {
    let cap = if min_one { src.len().max(1) } else { src.len() };
    // SAFETY: active PG MemoryContext.
    unsafe {
        let p = host_alloc_bytes(cap * size_of::<T>(), false).cast::<T>();
        if !src.is_empty() {
            opt_slice_mut(p, src.len()).copy_from_slice(src);
        }
        p
    }
}

/// Reads a Format 2.1–2.5 derived directory (`sift_derived_dir_read` in `ledger_dir.c`).
///
/// # Safety
/// All non-null pointers and callbacks must be valid per C caller contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_dir_read_io(
    host: *const SiftDerivedIoHostC,
    root_blk: u32,
    root_gen: u64,
    nrecords: u32,
    packed: bool,
    slices: bool,
    expect_v3: bool,
    expect_v4: bool,
    header_only: bool,
    first_out: *mut SiftDerivedRecord,
    sink_ctx: *mut c_void,
    sink_put: Option<SiftRecPutTryFn>,
    ledger: *mut SiftDerivedLedger,
    pages_read_out: *mut u64,
    epoch_pages_read_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `host` and `ledger` are valid.
        let (mut h, rec_ptr) = unsafe { (CPageHost(*host), (*ledger).records) };
        let mut sink = CRecSink {
            ctx: sink_ctx,
            put_fn: sink_put,
            records_ptr: rec_ptr,
            pos: 0,
        };
        let res = read_dir_io(
            &mut h,
            &CAbiHost,
            &mut sink,
            root_blk,
            root_gen,
            nrecords as usize,
            packed,
            slices,
            expect_v3,
            expect_v4,
            header_only,
            !first_out.is_null(),
        )?;
        // SAFETY: active PG MemoryContext; `ledger`, `first_out`, and counter pointers are writable.
        unsafe {
            let led = &mut *ledger;
            apply_decoded_root(led, &res.root);
            if !res.epochs.is_empty() {
                let ep_ptr =
                    host_alloc_bytes(res.epochs.len() * size_of::<SiftDerivedEpoch>(), false)
                        .cast::<SiftDerivedEpoch>();
                let dst = opt_slice_mut(ep_ptr, res.epochs.len());
                for (d, e) in dst.iter_mut().zip(res.epochs.iter()) {
                    *d = from_wire_epoch(*e);
                }
                led.epochs = ep_ptr;
            }
            if let Some(ref raw0) = res.first_record
                && !first_out.is_null()
            {
                ptr::copy_nonoverlapping(raw0.as_ptr(), first_out.cast::<u8>(), 384);
            }
            if !header_only {
                led.blocks = alloc_copy_slice(&res.blocks, true);
                led.nblocks = res.blocks.len() as c_int;
                led.leaf_end = alloc_copy_slice(&res.leaf_ends, true);
                led.nleaves = res.leaf_ends.len() as c_int;
                if !res.epoch_leaf_ends.is_empty() {
                    led.epoch_leaf_end = alloc_copy_slice(&res.epoch_leaf_ends, false);
                    led.epoch_nleaves = res.epoch_leaf_ends.len() as c_int;
                }
                led.epochs_rev = res.epochs_rev;
                led.n = res.nrecords as c_int;
                led.gens = res.gens;
                led.has_batch_cd = res.has_batch_cd;
                led.gens_valid = true;
            }
            if !pages_read_out.is_null() {
                *pages_read_out = res.pages_read;
            }
            if !epoch_pages_read_out.is_null() {
                *epoch_pages_read_out = res.epoch_pages_read;
            }
        }
        Ok(())
    })
}

/// C-ABI fence output from `sift_rs_derived_cursor_read_node_io`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCursorNodeOutC {
    pub level: c_int,
    pub count: c_int,
    pub fence_first_gen: u64,
    pub fence_first_gran: u32,
    pub _pad0: u32,
    pub fence_last_gen: u64,
    pub fence_last_end: u64,
    pub store_leaf: bool,
    pub _pad1: [u8; 7],
    pub epoch_pages_read: u64,
}

/// Reads and validates one cursor directory node (`read_cursor_node` + `probe_leaf` in `ledger_dir.c`).
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_cursor_read_node_io(
    host: *const SiftDerivedIoHostC,
    blk: u32,
    root_gen: u64,
    shape: *mut DirShape,
    ledger: *mut SiftDerivedLedger,
    packed: bool,
    slices: bool,
    level: c_int,
    at: c_int,
    wanted_gen: u64,
    wanted_granule: u32,
    v3_branch_out: *mut DerivedBranchEntry,
    v2_branch_out: *mut u32,
    leaf_out: *mut SiftDerivedRecord,
    node_out: *mut SiftCursorNodeOutC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `host`, `shape`, `ledger` are readable.
        let (mut h, sh, lm) = unsafe { (CPageHost(*host), *shape, (*ledger).header.link_mode) };
        let res = read_cursor_node_io(
            &mut h,
            &CAbiHost,
            blk,
            root_gen,
            sh.nrecords.max(0) as usize,
            sh.levels.max(0) as usize,
            sh.fan.max(0) as usize,
            &sh.count,
            sh.keyed,
            sh.v3,
            sh.v4,
            lm,
            packed,
            slices,
            if level < 0 {
                None
            } else {
                Some(level as usize)
            },
            at.max(0) as usize,
            wanted_gen,
            wanted_granule,
        )?;
        // SAFETY: output pointers and `shape`/`ledger` are writable.
        unsafe {
            if let Some(ref dr) = res.root {
                apply_decoded_root(&mut *ledger, dr);
                let s = &mut *shape;
                s.keyed = dr.keyed;
                s.v3 = dr.v3;
                s.v4 = dr.v4;
                s.fan = dr.fan as c_int;
                s.levels = dr.levels as c_int;
                s.npages = dr.npages as c_int;
                s.count = dr.count;
                s.offset = dr.offset;
            }
            let cnt = if res.level > 0 {
                if !res.v3_branches.is_empty() && !v3_branch_out.is_null() {
                    let dst = opt_slice_mut(v3_branch_out, res.v3_branches.len());
                    for (d, b) in dst.iter_mut().zip(res.v3_branches.iter()) {
                        *d = DerivedBranchEntry {
                            max_src_gen: b.max_src_gen,
                            max_subkey: b.max_subkey,
                            child_blk: b.child_blk,
                            subtree_records: b.subtree_records,
                        };
                    }
                    res.v3_branches.len() as c_int
                } else if !res.v2_branches.is_empty() && !v2_branch_out.is_null() {
                    opt_slice_mut(v2_branch_out, res.v2_branches.len())
                        .copy_from_slice(&res.v2_branches);
                    res.v2_branches.len() as c_int
                } else {
                    0
                }
            } else {
                if res.store_leaf && !res.leaf_records.is_empty() && !leaf_out.is_null() {
                    for (i, r) in res.leaf_records.iter().enumerate() {
                        ptr::copy_nonoverlapping(r.as_ptr(), leaf_out.add(i).cast::<u8>(), 384);
                    }
                }
                res.leaf_records.len() as c_int
            };
            *node_out = SiftCursorNodeOutC {
                level: res.level as c_int,
                count: cnt,
                fence_first_gen: res.fence_first_gen,
                fence_first_gran: res.fence_first_gran,
                _pad0: 0,
                fence_last_gen: res.fence_last_gen,
                fence_last_end: res.fence_last_end,
                store_leaf: res.store_leaf,
                _pad1: [0; 7],
                epoch_pages_read: res.epoch_pages_read,
            };
        }
        Ok(())
    })
}

/// Lower-bound search on a derived ledger (`sift_derived_lower` in `ledger.c`).
///
/// # Safety
/// `ledger`, `get_fn`, `pos_out`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_lower_io(
    ledger: *mut SiftDerivedLedger,
    get_fn: SiftRecGetTryFn,
    target_gen: u64,
    pos_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ledger` is valid.
        let (n, hv, hp, hg) = unsafe {
            let l = &*ledger;
            (
                l.n.max(0) as usize,
                l.hint_valid,
                l.hint_pos.max(0) as usize,
                l.hint_gen,
            )
        };
        let mut r = CRecReader {
            ctx: ledger.cast::<c_void>(),
            get_fn,
        };
        let pos = lower_bound_io(&mut r, n, hv, hp, hg, target_gen)?;
        // SAFETY: `ledger` and `pos_out` are writable.
        unsafe {
            let l = &mut *ledger;
            if n > 0 {
                l.hint_pos = pos as c_int;
                l.hint_gen = target_gen;
                l.hint_valid = true;
            }
            *pos_out = pos as c_int;
        }
        Ok(())
    })
}

/// Granule-record binary search on a derived ledger (`sift_derived_granule_record` in `ledger.c`).
///
/// # Safety
/// `ledger`, `get_fn`, `pos_out`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_granule_pos_io(
    ledger: *const SiftDerivedLedger,
    get_fn: SiftRecGetTryFn,
    src_gen: u64,
    granule: u32,
    pos_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ledger` is readable.
        let n = unsafe { (*ledger).n.max(0) as usize };
        let mut r = CRecReader {
            ctx: ledger.cast_mut().cast::<c_void>(),
            get_fn,
        };
        let pos = granule_record_pos_io(&mut r, n, src_gen, granule)?;
        // SAFETY: `pos_out` is writable.
        unsafe {
            *pos_out = pos as c_int;
        }
        Ok(())
    })
}

/// Checks whether two ledgers have identical payloads or byte-identical records (`ledger.c`).
///
/// # Safety
/// `a`, `b`, `get_fn`, `same_out`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_ledgers_equal_io(
    a: *const SiftDerivedLedger,
    b: *const SiftDerivedLedger,
    get_fn: SiftRecGetTryFn,
    payloads_only: bool,
    same_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `a` and `b` are readable.
        let n = unsafe { (*a).n.max(0) as usize };
        let mut ra = CRecReader {
            ctx: a.cast_mut().cast::<c_void>(),
            get_fn,
        };
        let mut rb = CRecReader {
            ctx: b.cast_mut().cast::<c_void>(),
            get_fn,
        };
        let same = if payloads_only {
            ledgers_payloads_identical_io(&mut ra, &mut rb, n)?
        } else {
            ledgers_same_records_io(&mut ra, &mut rb, n)?
        };
        // SAFETY: `same_out` is writable.
        unsafe {
            *same_out = same;
        }
        Ok(())
    })
}

pub type SiftRetirePutFn =
    unsafe extern "C" fn(*mut c_void, u64, *const u8, u32, *mut SiftErrBuf) -> SiftStatus;

struct CRetireSink {
    ctx: *mut c_void,
    put: SiftRetirePutFn,
}

impl RetireDiffSink for CRetireSink {
    fn put_live_gen(&mut self, derived_gen: u64) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `put` wraps `sift_bsort_put_raw` in `SIFT_HOST_TRY`.
        let rc = unsafe {
            (self.put)(
                self.ctx,
                derived_gen,
                ptr::from_ref(&derived_gen).cast::<u8>(),
                8,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    }

    fn put_retired_part(
        &mut self,
        derived_gen: u64,
        part_raw: &[u8; 312],
    ) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `put` wraps `sift_bsort_put_raw` in `SIFT_HOST_TRY`.
        let rc = unsafe { (self.put)(self.ctx, derived_gen, part_raw.as_ptr(), 312, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    }
}

/// Runs the sorted retirement diff walk (`retirement_diff` in `ledger.c`).
///
/// # Safety
/// All pointers and callbacks must be valid per C caller contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_retirement_diff_io(
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    get_fn: SiftRecGetTryFn,
    sink_ctx: *mut c_void,
    sink_put: SiftRetirePutFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ledger` and `previous` are readable.
        let (cur_n, prev_n, lm) = unsafe {
            (
                (*ledger).n.max(0) as usize,
                (*previous).n.max(0) as usize,
                (*ledger).header.link_mode,
            )
        };
        let mut cur_r = CRecReader {
            ctx: ledger.cast_mut().cast::<c_void>(),
            get_fn,
        };
        let mut prev_r = CRecReader {
            ctx: previous.cast_mut().cast::<c_void>(),
            get_fn,
        };
        let mut sink = CRetireSink {
            ctx: sink_ctx,
            put: sink_put,
        };
        retirement_diff_io(&mut cur_r, cur_n, &mut prev_r, prev_n, lm, &mut sink)
    })
}

/// C-ABI outcome for `sift_rs_derived_finish_source`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftFinishSourceOutC {
    pub add_scanned_bytes: u64,
    pub add_written_bytes: u64,
    pub next_cursor_gen: u64,
    pub preagg_stat_merges: u64,
    pub preagg_stat_granules: u64,
    pub next_cursor_granule: u32,
    pub inc_reused_batches: bool,
    pub set_yielded: bool,
    pub set_more: bool,
    pub copy_suffix: bool,
}

impl From<sift_f2_derived::host_io::ledger_queries::FinishSourceOutcome> for SiftFinishSourceOutC {
    fn from(r: sift_f2_derived::host_io::ledger_queries::FinishSourceOutcome) -> Self {
        Self {
            add_scanned_bytes: r.add_scanned_bytes,
            add_written_bytes: r.add_written_bytes,
            next_cursor_gen: r.next_cursor_gen,
            preagg_stat_merges: r.preagg_stat_merges,
            preagg_stat_granules: r.preagg_stat_granules,
            next_cursor_granule: r.next_cursor_granule,
            inc_reused_batches: r.inc_reused_batches,
            set_yielded: r.set_yielded,
            set_more: r.set_more,
            copy_suffix: r.copy_suffix,
        }
    }
}

/// Computes accounting updates for `sift_derived_finish_source` (`ledger.c`).
///
/// # Safety
/// `out` and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_finish_source(
    is_preagg: bool,
    link_mode: u8,
    src_gen: u64,
    src_nbytes: u64,
    src_ngranules: u32,
    has_old: bool,
    delta_bytes: u64,
    delta_written: u64,
    before_scanned: u64,
    cur_scanned: u64,
    merged: bool,
    build_yielded: bool,
    yield_granule: u32,
    budget_hit: bool,
    out: *mut SiftFinishSourceOutC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let r = compute_finish_source(
            is_preagg,
            link_mode,
            src_gen,
            src_nbytes,
            src_ngranules,
            has_old,
            delta_bytes,
            delta_written,
            before_scanned,
            cur_scanned,
            merged,
            build_yielded,
            yield_granule,
            budget_hit,
        );
        // SAFETY: `out` is writable.
        unsafe {
            *out = SiftFinishSourceOutC::from(r);
        }
        Ok(())
    })
}

/// Checks unsettled-DV carry eligibility across records for `src_gen` (`dirty_plan.c`).
///
/// # Safety
/// `previous`, `get_fn`, `out_ok`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_unsettled_carry_ok(
    previous: *const SiftDerivedLedger,
    get_fn: SiftRecGetTryFn,
    start_pos: c_int,
    src_gen: u64,
    by_granule: bool,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `previous` is readable.
        let n = unsafe { (*previous).n.max(0) as usize };
        let mut r = CRecReader {
            ctx: previous.cast_mut().cast::<c_void>(),
            get_fn,
        };
        let ok =
            records_unsettled_carry_ok(&mut r, n, start_pos.max(0) as usize, src_gen, by_granule)?;
        // SAFETY: `out_ok` is writable.
        unsafe {
            *out_ok = ok;
        }
        Ok(())
    })
}

/// Evaluates `sift_derived_reclaim_pre` coarse checks (`idle_tail.c`).
///
/// # Safety
/// Output pointers and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_reclaim_pre_coarse(
    blocks: u32,
    is_preagg: bool,
    reusable: u64,
    quarantine: u64,
    struct_pending: u64,
    total: u64,
    min_blocks: u64,
    pre_bloat_pct: u64,
    free_pct: u64,
    clean_out: *mut bool,
    need_bloat_out: *mut bool,
    q_bloat_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (c, nb, qb) = eval_reclaim_pre_coarse(
            blocks,
            is_preagg,
            reusable,
            quarantine,
            struct_pending,
            total,
            min_blocks,
            pre_bloat_pct,
            free_pct,
        );
        // SAFETY: output pointers are writable.
        unsafe {
            *clean_out = c;
            *need_bloat_out = nb;
            *q_bloat_out = qb;
        }
        Ok(())
    })
}

/// Evaluates `sift_derived_fresh_tail` (`idle_tail.c`).
///
/// # Safety
/// `out_fresh` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_is_fresh_tail(
    nblocks: u32,
    blocks_before: u32,
    high_water: u32,
    post_free: u64,
    min_blocks: u64,
    out_fresh: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_fresh` is writable.
        unsafe {
            *out_fresh = is_fresh_tail(nblocks, blocks_before, high_water, post_free, min_blocks);
        }
        Ok(())
    })
}

/// Evaluates final tail cut (`sift_derived_tail_cut` in `idle_tail.c`).
///
/// # Safety
/// `cut_out`, `ok_out`, `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_eval_tail_cut(
    eff_hw: u32,
    reusable: u64,
    avail2: u64,
    top: u32,
    rehome_cut: u32,
    min_blocks: u64,
    pieces_pct: u64,
    free_pct: u64,
    move_blocks: u64,
    cut_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let res = eval_tail_cut_final(
            eff_hw,
            reusable,
            avail2,
            top,
            rehome_cut,
            min_blocks,
            pieces_pct,
            free_pct,
            move_blocks,
        );
        // SAFETY: `cut_out` and `ok_out` are writable.
        unsafe {
            if let Some(c) = res {
                *cut_out = c;
                *ok_out = true;
            } else {
                *ok_out = false;
            }
        }
        Ok(())
    })
}

/// Computes `plan_set_full_part` dirty rows & reasons (`dirty_plan.c`).
///
/// # Safety
/// `dirty_rows_out`, `reasons_out`, `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_full_part_dirty_rows(
    has_old: bool,
    src_nrows: u64,
    src_ndead: u64,
    old_ndead: u64,
    lookup_dirty_granules: u32,
    rebuild_reasons: u16,
    patched: bool,
    dirty_rows_out: *mut u64,
    reasons_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (dr, r) = compute_full_part_dirty_rows(
            has_old,
            src_nrows,
            src_ndead,
            old_ndead,
            lookup_dirty_granules,
            rebuild_reasons,
            patched,
        );
        // SAFETY: output pointers are writable.
        unsafe {
            *dirty_rows_out = dr;
            *reasons_out = r;
        }
        Ok(())
    })
}
