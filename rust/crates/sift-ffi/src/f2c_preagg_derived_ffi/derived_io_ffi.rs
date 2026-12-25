//! `ffi_guard!`-protected C-ABI exports backing callback-driven Format 2.1–2.5
//! derived directory and EpochTree I/O in
//! `src/col/f2/derived/{ledger_epochs,ledger_dir_v4_write,ledger_dir}.c`.

use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_derived_v3_phase_visit;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_derived::host_io::dir_ops::{OldV2V3Dir, count_dir_touched_pages, write_v2_v3_dir_io};
use sift_f2_derived::host_io::epochs::{
    OldEpochTree, read_epoch_chain_io, read_epoch_tree_io, write_epoch_chain_io,
    write_epoch_tree_io,
};
use sift_f2_derived::host_io::v4_write::{
    OldV4Dir, V4RootMeta, write_v4_dir_io, write_v4_dir_stream_io,
};
use sift_f2_derived::host_io::{DerivedPageHost, DerivedRecReader, DerivedRecStream};
use sift_f2_wire::epoch_wire::{
    SiftConnStamp as WireConnStamp, SiftDerivedEpoch as WireEpoch,
    SiftDerivedResumeCursor as WireResume, SiftDerivedWatermark as WireWatermark,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;

use crate::c_host::CAbiHost;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::derived_abi::{
    DerivedBranchEntry, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
};
use super::derived_epochs::{SiftDerivedEpoch, SiftDerivedWatermark, sift_derived_epoch_digest};
use super::derived_ledger_ffi::{from_wire_epoch, to_wire_epoch};
use super::derived_ops::to_wire_branch;
use super::{format_24_ext_write_allowed, host_err_from_buf};

pub type SiftPageReadTryFn =
    unsafe extern "C" fn(*mut c_void, u32, *mut u8, *mut SiftErrBuf) -> SiftStatus;
pub type SiftMetaAllocTryFn =
    unsafe extern "C" fn(*mut c_void, *mut u32, *mut SiftErrBuf) -> SiftStatus;
pub type SiftPagesWriteTryFn =
    unsafe extern "C" fn(*mut c_void, *const u32, *const u8, c_int, *mut SiftErrBuf) -> SiftStatus;
pub type SiftRecGetTryFn =
    unsafe extern "C" fn(*mut c_void, c_int, *mut u8, *mut SiftErrBuf) -> SiftStatus;
pub type SiftRecNextTryFn =
    unsafe extern "C" fn(*mut c_void, *mut u8, *mut bool, *mut SiftErrBuf) -> SiftStatus;

/// C-ABI bundle of `SIFT_HOST_TRY`-guarded page/alloc/write callbacks.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedIoHostC {
    pub ctx: *mut c_void,
    pub read_page: Option<SiftPageReadTryFn>,
    pub alloc_meta: Option<SiftMetaAllocTryFn>,
    pub write_pages: Option<SiftPagesWriteTryFn>,
}

pub(super) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    host_err_from_buf(st, eb)
}

pub(super) struct CPageHost(pub(super) SiftDerivedIoHostC);

impl DerivedPageHost for CPageHost {
    fn note_v3_check_branch(&mut self) {
        // SAFETY: pure phase-visit counter increment in C.
        unsafe { sift_derived_v3_phase_visit(0) };
    }

