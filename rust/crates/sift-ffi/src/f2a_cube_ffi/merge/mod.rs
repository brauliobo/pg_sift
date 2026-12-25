//! Live Rust replacement for `src/col/f2/cube/merge.c`.
//!
//! Disjoint-granule scope summary merger (`sift_scope_merge`,
//! `sift_scope_merge_with`, `sift_scope_merge_key_range`) with sequential read
//! windows for stream-backed metadata sections.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SMETA_DICT64, SIFT_SMETA_EM_DAY_MASKS,
    SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_L0_OFF64, SIFT_SMETA_L1_OFF64, SIFT_SMETA_LIST_CUBE,
    SIFT_SMETA_NATIVE_V3, SIFT_SMETA_OFF64, SIFT_SMETA_PART_ALIGNED, SIFT_SMETA_TOPK_WIDE,
    SIFT_TOPK_COMPACT_GRANS, SiftEmitC, SiftJoinSrcC, SiftPartContribWriterC, SiftScopeExclFooterC,
    SiftScopeExclKeyC, SiftScopeGranRefC, SiftScopeL0SliceEntryC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeMergeJobC, SiftScopeMetaC, SiftScopePoolBudgetC, SiftScopePoolC,
    SiftScopeSectionC, SiftScopeWriteC, StringInfoDataC, sift_f2a_allocset_exact_create,
    sift_f2a_bytes_read, sift_f2a_mcxt_delete_release, sift_f2a_mcxt_mem_allocated,
    sift_f2a_mcxt_reset, sift_f2a_mcxt_switch, sift_f2a_merge_call_keys_fn,
    sift_f2a_merge_call_months_fn, sift_f2a_merge_entries_cb, sift_f2a_merge_sec_win_cb,
    sift_f2a_merge_sliced_ref_cb, sift_f2a_merge_spec_info, sift_f2a_merge_win_excl_cb,
    sift_f2a_merge_win_l1_cb, sift_f2a_part_source_info, sift_f2a_phase_visit_merge,
    sift_f2a_progress_build_count, sift_f2a_scope_ring_depth, sift_f2a_scope_write_flat_fn,
    sift_f2a_sec_call_read, sift_f2a_slc_merge, sift_f2a_src_map_gidx,
    sift_f2a_topk_read_blocks_fn,
};
use crate::f2a_cube_ffi::emit::{sift_emit_parts, sift_rs_f2a_scope_stream_range};
use crate::f2a_cube_ffi::emit_stream::{
    SiftEmitStreamState, sift_emit_stream_abort, sift_emit_stream_set_budget,
    sift_emit_stream_set_peak, sift_emit_stream_share_room, sift_rs_f2a_emit_stream_begin,
    sift_rs_f2a_emit_stream_finish,
};
use crate::f2a_cube_ffi::ent_month_read::{sift_rs_f2a_em_merge_sections, sift_rs_f2a_em_nentries};
use crate::f2a_cube_ffi::join::{sift_rs_f2a_join_key_stream, sift_rs_f2a_join_rec_copy_stream};
use crate::f2a_cube_ffi::join_coal::sift_rs_f2a_join_key_has_coalescible;
use crate::f2a_cube_ffi::mpost_read::sift_rs_f2a_mpost_merge_sources;
use crate::f2a_cube_ffi::pairmap::spm_key_of_res;
use crate::f2a_cube_ffi::part_contrib::{
    sift_rs_f2a_pcontrib_merge_sources, sift_rs_f2a_pcw_close,
};
use crate::f2a_cube_ffi::pool::{
    sift_rs_f2a_scope_sections_equal, sift_rs_f2a_scpool_init, sift_scpool_attach_budget,
    sift_scpool_close, sift_scpool_close_unwind, sift_scpool_section,
};
use crate::f2a_cube_ffi::{palloc, pfree, set_err, set_err_hint};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod serial;

pub use serial::{
    sift_rs_f2a_merge_keys_serial, sift_rs_f2a_scope_merge_key_range, sift_rs_f2a_scope_merge_with,
};

