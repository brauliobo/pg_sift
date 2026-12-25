//! Live C-ABI cutover replacing `src/col/f2/del/pend.c`.

use sift_abi::pg::BLCKSZ;
pub(crate) mod stamp;
pub use self::stamp::{
    sift_pdel_idx_free, sift_pdel_idx_release, sift_pend_del_release_until, sift_r3_pdel_idx_build,
    sift_r3_pdel_idx_chain, sift_r3_pend_del_passthrough, sift_r3_pend_del_read_chain,
    sift_r3_pend_del_settleable, sift_r3_pend_del_stamp, sift_r3_pend_del_tail_suffix,
    sift_r3_pend_del_trim_settled, sift_r3_pend_del_unpair,
};

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::r3_f2_gp_ffi::del_ops_ffi::{
    CPartTailViewBuf, CPartitionEntryBuf, CPendDelPageData, INVALID_BLOCK_NUMBER,
    SIFT_PD_CHAIN_UNSETTLED, SIFT_PD_TID_MASK, SIFT_PD_TID_RUN, SIFT_PD_TID_SUCC,
    SIFT_PD_TID_UPDATED, SIFT_PEND_DEL_REV, SIFT_PEND_DEL_SETTLED, SIFT_PEND_DEL_WAIT_MASK,
    sift_r3_del_global_vis_removable_fxid, sift_r3_del_page_get_used, sift_r3_del_pd_read_page_try,
};
use crate::r3_f2_gp_ffi::delvec_ffi::{CChainStamp, fxid_follows, fxid_is_valid, xid_is_normal};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current;
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_alloc;
use crate::r3_f2_gp_ffi::{
    corrupt_err, err_from_buf, invalid_err, scope_alloc, scope_free, status_from_eb,
};

const WALK_MAX: u32 = 1_048_576;

/// C-ABI mirror of `SiftPendDelIndex` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPendDelIndex {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
    pub n: c_int,
    pub mask: u32,
    pub htab: *mut u64,
    pub _pad: [u64; 2],
    pub parent: *const CPendDelIndex,
}

/// C-ABI mirror of `SiftPendDelSnap` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPendDelSnap {
    pub head_blk: u32,
    pub tail_blk: u32,
    pub tail_next_blk: u32,
    pub _pad0: u32,
    pub tail_lsn: u64,
    pub tail_nrecs: u16,
    pub tail_held: u16,
    pub tail_wait: u16,
    pub rev: bool,
    pub _pad1: u8,
}

/// C-ABI mirror of `SiftMetaNew` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMetaNew {
    pub blk: u32,
    pub _pad: u32,
    pub gen_id: u64,
}

const _: () = assert!(core::mem::size_of::<CPendDelIndex>() == 64);
const _: () = assert!(core::mem::size_of::<CPendDelSnap>() == 32);
const _: () = assert!(core::mem::size_of::<CMetaNew>() == 16);

#[inline]
pub(crate) unsafe fn sift_r3_pend_page_lsn(page: *const u8) -> u64 {
    // SAFETY: `page` points to an 8 KiB page buffer.
    sift_f2_l0::l0_wire::slab_page_lsn(unsafe { &*page.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>() })
}

pub use crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::{
    sift_r3_pend_can_place_try, sift_r3_pend_clear_prev_try, sift_r3_pend_count_read,
    sift_r3_pend_global_vis_removable_xid, sift_r3_pend_meta_new_try,
    sift_r3_pend_meta_release_try, sift_r3_pend_release_until_quiet, sift_r3_pend_wal_conflict_try,
};

#[inline]
pub(crate) fn tid_block_bit(tid: u64) -> u64 {
    let blk = tid >> 16;
    let h = blk.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58;
    1u64 << (h & 63)
}

#[inline]
fn pd_held(page: *const u8) -> usize {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let used = unsafe { sift_r3_del_page_get_used(page) } as usize;
    used.saturating_sub(core::mem::size_of::<CPendDelPageData>())
        / core::mem::size_of::<CPendDelRec>()
}