    fn note_v3_branch_summary(&mut self) {
        // SAFETY: pure phase-visit counter increment in C.
        unsafe { sift_derived_v3_phase_visit(1) };
    }
    fn read_page(&mut self, blk: u32, out: &mut [u8; BLCKSZ]) -> Result<(), SiftError> {
        let Some(f) = self.0.read_page else {
            return Err(SiftError::InvalidParam {
                msg: "missing read_page callback".to_owned(),
            });
        };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `read_page` wraps PG buffer read in `SIFT_HOST_TRY` and writes `BLCKSZ` bytes.
        let rc = unsafe { f(self.0.ctx, blk, out.as_mut_ptr(), &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    }

    fn alloc_meta(&mut self) -> Result<u32, SiftError> {
        let Some(f) = self.0.alloc_meta else {
            return Err(SiftError::InvalidParam {
                msg: "missing alloc_meta callback".to_owned(),
            });
        };
        let mut blk = u32::MAX;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `alloc_meta` wraps PG block allocation in `SIFT_HOST_TRY`.
        let rc = unsafe { f(self.0.ctx, &mut blk, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(blk)
    }

    fn write_pages(&mut self, blks: &[u32], images: &[[u8; BLCKSZ]]) -> Result<(), SiftError> {
        let Some(f) = self.0.write_pages else {
            return Err(SiftError::InvalidParam {
                msg: "missing write_pages callback".to_owned(),
            });
        };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `blks` and `images` have matching lengths; `write_pages` wraps PG XLOG in `SIFT_HOST_TRY`.
        let rc = unsafe {
            f(
                self.0.ctx,
                blks.as_ptr(),
                images.as_ptr().cast::<u8>(),
                blks.len() as c_int,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    }
}

pub(super) struct CRecReader {
    pub(super) ctx: *mut c_void,
    pub(super) get_fn: SiftRecGetTryFn,
}

impl DerivedRecReader for CRecReader {
    fn get_raw(&mut self, idx: usize) -> Result<[u8; 384], SiftError> {
        let mut buf = [0u8; 384];
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `get_fn` wraps `sift_derived_get` in `SIFT_HOST_TRY` and writes 384 bytes.
        let rc = unsafe { (self.get_fn)(self.ctx, idx as c_int, buf.as_mut_ptr(), &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(buf)
    }
}

struct CRecStream {
    ctx: *mut c_void,
    next_fn: SiftRecNextTryFn,
}

impl DerivedRecStream for CRecStream {
    fn next_raw(&mut self) -> Result<Option<[u8; 384]>, SiftError> {
        let mut buf = [0u8; 384];
        let mut found = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `next_fn` wraps spool/bsort read in `SIFT_HOST_TRY` and writes 384 bytes.
        let rc = unsafe { (self.next_fn)(self.ctx, buf.as_mut_ptr(), &mut found, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(found.then_some(buf))
    }
}

fn to_wire_wm(w: &SiftDerivedWatermark) -> WireWatermark {
    WireWatermark {
        version: w.part_gen,
        head: w.head,
        count: w.count,
    }
}

unsafe fn extract_epochs(ptr: *const SiftDerivedEpoch, n: usize) -> Vec<WireEpoch> {
    if ptr.is_null() || n == 0 {
        return Vec::new();
    }
    // SAFETY: caller guarantees `ptr` covers `n` epochs.
    unsafe { opt_slice(ptr, n) }
        .iter()
        .map(to_wire_epoch)
        .collect()
}

unsafe fn build_root_meta<'a>(
    led: &SiftDerivedLedger,
    epochs_wire: &'a [WireEpoch],
    ext_allowed: bool,
) -> V4RootMeta<'a> {
    let mut lh = [0u8; 48];
    // SAFETY: `SiftDerivedLinkHeader` is 48-byte `#[repr(C)]` POD.
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::from_ref::<SiftDerivedLinkHeader>(&led.header).cast::<u8>(),
            lh.as_mut_ptr(),
            48,
        );
    }
    let cert = [
        WireConnStamp {
            lineage: led.certified_lookup[0].lineage,
            xmin: led.certified_lookup[0].xmin,
            reserved: led.certified_lookup[0].reserved,
        },
        WireConnStamp {
            lineage: led.certified_lookup[1].lineage,
            xmin: led.certified_lookup[1].xmin,
            reserved: led.certified_lookup[1].reserved,
        },
    ];
    // SAFETY: `led.epochs` covers `led.validated.count` items when non-null.
    let digest = unsafe { sift_derived_epoch_digest(led.epochs.cast_const(), led.validated.count) };
    let resume = WireResume {
        src_gen: led.resume.src_gen,
        granule: led.resume.granule,
        flags: led.resume.flags,
    };
    V4RootMeta {
        link_header_bytes: lh,
        link_mode: led.header.link_mode,
        nrecords: led.n.max(0) as usize,
        has_dv: led.has_dv,
        lookup_certified: led.lookup_certified,
        certified_lookup: cert,
        has_diag: led.has_diag,
        diag_flags: led.diag_flags,
        diag_dirty_granules: led.diag_dirty_granules,
        total_slack_bytes: led.total_slack_bytes,
        corr_ack_seq: led.corr_ack_seq,
        next_slice_id: led.next_slice_id,
        resume,
        validated: to_wire_wm(&led.validated),
        epochs: epochs_wire,
        epoch_digest: digest,
        ext_write_allowed: ext_allowed,
    }
}

unsafe fn prepare_epoch_read(
    host: *const SiftDerivedIoHostC,
    mark: *const SiftDerivedWatermark,
    check: *const SiftDerivedEpoch,
) -> (CPageHost, WireWatermark, Option<Vec<WireEpoch>>) {
    // SAFETY: `host` and `mark` are readable; `check` optional.
    unsafe {
        let wm = to_wire_wm(&*mark);
        let chk = (!check.is_null()).then(|| extract_epochs(check, wm.count as usize));
        (CPageHost(*host), wm, chk)
    }
}

unsafe fn extract_wire_branches(
    root_branches: *const DerivedBranchEntry,
    nroot_branches: c_int,
) -> Vec<sift_f2_wire::epoch_wire::DerivedBranchEntry> {
    if root_branches.is_null() || nroot_branches <= 0 {
        return Vec::new();
    }
    // SAFETY: `root_branches` covers `nroot_branches` entries.
    unsafe { opt_slice(root_branches, nroot_branches as usize) }
        .iter()
        .copied()
        .map(to_wire_branch)
        .collect()
}

fn make_rec_readers(
    cur_ctx: *mut c_void,
    cur_get: SiftRecGetTryFn,
    prev_ctx: *mut c_void,
    prev_get: Option<SiftRecGetTryFn>,
) -> (CRecReader, Option<CRecReader>) {
    (
        CRecReader {
            ctx: cur_ctx,
            get_fn: cur_get,
        },
        prev_get.map(|f| CRecReader {
            ctx: prev_ctx,
            get_fn: f,
        }),
    )
}

unsafe fn write_dir_out_result(
    blocks: &[u32],
    reused: u64,
    root_blk: u32,
    blocks_out: *mut *mut u32,
    nblocks_out: *mut c_int,
    reused_out: *mut u64,
    root_out: *mut u32,
) {
    // SAFETY: active PG MemoryContext; output pointers are writable.
    unsafe {
        copy_blocks_out(blocks, blocks_out, nblocks_out);
        if !reused_out.is_null() {
            *reused_out = reused;
        }
        *root_out = root_blk;
    }
}

/// Reads and validates a `PGE1`/`PGE2` epoch chain (`sift_derived_read_epochs`).
///
/// # Safety
/// `host`, `mark`, optional `check`, optional `ledger`, `same_out`, `pages_read_out`, `err` valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_read_epochs_io(
    host: *const SiftDerivedIoHostC,
    mark: *const SiftDerivedWatermark,
    check: *const SiftDerivedEpoch,
    ledger: *mut SiftDerivedLedger,
    same_out: *mut bool,
    pages_read_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `host` and `mark` are valid.
        let (mut h, wm, chk) = unsafe { prepare_epoch_read(host, mark, check) };
        let collect = !ledger.is_null();
        let res = read_epoch_chain_io(&mut h, &wm, chk.as_deref(), collect)?;
        // SAFETY: output pointers and optional `ledger` arrays are valid.
        unsafe {
            if let Some(led) = ledger.as_mut() {
                led.epochs_rev = res.is_rev;
                let base_blk = led.nblocks.max(0) as usize;
                led.nblocks += res.blocks.len() as c_int;
                if !led.blocks.is_null() && !res.blocks.is_empty() {
                    let dst = opt_slice_mut(led.blocks.add(base_blk), res.blocks.len());
                    dst.copy_from_slice(&res.blocks);
                }
                if !led.epochs.is_null() && !res.epochs.is_empty() {
                    let dst = opt_slice_mut(led.epochs, res.epochs.len());
                    for (d, e) in dst.iter_mut().zip(res.epochs.iter()) {
                        *d = from_wire_epoch(*e);
                    }
                }
            }
            *same_out = res.same;
            if !pages_read_out.is_null() {
                *pages_read_out = res.pages_read;
            }
        }
        Ok(())
    })
}

/// Reads and validates a Format 2.5 `PGE3` EpochTree (`sift_derived_read_epoch_tree`).
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_read_epoch_tree_io(
    host: *const SiftDerivedIoHostC,
    mark: *const SiftDerivedWatermark,
    levels: u16,
    expected_pages: u32,
    check: *const SiftDerivedEpoch,
    ledger: *mut SiftDerivedLedger,
    same_out: *mut bool,
    pages_read_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `host` and `mark` are valid.
        let (mut h, wm, chk) = unsafe { prepare_epoch_read(host, mark, check) };
        let collect = !ledger.is_null();
        let res = read_epoch_tree_io(
            &mut h,
            &CAbiHost,
            &wm,
            levels,
            expected_pages,
            chk.as_deref(),
            collect,
        )?;
        // SAFETY: active PG MemoryContext for `epoch_leaf_end`; output pointers are valid.
        unsafe {
            if let Some(led) = ledger.as_mut() {
                let base_blk = led.nblocks.max(0) as usize;
                if !led.blocks.is_null() && !res.blocks.is_empty() {
                    let dst = opt_slice_mut(led.blocks.add(base_blk), res.blocks.len());
                    dst.copy_from_slice(&res.blocks);
                }
                led.nblocks = (base_blk + res.blocks.len()) as c_int;
                if !led.epochs.is_null() && !res.epochs.is_empty() {
                    let dst = opt_slice_mut(led.epochs, res.epochs.len());
                    for (d, e) in dst.iter_mut().zip(res.epochs.iter()) {
                        *d = from_wire_epoch(*e);
                    }
                }
                led.epoch_nleaves = res.leaf_ends.len() as c_int;
                if !res.leaf_ends.is_empty() {
                    let ptr = host_alloc_bytes(res.leaf_ends.len() * size_of::<c_int>(), false)
                        .cast::<c_int>();
                    opt_slice_mut(ptr, res.leaf_ends.len()).copy_from_slice(&res.leaf_ends);
                    led.epoch_leaf_end = ptr;
                }
            }
            *same_out = res.same;
            if !pages_read_out.is_null() {
                *pages_read_out = res.pages_read;
            }
        }
        Ok(())
    })
}

/// Writes a `PGE2` reversed epoch chain (`sift_derived_write_epochs`).
///
/// # Safety
/// `host`, `ledger`, optional `old`, `pages_out`, `head_out`, `err` valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_write_epochs_io(
    host: *const SiftDerivedIoHostC,
    ledger: *const SiftDerivedLedger,
    old: *const SiftDerivedLedger,
    generation: u64,
    below: u32,
    pages_out: *mut u32,
    head_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `host`, `ledger`, and optional `old` are valid.
        let (mut h, epochs, old_epochs, old_blocks, can_reuse) = unsafe {
            let led = &*ledger;
            let ep = extract_epochs(led.epochs.cast_const(), led.validated.count as usize);
            let (oe, ob, cr) = if let Some(o) = old.as_ref() {
                let cr = o.keyed && !o.v4 && o.epochs_rev && o.validated.head != u32::MAX;
                let oe = if cr {
                    Some(extract_epochs(
                        o.epochs.cast_const(),
                        o.validated.count as usize,
                    ))
                } else {
                    None
                };
                let ob = if cr && !o.blocks.is_null() && o.nblocks > 0 {
                    Some(opt_slice(o.blocks.cast_const(), o.nblocks as usize))
                } else {
                    None
                };
                (oe, ob, cr)
            } else {
                (None, None, false)
            };
            (CPageHost(*host), ep, oe, ob, cr)
        };
        let (head, pages) = write_epoch_chain_io(
            &mut h,
            &epochs,
            old_epochs.as_deref(),
            old_blocks,
            can_reuse,
            generation,
            below,
        )?;
        // SAFETY: `pages_out` covers `pages.len()`; `head_out` is writable.
        unsafe {
            if !pages_out.is_null() && !pages.is_empty() {
                opt_slice_mut(pages_out, pages.len()).copy_from_slice(&pages);
            }
            *head_out = head;
        }
        Ok(())
    })
}