const LAYOUT_FLAGS: u32 = SIFT_SMETA_TOPK_WIDE
    | SIFT_SMETA_OFF64
    | SIFT_SMETA_L0_OFF64
    | SIFT_SMETA_L1_OFF64
    | SIFT_SMETA_DICT64
    | SIFT_SMETA_ENTITY_MONTH
    | SIFT_SMETA_EM_DAY_MASKS
    | SIFT_SMETA_PART_ALIGNED
    | SIFT_SMETA_NATIVE_V3
    | SIFT_SMETA_LIST_CUBE;

const MERGE_SEC_WIN_BYTES: u64 = 16 * 1024;
const MERGE_SEC_WIN_SLACK: u64 = 2 * 1024;
const SIFT_ENT_MONTH_MIN_ROWS: u64 = 64;

#[inline]
pub(crate) unsafe fn scope_root_at(
    m: *const SiftScopeMetaC,
    idx: u32,
    out: &mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    let rsz = size_of::<SiftScopeL2RootC>() as u64;
    if !mr.roots.is_null() {
        // SAFETY: `idx < mr.hdr.nkeys`.
        *out = unsafe { *mr.roots.add(idx as usize) };
        return SiftStatus::Ok;
    }
    // SAFETY: reads root descriptor from `mr.l2`.
    unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(&mr.l2).cast::<c_void>(),
            mr.roots_off + u64::from(idx) * rsz,
            rsz,
            ptr::from_mut(out).cast::<c_void>(),
            err,
        )
    }
}

#[inline]
unsafe fn merge_sample_peak(job: &SiftScopeMergeJobC, root_cx: *mut HostMemCtx) {
    if !job.peak_bytes.is_null() {
        // SAFETY: queries allocated bytes in `root_cx`.
        let cur = unsafe { sift_f2a_mcxt_mem_allocated(root_cx, true) } as u64;
        // SAFETY: updates `*job.peak_bytes`.
        unsafe {
            if cur > *job.peak_bytes {
                *job.peak_bytes = cur;
            }
        }
    }
}

struct MergeL0 {
    job: *const SiftScopeMergeJobC,
    n: u32,
    source: u32,
    first: u32,
    cur_off: u64,
}

/// Callback invoked by `SiftScopeSection.read` for merged L0 slice entries.
///
/// # Safety
/// `arg` and `dst` (for `len` bytes) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_merge_entries_read(
    arg: *mut c_void,
    off: u64,
    mut len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `l0`.
    let l0 = unsafe {
        sift_f2a_phase_visit_merge(0);
        &mut *arg.cast::<MergeL0>()
    };
    let esz = size_of::<SiftScopeL0SliceEntryC>() as u64;
    let mut pos = (off / esz) as u32;
    let mut e = dst.cast::<SiftScopeL0SliceEntryC>();
    if pos == 0 {
        l0.source = 0;
        l0.first = 0;
        l0.cur_off = 0;
    }
    // SAFETY: `l0.job` is valid.
    let job = unsafe { &*l0.job };
    while len > 0 {
        // SAFETY: `l0.source < job.nsrc`.
        let src = unsafe { &*job.src.add(l0.source as usize) };
        // SAFETY: `src.meta` is valid.
        let m = unsafe { &*src.meta };
        let i = pos - l0.first;
        let take = ((len / esz) as u32).min(m.hdr.nl0_slices - i);
        if take == 0 {
            l0.first = pos;
            l0.source += 1;
            continue;
        }
        // SAFETY: reads `take` entries from `m.l0`.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(&m.l0).cast::<c_void>(),
                m.slices_off + u64::from(i) * esz,
                u64::from(take) * esz,
                e.cast::<c_void>(),
                err,
            )
        });
        for j in 0..take {
            // SAFETY: `j < take`.
            let ej = unsafe { &mut *e.add(j as usize) };
            if ej.cube_len > 0 {
                ej.cube_off = l0.cur_off as u32;
                l0.cur_off += u64::from(ej.cube_len);
            } else {
                ej.cube_off = 0;
            }
            // SAFETY: maps granule index.
            ej.global_granule_idx = unsafe {
                sift_f2a_src_map_gidx(
                    src.part_gidx_map.cast::<u32>(),
                    src.npart_gidx_map,
                    src.gidx_shift,
                    ej.global_granule_idx,
                )
            };
        }
        pos += take;
        // SAFETY: advances `e` by `take`.
        e = unsafe { e.add(take as usize) };
        len -= u64::from(take) * esz;
        if i + take == m.hdr.nl0_slices {
            l0.first = pos;
            l0.source += 1;
        }
    }
    SiftStatus::Ok
}