fn pd_decode(page: *const u8, out: &mut [CPendDelRec]) -> Option<usize> {
    let hdr_sz = core::mem::size_of::<CPendDelPageData>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let input = unsafe { page.add(24 + hdr_sz).cast::<CPendDelRec>() };
    let held = pd_held(page);
    let cap = out.len();
    let mut n = 0usize;
    let mut i = 0usize;
    while i < held {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cur = unsafe { *input.add(i) };
        if (cur.tid & SIFT_PD_TID_RUN) == 0 {
            if n == cap {
                return None;
            }
            out[n] = cur;
            n += 1;
            i += 1;
            continue;
        }
        if i + 1 == held {
            return None;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let next = unsafe { *input.add(i + 1) };
        if (next.xmax as usize) > (cap - n) / 2 {
            return None;
        }
        let base_tid = cur.tid & !SIFT_PD_TID_RUN;
        for k in 0..next.xmax as u64 {
            out[n] = CPendDelRec {
                tid: base_tid.wrapping_add(k),
                xmax: cur.xmax,
                cmax: cur.cmax,
            };
            out[n + 1] = CPendDelRec {
                tid: next.tid.wrapping_add(k),
                xmax: 0,
                cmax: 0,
            };
            n += 2;
        }
        i += 2;
    }
    Some(n)
}

fn alloc_huge(bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cx = unsafe { sift_r3_mcxt_current() };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let p = unsafe { sift_r3_rb_alloc(cx, bytes.max(1), zero, true, &mut eb) };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

#[inline]
fn pair_kept(recs: *const CPendDelRec, i: usize, n: usize) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let r = unsafe { *recs.add(i) };
    (r.tid & SIFT_PD_TID_UPDATED) != 0
        && i + 1 < n
        && xid_is_normal(r.xmax)
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        && !unsafe { sift_r3_pend_global_vis_removable_xid(r.xmax) }
}

pub(crate) fn pdel_idx_build_impl(
    tids: *const u64,
    n: c_int,
) -> Result<*mut CPendDelIndex, SiftError> {
    let px = scope_alloc(core::mem::size_of::<CPendDelIndex>(), true)?.cast::<CPendDelIndex>();
    let slots = ((n.max(0) as usize) * 2).max(16).next_power_of_two();
    let htab = alloc_huge(slots * 8, true)?.cast::<u64>();
    let mask = (slots - 1) as u32;
    let mut tid_min = u64::MAX;
    let mut tid_max = 0u64;
    let mut blk_bloom = 0u64;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let tid = unsafe { *tids.add(i) };
        let mut slot = ((tid.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as u32) & mask;
        tid_min = tid_min.min(tid);
        tid_max = tid_max.max(tid);
        blk_bloom |= tid_block_bit(tid);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        while unsafe { *htab.add(slot as usize) } != 0 && unsafe { *htab.add(slot as usize) } != tid
        {
            slot = (slot + 1) & mask;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *htab.add(slot as usize) = tid };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        (*px).n = n;
        (*px).mask = mask;
        (*px).htab = htab;
        (*px).tid_min = tid_min;
        (*px).tid_max = tid_max;
        (*px).blk_bloom = blk_bloom;
    }
    Ok(px)
}

pub(crate) fn read_chain_impl(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    settled: *mut u32,
    n_out: *mut c_int,
    pages_out: *mut *mut u32,
    npages_out: *mut c_int,
    snap: *mut CPendDelSnap,
    single_page: bool,
) -> Result<*mut CPendDelRec, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_pend_count_read() };
    if !settled.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *settled = INVALID_BLOCK_NUMBER };
    }
    if !snap.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *snap = CPendDelSnap {
                head_blk: head,
                tail_blk: INVALID_BLOCK_NUMBER,
                tail_next_blk: INVALID_BLOCK_NUMBER,
                ..Default::default()
            };
        }
    }
    let mut blks: Vec<u32> = Vec::with_capacity(8);
    let mut chunks: Vec<Vec<CPendDelRec>> = Vec::with_capacity(8);
    let mut total: i64 = 0;
    let mut rev = false;
    let mut blk = head;
    let mut page_buf = [0u8; BLCKSZ];
    let mut steps = 0u32;

    while blk != INVALID_BLOCK_NUMBER {
        let pd = read_pd_chain_page(rel, blk, part_id as u32, &mut steps, &mut page_buf)?;
        if !settled.is_null() && (pd.flags & SIFT_PEND_DEL_SETTLED) != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *settled = blk };
            break;
        }
        if blks.is_empty() {
            rev = (pd.flags & SIFT_PEND_DEL_REV) != 0;
        }
        if !snap.is_null() && (blks.is_empty() || !rev) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                (*snap).tail_blk = blk;
                (*snap).tail_next_blk = pd.next_or_prev_blk;
                (*snap).tail_lsn = sift_r3_pend_page_lsn(page_buf.as_ptr());
                (*snap).tail_nrecs = pd.nrecs;
                (*snap).tail_held = pd_held(page_buf.as_ptr()) as u16;
                (*snap).tail_wait = pd.flags & SIFT_PEND_DEL_WAIT_MASK;
                (*snap).rev = rev;
            }
        }
        let nr = pd.nrecs as usize;
        let mut decoded = vec![
            CPendDelRec {
                tid: 0,
                xmax: 0,
                cmax: 0
            };
            nr
        ];
        if pd_decode(page_buf.as_ptr(), &mut decoded) != Some(nr) {
            return Err(corrupt_err(format!(
                "Block {blk}: the pending deletes of partition {} are damaged.",
                part_id as u32
            )));
        }
        blks.push(blk);
        chunks.push(decoded);
        total += nr as i64;
        if total > c_int::MAX as i64 {
            return Err(invalid_err(format!(
                "the pending deletes of partition {} hold more than {} records",
                part_id as u32,
                c_int::MAX
            )));
        }
        blk = if single_page {
            INVALID_BLOCK_NUMBER
        } else {
            pd.next_or_prev_blk
        };
    }

    let out = alloc_huge(
        (total.max(1) as usize) * core::mem::size_of::<CPendDelRec>(),
        false,
    )?
    .cast::<CPendDelRec>();
    let np = blks.len();
    let mut pos = 0usize;
    for i in 0..np {
        let at = if rev { np - 1 - i } else { i };
        let ch = &chunks[at];
        if !ch.is_empty() {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(ch.as_ptr(), out.add(pos), ch.len()) };
            pos += ch.len();
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *n_out = pos as c_int };
    if rev {
        blks.reverse();
    }
    if !pages_out.is_null() {
        let pbuf = scope_alloc(blks.len().max(1) * 4, false)?.cast::<u32>();
        if !blks.is_empty() {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(blks.as_ptr(), pbuf, blks.len()) };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *pages_out = pbuf };
    }
    if !npages_out.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *npages_out = np as c_int };
    }
    Ok(out)
}