/// Writes a Format 2.5 `PGE3` EpochTree (`sift_derived_write_epoch_tree`).
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_write_epoch_tree_io(
    host: *const SiftDerivedIoHostC,
    ledger: *const SiftDerivedLedger,
    old: *const SiftDerivedLedger,
    generation: u64,
    below: u32,
    allow_lz4: bool,
    pages_out: *mut u32,
    levels_out: *mut u16,
    npages_out: *mut u32,
    root_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `host`, `ledger`, and optional `old` are readable.
        let (mut h, epochs, old_ep_vec, old_meta) = unsafe {
            let led = &*ledger;
            let ep = extract_epochs(led.epochs.cast_const(), led.validated.count as usize);
            let mut old_ep = Vec::new();
            let old_m = if let Some(o) = old.as_ref()
                && o.v4
                && o.epoch_levels > 0
                && o.epoch_nleaves > 0
                && o.epoch_pages > 0
                && !o.epochs.is_null()
                && !o.blocks.is_null()
                && !o.epoch_leaf_end.is_null()
            {
                old_ep = extract_epochs(o.epochs.cast_const(), o.validated.count as usize);
                let ends = opt_slice(o.epoch_leaf_end.cast_const(), o.epoch_nleaves as usize);
                let ep_off = (o.nblocks as usize).saturating_sub(o.epoch_pages as usize);
                let blks = opt_slice(o.blocks.add(ep_off).cast_const(), o.epoch_pages as usize);
                Some((ends, blks, usize::from(o.epoch_levels)))
            } else {
                None
            };
            (CPageHost(*host), ep, old_ep, old_m)
        };
        let old_arg = old_meta.map(|(ends, blks, lv)| OldEpochTree {
            epochs: &old_ep_vec,
            leaf_ends: ends,
            blocks: blks,
            levels: lv,
        });
        let res = write_epoch_tree_io(
            &mut h, &CAbiHost, &epochs, old_arg, generation, below, allow_lz4,
        )?;
        // SAFETY: output pointers are valid.
        unsafe {
            if !pages_out.is_null() && !res.pages.is_empty() {
                opt_slice_mut(pages_out, res.pages.len()).copy_from_slice(&res.pages);
            }
            *levels_out = res.levels;
            *npages_out = res.npages;
            *root_out = res.root_blk;
        }
        Ok(())
    })
}