unsafe fn merge_slices(
    job: &SiftScopeMergeJobC,
    out: *mut SiftScopeWriteC,
    base: &mut [u32],
    l0: &mut MergeL0,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_merge(1) };
    l0.job = job;
    let esz = size_of::<SiftScopeL0SliceEntryC>() as u64;
    for (s, base_s) in base.iter_mut().enumerate().take(job.nsrc as usize) {
        // SAFETY: `s < job.nsrc`.
        let m = unsafe { &*(*job.src.add(s)).meta };
        let total = u64::from(l0.n) + u64::from(m.hdr.nl0_slices);
        if total >= u64::from(SIFT_SCOPE_INLINE_SCAN) {
            let msg = format!("scope summary has {total} level-0 slices");
            return set_err_hint(
                err,
                SiftStatus::ErrLimit,
                &msg,
                "Use fewer keys per member or cluster the scope.",
            );
        }
        *base_s = l0.n;
        l0.n = total as u32;
        let mut start = 0u64;
        let mut bytes = 0u64;
        let mut pos = 0u32;
        while pos < m.hdr.nl0_slices {
            let mut batch = [SiftScopeL0SliceEntryC::default(); 64];
            let mut hi = [0u32; 64];
            let take = 64u32.min(m.hdr.nl0_slices - pos);
            // SAFETY: checks interrupts.
            crate::try_status!(unsafe { sift_host_check_interrupts(err) });
            // SAFETY: reads batch of L0 slice entries.
            crate::try_status!(unsafe {
                sift_f2a_bytes_read(
                    ptr::from_ref(&m.l0).cast::<c_void>(),
                    m.slices_off + u64::from(pos) * esz,
                    u64::from(take) * esz,
                    batch.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            });
            if m.l0_off64 {
                let hi_off = m.slices_off + u64::from(m.hdr.nl0_slices) * esz;
                // SAFETY: reads high 32-bit offsets.
                crate::try_status!(unsafe {
                    sift_f2a_bytes_read(
                        ptr::from_ref(&m.l0).cast::<c_void>(),
                        hi_off + u64::from(pos) * 4,
                        u64::from(take) * 4,
                        hi.as_mut_ptr().cast::<c_void>(),
                        err,
                    )
                });
            }
            for j in 0..(take as usize) {
                let off = if m.l0_off64 {
                    (u64::from(hi[j]) << 32) | u64::from(batch[j].cube_off)
                } else {
                    u64::from(batch[j].cube_off)
                };
                if batch[j].cube_len == 0 {
                    continue;
                }
                if off != start + bytes {
                    crate::try_status!(stream_l0_run(out, m, start, bytes, err));
                    start = off;
                    bytes = 0;
                }
                bytes += u64::from(batch[j].cube_len);
            }
            pos += take;
        }
        crate::try_status!(stream_l0_run(out, m, start, bytes, err));
    }
    SiftStatus::Ok
}

fn stream_l0_run(
    out: *mut SiftScopeWriteC,
    m: &SiftScopeMetaC,
    start: u64,
    bytes: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if bytes == 0 {
        return SiftStatus::Ok;
    }
    if start + bytes > m.slices_off {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope merge: level-0 pool extends into its directory",
        );
    }
    // SAFETY: streams contiguous L0 slice range.
    unsafe { sift_rs_f2a_scope_stream_range(out, &m.l0, start, bytes, err) }
}

