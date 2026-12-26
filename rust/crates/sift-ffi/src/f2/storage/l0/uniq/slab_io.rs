//! Pure-Rust replacements for `sift_r3_uniq_chain_stamp_try`,
//! `sift_r3_uniq_read_href_page_try`, and `sift_r3_uniq_refresh_batches_try`
//! in `src/col/f2/uniq/pg.c`, backed by safe `sift_f2_l0::l0_wire`.

use core::ffi::{c_int, c_void};
use core::ptr;
use std::collections::HashSet;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_wire::{
    L0SlabPageHeader, SIFT_L0_HEAPREF_CAP, SIFT_L0_SHARD_ABS_MAX, SIFT_L0_SHARD_DIR_MAGIC,
    SIFT_L0_SHARD_DIR_SIZE, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC,
    SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, inspect_slab_page, l0_slab_sum_ok, slab_page_lsn,
};
use sift_f2_l0::wire::INVALID_BLOCK_NO;
use sift_f2_wire::page::{PageReader, SiftPageType};

use crate::f2d_storage_ffi::l0_batch_codec_ffi::sift_rs_l0_decode_batch_cols;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::sift_l0_page_is_dir;
use crate::r3_f2_gp_ffi::l0_ffi::sift_r3_l0_rowbuf_free;
use crate::r3_f2_gp_ffi::l0_ffi::slab::{sift_r3_l0_page_batch_at, sift_r3_l0_slab_stamp};
use crate::r3_f2_gp_ffi::rowbuf_ffi::CRowBuf;
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_r3_rowbuf_new_named;
use crate::r3_f2_gp_ffi::uniq_ffi::{CChainStamp, CItemPointerData, CL0HeapRef, CL0ShardDirData};
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_alloc, write_opt};

use crate::r3_f2_gp_ffi::uniq_ffi::pg_leaf::sift_r3_uniq_rel_spec_snap_try;

use crate::r3_f2_gp_ffi::l0_ffi::slab::{BufGuard, read_slab_rows_into};

struct UniqRowBufGuard(*mut CRowBuf);
impl Drop for UniqRowBufGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: frees temporary `CRowBuf`.
            unsafe { sift_r3_l0_rowbuf_free(self.0.cast()) };
        }
    }
}

/// Pure-Rust replacement for `sift_r3_uniq_chain_stamp_try`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_uniq_chain_stamp_try(
    index: *mut c_void,
    part_id: u64,
    tail: u32,
    href: *mut bool,
    rev: *mut bool,
    dir: *mut CL0ShardDirData,
    want_dir: bool,
    dir_sealed: *mut bool,
    out: *mut CChainStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let bg = BufGuard::read_share(index, tail)?;
        let page = bg.page();
        let pr = PageReader::open(page)?;
        pr.expect(SiftPageType::L0Slab, 0, part_id as u32)?;
        let pay = pr.payload();
        let hdr = L0SlabPageHeader::decode(pay)?;
        if hdr.magic != SIFT_L0_SLAB_MAGIC || !l0_slab_sum_ok(page, want_dir) {
            return Err(corrupt_err(format!(
                "Block {tail}: the slab of partition {} is damaged.",
                part_id as u32
            )));
        }
        let stamp = CChainStamp {
            lsn: slab_page_lsn(page),
            count: u64::from(hdr.chain_rows),
            pages: u32::from(hdr.chain_pages),
            _pad: 0,
            max_xid: 0,
        };
        // SAFETY: output pointers are validated/null-checked.
        unsafe {
            write_opt(href, (hdr.flags & SIFT_L0_SLAB_HEAPREF) != 0);
            write_opt(rev, (hdr.flags & SIFT_L0_SLAB_REV) != 0);
        }
        // SAFETY: `page.as_ptr()` is a valid 8 KiB page.
        if want_dir && unsafe { sift_l0_page_is_dir(page.as_ptr().cast()) } {
            if pay.len() < SIFT_L0_SLAB_HDR_SIZE + SIFT_L0_SHARD_DIR_SIZE {
                return Err(corrupt_err(format!(
                    "Block {tail}: the shard directory of partition {} is cut short.",
                    part_id as u32
                )));
            }
            // SAFETY: reads 152-byte `CL0ShardDirData` at offset 24 + 40.
            let d = unsafe {
                ptr::read_unaligned(
                    page.as_ptr()
                        .add(24 + SIFT_L0_SLAB_HDR_SIZE)
                        .cast::<CL0ShardDirData>(),
                )
            };
            if d.dir_magic != SIFT_L0_SHARD_DIR_MAGIC
                || usize::from(d.nshards) > SIFT_L0_SHARD_ABS_MAX
            {
                return Err(corrupt_err(format!(
                    "Block {tail}: the shard directory of partition {} names {} shards.",
                    part_id as u32, d.nshards
                )));
            }
            // SAFETY: `dir` and optional `dir_sealed` are writable.
            unsafe {
                write_opt(dir, d);
                write_opt(dir_sealed, (hdr.flags & SIFT_L0_SLAB_SEALED) != 0);
            }
        }
        // SAFETY: `out` is writable.
        unsafe { write_opt(out, stamp) };
        Ok(())
    })
}

