//! Internal Rust helpers backed by `sift_f2_manifest::batch_ops` for
//! `mf_rt_read::sift_source_next` and `mf_rt_write::sift_manifest_split_empty`.

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::batch_ops::{SIFT_SOURCE_PAGE_PARTS, SourceCursorState, split_empty_entries};
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::partlist_stream::SourceDeltaInfo;
use sift_f2_manifest::wire::{SIFT_PARTLIST_DELTA_MAX_DEPTH, SiftPartDesc, SiftPartitionEntry};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::{Host, SiftError};

use crate::c_host::CAbiHost;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::mf_io::{
    SIFT_PARTLIST_MAGIC, SIFT_PT_PARTLIST, read_image_inner, sift_mf_pg_phase_visit,
    sift_owner_stats,
};
use super::{req_mut, req_ref};

/// C-ABI mirror of the flat fields of `SiftSourceCursor` passed to `sift_rs_mf_source_next`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRsSourceState {
    pub next: u32,
    pub _pad0: u32,
    pub generation: u64,
    pub ordinal: u32,
    pub _pad1: u32,
    pub steps: u64,
    pub reads: u64,
    pub checkpoint: bool,
    pub has_image: bool,
    pub offset: u16,
    pub depth: i32,
    pub add: i32,
    pub _pad2: u32,
    pub deltas: [SourceDeltaInfo; SIFT_PARTLIST_DELTA_MAX_DEPTH + 4],
}

/// Live `sift_source_next` backed by `SourceCursorState::next_window`.
///
/// # Safety
/// All pointers must be valid per `mf_rt_read::sift_source_next`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_mf_source_next(
    rel: *mut c_void,
    entry: *const SiftPartitionEntry,
    max_steps: u64,
    state: *mut CRsSourceState,
    image_buf: *mut u8,
    out_first: *mut u32,
    out_n: *mut u32,
    out_parts: *mut SiftPartDesc,
    out_more: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (ent, st, first_dst, n_dst, more_dst) = unsafe {
            (
                req_ref(entry, "sift_rs_mf_source_next")?,
                req_mut(state, "sift_rs_mf_source_next")?,
                req_mut(out_first, "sift_rs_mf_source_next")?,
                req_mut(out_n, "sift_rs_mf_source_next")?,
                req_mut(out_more, "sift_rs_mf_source_next")?,
            )
        };
        let (img_slice, parts_dst) = unsafe {
            (
                opt_slice_mut(image_buf, BLCKSZ),
                opt_slice_mut(out_parts, SIFT_SOURCE_PAGE_PARTS),
            )
        };
        if img_slice.len() != BLCKSZ || parts_dst.len() != SIFT_SOURCE_PAGE_PARTS {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_source_next: null buffer".to_owned(),
            });
        }
        let depth = st.depth.max(0) as usize;
        let mut cursor = SourceCursorState {
            next: st.next,
            generation: st.generation,
            ordinal: st.ordinal,
            steps: st.steps,
            reads: st.reads,
            checkpoint: st.checkpoint,
            image: if st.has_image {
                let mut b = Box::new([0u8; BLCKSZ]);
                b.copy_from_slice(img_slice);
                Some(b)
            } else {
                None
            },
            offset: st.offset,
            depth,
            add: st.add.max(0) as usize,
            deltas: st.deltas[..depth.min(st.deltas.len())].to_vec(),
        };
        let res = cursor.next_window(
            ent,
            max_steps,
            |blk, page_gen| {
                let mut pg = [0u8; BLCKSZ];
                read_image_inner(
                    rel,
                    blk,
                    SIFT_PT_PARTLIST,
                    SIFT_PARTLIST_MAGIC,
                    page_gen,
                    ent.part_id as u32,
                    &mut pg,
                )?;
                let nparts = u16::from_ne_bytes([
                    pg[SIFT_PAGE_DATA_OFFSET + 4],
                    pg[SIFT_PAGE_DATA_OFFSET + 5],
                ]);
                unsafe {
                    sift_owner_stats.list_pages += 1;
                    sift_owner_stats.descriptors += u64::from(nparts);
                }
                Ok(pg)
            },
            || {
                if CAbiHost.interrupt_pending() {
                    CAbiHost.check_interrupts_slow()?;
                }
                Ok(())
            },
            || unsafe { sift_mf_pg_phase_visit(16) },
            || unsafe { sift_mf_pg_phase_visit(17) },
        )?;
        st.next = cursor.next;
        st.generation = cursor.generation;
        st.ordinal = cursor.ordinal;
        st.steps = cursor.steps;
        st.reads = cursor.reads;
        st.checkpoint = cursor.checkpoint;
        st.offset = cursor.offset;
        st.depth = cursor.depth as i32;
        st.add = cursor.add as i32;
        for (i, d) in cursor.deltas.iter().enumerate() {
            if i < st.deltas.len() {
                st.deltas[i] = *d;
            }
        }
        if let Some(img) = cursor.image {
            img_slice.copy_from_slice(&img[..]);
            st.has_image = true;
        } else {
            st.has_image = false;
        }
        match res {
            Some((first, parts)) => {
                *first_dst = first;
                *n_dst = parts.len() as u32;
                parts_dst[..parts.len()].copy_from_slice(&parts);
                *more_dst = true;
            }
            None => {
                *n_dst = 0;
                *more_dst = false;
            }
        }
        Ok(())
    })
}

/// Live `build_split_empty` backed by `split_empty_entries`.
///
/// # Safety
/// `ents` holds `1 + n` writable `SiftPartitionEntry` slots; `keys` holds `n` bounds.
pub unsafe extern "C" fn sift_rs_mf_split_empty(
    manifest_version: u64,
    ents: *mut SiftPartitionEntry,
    nents_before: i32,
    keys: *const BoundBytes,
    n: i32,
    first_id: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nents_before != 1 || n < 0 {
            return Err(SiftError::Invariant {
                msg: "sift: expected a newly initialized manifest".to_owned(),
            });
        }
        let nu = n as usize;
        let (out_slice, key_slice) = unsafe { (opt_slice_mut(ents, 1 + nu), opt_slice(keys, nu)) };
        if out_slice.len() != 1 + nu || key_slice.len() != nu {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_split_empty: null pointer".to_owned(),
            });
        }
        let built = split_empty_entries(manifest_version, &out_slice[0], key_slice, first_id)?;
        out_slice.copy_from_slice(&built);
        Ok(())
    })
}
