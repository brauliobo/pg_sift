use crate::c::CAbiHost;
use crate::f2::preagg::pdl::derived_run::sift_derived_v3_phase_visit;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::host_alloc_bytes;
use crate::preagg::derived::abi::{DerivedBranchEntry, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord};
use crate::preagg::derived::epochs::{SiftDerivedEpoch, SiftDerivedWatermark, sift_derived_epoch_digest};
use crate::preagg::derived::ledger::validated_epochs;
use crate::preagg::format_24_ext_write_allowed;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_derived::host_io::dir::{
    CountDirTouchedPagesArgs, OldV2V3Dir, count_dir_touched_pages, write_v2_v3_dir_io,
};
use sift_f2_derived::host_io::epochs::{OldEpochTree, read_epoch_chain_io, read_epoch_tree_io};
use sift_f2_derived::host_io::v4_write::{OldV4Dir, V4RootMeta, write_v4_dir_io, write_v4_dir_stream_io};
use sift_f2_derived::host_io::{DerivedPageHost, DerivedRecReader, DerivedRecStream};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
pub type SiftPageReadTryFn = unsafe extern "C" fn(*mut c_void, u32, *mut u8, *mut SiftErrBuf) -> SiftStatus;
pub type SiftMetaAllocTryFn = unsafe extern "C" fn(*mut c_void, *mut u32, *mut SiftErrBuf) -> SiftStatus;
pub type SiftPagesWriteTryFn =
    unsafe extern "C" fn(*mut c_void, *const u32, *const u8, c_int, *mut SiftErrBuf) -> SiftStatus;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedIoHostC {
    pub ctx: *mut c_void,
    pub read_page: Option<SiftPageReadTryFn>,
    pub alloc_meta: Option<SiftMetaAllocTryFn>,
    pub write_pages: Option<SiftPagesWriteTryFn>,
}
pub(crate) struct CPageHost(pub(crate) SiftDerivedIoHostC);
impl DerivedPageHost for CPageHost {
    fn note_read_epochs(&mut self) {
        crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_READ_EPOCHS);
    }
    fn note_write_epochs(&mut self) {
        crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_WRITE_EPOCHS);
    }
    fn note_v3_check_branch(&mut self) {
        sift_derived_v3_phase_visit(0);
    }
    fn note_v3_branch_summary(&mut self) {
        sift_derived_v3_phase_visit(1);
    }
    fn read_page(&mut self, blk: u32, out: &mut [u8; BLCKSZ]) -> Result<(), SiftError> {
        let Some(f) = self.0.read_page else {
            return Err(SiftError::invalid("missing read_page callback"));
        };
        crate::f2::preagg::common::try_host_status(|eb| unsafe { f(self.0.ctx, blk, out.as_mut_ptr(), eb) })
    }
    fn alloc_meta(&mut self) -> Result<u32, SiftError> {
        let Some(f) = self.0.alloc_meta else {
            return Err(SiftError::invalid("missing alloc_meta callback"));
        };
        let mut blk = u32::MAX;
        crate::f2::preagg::common::try_host_status(|eb| unsafe { f(self.0.ctx, &mut blk, eb) })?;
        Ok(blk)
    }
    fn write_pages(&mut self, blks: &[u32], images: &[[u8; BLCKSZ]]) -> Result<(), SiftError> {
        let Some(f) = self.0.write_pages else {
            return Err(SiftError::invalid("missing write_pages callback"));
        };
        crate::f2::preagg::common::try_host_status(|eb| unsafe {
            f(self.0.ctx, blks.as_ptr(), images.as_ptr().cast::<u8>(), blks.len() as i32, eb)
        })
    }
}
const _: () = assert!(size_of::<SiftDerivedRecord>() == 384);