/// Pure-Rust replacement for `sift_r3_uniq_read_href_page_try`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_uniq_read_href_page_try(
    index: *mut c_void,
    part_id: u64,
    blk: u32,
    pgen_out: *mut u64,
    prows_out: *mut u32,
    prev_out: *mut u32,
    refs_out: *mut CL0HeapRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let bg = BufGuard::read_share(index, blk)?;
        let page = bg.page();
        let pr = PageReader::open(page)?;
        pr.expect(SiftPageType::L0Slab, 0, part_id as u32)?;
        let hdr = L0SlabPageHeader::decode(pr.payload())?;
        let prows = usize::from(hdr.page_rows);
        if hdr.magic != SIFT_L0_SLAB_MAGIC
            || (hdr.flags & SIFT_L0_SLAB_HEAPREF) == 0
            || prows > SIFT_L0_HEAPREF_CAP
            || !l0_slab_sum_ok(page, false)
        {
            return Err(corrupt_err(format!(
                "Block {blk}: the slab of partition {} is damaged.",
                part_id as u32
            )));
        }
        let pgen = pr.opaque().generation;
        // SAFETY: output pointers are valid; `refs_out` holds `>= prows` `CL0HeapRef` items.
        unsafe {
            write_opt(pgen_out, pgen);
            write_opt(prows_out, prows as u32);
            write_opt(prev_out, hdr.link_blk);
            if prows > 0 {
                ptr::copy_nonoverlapping(
                    page.as_ptr().add(24 + SIFT_L0_SLAB_HDR_SIZE),
                    refs_out.cast::<u8>(),
                    prows * core::mem::size_of::<CL0HeapRef>(),
                );
            }
        }
        Ok(())
    })
}

