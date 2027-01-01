use crate::cube::abi::Section;
use crate::cube::abi::{SectionRead, SiftScopeMergeSrcC, record_bytes};
use crate::cube::object::root_at;
use crate::cube::out::ScopeOut;
use crate::cube::ring_io::blocks::topk_blocks;
use crate::f2::cube::abi::{
    SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SMETA_DICT64, SIFT_SMETA_EM_DAY_MASKS,
    SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_L0_OFF64, SIFT_SMETA_L1_OFF64, SIFT_SMETA_LIST_CUBE,
    SIFT_SMETA_MEMBER_LIST_CUBE, SIFT_SMETA_NATIVE_V3, SIFT_SMETA_OFF64, SIFT_SMETA_PART_ALIGNED, SIFT_SMETA_TOPK_WIDE,
    SIFT_TOPK_COMPACT_GRANS, SiftEmitC, SiftJoinSrcC, SiftPartContribWriterC, SiftScopeExclFooterC, SiftScopeExclKeyC,
    SiftScopeGranRefC, SiftScopeL0SliceEntryC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMergeJobC, SiftScopeMetaC,
    SiftScopePoolC, SiftScopeSectionC, sift_f2a_allocset_exact_create, sift_f2a_mcxt_delete_release,
    sift_f2a_mcxt_mem_allocated, sift_f2a_mcxt_reset, sift_f2a_merge_spec_info, sift_f2a_part_source_info,
    sift_f2a_phase_visit_merge, sift_f2a_progress_build_count, sift_f2a_scope_ring_depth, sift_f2a_src_map_gidx,
};
use crate::f2::cube::emit::{sift_emit_parts, sift_rs_f2a_scope_stream_range};
use crate::f2::cube::emit_stream::{
    SiftEmitStreamState, sift_emit_stream_abort, sift_emit_stream_set_budget, sift_emit_stream_set_peak,
    sift_emit_stream_share_room, sift_rs_f2a_emit_stream_begin, sift_rs_f2a_emit_stream_finish,
};
use crate::f2::cube::ent_month_read::{EmMerge, em_merge_sections, em_read_header};
use crate::f2::cube::join::{sift_rs_f2a_join_key_stream, sift_rs_f2a_join_rec_copy_stream};
use crate::f2::cube::join_coal::sift_rs_f2a_join_key_has_coalescible;
use crate::f2::cube::mpost_read::sift_rs_f2a_mpost_merge_sources;
use crate::f2::cube::pairmap::spm_key_of_res;
use crate::f2::cube::part_contrib::{sift_rs_f2a_pcontrib_merge_sources, sift_rs_f2a_pcw_close};
use crate::f2::cube::pool::{
    sift_rs_f2a_scope_sections_equal, sift_rs_f2a_scpool_init, sift_scpool_attach_budget, sift_scpool_close,
    sift_scpool_section,
};
use crate::host::sift_host_current_mcxt;
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_host::SiftError;
pub(crate) mod serial;
pub(crate) use serial::{
    MergeKeyPass, sift_rs_f2a_merge_keys_serial, sift_rs_f2a_scope_merge_key_range, sift_rs_f2a_scope_merge_with,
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
    | SIFT_SMETA_LIST_CUBE
    | SIFT_SMETA_MEMBER_LIST_CUBE;
const MERGE_SEC_WIN_BYTES: u64 = 16 * 1024;
const MERGE_SEC_WIN_SLACK: u64 = 2 * 1024;
use crate::f2::cube::common::em_min_rows;
#[inline]
unsafe fn merge_sample_peak(job: &SiftScopeMergeJobC, root_cx: *mut HostMemCtx) {
    unsafe {
        if !job.peak_bytes.is_null() {
            let cur = sift_f2a_mcxt_mem_allocated(root_cx, true) as u64;
            if cur > *job.peak_bytes {
                *job.peak_bytes = cur;
            }
        }
    }
}
/// The level-0 entries of the merged object: those of every source, with offsets into the merged pool.
struct MergeL0<'a> {
    src: &'a [SiftScopeMergeSrcC],
    source: usize,
    first: u32,
    cur_off: u64,
}
impl SectionRead for MergeL0<'_> {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        const ENTRY: usize = size_of::<SiftScopeL0SliceEntryC>();
        sift_f2a_phase_visit_merge(0);
        let mut pos = (off / ENTRY as u64) as u32;
        if pos == 0 {
            (self.source, self.first, self.cur_off) = (0, 0, 0);
        }
        let mut dst = dst;
        let mut batch = [SiftScopeL0SliceEntryC::default(); 64];
        while !dst.is_empty() {
            let src = &self.src[self.source];
            let m = unsafe { &*src.meta };
            let i = pos - self.first;
            let take = (dst.len() / ENTRY).min(batch.len()).min((m.hdr.nl0_slices - i) as usize);
            if take == 0 {
                self.first = pos;
                self.source += 1;
                continue;
            }
            let batch = &mut batch[..take];
            m.l0.get().read_slice(m.slices_off + u64::from(i) * ENTRY as u64, batch)?;
            for e in batch.iter_mut() {
                e.cube_off = if e.cube_len > 0 { self.cur_off as u32 } else { 0 };
                self.cur_off += u64::from(e.cube_len);
                e.global_granule_idx = unsafe {
                    sift_f2a_src_map_gidx(
                        src.part_gidx_map.cast::<u32>(),
                        src.npart_gidx_map,
                        src.gidx_shift,
                        e.global_granule_idx,
                    )
                };
            }
            let (head, tail) = dst.split_at_mut(take * ENTRY);
            head.copy_from_slice(record_bytes(batch));
            dst = tail;
            pos += take as u32;
        }
        Ok(())
    }
}
unsafe fn merge_slices(
    job: &SiftScopeMergeJobC,
    out: &mut dyn ScopeOut,
    base: &mut [u32],
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_merge(1);
        let mut nslices = 0u32;
        let esz = size_of::<SiftScopeL0SliceEntryC>() as u64;
        for (s, base_s) in base.iter_mut().enumerate().take(job.nsrc as usize) {
            let m = &*sift_pg_base::guard::opt_slice(job.src, job.nsrc as usize)[s].meta;
            let total = u64::from(nslices) + u64::from(m.hdr.nl0_slices);
            if total >= u64::from(SIFT_SCOPE_INLINE_SCAN) {
                let msg = format!("scope summary has {total} level-0 slices");
                return Err(crate::err_of_hint(
                    SiftStatus::ErrLimit,
                    &msg,
                    "Use fewer keys per member or cluster the scope.",
                ));
            }
            *base_s = nslices;
            nslices = total as u32;
            let (mut start, mut bytes) = (0u64, 0u64);
            for pos in (0..m.hdr.nl0_slices).step_by(64) {
                let mut batch = [SiftScopeL0SliceEntryC::default(); 64];
                let mut hi = [0u32; 64];
                let take = 64u32.min(m.hdr.nl0_slices - pos);
                sift_pg_base::pg::check_interrupts()?;
                m.l0.get().read_slice(m.slices_off + u64::from(pos) * esz, &mut batch[..take as usize])?;
                if m.l0_off64 {
                    let hi_off = m.slices_off + u64::from(m.hdr.nl0_slices) * esz;
                    m.l0.get().read_slice(hi_off + u64::from(pos) * 4, &mut hi[..take as usize])?;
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
                        stream_l0_run(out, m, start, bytes)?;
                        start = off;
                        bytes = 0;
                    }
                    bytes += u64::from(batch[j].cube_len);
                }
            }
            stream_l0_run(out, m, start, bytes)?;
        }
        Ok(nslices)
    }
}
fn stream_l0_run(
    out: &mut dyn ScopeOut,
    m: &SiftScopeMetaC,
    start: u64,
    bytes: u64,
) -> Result<(), sift_host::SiftError> {
    if bytes == 0 {
        return Ok(());
    }
    if start + bytes > m.slices_off {
        return Err(crate::err_of(SiftStatus::ErrInvariant, "scope merge: level-0 pool extends into its directory"));
    }
    sift_rs_f2a_scope_stream_range(out, m.l0.get(), start, bytes)
}
unsafe fn find_first_root_ge(m: &SiftScopeMetaC, target: i64, pos_out: &mut u32) -> Result<(), sift_host::SiftError> {
    *pos_out = crate::cube::common::lower_bound_u32(m.hdr.nkeys, |mid| Ok(root_at(m, mid)?.scope_key < target))?;
    Ok(())
}
/// Sequential read-ahead over one range of a stream-backed section.
struct SecWindow<'a> {
    orig: Section<'a>,
    lo: u64,
    hi: u64,
    win_off: u64,
    win_len: u64,
    buf: Vec<u8>,
}
impl<'a> SecWindow<'a> {
    fn new(orig: Section<'a>, lo: u64, hi: u64) -> Self {
        Self { orig, lo, hi: hi.min(orig.len()), win_off: 0, win_len: 0, buf: Vec::new() }
    }
    fn holds(&self, off: u64, len: u64) -> bool {
        off >= self.win_off && off - self.win_off <= self.win_len && len <= self.win_len - (off - self.win_off)
    }
    fn advance(&mut self, off: u64, len: u64) -> Result<(), SiftError> {
        self.buf.resize(MERGE_SEC_WIN_BYTES as usize, 0);
        let mut start = off;
        if off >= self.win_off && off - self.win_off < self.win_len {
            start -= (off - self.lo).min(MERGE_SEC_WIN_SLACK.min(MERGE_SEC_WIN_BYTES - len));
        }
        let take = MERGE_SEC_WIN_BYTES.min(self.hi - start);
        self.win_len = 0;
        self.orig.read_into(start, &mut self.buf[..take as usize])?;
        (self.win_off, self.win_len) = (start, take);
        Ok(())
    }
}
impl SectionRead for SecWindow<'_> {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        sift_f2a_phase_visit_merge(2);
        let len = dst.len() as u64;
        if off < self.lo || off >= self.hi || len > self.hi - off || len > MERGE_SEC_WIN_BYTES {
            return self.orig.read_into(off, dst);
        }
        if self.buf.is_empty() || !self.holds(off, len) {
            self.advance(off, len)?;
        }
        let at = (off - self.win_off) as usize;
        dst.copy_from_slice(&self.buf[at..at + dst.len()]);
        Ok(())
    }
}
/// Level 1: the node records and the high halves of their offsets advance separately.
struct L1Windows<'a> {
    nodes: SecWindow<'a>,
    hi: SecWindow<'a>,
}
impl SectionRead for L1Windows<'_> {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        sift_f2a_phase_visit_merge(3);
        if off < self.nodes.lo {
            self.nodes.orig.read_into(off, dst)
        } else if self.hi.lo == self.hi.hi || off < self.hi.lo {
            self.nodes.read_at(off, dst)
        } else {
            self.hi.read_at(off, dst)
        }
    }
}
/// Excluded cubes: the footer is read once and places the window over the key records.
struct ExclWindow<'a> {
    footer: Option<SiftScopeExclFooterC>,
    keys: SecWindow<'a>,
}
impl SectionRead for ExclWindow<'_> {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        sift_f2a_phase_visit_merge(4);
        let orig = self.keys.orig;
        if dst.len() != size_of::<SiftScopeExclFooterC>() || off + dst.len() as u64 != orig.len() {
            return self.keys.read_at(off, dst);
        }
        let footer = match self.footer {
            Some(footer) => footer,
            None => {
                let footer: SiftScopeExclFooterC = orig.read(off)?;
                let bytes = u64::from(footer.nkeys) * size_of::<SiftScopeExclKeyC>() as u64;
                if orig.fits(footer.keys_off, bytes) {
                    (self.keys.lo, self.keys.hi) = (footer.keys_off, footer.keys_off + bytes);
                }
                *self.footer.insert(footer)
            }
        };
        dst.copy_from_slice(record_bytes(&[footer]));
        Ok(())
    }
}
/// The read windows of one source of a merge.
struct MergeSrcWin<'a> {
    l2: RefCell<SecWindow<'a>>,
    l1: RefCell<L1Windows<'a>>,
    topk: RefCell<SecWindow<'a>>,
    monthmap: RefCell<SecWindow<'a>>,
    excl: RefCell<ExclWindow<'a>>,
}
impl<'a> MergeSrcWin<'a> {
    fn new(m: &'a SiftScopeMetaC) -> Self {
        let whole = |sec: Section<'a>| RefCell::new(SecWindow::new(sec, 0, sec.len()));
        let (l2, l1, excl) = (m.l2.get(), m.l1.get(), m.excl.get());
        let roots_end = m.roots_off + u64::from(m.hdr.nkeys) * size_of::<SiftScopeL2RootC>() as u64;
        let nodes_end = m.nodes_off + u64::from(m.hdr.nl1_nodes) * size_of::<SiftScopeL1NodeC>() as u64;
        let hi_end = nodes_end + if m.l1_off64 { u64::from(m.hdr.nl1_nodes) * 4 } else { 0 };
        Self {
            l2: RefCell::new(SecWindow::new(l2, m.roots_off, roots_end)),
            l1: RefCell::new(L1Windows {
                nodes: SecWindow::new(l1, m.nodes_off, nodes_end),
                hi: SecWindow::new(l1, nodes_end, hi_end),
            }),
            topk: whole(m.topk.get()),
            monthmap: whole(m.monthmap.get()),
            excl: RefCell::new(ExclWindow { footer: None, keys: SecWindow::new(excl, excl.len(), excl.len()) }),
        }
    }
    /// `m` as read through these windows.
    unsafe fn windowed(&self, m: &SiftScopeMetaC) -> SiftScopeMetaC {
        fn install<T: SectionRead>(field: &SiftScopeSectionC, window: &RefCell<T>) {
            let sec = field.get();
            if sec.is_stream() && !sec.is_empty() && topk_blocks(sec).is_none() {
                unsafe { field.set(Section::stream(window, sec.len())) };
            }
        }
        let m = unsafe { m.alias() };
        if m.hdr.nkeys > 0 {
            install(&m.l2, &self.l2);
        }
        if m.hdr.nl1_nodes > 0 {
            install(&m.l1, &self.l1);
        }
        install(&m.topk, &self.topk);
        install(&m.monthmap, &self.monthmap);
        if m.excl.len() >= size_of::<SiftScopeExclFooterC>() as u64 {
            install(&m.excl, &self.excl);
        }
        m
    }
}
