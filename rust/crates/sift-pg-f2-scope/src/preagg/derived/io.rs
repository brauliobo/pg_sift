use crate::c::CAbiHost;
use crate::f2::preagg::pdl::derived_run::sift_derived_v3_phase_visit;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::host_alloc_bytes;
use crate::preagg::derived::abi::{
    DerivedBranchEntry, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
};
use crate::preagg::derived::epochs::{
    SiftDerivedEpoch, SiftDerivedWatermark, sift_derived_epoch_digest,
};
use crate::preagg::derived::ledger::{from_wire_epoch, to_wire_epoch};
use crate::preagg::derived::ops::to_wire_branch;
use crate::preagg::{format_24_ext_write_allowed, host_err_from_buf};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_derived::host_io::dir::{
    CountDirTouchedPagesArgs, OldV2V3Dir, count_dir_touched_pages, write_v2_v3_dir_io,
};
use sift_f2_derived::host_io::epochs::{OldEpochTree, read_epoch_chain_io, read_epoch_tree_io};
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
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedIoHostC {
    pub ctx: *mut c_void,
    pub read_page: Option<SiftPageReadTryFn>,
    pub alloc_meta: Option<SiftMetaAllocTryFn>,
    pub write_pages: Option<SiftPagesWriteTryFn>,
}
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    host_err_from_buf(st, eb)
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
        let mut eb = SiftErrBuf::default();
        let rc = unsafe { f(self.0.ctx, blk, out.as_mut_ptr(), &mut eb) };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
        Ok(())
    }
    fn alloc_meta(&mut self) -> Result<u32, SiftError> {
        let Some(f) = self.0.alloc_meta else {
            return Err(SiftError::invalid("missing alloc_meta callback"));
        };
        let mut blk = u32::MAX;
        let mut eb = SiftErrBuf::default();
        let rc = unsafe { f(self.0.ctx, &mut blk, &mut eb) };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
        Ok(blk)
    }
    fn write_pages(&mut self, blks: &[u32], images: &[[u8; BLCKSZ]]) -> Result<(), SiftError> {
        let Some(f) = self.0.write_pages else {
            return Err(SiftError::invalid("missing write_pages callback"));
        };
        let mut eb = SiftErrBuf::default();
        let rc = unsafe {
            f(
                self.0.ctx,
                blks.as_ptr(),
                images.as_ptr().cast::<u8>(),
                blks.len() as i32,
                &mut eb,
            )
        };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
        Ok(())
    }
}
pub(crate) struct CRecReader {
    pub(crate) ctx: *mut c_void,
    pub(crate) get_fn: SiftRecGetTryFn,
}
impl DerivedRecReader for CRecReader {
    fn get_raw(&mut self, idx: usize) -> Result<[u8; 384], SiftError> {
        let mut buf = [0u8; 384];
        let mut eb = SiftErrBuf::default();
        let rc = unsafe { (self.get_fn)(self.ctx, idx as i32, buf.as_mut_ptr(), &mut eb) };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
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
        let mut eb = SiftErrBuf::default();
        let rc = unsafe { (self.next_fn)(self.ctx, buf.as_mut_ptr(), &mut found, &mut eb) };
        rc.into_result().map_err(|err| err_from_buf(err, &eb))?;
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
    unsafe { opt_slice(ptr, n) }
        .iter()
        .map(to_wire_epoch)
        .collect()
}
fn build_root_meta<'a>(
    led: &SiftDerivedLedger,
    epochs_wire: &'a [WireEpoch],
    ext_allowed: bool,
) -> V4RootMeta<'a> {
    unsafe {
        let mut lh = [0u8; 48];
        ptr::copy_nonoverlapping(
            ptr::from_ref::<SiftDerivedLinkHeader>(&led.header).cast::<u8>(),
            lh.as_mut_ptr(),
            48,
        );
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
        let digest = sift_derived_epoch_digest(led.epochs.cast_const(), led.validated.count);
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
}
unsafe fn prepare_epoch_read(
    host: &SiftDerivedIoHostC,
    mark: &SiftDerivedWatermark,
    check: *const SiftDerivedEpoch,
) -> (CPageHost, WireWatermark, Option<Vec<WireEpoch>>) {
    unsafe {
        let wm = to_wire_wm(mark);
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
        let (mut h, wm, chk) = prepare_epoch_read(host, mark, check);
        let collect = !ledger.is_null();
        let res = read_epoch_chain_io(&mut h, &wm, chk.as_deref(), collect)?;
        {
            if let Some(led) = ledger.as_mut() {
                led.epochs_rev = res.is_rev;
                let base_blk = led.nblocks.max(0) as usize;
                led.nblocks += res.blocks.len() as i32;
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
            *pages_read_out = res.pages_read;
        }
        Ok(())
    }
}
pub(crate) struct SiftRsDerivedReadEpochTreeIoArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) host: &'a0 SiftDerivedIoHostC,
    pub(crate) mark: &'a1 SiftDerivedWatermark,
    pub(crate) levels: u16,
    pub(crate) expected_pages: u32,
    pub(crate) check: *const SiftDerivedEpoch,
    pub(crate) ledger: *mut SiftDerivedLedger,
    pub(crate) same_out: &'a2 mut bool,
    pub(crate) pages_read_out: &'a3 mut u64,
}
pub(crate) unsafe fn sift_rs_derived_read_epoch_tree_io(
    SiftRsDerivedReadEpochTreeIoArgs {
        host,
        mark,
        levels,
        expected_pages,
        check,
        ledger,
        same_out,
        pages_read_out,
    }: SiftRsDerivedReadEpochTreeIoArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut h, wm, chk) = prepare_epoch_read(host, mark, check);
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
        {
            if let Some(led) = ledger.as_mut() {
                let base_blk = led.nblocks.max(0) as usize;
                if !led.blocks.is_null() && !res.blocks.is_empty() {
                    let dst = opt_slice_mut(led.blocks.add(base_blk), res.blocks.len());
                    dst.copy_from_slice(&res.blocks);
                }
                led.nblocks = (base_blk + res.blocks.len()) as i32;
                if !led.epochs.is_null() && !res.epochs.is_empty() {
                    let dst = opt_slice_mut(led.epochs, res.epochs.len());
                    for (d, e) in dst.iter_mut().zip(res.epochs.iter()) {
                        *d = from_wire_epoch(*e);
                    }
                }
                led.epoch_nleaves = res.leaf_ends.len() as i32;
                if !res.leaf_ends.is_empty() {
                    let ptr = host_alloc_bytes(res.leaf_ends.len() * size_of::<c_int>(), false)
                        .cast::<c_int>();
                    opt_slice_mut(ptr, res.leaf_ends.len()).copy_from_slice(&res.leaf_ends);
                    led.epoch_leaf_end = ptr;
                }
            }
            *same_out = res.same;
            *pages_read_out = res.pages_read;
        }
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
pub(crate) struct SiftRsDerivedV4DirWriteStreamArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) host: &'a0 SiftDerivedIoHostC,
    pub(crate) ledger: *const SiftDerivedLedger,
    pub(crate) stream_ctx: *mut c_void,
    pub(crate) stream_next: SiftRecNextTryFn,
    pub(crate) generation: u64,
    pub(crate) allow_lz4: bool,
    pub(crate) blocks_out: &'a1 mut *mut u32,
    pub(crate) nblocks_out: &'a2 mut c_int,
    pub(crate) root_out: &'a3 mut u32,
}
pub(crate) unsafe fn sift_rs_derived_v4_dir_write_stream(
    SiftRsDerivedV4DirWriteStreamArgs {
        host,
        ledger,
        stream_ctx,
        stream_next,
        generation,
        allow_lz4,
        blocks_out,
        nblocks_out,
        root_out,
    }: SiftRsDerivedV4DirWriteStreamArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut h, led, epochs, ext_ok) = {
            let led = &*ledger;
            let ep = extract_epochs(led.epochs.cast_const(), led.validated.count as usize);
            (CPageHost(*host), led, ep, format_24_ext_write_allowed())
        };
        let meta = build_root_meta(led, &epochs, ext_ok);
        let mut st = CRecStream {
            ctx: stream_ctx,
            next_fn: stream_next,
        };
        let res = write_v4_dir_stream_io(&mut h, &mut st, &CAbiHost, &meta, generation, allow_lz4)?;
        copy_blocks_out(&res.blocks, blocks_out, nblocks_out);
        *root_out = res.root_blk;
        Ok(())
    }
}
unsafe fn prepare_dir_write_base(
    host: *const SiftDerivedIoHostC,
    led: &SiftDerivedLedger,
    root_branches: *const DerivedBranchEntry,
    nroot_branches: c_int,
) -> (
    CPageHost,
    &SiftDerivedLedger,
    Vec<WireEpoch>,
    bool,
    Vec<sift_f2_wire::epoch_wire::DerivedBranchEntry>,
) {
    unsafe {
        let ep = extract_epochs(led.epochs.cast_const(), led.validated.count as usize);
        let rb = extract_wire_branches(root_branches, nroot_branches);
        (CPageHost(*host), led, ep, format_24_ext_write_allowed(), rb)
    }
}
pub(crate) struct SiftRsDerivedV4DirWriteCowArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) host: &'a0 SiftDerivedIoHostC,
    pub(crate) ledger: &'a1 SiftDerivedLedger,
    pub(crate) previous: *const SiftDerivedLedger,
    pub(crate) cur_ctx: *mut c_void,
    pub(crate) cur_get: SiftRecGetTryFn,
    pub(crate) prev_ctx: *mut c_void,
    pub(crate) prev_get: Option<SiftRecGetTryFn>,
    pub(crate) validate_only: bool,
    pub(crate) root_branches: *const DerivedBranchEntry,
    pub(crate) nroot_branches: c_int,
    pub(crate) generation: u64,
    pub(crate) below: u32,
    pub(crate) allow_lz4: bool,
    pub(crate) blocks_out: &'a2 mut *mut u32,
    pub(crate) nblocks_out: &'a3 mut c_int,
    pub(crate) reused_out: &'a4 mut u64,
    pub(crate) root_out: &'a5 mut u32,
}
pub(crate) unsafe fn sift_rs_derived_v4_dir_write_cow(
    SiftRsDerivedV4DirWriteCowArgs {
        host,
        ledger,
        previous,
        cur_ctx,
        cur_get,
        prev_ctx,
        prev_get,
        validate_only,
        root_branches,
        nroot_branches,
        generation,
        below,
        allow_lz4,
        blocks_out,
        nblocks_out,
        reused_out,
        root_out,
    }: SiftRsDerivedV4DirWriteCowArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut h, led, epochs, ext_ok, rb_vec) =
            prepare_dir_write_base(host, ledger, root_branches, nroot_branches);
        let mut old_ep_vec = Vec::new();
        let old_parts = {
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
        let meta = build_root_meta(led, &epochs, ext_ok);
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
pub(crate) struct SiftRsDerivedV2V3DirWriteArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) host: &'a0 SiftDerivedIoHostC,
    pub(crate) ledger: &'a1 SiftDerivedLedger,
    pub(crate) previous: *const SiftDerivedLedger,
    pub(crate) cur_ctx: *mut c_void,
    pub(crate) cur_get: SiftRecGetTryFn,
    pub(crate) stream_ctx: *mut c_void,
    pub(crate) stream_next: Option<SiftRecNextTryFn>,
    pub(crate) prev_ctx: *mut c_void,
    pub(crate) prev_get: Option<SiftRecGetTryFn>,
    pub(crate) v3: bool,
    pub(crate) legacy_21: bool,
    pub(crate) validate_only: bool,
    pub(crate) root_branches: *const DerivedBranchEntry,
    pub(crate) nroot_branches: c_int,
    pub(crate) generation: u64,
    pub(crate) below: u32,
    pub(crate) blocks_out: &'a2 mut *mut u32,
    pub(crate) nblocks_out: &'a3 mut c_int,
    pub(crate) reused_out: &'a4 mut u64,
    pub(crate) root_out: &'a5 mut u32,
}
pub(crate) unsafe fn sift_rs_derived_v2_v3_dir_write(
    SiftRsDerivedV2V3DirWriteArgs {
        host,
        ledger,
        previous,
        cur_ctx,
        cur_get,
        stream_ctx,
        stream_next,
        prev_ctx,
        prev_get,
        v3,
        legacy_21,
        validate_only,
        root_branches,
        nroot_branches,
        generation,
        below,
        blocks_out,
        nblocks_out,
        reused_out,
        root_out,
    }: SiftRsDerivedV2V3DirWriteArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut h, led, epochs, ext_ok, rb_vec) =
            prepare_dir_write_base(host, ledger, root_branches, nroot_branches);
        let mut old_ep_vec = Vec::new();
        let old_parts = {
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
        let meta = build_root_meta(led, &epochs, ext_ok);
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
