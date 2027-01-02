use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{SiftColUnitC, SiftColZoneC, cseg_zone};
use crate::c::CAbiHost;
use crate::consts::SIFT_COL_PAD;
pub use crate::consts::{SIFT_COLZ_CONST, SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW};
use crate::core::ctest::SiftColPredC;
use crate::core::{SIFT_PAGEMASK_WORDS, intern_text};
use crate::leaf::scan_visibility::{hf_ignore_tombs, hf_taken_add};
use crate::pagg::types::SiftCHistDimC;
use crate::scan::prune_point::scan_point_count_impl;
use crate::scan::view_mem::{col_hf_block_any_impl, col_hf_block_gone_impl};
use crate::scan::{
    COLO_TABLE, ColCursor, INL_ID_FLAG, SIFT_COLENC_ISTR, SIFT_COLZ_NOSUM, SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN,
    SiftColRangeC, cseg_dict_counted, cseg_dirty_any_try, cseg_gorder_each_exact_try, cseg_gorder_group,
    cseg_gorder_strkeys_try, cseg_keyed, cseg_page_mask_try, cseg_page_masks_try, cseg_super_at, cseg_super_fan,
    cseg_super_of, cseg_super_range, cseg_unit_sb, hf_on_pg_try, hf_stamped_pg, jitter, sb_pages, tomb_deleted_in_try,
    vis_has_heap,
};
use crate::seg::net::{live_dead, net_has};
use crate::seg::segment::Segment;
use crate::table::col::dict::{SiftCDictC, SiftColValueC, sift_cdict_create};
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::bits::{RowMask, mask_words};
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::format::{SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};
use sift_f1_store::chunk::Chunk;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRef;

use sift_pg_base::pg::{McxtOps, McxtRef, PgVec};