unsafe fn copy_blocks_out(blocks: &[u32], blocks_out: *mut *mut u32, nblocks_out: *mut c_int) {
    // SAFETY: active PG MemoryContext; `blocks_out` and `nblocks_out` are writable.
    unsafe {
        let ptr = host_alloc_bytes(blocks.len().max(1) * size_of::<u32>(), false).cast::<u32>();
        if !blocks.is_empty() {
            opt_slice_mut(ptr, blocks.len()).copy_from_slice(blocks);
        }
        *blocks_out = ptr;
        *nblocks_out = blocks.len() as c_int;
    }
}

/// Streams a bsort source into a Format 2.5 V4 derived directory (`v4_write_stream_bsort`).
///
/// # Safety
/// All non-null pointers and callbacks must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_derived_v4_dir_write_stream(
    host: *const SiftDerivedIoHostC,
    ledger: *const SiftDerivedLedger,
    stream_ctx: *mut c_void,
    stream_next: SiftRecNextTryFn,
    generation: u64,
    allow_lz4: bool,
    blocks_out: *mut *mut u32,
    nblocks_out: *mut c_int,
    root_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `host` and `ledger` are readable.
        let (mut h, led, epochs, ext_ok) = unsafe {
            let led = &*ledger;
            let ep = extract_epochs(led.epochs.cast_const(), led.validated.count as usize);
            (CPageHost(*host), led, ep, format_24_ext_write_allowed())
        };
        // SAFETY: `led` and `epochs` are valid.
        let meta = unsafe { build_root_meta(led, &epochs, ext_ok) };
        let mut st = CRecStream {
            ctx: stream_ctx,
            next_fn: stream_next,
        };
        let res = write_v4_dir_stream_io(&mut h, &mut st, &CAbiHost, &meta, generation, allow_lz4)?;
        // SAFETY: active PG MemoryContext; output pointers are writable.
        unsafe {
            copy_blocks_out(&res.blocks, blocks_out, nblocks_out);
            *root_out = res.root_blk;
        }
        Ok(())
    })
}

