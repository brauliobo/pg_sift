use crate::c::CAbiHost;
use crate::guard::opt_slice_mut;
use crate::host::host_alloc_bytes;
use crate::preagg::derived::abi::{
    DerivedBranchEntry, DirShape, SiftConnStamp, SiftDerivedLedger, SiftDerivedRecord,
    SiftDerivedResumeCursor,
};
use crate::preagg::derived::epochs::{SiftDerivedEpoch, SiftDerivedWatermark};
use crate::preagg::derived::io::{
    CPageHost, CRecReader, SiftDerivedIoHostC, SiftRecGetTryFn, err_from_buf,
};
use crate::preagg::derived::ledger::from_wire_epoch;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_derived::host_io::dir_read::{
    DecodedDirRoot, DerivedRecSink, read_cursor_node_io, read_dir_io,
};
use sift_f2_derived::host_io::ledger_queries::{
    ComputeFinishSourceArgs, EvalReclaimPreCoarseArgs, EvalTailCutFinalArgs, RetireDiffSink,
    compute_finish_source, compute_full_part_dirty_rows, eval_reclaim_pre_coarse,
    eval_tail_cut_final, granule_record_pos_io, is_fresh_tail, ledgers_payloads_identical_io,
    ledgers_same_records_io, lower_bound_io, records_unsettled_carry_ok, retirement_diff_io,
};
use sift_host::SiftError;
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
        unsafe {
            if let Some(f) = self.put_fn {
                let mut eb = SiftErrBuf::default();
                let rc = f(self.ctx, raw.as_ptr(), &mut eb);
                rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
            } else if !self.records_ptr.is_null() {
                ptr::copy_nonoverlapping(
                    raw.as_ptr(),
                    self.records_ptr.add(self.pos).cast::<u8>(),
                    384,
                );
                self.pos += 1;
            }
            Ok(())
        }
    }
}
fn apply_decoded_root(led: &mut SiftDerivedLedger, root: &DecodedDirRoot) {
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
fn alloc_copy_slice<T: Copy>(src: &[T], min_one: bool) -> *mut T {
    let cap = if min_one { src.len().max(1) } else { src.len() };
    unsafe {
        let p = host_alloc_bytes(cap * size_of::<T>(), false).cast::<T>();
        if !src.is_empty() {
            opt_slice_mut(p, src.len()).copy_from_slice(src);
        }
        p
    }
}
pub(crate) struct SiftRsDerivedDirReadIoArgs<'a0, 'a1, 'a2> {
    pub(crate) host: &'a0 SiftDerivedIoHostC,
    pub(crate) root_blk: u32,
    pub(crate) root_gen: u64,
    pub(crate) nrecords: u32,
    pub(crate) packed: bool,
    pub(crate) slices: bool,
    pub(crate) expect_v3: bool,
    pub(crate) expect_v4: bool,
    pub(crate) header_only: bool,
    pub(crate) first_out: *mut SiftDerivedRecord,
    pub(crate) sink_ctx: *mut c_void,
    pub(crate) sink_put: Option<SiftRecPutTryFn>,
    pub(crate) ledger: *mut SiftDerivedLedger,
    pub(crate) pages_read_out: &'a1 mut u64,
    pub(crate) epoch_pages_read_out: &'a2 mut u64,
}
pub(crate) unsafe fn sift_rs_derived_dir_read_io(
    SiftRsDerivedDirReadIoArgs {
        host,
        root_blk,
        root_gen,
        nrecords,
        packed,
        slices,
        expect_v3,
        expect_v4,
        header_only,
        first_out,
        sink_ctx,
        sink_put,
        ledger,
        pages_read_out,
        epoch_pages_read_out,
    }: SiftRsDerivedDirReadIoArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut h, rec_ptr) = (CPageHost(*host), (*ledger).records);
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
        {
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
                led.nblocks = res.blocks.len() as i32;
                led.leaf_end = alloc_copy_slice(&res.leaf_ends, true);
                led.nleaves = res.leaf_ends.len() as i32;
                if !res.epoch_leaf_ends.is_empty() {
                    led.epoch_leaf_end = alloc_copy_slice(&res.epoch_leaf_ends, false);
                    led.epoch_nleaves = res.epoch_leaf_ends.len() as i32;
                }
                led.epochs_rev = res.epochs_rev;
                led.n = res.nrecords as i32;
                led.gens = res.gens;
                led.has_batch_cd = res.has_batch_cd;
                led.gens_valid = true;
            }
            *pages_read_out = res.pages_read;
            *epoch_pages_read_out = res.epoch_pages_read;
        }
        Ok(())
    }
}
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
pub(crate) struct SiftRsDerivedCursorReadNodeIoArgs<'a0, 'a1> {
    pub(crate) host: &'a0 SiftDerivedIoHostC,
    pub(crate) blk: u32,
    pub(crate) root_gen: u64,
    pub(crate) shape: *mut DirShape,
    pub(crate) ledger: *mut SiftDerivedLedger,
    pub(crate) packed: bool,
    pub(crate) slices: bool,
    pub(crate) level: c_int,
    pub(crate) at: c_int,
    pub(crate) wanted_gen: u64,
    pub(crate) wanted_granule: u32,
    pub(crate) v3_branch_out: *mut DerivedBranchEntry,
    pub(crate) v2_branch_out: *mut u32,
    pub(crate) leaf_out: *mut SiftDerivedRecord,
    pub(crate) node_out: &'a1 mut SiftCursorNodeOutC,
}
pub(crate) unsafe fn sift_rs_derived_cursor_read_node_io(
    SiftRsDerivedCursorReadNodeIoArgs {
        host,
        blk,
        root_gen,
        shape,
        ledger,
        packed,
        slices,
        level,
        at,
        wanted_gen,
        wanted_granule,
        v3_branch_out,
        v2_branch_out,
        leaf_out,
        node_out,
    }: SiftRsDerivedCursorReadNodeIoArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut h, sh, lm) = (CPageHost(*host), *shape, (*ledger).header.link_mode);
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
        {
            if let Some(ref dr) = res.root {
                apply_decoded_root(&mut *ledger, dr);
                let s = &mut *shape;
                s.keyed = dr.keyed;
                s.v3 = dr.v3;
                s.v4 = dr.v4;
                s.fan = dr.fan as i32;
                s.levels = dr.levels as i32;
                s.npages = dr.npages as i32;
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
                    res.v3_branches.len() as i32
                } else if !res.v2_branches.is_empty() && !v2_branch_out.is_null() {
                    opt_slice_mut(v2_branch_out, res.v2_branches.len())
                        .copy_from_slice(&res.v2_branches);
                    res.v2_branches.len() as i32
                } else {
                    0
                }
            } else {
                if res.store_leaf && !res.leaf_records.is_empty() && !leaf_out.is_null() {
                    for (i, r) in res.leaf_records.iter().enumerate() {
                        ptr::copy_nonoverlapping(r.as_ptr(), leaf_out.add(i).cast::<u8>(), 384);
                    }
                }
                res.leaf_records.len() as i32
            };
            *node_out = SiftCursorNodeOutC {
                level: res.level as i32,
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
    }
}
pub(crate) unsafe fn sift_rs_derived_lower_io(
    ledger: *mut SiftDerivedLedger,
    get_fn: SiftRecGetTryFn,
    target_gen: u64,
    pos_out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (n, hv, hp, hg) = {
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
        {
            let l = &mut *ledger;
            if n > 0 {
                l.hint_pos = pos as i32;
                l.hint_gen = target_gen;
                l.hint_valid = true;
            }
            *pos_out = pos as i32;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_derived_granule_pos_io(
    ledger: *const SiftDerivedLedger,
    get_fn: SiftRecGetTryFn,
    src_gen: u64,
    granule: u32,
    pos_out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let n = unsafe { (*ledger).n.max(0) as usize };
    let mut r = CRecReader {
        ctx: ledger.cast_mut().cast::<c_void>(),
        get_fn,
    };
    let pos = granule_record_pos_io(&mut r, n, src_gen, granule)?;
    *pos_out = pos as i32;
    Ok(())
}
pub(crate) unsafe fn sift_rs_derived_ledgers_equal_io(
    a: *const SiftDerivedLedger,
    b: *const SiftDerivedLedger,
    get_fn: SiftRecGetTryFn,
    payloads_only: bool,
    same_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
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
    *same_out = same;
    Ok(())
}
pub type SiftRetirePutFn =
    unsafe extern "C" fn(*mut c_void, u64, *const u8, u32, *mut SiftErrBuf) -> SiftStatus;
struct CRetireSink {
    ctx: *mut c_void,
    put: SiftRetirePutFn,
}
impl RetireDiffSink for CRetireSink {
    fn put_live_gen(&mut self, derived_gen: u64) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        let rc = unsafe {
            (self.put)(
                self.ctx,
                derived_gen,
                ptr::from_ref(&derived_gen).cast::<u8>(),
                8,
                &mut eb,
            )
        };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
        Ok(())
    }
    fn put_retired_part(
        &mut self,
        derived_gen: u64,
        part_raw: &[u8; 312],
    ) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        let rc = unsafe { (self.put)(self.ctx, derived_gen, part_raw.as_ptr(), 312, &mut eb) };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_derived_retirement_diff_io(
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    get_fn: SiftRecGetTryFn,
    sink_ctx: *mut c_void,
    sink_put: SiftRetirePutFn,
) -> Result<(), sift_host::SiftError> {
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
}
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
pub(crate) struct SiftRsDerivedFinishSourceArgs<'a0> {
    pub(crate) is_preagg: bool,
    pub(crate) link_mode: u8,
    pub(crate) src_gen: u64,
    pub(crate) src_nbytes: u64,
    pub(crate) src_ngranules: u32,
    pub(crate) has_old: bool,
    pub(crate) delta_bytes: u64,
    pub(crate) delta_written: u64,
    pub(crate) before_scanned: u64,
    pub(crate) cur_scanned: u64,
    pub(crate) merged: bool,
    pub(crate) build_yielded: bool,
    pub(crate) yield_granule: u32,
    pub(crate) budget_hit: bool,
    pub(crate) out: &'a0 mut SiftFinishSourceOutC,
}
pub(crate) fn sift_rs_derived_finish_source(
    SiftRsDerivedFinishSourceArgs {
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
        out,
    }: SiftRsDerivedFinishSourceArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    let r = compute_finish_source(ComputeFinishSourceArgs {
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
    });
    *out = SiftFinishSourceOutC::from(r);
    Ok(())
}
pub(crate) unsafe fn sift_rs_derived_unsettled_carry_ok(
    previous: *const SiftDerivedLedger,
    get_fn: SiftRecGetTryFn,
    start_pos: c_int,
    src_gen: u64,
    by_granule: bool,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let n = unsafe { (*previous).n.max(0) as usize };
    let mut r = CRecReader {
        ctx: previous.cast_mut().cast::<c_void>(),
        get_fn,
    };
    let ok = records_unsettled_carry_ok(&mut r, n, start_pos.max(0) as usize, src_gen, by_granule)?;
    *out_ok = ok;
    Ok(())
}
pub(crate) struct SiftRsDerivedReclaimPreCoarseArgs<'a0, 'a1, 'a2> {
    pub(crate) blocks: u32,
    pub(crate) is_preagg: bool,
    pub(crate) reusable: u64,
    pub(crate) quarantine: u64,
    pub(crate) struct_pending: u64,
    pub(crate) total: u64,
    pub(crate) min_blocks: u64,
    pub(crate) pre_bloat_pct: u64,
    pub(crate) free_pct: u64,
    pub(crate) clean_out: &'a0 mut bool,
    pub(crate) need_bloat_out: &'a1 mut bool,
    pub(crate) q_bloat_out: &'a2 mut bool,
}
pub(crate) fn sift_rs_derived_reclaim_pre_coarse(
    SiftRsDerivedReclaimPreCoarseArgs {
        blocks,
        is_preagg,
        reusable,
        quarantine,
        struct_pending,
        total,
        min_blocks,
        pre_bloat_pct,
        free_pct,
        clean_out,
        need_bloat_out,
        q_bloat_out,
    }: SiftRsDerivedReclaimPreCoarseArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let (c, nb, qb) = eval_reclaim_pre_coarse(EvalReclaimPreCoarseArgs {
        blocks,
        is_preagg,
        reusable,
        quarantine,
        struct_pending,
        total,
        min_blocks,
        pre_bloat_pct,
        free_pct,
    });
    *clean_out = c;
    *need_bloat_out = nb;
    *q_bloat_out = qb;
    Ok(())
}
pub(crate) fn sift_rs_derived_is_fresh_tail(
    nblocks: u32,
    blocks_before: u32,
    high_water: u32,
    post_free: u64,
    min_blocks: u64,
    out_fresh: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *out_fresh = is_fresh_tail(nblocks, blocks_before, high_water, post_free, min_blocks);
    Ok(())
}
pub(crate) struct SiftRsDerivedEvalTailCutArgs<'a0, 'a1> {
    pub(crate) eff_hw: u32,
    pub(crate) reusable: u64,
    pub(crate) avail2: u64,
    pub(crate) top: u32,
    pub(crate) rehome_cut: u32,
    pub(crate) min_blocks: u64,
    pub(crate) pieces_pct: u64,
    pub(crate) free_pct: u64,
    pub(crate) move_blocks: u64,
    pub(crate) cut_out: &'a0 mut u32,
    pub(crate) ok_out: &'a1 mut bool,
}
pub(crate) fn sift_rs_derived_eval_tail_cut(
    SiftRsDerivedEvalTailCutArgs {
        eff_hw,
        reusable,
        avail2,
        top,
        rehome_cut,
        min_blocks,
        pieces_pct,
        free_pct,
        move_blocks,
        cut_out,
        ok_out,
    }: SiftRsDerivedEvalTailCutArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    let res = eval_tail_cut_final(EvalTailCutFinalArgs {
        eff_hw,
        reusable,
        avail2,
        top,
        rehome_cut,
        min_blocks,
        pieces_pct,
        free_pct,
        move_blocks,
    });
    {
        if let Some(c) = res {
            *cut_out = c;
            *ok_out = true;
        } else {
            *ok_out = false;
        }
    }
    Ok(())
}
pub(crate) struct SiftRsDerivedFullPartDirtyRowsArgs<'a0, 'a1> {
    pub(crate) has_old: bool,
    pub(crate) src_nrows: u64,
    pub(crate) src_ndead: u64,
    pub(crate) old_ndead: u64,
    pub(crate) lookup_dirty_granules: u32,
    pub(crate) rebuild_reasons: u16,
    pub(crate) patched: bool,
    pub(crate) dirty_rows_out: &'a0 mut u64,
    pub(crate) reasons_out: &'a1 mut u16,
}
pub(crate) fn sift_rs_derived_full_part_dirty_rows(
    SiftRsDerivedFullPartDirtyRowsArgs {
        has_old,
        src_nrows,
        src_ndead,
        old_ndead,
        lookup_dirty_granules,
        rebuild_reasons,
        patched,
        dirty_rows_out,
        reasons_out,
    }: SiftRsDerivedFullPartDirtyRowsArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    let (dr, r) = compute_full_part_dirty_rows(
        has_old,
        src_nrows,
        src_ndead,
        old_ndead,
        lookup_dirty_granules,
        rebuild_reasons,
        patched,
    );
    *dirty_rows_out = dr;
    *reasons_out = r;
    Ok(())
}