/// Pure-Rust replacement for `sift_r3_uniq_refresh_batches_try`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_uniq_refresh_batches_try(
    index: *mut c_void,
    _heap: *mut c_void,
    part_id: u64,
    tail: u32,
    rev: bool,
    s_stamped: bool,
    s_blk: u32,
    s_pgen: u64,
    s_nrefs: u32,
    s_pused: u32,
    s_stamp: CChainStamp,
    out_blk: *mut u32,
    out_pgen: *mut u64,
    out_nrefs: *mut u32,
    out_pused: *mut u32,
    out_stamp: *mut CChainStamp,
    matched_out: *mut bool,
    skip_out: *mut bool,
    tids_out: *mut *mut CItemPointerData,
    ntids_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: initializes output flags to safe defaults.
        unsafe {
            write_opt(tids_out, ptr::null_mut());
            write_opt(ntids_out, 0);
            write_opt(skip_out, false);
            write_opt(matched_out, false);
        }
        let mut spec: *const c_void = ptr::null();
        let mut snap: *mut c_void = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: gets `&sift_f2_rel(index)->spec` and optional `GetActiveSnapshot()`.
        let st0 =
            unsafe { sift_r3_uniq_rel_spec_snap_try(index, !rev, &mut spec, &mut snap, &mut eb) };
        if st0 != SiftStatus::Ok {
            return Err(err_from_buf(st0, &eb));
        }
        let mut rb_ptr: *mut CRowBuf = ptr::null_mut();
        // SAFETY: allocates temporary `CRowBuf` via Rust `sift_r3_rowbuf_new_named`.
        let st_rb = unsafe {
            sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), &mut rb_ptr, &mut eb)
        };
        if st_rb != SiftStatus::Ok {
            return Err(err_from_buf(st_rb, &eb));
        }
        let _rb_guard = UniqRowBufGuard(rb_ptr);
        let mut from_row = 0u32;

        if rev {
            let mut tail_gen = 0u64;
            let mut tail_batches = 0u32;
            let mut tail_used = 0u32;
            let mut matched = false;
            let mut seen = HashSet::new();
            let mut blk = tail;
            while blk != INVALID_BLOCK_NO {
                if !seen.insert(blk) {
                    return Err(corrupt_err(format!(
                        "Block {blk}: cycle in the L0 slab chain of partition {}.",
                        part_id as u32
                    )));
                }
                let bg = BufGuard::read_share(index, blk)?;
                let page = bg.page();
                let pr = PageReader::open(page)?;
                let pgen = pr.opaque().generation;
                let info = inspect_slab_page(page, blk, part_id as u32, true)?;
                let nb = info.hdr.nbatches;
                let prev = info.hdr.link_blk;
                if blk == tail {
                    tail_gen = pgen;
                    tail_batches = u32::from(nb);
                    tail_used = info.used;
                }
                let mut start_b = 0u16;
                let mut off = SIFT_L0_SLAB_HDR_SIZE as u32;
                if s_stamped
                    && blk == s_blk
                    && pgen == s_pgen
                    && u32::from(nb) >= s_nrefs
                    && info.used >= s_pused
                {
                    start_b = s_nrefs as u16;
                    off = s_pused;
                    matched = true;
                }
                // SAFETY: payload begins at offset 24 of `page`.
                let pay_ptr = unsafe { page.as_ptr().add(24).cast() };
                for i in start_b..nb {
                    let mut bptr: *const c_void = ptr::null();
                    // SAFETY: validates batch offset via Rust `sift_r3_l0_page_batch_at`.
                    let rc1 = unsafe {
                        sift_r3_l0_page_batch_at(
                            index,
                            blk,
                            c_int::from(i),
                            pay_ptr,
                            info.used,
                            off,
                            &mut bptr,
                            &mut eb,
                        )
                    };
                    if rc1 != SiftStatus::Ok {
                        return Err(err_from_buf(rc1, &eb));
                    }
                    // SAFETY: decodes full batch via Rust `sift_rs_l0_decode_batch_cols`.
                    let rc2 = unsafe {
                        sift_rs_l0_decode_batch_cols(
                            index,
                            rb_ptr.cast(),
                            spec,
                            bptr.cast::<u8>(),
                            0,
                            ptr::null(),
                            &mut eb,
                        )
                    };
                    if rc2 != SiftStatus::Ok {
                        return Err(err_from_buf(rc2, &eb));
                    }
                    // SAFETY: `bptr` is validated; `bytes` field is at offset 4.
                    let bbytes = unsafe { *bptr.cast::<u8>().add(4).cast::<u32>() };
                    off = off.saturating_add(bbytes);
                }
                if matched {
                    break;
                }
                blk = prev;
            }
            // SAFETY: writes reverse-chain refresh outputs.
            unsafe {
                write_opt(matched_out, matched);
                write_opt(out_blk, tail);
                write_opt(out_pgen, tail_gen);
                write_opt(out_nrefs, tail_batches);
                write_opt(out_pused, tail_used);
            }
        } else {
            let mut fwd_stamp = CChainStamp::default();
            // SAFETY: computes forward chain stamp via Rust `sift_r3_l0_slab_stamp`.
            let rc_s = unsafe {
                sift_r3_l0_slab_stamp(index, part_id, tail, (&raw mut fwd_stamp).cast(), &mut eb)
            };
            if rc_s != SiftStatus::Ok {
                return Err(err_from_buf(rc_s, &eb));
            }
            if s_stamped
                && s_blk == tail
                && s_stamp.lsn == fwd_stamp.lsn
                && s_stamp.count == fwd_stamp.count
                && s_stamp.pages == fwd_stamp.pages
            {
                // SAFETY: marks unchanged forward slab skipped.
                unsafe { write_opt(skip_out, true) };
                return Ok(());
            }
            let _ = read_slab_rows_into(index, part_id, tail, rb_ptr.cast(), spec, snap)?;
            // SAFETY: reads `rb.n`.
            let rbn = unsafe { (*rb_ptr).n.max(0) as u32 };
            let matched = s_stamped && s_blk == tail && rbn >= s_nrefs;
            from_row = if matched { s_nrefs } else { 0 };
            // SAFETY: writes forward-chain refresh outputs.
            unsafe {
                write_opt(matched_out, matched);
                write_opt(out_blk, tail);
                write_opt(out_nrefs, rbn);
                write_opt(out_stamp, fwd_stamp);
            }
        }

        // SAFETY: reads decoded TIDs from `rb_ptr`.
        let rbn = unsafe { (*rb_ptr).n.max(0) as u32 };
        if rbn > from_row {
            let cnt = (rbn - from_row) as usize;
            let tids_p = scope_alloc(cnt * core::mem::size_of::<CItemPointerData>(), false)?
                .cast::<CItemPointerData>();
            // SAFETY: `rb.tid` holds `rbn` packed u64 TIDs; converts to `CItemPointerData`.
            unsafe {
                let src = opt_slice((*rb_ptr).tid.add(from_row as usize), cnt);
                let dst = opt_slice_mut(tids_p, cnt);
                for (d, &t) in dst.iter_mut().zip(src.iter()) {
                    let blk = (t >> 16) as u32;
                    let off = (t & 0xFFFF) as u16;
                    *d = CItemPointerData::new(blk, off);
                }
                write_opt(tids_out, tids_p);
                write_opt(ntids_out, cnt as u32);
            }
        }
        Ok(())
    })
}