unsafe fn prepare_dir_write_base(
    host: *const SiftDerivedIoHostC,
    ledger: *const SiftDerivedLedger,
    root_branches: *const DerivedBranchEntry,
    nroot_branches: c_int,
) -> (
    CPageHost,
    &'static SiftDerivedLedger,
    Vec<WireEpoch>,
    bool,
    Vec<sift_f2_wire::epoch_wire::DerivedBranchEntry>,
) {
    // SAFETY: `host`, `ledger`, and optional `root_branches` are valid for the FFI call.
    unsafe {
        let led = &*ledger;
        let ep = extract_epochs(led.epochs.cast_const(), led.validated.count as usize);
        let rb = extract_wire_branches(root_branches, nroot_branches);
        (CPageHost(*host), led, ep, format_24_ext_write_allowed(), rb)
    }
}

/// Writes a Format 2.5 V4 derived directory with CoW reuse (`sift_derived_v4_dir_write`).
///
/// # Safety
/// All non-null pointers and callbacks must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_derived_v4_dir_write_cow(
    host: *const SiftDerivedIoHostC,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    cur_ctx: *mut c_void,
    cur_get: SiftRecGetTryFn,
    prev_ctx: *mut c_void,
    prev_get: Option<SiftRecGetTryFn>,
    validate_only: bool,
    root_branches: *const DerivedBranchEntry,
    nroot_branches: c_int,
    generation: u64,
    below: u32,
    allow_lz4: bool,
    blocks_out: *mut *mut u32,
    nblocks_out: *mut c_int,
    reused_out: *mut u64,
    root_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `host`, `ledger`, optional `previous`, optional `root_branches` are valid.
        let (mut h, led, epochs, ext_ok, rb_vec) =
            unsafe { prepare_dir_write_base(host, ledger, root_branches, nroot_branches) };
        let mut old_ep_vec = Vec::new();
        // SAFETY: optional `previous` and its slices are valid when present.
        let old_parts = unsafe {
            if let Some(p) = previous.as_ref()
                && p.v4
                && p.nleaves > 0
                && !p.leaf_end.is_null()
                && !p.blocks.is_null()
            {
                let ends = opt_slice(p.leaf_end.cast_const(), p.nleaves as usize);
                let blks = opt_slice(p.blocks.cast_const(), p.nblocks.max(0) as usize);
                let ep_meta = if p.epoch_levels > 0
                    && p.epoch_nleaves > 0
                    && p.epoch_pages > 0
                    && !p.epochs.is_null()
                    && !p.epoch_leaf_end.is_null()
                {
                    old_ep_vec = extract_epochs(p.epochs.cast_const(), p.validated.count as usize);
                    let e_ends = opt_slice(p.epoch_leaf_end.cast_const(), p.epoch_nleaves as usize);
                    let ep_off = (p.nblocks as usize).saturating_sub(p.epoch_pages as usize);
                    let e_blks =
                        opt_slice(p.blocks.add(ep_off).cast_const(), p.epoch_pages as usize);
                    Some((e_ends, e_blks, usize::from(p.epoch_levels)))
                } else {
                    None
                };
                Some((p.n.max(0) as usize, ends, blks, p.root_blk, ep_meta))
            } else {
                None
            }
        };
        // SAFETY: `led` and `epochs` are valid.
        let meta = unsafe { build_root_meta(led, &epochs, ext_ok) };
        let old_dir = old_parts.map(|(nrec, ends, blks, rblk, ep_m)| OldV4Dir {
            nrecords: nrec,
            leaf_ends: ends,
            blocks: blks,
            root_blk: rblk,
            validate_only,
            root_branches: &rb_vec,
            old_epoch_tree: ep_m.map(|(e_ends, e_blks, lv)| OldEpochTree {
                epochs: &old_ep_vec,
                leaf_ends: e_ends,
                blocks: e_blks,
                levels: lv,
            }),
        });
        let (mut cur_r, mut prev_r_opt) = make_rec_readers(cur_ctx, cur_get, prev_ctx, prev_get);
        let res = write_v4_dir_io(
            &mut h,
            &mut cur_r,
            prev_r_opt.as_mut(),
            &CAbiHost,
            &meta,
            old_dir,
            generation,
            below,
            allow_lz4,
        )?;
        // SAFETY: active PG MemoryContext; output pointers are writable.
        unsafe {
            write_dir_out_result(
                &res.blocks,
                res.reused_pages,
                res.root_blk,
                blocks_out,
                nblocks_out,
                reused_out,
                root_out,
            );
        }
        Ok(())
    })
}