pub(crate) struct CRecReader(pub(crate) *mut SiftDerivedLedger);
impl DerivedRecReader for CRecReader {
    #[inline]
    fn raw_slice(&self) -> Option<&[[u8; 384]]> {
        if self.0.is_null() {
            return None;
        }
        let l = unsafe { &*self.0 };
        if l.output.is_null() && l.input.is_null() && !l.records.is_null() {
            Some(unsafe { opt_slice(l.records.cast::<[u8; 384]>(), l.n.max(0) as usize) })
        } else {
            None
        }
    }
    fn get_raw(&mut self, idx: usize) -> Result<[u8; 384], SiftError> {
        if let Some(s) = self.raw_slice() {
            return Ok(s[idx]);
        }
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                let mut tmp = <SiftDerivedRecord as sift_pg_base::zero::FromZeros>::new_zeroed();
                crate::preagg::derived_ledger_api::sift_derived_get(self.0, idx as c_int, &mut tmp);
                let mut buf = [0u8; 384];
                sift_pg_base::guard::copy_opt((&raw const tmp).cast::<u8>(), buf.as_mut_ptr(), 384);
                buf
            })
        }
    }
}
struct CRecStream(*mut c_void);
impl DerivedRecStream for CRecStream {
    fn next_raw(&mut self) -> Result<Option<[u8; 384]>, SiftError> {
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                let (mut raw, mut len) = (ptr::null(), 0u32);
                if crate::f2::preagg::common::sift_bsort_next_raw(self.0.cast(), &mut raw, &mut len) {
                    let mut buf = [0u8; 384];
                    sift_pg_base::guard::copy_opt(raw, buf.as_mut_ptr(), len as usize);
                    Some(buf)
                } else {
                    None
                }
            })
        }
    }
}
/// # Safety
/// As [`validated_epochs`].
unsafe fn root_meta<'a>(led: &'a SiftDerivedLedger) -> V4RootMeta<'a> {
    unsafe {
        let mut lh = [0u8; 48];
        sift_pg_base::guard::copy_opt(
            ptr::from_ref::<SiftDerivedLinkHeader>(&led.header).cast::<u8>(),
            lh.as_mut_ptr(),
            48,
        );
        V4RootMeta {
            link_header_bytes: lh,
            link_mode: led.header.link_mode,
            nrecords: led.n.max(0) as usize,
            has_dv: led.has_dv,
            lookup_certified: led.lookup_certified,
            certified_lookup: led.certified_lookup,
            has_diag: led.has_diag,
            diag_flags: led.diag_flags,
            diag_dirty_granules: led.diag_dirty_granules,
            total_slack_bytes: led.total_slack_bytes,
            corr_ack_seq: led.corr_ack_seq,
            next_slice_id: led.next_slice_id,
            resume: led.resume,
            validated: led.validated,
            epochs: validated_epochs(led),
            epoch_digest: sift_derived_epoch_digest(led.epochs, led.validated.count),
            ext_write_allowed: format_24_ext_write_allowed(),
        }
    }
}
unsafe fn write_dir_out_result(
    blocks: &[u32],
    reused: u64,
    root_blk: u32,
    blocks_out: &mut *mut u32,
    nblocks_out: &mut c_int,
    reused_out: &mut u64,
    root_out: &mut u32,
) {
    unsafe {
        copy_blocks_out(blocks, blocks_out, nblocks_out);
        *reused_out = reused;
        *root_out = root_blk;
    }
}
pub(crate) unsafe fn sift_rs_derived_read_epochs_io(
    host: &SiftDerivedIoHostC,
    mark: &SiftDerivedWatermark,
    check: *const SiftDerivedEpoch,
    ledger: *mut SiftDerivedLedger,
    same_out: &mut bool,
    pages_read_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let check = (!check.is_null()).then(|| opt_slice(check, mark.count as usize));
        let collect = !ledger.is_null();
        let res = read_epoch_chain_io(&mut CPageHost(*host), mark, check, collect)?;

        if let Some(led) = ledger.as_mut() {
            led.epochs_rev = res.is_rev;
            let base_blk = led.nblocks.max(0) as usize;
            led.nblocks += res.blocks.len() as i32;
            if !led.blocks.is_null() && !res.blocks.is_empty() {
                let dst = opt_slice_mut(led.blocks.add(base_blk), res.blocks.len());
                dst.copy_from_slice(&res.blocks);
            }
            if !led.epochs.is_null() && !res.epochs.is_empty() {
                opt_slice_mut(led.epochs, res.epochs.len()).copy_from_slice(&res.epochs);
            }
        }
        *same_out = res.same;
        *pages_read_out = res.pages_read;

        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_derived_read_epoch_tree_io(
    host: &SiftDerivedIoHostC,
    mark: &SiftDerivedWatermark,
    levels: u16,
    expected_pages: u32,
    check: *const SiftDerivedEpoch,
    ledger: *mut SiftDerivedLedger,
    same_out: &mut bool,
    pages_read_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let check = (!check.is_null()).then(|| opt_slice(check, mark.count as usize));
        let collect = !ledger.is_null();
        let res = read_epoch_tree_io(&mut CPageHost(*host), &CAbiHost, mark, levels, expected_pages, check, collect)?;

        if let Some(led) = ledger.as_mut() {
            let base_blk = led.nblocks.max(0) as usize;
            if !led.blocks.is_null() && !res.blocks.is_empty() {
                let dst = opt_slice_mut(led.blocks.add(base_blk), res.blocks.len());
                dst.copy_from_slice(&res.blocks);
            }
            led.nblocks = (base_blk + res.blocks.len()) as i32;
            if !led.epochs.is_null() && !res.epochs.is_empty() {
                opt_slice_mut(led.epochs, res.epochs.len()).copy_from_slice(&res.epochs);
            }
            led.epoch_nleaves = res.leaf_ends.len() as i32;
            if !res.leaf_ends.is_empty() {
                let ptr = host_alloc_bytes(res.leaf_ends.len() * size_of::<c_int>(), false).cast::<c_int>();
                opt_slice_mut(ptr, res.leaf_ends.len()).copy_from_slice(&res.leaf_ends);
                led.epoch_leaf_end = ptr;
            }
        }
        *same_out = res.same;
        *pages_read_out = res.pages_read;

        Ok(())
    }
}
unsafe fn copy_blocks_out(blocks: &[u32], blocks_out: &mut *mut u32, nblocks_out: &mut c_int) {
    unsafe {
        let ptr = host_alloc_bytes(blocks.len().max(1) * size_of::<u32>(), false).cast::<u32>();
        if !blocks.is_empty() {
            opt_slice_mut(ptr, blocks.len()).copy_from_slice(blocks);
        }
        *blocks_out = ptr;
        *nblocks_out = blocks.len() as i32;
    }
}
pub(crate) unsafe fn sift_rs_derived_v4_dir_write_stream(
    host: &SiftDerivedIoHostC,
    ledger: *const SiftDerivedLedger,
    stream_ctx: *mut c_void,
    generation: u64,
    allow_lz4: bool,
    blocks_out: &mut *mut u32,
    nblocks_out: &mut c_int,
    root_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let meta = root_meta(&*ledger);
        let mut st = CRecStream(stream_ctx);
        let res = write_v4_dir_stream_io(&mut CPageHost(*host), &mut st, &CAbiHost, &meta, generation, allow_lz4)?;
        copy_blocks_out(&res.blocks, blocks_out, nblocks_out);
        *root_out = res.root_blk;
        Ok(())
    }
}
/// The leaf ends and pages of a published directory whose leaves may be kept.
///
/// # Safety
/// `p` owns the arrays its counters describe, unless they are null.
unsafe fn old_leaves(p: &SiftDerivedLedger) -> Option<(&[c_int], &[u32])> {
    if p.nleaves <= 0 || p.leaf_end.is_null() || p.blocks.is_null() {
        return None;
    }
    let ends = unsafe { opt_slice(p.leaf_end, p.nleaves as usize) };
    Some((ends, unsafe { opt_slice(p.blocks, p.nblocks.max(0) as usize) }))
}
pub(crate) unsafe fn sift_rs_derived_v4_dir_write_cow(
    host: &SiftDerivedIoHostC,
    ledger: &SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    validate_only: bool,
    root_branches: *const DerivedBranchEntry,
    nroot_branches: c_int,
    generation: u64,
    below: u32,
    allow_lz4: bool,
    blocks_out: &mut *mut u32,
    nblocks_out: &mut c_int,
    reused_out: &mut u64,
    root_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let meta = root_meta(ledger);
        let old_dir = previous.as_ref().filter(|p| p.v4).and_then(|p| {
            let (leaf_ends, blocks) = old_leaves(p)?;
            let has_epoch_tree = p.epoch_levels > 0
                && p.epoch_nleaves > 0
                && p.epoch_pages > 0
                && !p.epochs.is_null()
                && !p.epoch_leaf_end.is_null();
            let epoch_blocks = (p.nblocks as usize).saturating_sub(p.epoch_pages as usize);
            Some(OldV4Dir {
                nrecords: p.n.max(0) as usize,
                leaf_ends,
                blocks,
                root_blk: p.root_blk,
                validate_only,
                root_branches: opt_slice(root_branches, nroot_branches.max(0) as usize),
                old_epoch_tree: has_epoch_tree.then(|| OldEpochTree {
                    epochs: validated_epochs(p),
                    leaf_ends: opt_slice(p.epoch_leaf_end, p.epoch_nleaves as usize),
                    blocks: opt_slice(p.blocks.add(epoch_blocks), p.epoch_pages as usize),
                    levels: usize::from(p.epoch_levels),
                }),
            })
        });
        let mut cur_r = CRecReader(ptr::from_ref(ledger).cast_mut());
        let mut prev_r_opt = (!previous.is_null()).then(|| CRecReader(previous.cast_mut()));
        let res = write_v4_dir_io(
            &mut CPageHost(*host),
            &mut cur_r,
            prev_r_opt.as_mut(),
            &CAbiHost,
            &meta,
            old_dir,
            generation,
            below,
            allow_lz4,
        )?;
        write_dir_out_result(
            &res.blocks,
            res.reused_pages,
            res.root_blk,
            blocks_out,
            nblocks_out,
            reused_out,
            root_out,
        );
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_derived_dir_touched_pages(
    previous: *const SiftDerivedLedger,
    records: *const SiftDerivedRecord,
    moved_gens: *const u64,
    nmoved: c_int,
    below: u32,
    out_touched: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let touched = unsafe {
        let Some(p) = previous.as_ref() else {
            *out_touched = 1;
            return Ok(());
        };
        if p.nblocks <= 1 || !p.keyed || p.nleaves <= 0 || p.blocks.is_null() {
            *out_touched = p.nblocks.max(1) as u32;
            return Ok(());
        }
        let nrec = p.n.max(0) as usize;
        let nleaves = p.nleaves as usize;
        let ends = (!p.leaf_end.is_null()).then(|| opt_slice(p.leaf_end.cast_const(), nleaves));
        let blks = opt_slice(p.blocks.cast_const(), p.nblocks.max(0) as usize);
        let rec_gens: Option<Vec<u64>> = if records.is_null() {
            None
        } else {
            Some(opt_slice(records, nrec).iter().map(|r| r.link.derived_gen).collect())
        };
        let moved =
            if moved_gens.is_null() || nmoved <= 0 { &[][..] } else { opt_slice(moved_gens, nmoved.max(0) as usize) };
        count_dir_touched_pages(CountDirTouchedPagesArgs {
            nrecords: nrec,
            nleaves,
            leaf_ends: ends,
            blocks: blks,
            lookup_certified: p.lookup_certified,
            v3: p.v3,
            v4: p.v4,
            rec_derived_gens: rec_gens.as_deref(),
            moved_gens: moved,
            below,
        })
    };
    *out_touched = touched;
    Ok(())
}
pub(crate) unsafe fn sift_rs_derived_v2_v3_dir_write(
    host: &SiftDerivedIoHostC,
    ledger: &SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    stream_ctx: *mut c_void,
    v3: bool,
    legacy_21: bool,
    validate_only: bool,
    root_branches: *const DerivedBranchEntry,
    nroot_branches: c_int,
    generation: u64,
    below: u32,
    blocks_out: &mut *mut u32,
    nblocks_out: &mut c_int,
    reused_out: &mut u64,
    root_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let meta = root_meta(ledger);
        let old_dir = previous.as_ref().filter(|p| p.keyed && !p.v4).and_then(|p| {
            let (leaf_ends, blocks) = old_leaves(p)?;
            Some(OldV2V3Dir {
                nrecords: p.n.max(0) as usize,
                v3: p.v3,
                lookup_certified: p.lookup_certified,
                leaf_ends,
                blocks,
                validate_only,
                root_branches: opt_slice(root_branches, nroot_branches.max(0) as usize),
                epochs: validated_epochs(p),
                epochs_rev: p.epochs_rev,
                has_epoch_head: p.validated.head != u32::MAX,
            })
        });
        let mut cur_r = CRecReader(ptr::from_ref(ledger).cast_mut());
        let mut prev_r_opt = (!previous.is_null()).then(|| CRecReader(previous.cast_mut()));
        let mut st_opt = (!stream_ctx.is_null()).then(|| CRecStream(stream_ctx));
        let res = write_v2_v3_dir_io(
            &mut CPageHost(*host),
            &mut cur_r,
            st_opt.as_mut(),
            prev_r_opt.as_mut(),
            &meta,
            old_dir,
            v3,
            legacy_21,
            generation,
            below,
        )?;
        write_dir_out_result(
            &res.blocks,
            res.reused_pages,
            res.root_blk,
            blocks_out,
            nblocks_out,
            reused_out,
            root_out,
        );
        Ok(())
    }
}
