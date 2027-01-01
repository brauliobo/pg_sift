use crate::c::CAbiHost;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::host_alloc_bytes;
use crate::preagg::derived::abi::{DerivedBranchEntry, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord};
use crate::preagg::derived::epochs::sift_derived_epoch_digest;
use crate::preagg::derived::pages::DirPages;
use crate::preagg::format_24_ext_write_allowed;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr::{self, NonNull};
use sift_abi::handles::SiftBlockSort;
use sift_f2_derived::host_io::DerivedRecStream;
use sift_f2_derived::host_io::dir::{
    CountDirTouchedPagesArgs, OldV2V3Dir, count_dir_touched_pages, write_v2_v3_dir_io,
};
use sift_f2_derived::host_io::epochs::OldEpochTree;
use sift_f2_derived::host_io::v4_write::{OldV4Dir, V4RootMeta, write_v4_dir_io, write_v4_dir_stream_io};
use sift_host::SiftError;
const _: () = assert!(size_of::<SiftDerivedRecord>() == 384);

struct CRecStream(NonNull<SiftBlockSort>);
impl DerivedRecStream for CRecStream {
    fn next_raw(&mut self) -> Result<Option<[u8; 384]>, SiftError> {
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                let (mut raw, mut len) = (ptr::null(), 0u32);
                if crate::f2::preagg::common::sift_bsort_next_raw(self.0.as_ptr(), &mut raw, &mut len) {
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
fn root_meta(led: &SiftDerivedLedger) -> V4RootMeta<'_> {
    let mut lh = [0u8; 48];
    // SAFETY: the header is 48 bytes without padding.
    unsafe {
        sift_pg_base::guard::copy_opt(
            ptr::from_ref::<SiftDerivedLinkHeader>(&led.header).cast::<u8>(),
            lh.as_mut_ptr(),
            48,
        );
    }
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
        epochs: &led.epochs,
        epoch_digest: sift_derived_epoch_digest(&led.epochs),
        ext_write_allowed: format_24_ext_write_allowed(),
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
    pages: &mut DirPages<'_>,
    ledger: &SiftDerivedLedger,
    sort: NonNull<SiftBlockSort>,
    generation: u64,
    allow_lz4: bool,
    blocks_out: &mut *mut u32,
    nblocks_out: &mut c_int,
    root_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let meta = root_meta(ledger);
        let mut st = CRecStream(sort);
        let res = write_v4_dir_stream_io(pages, &mut st, &CAbiHost, &meta, generation, allow_lz4)?;
        copy_blocks_out(&res.blocks, blocks_out, nblocks_out);
        *root_out = res.root_blk;
        Ok(())
    }
}
/// The leaf ends and pages of a published directory whose leaves may be kept.
fn old_leaves(p: &SiftDerivedLedger) -> Option<(&[c_int], &[u32])> {
    (!p.leaf_ends.is_empty() && !p.blocks.is_empty()).then(|| (&p.leaf_ends[..], &p.blocks[..]))
}
pub(crate) unsafe fn sift_rs_derived_v4_dir_write_cow(
    pages: &mut DirPages<'_>,
    ledger: &SiftDerivedLedger,
    previous: Option<&SiftDerivedLedger>,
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
        let old_dir = previous.filter(|p| p.v4).and_then(|p| {
            let (leaf_ends, blocks) = old_leaves(p)?;
            let has_epoch_tree =
                p.epoch_levels > 0 && !p.epoch_leaf_ends.is_empty() && p.epoch_pages > 0 && !p.epochs.is_empty();
            let epoch_blocks = blocks.len().saturating_sub(p.epoch_pages as usize);
            Some(OldV4Dir {
                nrecords: p.n.max(0) as usize,
                leaf_ends,
                blocks,
                root_blk: p.root_blk,
                validate_only,
                root_branches: opt_slice(root_branches, nroot_branches.max(0) as usize),
                old_epoch_tree: has_epoch_tree.then(|| OldEpochTree {
                    epochs: &p.epochs,
                    leaf_ends: &p.epoch_leaf_ends,
                    blocks: &blocks[epoch_blocks..],
                    levels: usize::from(p.epoch_levels),
                }),
            })
        });
        let (mut cur_r, mut prev_r_opt) = (ledger, previous);
        let res = write_v4_dir_io(
            pages,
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
/// How many pages of the directory of `previous` change when the payloads `moved` get new places below `below`.
pub(crate) fn derived_dir_touched_pages(
    previous: &SiftDerivedLedger,
    records: &[SiftDerivedRecord],
    moved: &[u64],
    below: u32,
) -> u32 {
    if previous.blocks.len() <= 1 || !previous.keyed || previous.leaf_ends.is_empty() {
        return previous.blocks.len().max(1) as u32;
    }
    let gens: Option<Vec<u64>> = (!records.is_empty())
        .then(|| records.iter().take(previous.len()).map(|record| record.link.derived_gen).collect());
    count_dir_touched_pages(CountDirTouchedPagesArgs {
        nrecords: previous.len(),
        nleaves: previous.leaf_ends.len(),
        leaf_ends: Some(&previous.leaf_ends),
        blocks: &previous.blocks,
        lookup_certified: previous.lookup_certified,
        v3: previous.v3,
        v4: previous.v4,
        rec_derived_gens: gens.as_deref(),
        moved_gens: moved,
        below,
    })
}
pub(crate) unsafe fn sift_rs_derived_v2_v3_dir_write(
    pages: &mut DirPages<'_>,
    ledger: &SiftDerivedLedger,
    previous: Option<&SiftDerivedLedger>,
    sort: Option<NonNull<SiftBlockSort>>,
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
        let old_dir = previous.filter(|p| p.keyed && !p.v4).and_then(|p| {
            let (leaf_ends, blocks) = old_leaves(p)?;
            Some(OldV2V3Dir {
                nrecords: p.n.max(0) as usize,
                v3: p.v3,
                lookup_certified: p.lookup_certified,
                leaf_ends,
                blocks,
                validate_only,
                root_branches: opt_slice(root_branches, nroot_branches.max(0) as usize),
                epochs: &p.epochs,
                epochs_rev: p.epochs_rev,
                has_epoch_head: p.validated.head != u32::MAX,
            })
        });
        let (mut cur_r, mut prev_r_opt) = (ledger, previous);
        let mut st_opt = sort.map(CRecStream);
        let res = write_v2_v3_dir_io(
            pages,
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