/// Counts directory pages rewritten by CoW below `below` (`sift_derived_dir_touched_pages`).
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_dir_touched_pages(
    previous: *const SiftDerivedLedger,
    records: *const SiftDerivedRecord,
    moved_gens: *const u64,
    nmoved: c_int,
    below: u32,
    out_touched: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `previous` (optional), `records` (optional), `moved_gens[..nmoved]` are valid.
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
            let blks = opt_slice(p.blocks.cast_const(), p.nblocks as usize);
            let rec_gens: Option<Vec<u64>> = if records.is_null() {
                None
            } else {
                Some(
                    opt_slice(records, nrec)
                        .iter()
                        .map(|r| r.link.derived_gen)
                        .collect(),
                )
            };
            let moved = if moved_gens.is_null() || nmoved <= 0 {
                &[][..]
            } else {
                opt_slice(moved_gens, nmoved as usize)
            };
            count_dir_touched_pages(
                nrec,
                nleaves,
                ends,
                blks,
                p.lookup_certified,
                p.v3,
                p.v4,
                rec_gens.as_deref(),
                moved,
                below,
            )
        };
        // SAFETY: `out_touched` is writable.
        unsafe {
            *out_touched = touched;
        }
        Ok(())
    })
}

/// Writes a V1/V2/V3 derived directory with CoW reuse (`sift_derived_dir_write`).
///
/// # Safety
/// All non-null pointers and callbacks must be valid per C caller contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_v2_v3_dir_write(
    host: *const SiftDerivedIoHostC,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    cur_ctx: *mut c_void,
    cur_get: SiftRecGetTryFn,
    stream_ctx: *mut c_void,
    stream_next: Option<SiftRecNextTryFn>,
    prev_ctx: *mut c_void,
    prev_get: Option<SiftRecGetTryFn>,
    v3: bool,
    legacy_21: bool,
    validate_only: bool,
    root_branches: *const DerivedBranchEntry,
    nroot_branches: c_int,
    generation: u64,
    below: u32,
    blocks_out: *mut *mut u32,
    nblocks_out: *mut c_int,
    reused_out: *mut u64,
    root_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `host`, `ledger`, optional `previous`, optional `root_branches` are valid.
        let (mut h, led, epochs, ext_ok, rb_vec) =
            unsafe { prepare_dir_write_base(host, ledger, root_branches, nroot_branches) };
        let mut old_ep_vec = Vec::new();
        // SAFETY: optional `previous` and its slices are valid when present.
        let old_parts = unsafe {
            if let Some(p) = previous.as_ref()
                && p.keyed
                && !p.v4
                && p.nleaves > 0
                && !p.leaf_end.is_null()
                && !p.blocks.is_null()
            {
                let ends = opt_slice(p.leaf_end.cast_const(), p.nleaves as usize);
                let blks = opt_slice(p.blocks.cast_const(), p.nblocks.max(0) as usize);
                if p.validated.count > 0 && !p.epochs.is_null() {
                    old_ep_vec = extract_epochs(p.epochs.cast_const(), p.validated.count as usize);
                }
                Some((
                    p.n.max(0) as usize,
                    p.v3,
                    p.lookup_certified,
                    ends,
                    blks,
                    p.epochs_rev,
                    p.validated.head != u32::MAX,
                ))
            } else {
                None
            }
        };
        // SAFETY: `led` and `epochs` are valid.
        let meta = unsafe { build_root_meta(led, &epochs, ext_ok) };
        let old_dir =
            old_parts.map(
                |(nrec, ov3, ocert, ends, blks, ep_rev, has_ep_head)| OldV2V3Dir {
                    nrecords: nrec,
                    v3: ov3,
                    lookup_certified: ocert,
                    leaf_ends: ends,
                    blocks: blks,
                    validate_only,
                    root_branches: &rb_vec,
                    epochs: &old_ep_vec,
                    epochs_rev: ep_rev,
                    has_epoch_head: has_ep_head,
                },
            );
        let (mut cur_r, mut prev_r_opt) = make_rec_readers(cur_ctx, cur_get, prev_ctx, prev_get);
        let mut st_opt = stream_next.map(|f| CRecStream {
            ctx: stream_ctx,
            next_fn: f,
        });
        let res = write_v2_v3_dir_io(
            &mut h,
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
        // SAFETY: active PG MemoryContext; output pointers are writable.
        unsafe {
            write_dir_out_result(
                &res.blocks,
                res.reused_pages,
                res.root_blk,
                blocks_out,
                nblocks_out,
                reused_out,
                root_out,
            );
        }
        Ok(())
    })
}