/// Callback invoked by `sift_join_rec_copy_stream` to rebase impure slice IDs.
///
/// # Safety
/// `arg` must point to a `u32` slice base.
pub unsafe extern "C" fn sift_rs_f2a_merge_sliced_ref(
    arg: *mut c_void,
    mut rf: SiftScopeGranRefC,
) -> SiftScopeGranRefC {
    if rf.slice_id < SIFT_SCOPE_INLINE_SCAN {
        // SAFETY: `arg` points to `u32` slice base.
        rf.slice_id += unsafe { *arg.cast::<u32>() };
    }
    rf
}

unsafe fn find_first_root_ge(
    m: *const SiftScopeMetaC,
    target: i64,
    pos_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let nkeys = unsafe { (*m).hdr.nkeys };
    let mut rbuf = SiftScopeL2RootC::default();
    let lo = match crate::f2a_cube_ffi::lower_bound_u32(nkeys, |mid| {
        // SAFETY: reads root `mid`.
        let st = unsafe { scope_root_at(m, mid, &mut rbuf, err) };
        if st.is_ok() {
            Ok(rbuf.scope_key < target)
        } else {
            Err(st)
        }
    }) {
        Ok(v) => v,
        Err(st) => return st,
    };
    *pos_out = lo;
    SiftStatus::Ok
}

/* ---- Sequential read windows for stream-backed sections ---- */

struct MergeSecWin {
    orig: SiftScopeSectionC,
    min_off: u64,
    max_end: u64,
    win_off: u64,
    win_len: u32,
    buf: Vec<u8>,
}

impl MergeSecWin {
    fn empty() -> Self {
        Self {
            orig: crate::f2a_cube_ffi::empty_section(),
            min_off: 0,
            max_end: 0,
            win_off: 0,
            win_len: 0,
            buf: Vec::new(),
        }
    }

    fn init(&mut self, s: &SiftScopeSectionC, rel_min: u64, rel_end: u64) {
        self.orig = *s;
        self.min_off = s.off + rel_min;
        self.max_end = s.off + rel_end.min(s.len);
        self.win_off = 0;
        self.win_len = 0;
        self.buf.clear();
    }
}

struct MergeSrcWin {
    l2: MergeSecWin,
    l1_nodes: MergeSecWin,
    l1_hi: MergeSecWin,
    topk: MergeSecWin,
    monthmap: MergeSecWin,
    excl_keys: MergeSecWin,
    excl_ft: SiftScopeExclFooterC,
    excl_ft_abs: u64,
    has_excl_ft: bool,
    nodes_abs: u64,
    hi_abs: u64,
    has_l1_hi: bool,
}

impl MergeSrcWin {
    fn new() -> Self {
        Self {
            l2: MergeSecWin::empty(),
            l1_nodes: MergeSecWin::empty(),
            l1_hi: MergeSecWin::empty(),
            topk: MergeSecWin::empty(),
            monthmap: MergeSecWin::empty(),
            excl_keys: MergeSecWin::empty(),
            excl_ft: SiftScopeExclFooterC::default(),
            excl_ft_abs: 0,
            has_excl_ft: false,
            nodes_abs: 0,
            hi_abs: 0,
            has_l1_hi: false,
        }
    }
}