pub(crate) fn read_pd_chain_page(
    rel: *mut c_void,
    blk: u32,
    part_id: u32,
    steps: &mut u32,
    page_buf: &mut [u8; BLCKSZ],
) -> Result<CPendDelPageData, SiftError> {
    *steps += 1;
    if *steps > WALK_MAX {
        return Err(corrupt_err("the pending deletes chain loops".to_string()));
    }
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_host_check_interrupts(eb) }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { sift_r3_del_pd_read_page_try(rel, blk, part_id, page_buf.as_mut_ptr(), eb) }
    })?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    Ok(unsafe { *page_buf.as_ptr().add(24).cast::<CPendDelPageData>() })
}

pub(crate) fn trim_settled_impl(
    rel: *mut c_void,
    part_id: u32,
    head: u32,
    released: *mut *mut u32,
    nreleased: *mut c_int,
) -> Result<u32, SiftError> {
    let mut blocks: Vec<u32> = Vec::with_capacity(8);
    let mut keep = 0usize;
    let mut removed = 0u64;
    let mut blk = head;
    let mut page_buf = [0u8; BLCKSZ];
    let mut steps = 0u32;

    while blk != INVALID_BLOCK_NUMBER {
        let pd = read_pd_chain_page(rel, blk, part_id, &mut steps, &mut page_buf)?;
        blocks.push(blk);
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_r3_del_global_vis_removable_fxid(pd.max_xid) } {
            keep = blocks.len();
            removed = 0;
        } else if fxid_follows(pd.max_xid, removed) {
            removed = pd.max_xid;
        }
        blk = pd.next_or_prev_blk;
    }
    let n = blocks.len();
    if keep == n {
        return Ok(head);
    }
    let nrel = n - keep;
    let rel_buf = scope_alloc(nrel.max(1) * 4, false)?.cast::<u32>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(blocks.as_ptr().add(keep), rel_buf, nrel);
        *released = rel_buf;
        *nreleased = nrel as c_int;
    }
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pend_wal_conflict_try(rel, removed, eb) }
    })?;
    if keep == 0 {
        return Ok(INVALID_BLOCK_NUMBER);
    }
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pend_clear_prev_try(rel, part_id, blocks[keep - 1], eb) }
    })?;
    Ok(head)
}