#[derive(Debug)]
pub(crate) struct OpenUnit {
    arena: core::ptr::NonNull<sift_abi::HostMemCtx>,
    pub(super) cursor: Option<usize>,
}
impl OpenUnit {
    /// # Safety
    /// The parent must own the scan source and remain live for all unit reads.
    pub(crate) unsafe fn new(parent: McxtRef<'_>) -> Result<Self, SiftError> {
        let arena = sift_pg_base::pg::PgMemCtx::growing(parent, c"sift_col arena")?;
        let ptr = core::ptr::NonNull::from(arena.mcxt());
        arena.into_raw();
        Ok(Self { arena: ptr, cursor: None })
    }
    pub(super) fn arena(&self) -> McxtRef<'_> {
        unsafe { self.arena.as_ref() }
    }
}
pub(crate) struct ScanUnit<'a, 'u> {
    src: &'a mut SiftColSourceC,
    cu: &'a mut ColUnit<'u>,
    pub(super) arena: McxtRef<'u>,
}
impl<'a> ScanUnit<'a, 'a> {
    /// # Safety
    /// The handle must name the current unit of an exclusively borrowed source through its last use.
    #[inline]
    pub(crate) unsafe fn from_unit(unit: &'a SiftColUnitC) -> Self {
        unsafe {
            let src = &mut *unit.src_ref::<SiftColSourceC>().unwrap_unchecked().as_ptr();
            let cu = &mut *unit.priv_ref::<ColUnit<'a>>().unwrap_unchecked().as_ptr();
            let arena = src.unit.arena.as_ref();
            Self { src, cu, arena }
        }
    }
}
impl<'a, 'u> ScanUnit<'a, 'u> {
    pub(super) fn from_parts(src: &'a mut SiftColSourceC, cu: &'a mut ColUnit<'u>, arena: McxtRef<'u>) -> Self {
        Self { src, cu, arena }
    }
    #[inline]
    pub(in crate::scan) fn src(&self) -> &SiftColSourceC {
        self.src
    }
    #[inline]
    pub(in crate::scan) fn src_mut(&mut self) -> &mut SiftColSourceC {
        self.src
    }
    #[inline]
    pub(in crate::scan) fn cu(&self) -> &ColUnit<'u> {
        self.cu
    }
    #[inline]
    pub(in crate::scan) fn cu_mut(&mut self) -> &mut ColUnit<'u> {
        self.cu
    }
    #[inline]
    pub(in crate::scan) fn parts_mut(&mut self) -> (&mut SiftColSourceC, &mut ColUnit<'u>) {
        (self.src, self.cu)
    }
    fn segment(&self) -> Option<Segment<'u>> {
        self.cu.seg
    }
    pub(crate) fn dict_id(&self, col: c_int) -> u64 {
        if let Some(inline) = self.cu.inline.get(col as usize)
            && inline.dict.is_some()
        {
            return inline.id;
        }
        match self.cu.seg {
            Some(seg) => (seg.entry.seg_gen << 8) | (col as u64),
            None => (1u64 << 63) | ((self.cu.memid as u64) << 8) | (col as u64),
        }
    }
    pub(crate) fn chunk_raw(&mut self, col: c_int) -> Result<Option<Chunk<'u>>, SiftError> {
        let ci = col as usize;
        let (at, len) = self.cu.v.chunk_span(ci)?;
        if !self.cu.loaded.is_empty() && self.cu.loaded[ci] == 0 && len > 0 {
            let seg = self.cu.seg.ok_or_else(|| SiftError::invariant("a unit to read without its segment"))?;
            crate::seg::core::cseg_unit_fill(seg, self.cu.u, at, len)?;
            self.cu.loaded[ci] = 1;
            if self.src.chunk_units.is_empty() {
                self.src.chunk_units.resize(seg.columns().len(), 0);
            }
            self.src.chunk_units[ci] += 1;
        }
        self.cu.v.chunk(ci)
    }
    /// The chunk of a leaf, with codes in the place of inline texts. `rows` are those the caller reads, all for `None`.
    pub(crate) fn chunk_sel(&mut self, col: c_int, rows: Option<&[u32]>) -> Result<Option<Chunk<'u>>, SiftError> {
        let Some(chunk) = self.chunk_raw(col)? else {
            return Ok(None);
        };
        if chunk.enc != SIFT_COLENC_ISTR {
            return Ok(Some(chunk));
        }
        let (arena, ncols) = (self.arena, self.src.schema().ncols());
        if self.cu.inline.is_empty() {
            self.cu.inline = arena_filled(arena, ncols)?;
        }
        let inline = &mut self.cu.inline[col as usize];
        let covered = |have: &[u64]| rows.is_some_and(|rows| rows.iter().all(|&row| row_bit(have, row)));
        if inline.dict.is_none() || inline.have.is_some_and(|have| !covered(have)) {
            let (dict, codes) = intern_texts(&chunk, arena, rows)?;
            self.src.inl_seq += 1;
            let id = INL_ID_FLAG | (self.src.inl_seq << 8) | (col as u64);
            let have = match rows {
                None => None,
                Some(rows) => {
                    let bits = arena.alloc_zeroed_slice::<u64>(mask_words(chunk.n as usize))?;
                    rows.iter().for_each(|&row| bits[(row / 64) as usize] |= 1 << (row % 64));
                    Some(&*bits)
                }
            };
            // SAFETY: the dictionary lives in the unit arena.
            let dict = unsafe { PgRef::from_raw(core::ptr::from_mut(dict)) };
            *inline = ColInline { dict, codes, id, have };
        }
        // SAFETY: the codes are plain words, read as their bytes.
        let bytes = unsafe { opt_slice(inline.codes.as_ptr().cast(), chunk.n as usize * size_of::<u32>()) };
        Ok(Some(chunk.with_codes(bytes)))
    }
    pub(crate) fn chunk(&mut self, col: c_int) -> Result<Option<Chunk<'u>>, SiftError> {
        self.chunk_sel(col, None)
    }
    pub(crate) fn is_inline(&self, col: c_int) -> Result<bool, SiftError> {
        let Some(seg) = self.cu.seg else { return Ok(false) };
        {
            if self.src.schema().cols()[col as usize].store != SIFT_COLS_STR {
                return Ok(false);
            }
            let z = cseg_zone(seg, col, self.cu.u)?;
            Ok((z.flags & SIFT_COLZ_INLINE) != 0)
        }
    }
    pub(super) fn dict(&mut self, col: c_int) -> Result<Option<PgRef<'u, SiftCDictC>>, SiftError> {
        // SAFETY: `col` is a leaf of the schema of the scan.
        if self.src.schema().cols()[col as usize].store != SIFT_COLS_STR {
            return Ok(None);
        }
        let dict = match self.cu.seg {
            // SAFETY: a batch has a dictionary slot for each leaf, and lives as long as the unit.
            None => unsafe {
                let batch = self.cu.batch.ok_or_else(|| SiftError::invariant("a unit without rows"))?;
                PgRef::from_raw(crate::abi::F1BatchView::from_ref(batch).dicts[col as usize])
            },
            Some(seg) if !self.is_inline(col)? => {
                let dict = crate::seg::hooks::seg_checked(seg, |s| crate::seg::dict::cseg_dict(s, col))?;
                // SAFETY: the segment keeps its dictionaries while it is open.
                dict.and_then(|dict| unsafe { PgRef::from_raw(core::cell::Cell::as_ptr(dict)) })
            }
            Some(_) => {
                if self.cu.inline.get(col as usize).and_then(|inline| inline.dict).is_none() {
                    self.chunk(col)?;
                }
                self.cu.inline.get(col as usize).and_then(|inline| inline.dict)
            }
        };
        Ok(dict)
    }
    pub(crate) fn hf_unit(&mut self) -> Result<bool, SiftError> {
        unsafe {
            if self.cu.lane { hf_stamped_impl(self.src, self.cu.xstamp) } else { hf_seg_impl(self.src, self.segment()) }
        }
    }
    fn allvisible_keyed(&mut self) -> Result<(), SiftError> {
        unsafe {
            if !self.cu.av_ready {
                let flags = self.src.flags;
                let seg = self.segment();
                if !self.cu.lane
                    && col_range_allvisible_impl(self.src, seg, self.cu.v.kblk0(), self.cu.v.kblk1())?
                    && !(seg.is_some() && (flags & COLO_TABLE) == 0 && !segments_current_impl(self.src)?)
                {
                    self.cu.avk = None;
                    self.cu.av_ready = true;
                    return Ok(());
                }
                self.cu.marked = !self.cu.lane && hf_seg_impl(self.src, seg)?;
                self.cu.v.load_keyed()?;
                let npages = self.cu.v.npages() as usize;
                let visible = self.arena.alloc_zeroed_slice::<u64>(npages.div_ceil(64).max(1))?;
                if !self.cu.lane && vis_has_heap(self.src) {
                    let blocks = self.cu.v.blocks();
                    col_blocks_allvisible_impl(self.src, seg, blocks, &mut visible[..npages.div_ceil(64)])?;
                }
                if seg.is_some() && (flags & COLO_TABLE) == 0 && !segments_current_impl(self.src)? {
                    visible.fill(0);
                }
                self.cu.avk = Some(visible);
                self.cu.av_ready = true;
            }
            Ok(())
        }
    }
    pub(crate) fn allvisible_vm(&mut self) -> Result<(), SiftError> {
        if self.cu.v.keyed() {
            return self.allvisible();
        }
        unsafe {
            if !self.cu.avvm_ready {
                let flags = self.src.flags;
                if !self.cu.lane {
                    self.src.visible_mask(self.cu.sb, &mut self.cu.avvm)?;
                }
                clear_stale_av_mask(self.src, self.cu.seg.is_some(), flags, &mut self.cu.avvm)?;
                self.cu.avvm_ready = true;
            }
            Ok(())
        }
    }
    pub(crate) fn allvisible(&mut self) -> Result<(), SiftError> {
        if self.cu.v.keyed() {
            return self.allvisible_keyed();
        }
        unsafe {
            if !self.cu.av_ready {
                let flags = self.src.flags;
                if !self.cu.lane {
                    self.allvisible_vm()?;
                    self.cu.av = self.cu.avvm;
                    sb_add_log_impl(self.src, self.segment(), self.cu.sb, &mut self.cu.av)?;
                    for w in 0..SIFT_PAGEMASK_WORDS {
                        if (self.cu.v.pagemask()[w] & !self.cu.av[w]) != 0 && hf_seg_impl(self.src, self.segment())? {
                            self.cu.marked = true;
                        }
                    }
                }
                clear_stale_av_mask(self.src, self.cu.seg.is_some(), flags, &mut self.cu.av)?;
                self.cu.av_ready = true;
            }
            Ok(())
        }
    }
    pub(crate) fn is_clean(&mut self) -> Result<bool, SiftError> {
        if let Some(clean) = self.cu.clean {
            return Ok(clean);
        }
        self.allvisible_vm()?;
        jitter();
        let seg = self.cu.seg.ok_or_else(|| SiftError::invariant("a stored unit without its segment"))?;
        // SAFETY: the unit is open.
        let dirty = crate::seg::core::unit_dirty(seg, self.cu.u)?;
        self.cu.clean = Some(!dirty);
        Ok(!dirty)
    }
    pub(crate) fn pages_allvisible(&mut self) -> Result<bool, SiftError> {
        unsafe {
            let flags = self.src.flags;
            if !self.cu.v.keyed()
                && !self.cu.av_ready
                && !self.cu.lane
                && !(self.cu.seg.is_some() && (flags & COLO_TABLE) == 0 && !segments_current_impl(self.src)?)
            {
                self.allvisible_vm()?;
                return col_sb_covers_impl(
                    self.src,
                    self.segment(),
                    self.cu.sb,
                    Some(&self.cu.avvm),
                    self.cu.v.pagemask(),
                );
            }
            self.allvisible()?;
            if self.cu.v.keyed() {
                let Some(words) = self.cu.visible_pages(false) else { return Ok(true) };
                return Ok((0..self.cu.v.npages()).all(|p| words[p as usize / 64] & (1u64 << (p % 64)) != 0));
            }
            Ok(self.cu.v.pagemask().iter().zip(self.cu.av).all(|(&pages, visible)| pages & !visible == 0))
        }
    }
    pub(crate) fn net_rows(&mut self, nrows: u32) -> Result<c_int, SiftError> {
        if self.cu.lane || self.is_clean()? || !self.pages_allvisible()? {
            return Ok(-1);
        }
        if self.cu.live.is_none() {
            let arena = self.arena;
            let live = arena.alloc_zeroed_slice::<u64>(mask_words(nrows as usize))?;
            let seg = self.cu.seg.ok_or_else(|| SiftError::invariant("a stored unit without its segment"))?;
            // SAFETY: the unit is open.
            let dead = live_dead(seg, self.cu.u, live)?;
            self.cu.live = RowMask::new(live, nrows as usize);
            // SAFETY: as above.
            if net_has(seg, self.cu.u, dead)? {
                self.cu.net_dead = dead;
            }
        }
        Ok(if self.cu.net_dead == 0 { -1 } else { (nrows - self.cu.net_dead) as c_int })
    }
}
/// The dictionary of the texts at `rows`, all of them for `None`, and the code of each row in it.
pub(crate) fn intern_texts<'a>(
    chunk: &Chunk<'_>,
    arena: McxtRef<'a>,
    rows: Option<&[u32]>,
) -> Result<(&'a mut SiftCDictC, &'a mut [u32]), SiftError> {
    let (ends, bytes) = chunk.texts(&CAbiHost)?;
    // SAFETY: the arena is alive, and the codes have one entry for each row of the chunk.
    unsafe {
        let dict = sift_cdict_create(arena.as_ptr())
            .as_mut()
            .ok_or_else(|| SiftError::oom("cannot allocate inline dictionary", "Reduce the batch size."))?;
        let padded = arena.alloc_zeroed_slice::<u32>(chunk.n as usize + SIFT_COL_PAD / size_of::<u32>())?;
        let codes = &mut padded[..chunk.n as usize];
        let mut intern = |row: u32| -> Result<(), SiftError> {
            if !chunk.nulls.get(row) {
                let at = row as usize;
                let text = &bytes[ends[at] as usize..ends[at + 1] as usize];
                codes[at] = intern_text(dict, text)?;
            }
            Ok(())
        };
        match rows {
            Some(rows) => rows.iter().try_for_each(|&row| intern(row))?,
            None => (0..chunk.n).try_for_each(intern)?,
        }
        Ok((dict, codes))
    }
}
pub(crate) unsafe fn segments_current_impl(src: &mut SiftColSourceC) -> Result<bool, SiftError> {
    let version = unsafe { crate::store::directory_exports::sift_dir_version_peek(src.dirbuf) };
    if version != src.dir_checked {
        let now = crate::store::ops::Directory::read_segments(src.storage())?;
        src.dir_current = src
            .entries()
            .iter()
            .all(|s| s.kind != SIFT_SEG_IMMUTABLE || now.segments().iter().any(|n| n.generation == s.r#gen));
        src.dir_checked = version;
    }
    Ok(src.dir_current)
}
unsafe fn hf_stamped_impl(src: &mut SiftColSourceC, stamp: u32) -> Result<bool, SiftError> {
    {
        if !hf_stamped_pg(src, stamp) {
            return Ok(false);
        }
        hf_on_pg_try(src)
    }
}
unsafe fn hf_seg_impl(src: &mut SiftColSourceC, seg: Option<Segment<'_>>) -> Result<bool, SiftError> {
    unsafe {
        let Some(seg) = seg else { return Ok(false) };
        let stamp = crate::leaf::maintenance_callbacks::seg_xstamp_get(&seg.entry).unwrap_or(0);
        hf_stamped_impl(src, stamp)
    }
}
pub(crate) use crate::leaf::scan_visibility::hf_deleted_pg_try as col_hf_deleted_impl;
pub(crate) unsafe fn col_hf_filter_page_impl(
    src: &mut SiftColSourceC,
    blk: u32,
    offmask: &mut [u64; SIFT_OFFMASK_WORDS],
) -> Result<bool, SiftError> {
    unsafe {
        let mut gone = [0u64; SIFT_OFFMASK_WORDS];
        if !col_hf_block_gone_impl(src, blk, &mut gone)? {
            return Ok(false);
        }
        for (word, gw) in offmask.iter_mut().zip(gone) {
            *word &= !gw;
        }
        Ok(true)
    }
}
unsafe fn sb_add_log_impl(
    src: &mut SiftColSourceC,
    seg: Option<Segment<'_>>,
    sb: u32,
    av: &mut crate::seg::pagg_super::PageMask,
) -> Result<(), SiftError> {
    unsafe {
        if hf_seg_impl(src, seg)? {
            let mut bad = [0u64; SIFT_PAGEMASK_WORDS];
            let _ = col_hf_deleted_impl(src, sb * sb_pages(), sb_pages(), Some(&mut bad))?;
            for (w, &bw) in bad.iter().enumerate() {
                av[w] |= !bw;
            }
            hf_taken_add(1);
        }
        Ok(())
    }
}
pub(crate) unsafe fn col_hf_page_clear_impl(
    src: &mut SiftColSourceC,
    seg: Option<Segment<'_>>,
    blk: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if !hf_seg_impl(src, seg)? || col_hf_block_any_impl(src, blk)? {
            return Ok(false);
        }
        hf_taken_add(1);
        Ok(true)
    }
}
unsafe fn col_sb_covers_impl(
    src: &mut SiftColSourceC,
    seg: Option<Segment<'_>>,
    sb: u32,
    vm: Option<&crate::seg::pagg_super::PageMask>,
    pm: &crate::seg::pagg_super::PageMask,
) -> Result<bool, SiftError> {
    unsafe {
        let mut mine = [0u64; SIFT_PAGEMASK_WORDS];
        let av = if let Some(vm) = vm {
            vm
        } else {
            src.visible_mask(sb, &mut mine)?;
            &mine
        };
        let lacking = core::array::from_fn(|i| pm[i] & !av[i]);
        if lacking.iter().all(|&w| w == 0) {
            return Ok(true);
        }
        if !hf_seg_impl(src, seg)? {
            return Ok(false);
        }
        if !hf_ignore_tombs() && tomb_deleted_in_try(src, sb, &lacking)? {
            return Ok(false);
        }
        hf_taken_add(1);
        Ok(true)
    }
}
unsafe fn col_range_allvisible_impl(
    src: &mut SiftColSourceC,
    seg: Option<Segment<'_>>,
    lo: u32,
    hi: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if crate::host::vis_range_visible(&mut (*src).vis, lo, hi)? {
            return Ok(true);
        }
        if !hf_seg_impl(src, seg)? {
            return Ok(false);
        }
        if col_hf_deleted_impl(src, lo, hi - lo + 1, None)? {
            return Ok(false);
        }
        hf_taken_add(1);
        Ok(true)
    }
}
pub(crate) unsafe fn col_blocks_allvisible_impl(
    src: &mut SiftColSourceC,
    seg: Option<Segment<'_>>,
    list: &[u32],
    words: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        crate::host::vis_visible_blocks(&mut src.vis, list, words)?;
        if hf_seg_impl(src, seg)? {
            for (i, &block) in list.iter().enumerate() {
                let bit = 1u64 << (i % 64);
                if words[i / 64] & bit == 0 && !col_hf_block_any_impl(src, block)? {
                    words[i / 64] |= bit;
                    hf_taken_add(1);
                }
            }
        }
        Ok(())
    }
}
unsafe fn clear_stale_av_mask(
    src: &mut SiftColSourceC,
    has_seg: bool,
    flags: u32,
    mask: &mut [u64; SIFT_PAGEMASK_WORDS],
) -> Result<(), SiftError> {
    unsafe {
        if has_seg && (flags & COLO_TABLE) == 0 && !segments_current_impl(src)? {
            *mask = [0u64; SIFT_PAGEMASK_WORDS];
        }
    }
    Ok(())
}
/// The visible rows of a unit whose dead rows its segment keeps net sums for, -1 for any other unit.
pub(crate) unsafe fn unit_net_rows(unit: &SiftColUnitC) -> Result<c_int, SiftError> {
    unsafe { ScanUnit::from_unit(unit).net_rows(unit.nrows) }
}
pub unsafe fn sift_col_unit_net_dead(unit: &SiftColUnitC) -> u32 {
    unsafe { ColUnit::borrow(unit).net_dead }
}
pub mod seg;
pub use seg::*;
mod state;
pub(crate) use crate::core::unit_view::UnitView;
pub(crate) use state::{ColGroup, ColInline, ColRun, ColUnit, GroupElements, GroupRows};

impl<'u> ColUnit<'u> {
    #[inline]
    pub(in crate::scan) unsafe fn borrow(unit: &'u SiftColUnitC) -> &'u Self {
        unsafe { &*unit.priv_ref::<Self>().unwrap_unchecked().as_ptr() }
    }

    pub(in crate::scan) fn visible_pages(&self, vm_only: bool) -> Option<&[u64]> {
        if self.v.keyed() {
            self.avk.as_ref().map(|words| &words[..(self.v.npages() as usize).div_ceil(64)])
        } else if vm_only {
            Some(&self.avvm)
        } else {
            Some(&self.av)
        }
    }
}

/// `n` default values in the arena.
pub(crate) fn arena_filled<'a, T: Default>(arena: McxtRef<'a>, n: usize) -> Result<&'a mut [T], SiftError> {
    let mut values = PgVec::with_capacity_in(arena, n)?;
    for _ in 0..n {
        values.push(T::default())?;
    }
    Ok(values.into_slice()?.leak())
}
#[inline]
fn row_bit(words: &[u64], row: u32) -> bool {
    words[(row / 64) as usize] & (1 << (row % 64)) != 0
}