/// Callback invoked by `SiftScopeSection.read` for `MergeSecWin`.
///
/// # Safety
/// `arg` and `dst` (for `len` bytes) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_merge_sec_win_read(
    arg: *mut c_void,
    abs_off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows window.
    let w = unsafe {
        sift_f2a_phase_visit_merge(2);
        &mut *arg.cast::<MergeSecWin>()
    };
    if len == 0 {
        return SiftStatus::Ok;
    }
    if abs_off < w.min_off
        || abs_off >= w.max_end
        || len > w.max_end - abs_off
        || len > MERGE_SEC_WIN_BYTES
    {
        // SAFETY: passes through to original section reader.
        return unsafe { sift_f2a_sec_call_read(&w.orig, abs_off, len, dst, err) };
    }
    if !w.buf.is_empty()
        && abs_off >= w.win_off
        && abs_off - w.win_off <= u64::from(w.win_len)
        && len <= u64::from(w.win_len) - (abs_off - w.win_off)
    {
        let start = (abs_off - w.win_off) as usize;
        // SAFETY: copies cached window slice.
        unsafe {
            ptr::copy_nonoverlapping(w.buf.as_ptr().add(start), dst.cast::<u8>(), len as usize);
        }
        return SiftStatus::Ok;
    }
    if w.buf.is_empty() {
        w.buf.resize(MERGE_SEC_WIN_BYTES as usize, 0);
    }
    let mut new_off = abs_off;
    if w.win_len > 0 && abs_off >= w.win_off && abs_off - w.win_off < u64::from(w.win_len) {
        let slack = (abs_off - w.min_off).min(MERGE_SEC_WIN_SLACK.min(MERGE_SEC_WIN_BYTES - len));
        new_off = abs_off - slack;
    }
    w.win_off = new_off;
    w.win_len = MERGE_SEC_WIN_BYTES.min(w.max_end - new_off) as u32;
    // SAFETY: refills window buffer from original section reader.
    let st = unsafe {
        sift_f2a_sec_call_read(
            &w.orig,
            w.win_off,
            u64::from(w.win_len),
            w.buf.as_mut_ptr().cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        w.win_len = 0;
        return st;
    }
    let start = (abs_off - w.win_off) as usize;
    // SAFETY: copies requested slice from refilled buffer.
    unsafe {
        ptr::copy_nonoverlapping(w.buf.as_ptr().add(start), dst.cast::<u8>(), len as usize);
    }
    SiftStatus::Ok
}

/// Callback invoked by `SiftScopeSection.read` for windowed L1 section.
///
/// # Safety
/// `arg` and `dst` (for `len` bytes) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_merge_win_l1_read(
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `sw`.
    let sw = unsafe {
        sift_f2a_phase_visit_merge(3);
        &mut *arg.cast::<MergeSrcWin>()
    };
    if off < sw.nodes_abs {
        // SAFETY: reads payload bytes directly via original reader.
        unsafe { sift_f2a_sec_call_read(&sw.l1_nodes.orig, off, len, dst, err) }
    } else if !sw.has_l1_hi || off < sw.hi_abs {
        // SAFETY: reads L1 node descriptor through window.
        unsafe {
            sift_rs_f2a_merge_sec_win_read(
                ptr::from_mut(&mut sw.l1_nodes).cast::<c_void>(),
                off,
                len,
                dst,
                err,
            )
        }
    } else {
        // SAFETY: reads L1 high-offset through window.
        unsafe {
            sift_rs_f2a_merge_sec_win_read(
                ptr::from_mut(&mut sw.l1_hi).cast::<c_void>(),
                off,
                len,
                dst,
                err,
            )
        }
    }
}

/// Callback invoked by `SiftScopeSection.read` for windowed EXCL section.
///
/// # Safety
/// `arg` and `dst` (for `len` bytes) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_merge_win_excl_read(
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `sw`.
    let sw = unsafe {
        sift_f2a_phase_visit_merge(4);
        &mut *arg.cast::<MergeSrcWin>()
    };
    let fsz = size_of::<SiftScopeExclFooterC>() as u64;
    if !sw.has_excl_ft && off == sw.excl_ft_abs && len == fsz {
        // SAFETY: reads excl footer once.
        crate::try_status!(unsafe {
            sift_f2a_sec_call_read(
                &sw.excl_keys.orig,
                off,
                len,
                ptr::from_mut(&mut sw.excl_ft).cast::<c_void>(),
                err,
            )
        });
        let kbytes = u64::from(sw.excl_ft.nkeys) * (size_of::<SiftScopeExclKeyC>() as u64);
        if sw.excl_ft.keys_off <= sw.excl_keys.orig.len
            && kbytes <= sw.excl_keys.orig.len - sw.excl_ft.keys_off
        {
            sw.excl_keys.min_off = sw.excl_keys.orig.off + sw.excl_ft.keys_off;
            sw.excl_keys.max_end = sw.excl_keys.min_off + kbytes;
        }
        sw.has_excl_ft = true;
        // SAFETY: copies cached footer to `dst`.
        unsafe {
            ptr::copy_nonoverlapping(
                ptr::from_ref(&sw.excl_ft).cast::<u8>(),
                dst.cast::<u8>(),
                fsz as usize,
            );
        }
        return SiftStatus::Ok;
    }
    if sw.has_excl_ft && off == sw.excl_ft_abs && len == fsz {
        // SAFETY: returns cached footer.
        unsafe {
            ptr::copy_nonoverlapping(
                ptr::from_ref(&sw.excl_ft).cast::<u8>(),
                dst.cast::<u8>(),
                fsz as usize,
            );
        }
        return SiftStatus::Ok;
    }
    // SAFETY: reads excl keys through window.
    unsafe {
        sift_rs_f2a_merge_sec_win_read(
            ptr::from_mut(&mut sw.excl_keys).cast::<c_void>(),
            off,
            len,
            dst,
            err,
        )
    }
}

