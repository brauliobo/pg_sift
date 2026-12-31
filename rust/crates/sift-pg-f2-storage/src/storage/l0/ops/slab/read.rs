//! Reading the rows of a slab.

use core::ffi::c_int;
use core::ptr;

use sift_abi::handles::SiftAggSpec;
use sift_abi::{HostRel, HostRowBuf, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::{call_host, copy_opt, opt_slice, write_opt};
use sift_pg_base::pg::frame::pg_result_out;

use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::common::{corrupt_err, scope_alloc};
use crate::f2::storage::l0::batch_codec::{sift_rs_l0_batch_tid_bounds, sift_rs_l0_decode_batch_cols};
use crate::f2::storage::l0::delvec::CChainStamp;
use crate::f2::storage::l0::ops::href_fetch::{sift_r3_href_rows, sift_r3_l0h_rel_has_index};
use crate::f2::storage::l0::ops::shard_dir::walk::{SlabKind, SlabRefs, SlabWalk};
use crate::f2::storage::l0::rowbuf::{CRowBuf, RowBufGuard, sift_r3_rowbuf_new_named};

/// Where the rows of a slab came from.
#[derive(Debug)]
pub struct SlabRead {
    pub refs: bool,
    pub pages: Vec<u32>,
}

/// Adds the rows of the slab at `head` to `rows`, or those up to the one at `tid` if it is not 0. `want_cols` says
/// which columns are read.
///
/// # Safety
/// `rows` must be made for `spec`, the spec of the parts of the open relation `rel`, which has as many columns as
/// `want_cols` unless that is null; `snap` is a snapshot or null.
pub unsafe fn read_slab(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    rows: *mut CRowBuf,
    spec: *const CSiftPartSpec,
    snap: *mut HostSnap,
    tid: u64,
    want_cols: *const bool,
) -> Result<SlabRead, SiftError> {
    let host_rel = ptr::from_ref(rel).cast_mut();
    let mut pages = Vec::new();
    // SAFETY: the caller promises it.
    unsafe {
        let before = (*rows).n;
        for page in SlabWalk::new(rel, part_id as u32, head) {
            let page = page?;
            if page.holds_refs() {
                drop(page);
                return read_refs(rel, part_id as u32, head, rows, snap, want_cols);
            }
            page.check()?;
            pages.push(page.blk);
            for batch in page.batches()? {
                sift_rs_l0_decode_batch_cols(host_rel, rows.cast(), spec, batch?.as_ptr(), tid, want_cols)?;
                if tid != 0 && (*rows).n > before {
                    return Ok(SlabRead { refs: false, pages });
                }
            }
        }
    }
    Ok(SlabRead { refs: false, pages })
}

unsafe fn read_refs(
    rel: &HostRel,
    part_id: u32,
    head: u32,
    rows: *mut CRowBuf,
    snap: *mut HostSnap,
    want_cols: *const bool,
) -> Result<SlabRead, SiftError> {
    let host_rel = ptr::from_ref(rel).cast_mut();
    // SAFETY: the caller promises it.
    unsafe {
        if !sift_r3_l0h_rel_has_index(host_rel) {
            return Err(corrupt_err(format!(
                "Block {head}: the slab of partition {part_id} is marked as references to a heap, which a table does not have."
            )));
        }
        let SlabRefs { mut refs, pages } = SlabRefs::read(rel, part_id, head)?;
        let count = refs.len() as u32;
        sift_r3_href_rows(host_rel, snap, ptr::null(), refs.as_mut_ptr(), count, rows.cast(), want_cols)?;
        Ok(SlabRead { refs: true, pages })
    }
}

/// The heap addresses of the rows in the slab at `head`.
///
/// # Safety
/// `rel` must be open, and the spec that of its parts.
pub unsafe fn slab_tids(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
) -> Result<Vec<u64>, SiftError> {
    let mut rows = RowBufGuard(ptr::null_mut());
    let no_col = vec![false; spec.ncols.max(0) as usize];
    // SAFETY: the buffer is made here and lives until the addresses are copied.
    unsafe {
        call_host(|err| sift_r3_rowbuf_new_named(spec, c"sift slab addresses".as_ptr(), &raw mut rows.0, err))?;
        read_slab(&*rel, part_id, head, rows.0, spec, ptr::null_mut(), 0, no_col.as_ptr())?;
        Ok(opt_slice((*rows.0).tid, (*rows.0).n as usize).to_vec())
    }
}

/// The heap addresses of all entries of the slab at `head`, also of references whose row is gone.
///
/// # Safety
/// `rel` must be open, and the spec that of its parts.
pub(crate) unsafe fn slab_entry_tids(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    spec: &CSiftPartSpec,
) -> Result<Vec<u64>, SiftError> {
    // SAFETY: the caller promises an open relation and its spec.
    unsafe {
        if SlabKind::of(&*rel, part_id as u32, head)?.refs {
            return Ok(SlabRefs::read(&*rel, part_id as u32, head)?.tids());
        }
        slab_tids(rel, part_id, head, spec)
    }
}

/// What the slab at `head` holds now, with the lowest and the highest heap address of its rows.
///
/// # Safety
/// `spec` must be the spec of the parts of `rel`.
pub unsafe fn slab_tid_bounds(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    spec: *const SiftAggSpec,
) -> Result<(CChainStamp, u64, u64), SiftError> {
    let (mut stamp, mut lowest, mut highest) = (CChainStamp::default(), u64::MAX, 0);
    for page in SlabWalk::new(rel, part_id as u32, head) {
        let page = page?;
        page.check()?;
        page.add_to(&mut stamp);
        if page.header.is_heapref() {
            for tid in page.refs()?.map(|r| r.ctid.to_u64()) {
                (lowest, highest) = (lowest.min(tid), highest.max(tid));
            }
            continue;
        }
        for batch in page.batches()? {
            let (host_rel, batch) = (ptr::from_ref(rel).cast_mut(), batch?.as_ptr());
            // SAFETY: the batch is a whole record, and the caller promises the spec.
            unsafe { sift_rs_l0_batch_tid_bounds(host_rel, batch, spec, &mut lowest, &mut highest) }?;
        }
    }
    Ok((stamp, lowest, highest))
}

pub unsafe extern "C" fn sift_l0_slab_read(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    rows: *mut HostRowBuf,
    spec: *const CSiftPartSpec,
    snap: *mut HostSnap,
    pages: *mut *mut u32,
    npages: *mut c_int,
) -> bool {
    unsafe {
        pg_result_out(rel, false, |refs| {
            let read = read_slab(&*rel, part_id, head, rows.cast(), spec, snap, 0, ptr::null())?;
            if !pages.is_null() {
                let blocks = scope_alloc(size_of_val(&read.pages[..]).max(1), false)?.cast();
                copy_opt(read.pages.as_ptr(), blocks, read.pages.len());
                *pages = blocks;
            }
            write_opt(npages, read.pages.len() as c_int);
            *refs = read.refs;
            Ok(())
        })
    }
}