unsafe fn merge_win_setup(m: &mut SiftScopeMetaC, sw: *mut MergeSrcWin) {
    // SAFETY: `sw` is valid and pinned in `Vec`.
    let swr = unsafe { &mut *sw };
    // SAFETY: gets C callback addresses.
    let (sec_cb, l1_cb, excl_cb, topk_blk_fn) = unsafe {
        (
            sift_f2a_merge_sec_win_cb(),
            sift_f2a_merge_win_l1_cb(),
            sift_f2a_merge_win_excl_cb(),
            sift_f2a_topk_read_blocks_fn(),
        )
    };
    if m.l2.p.is_null() && !m.l2.read.is_null() && m.hdr.nkeys > 0 {
        let end = m.roots_off + u64::from(m.hdr.nkeys) * (size_of::<SiftScopeL2RootC>() as u64);
        swr.l2.init(&m.l2, m.roots_off, end);
        m.l2.read = sec_cb;
        m.l2.arg = ptr::from_mut(&mut swr.l2).cast::<c_void>();
    }
    if m.l1.p.is_null() && !m.l1.read.is_null() && m.hdr.nl1_nodes > 0 {
        let hi_off =
            m.nodes_off + u64::from(m.hdr.nl1_nodes) * (size_of::<SiftScopeL1NodeC>() as u64);
        let hi_end = if m.l1_off64 {
            hi_off + u64::from(m.hdr.nl1_nodes) * 4
        } else {
            hi_off
        };
        swr.nodes_abs = m.l1.off + m.nodes_off;
        swr.hi_abs = m.l1.off + hi_off;
        swr.has_l1_hi = m.l1_off64;
        swr.l1_nodes.init(&m.l1, m.nodes_off, hi_off);
        if m.l1_off64 {
            swr.l1_hi.init(&m.l1, hi_off, hi_end);
        }
        m.l1.read = l1_cb;
        m.l1.arg = sw.cast::<c_void>();
    }
    if m.topk.p.is_null() && !m.topk.read.is_null() && m.topk.read != topk_blk_fn && m.topk.len > 0
    {
        swr.topk.init(&m.topk, 0, m.topk.len);
        m.topk.read = sec_cb;
        m.topk.arg = ptr::from_mut(&mut swr.topk).cast::<c_void>();
    }
    if m.monthmap.p.is_null() && !m.monthmap.read.is_null() && m.monthmap.len > 0 {
        swr.monthmap.init(&m.monthmap, 0, m.monthmap.len);
        m.monthmap.read = sec_cb;
        m.monthmap.arg = ptr::from_mut(&mut swr.monthmap).cast::<c_void>();
    }
    if m.excl.p.is_null()
        && !m.excl.read.is_null()
        && m.excl.len >= (size_of::<SiftScopeExclFooterC>() as u64)
    {
        swr.excl_keys.init(&m.excl, m.excl.len, m.excl.len);
        swr.excl_ft_abs = m.excl.off + m.excl.len - (size_of::<SiftScopeExclFooterC>() as u64);
        m.excl.read = excl_cb;
        m.excl.arg = sw.cast::<c_void>();
    }
}
