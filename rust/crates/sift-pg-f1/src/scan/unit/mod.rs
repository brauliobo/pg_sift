use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{SiftColUnitC, SiftColZoneC, cseg_zone_try};
use crate::c::CAbiHost;
use crate::common::alloc_zero_in_typed;
use crate::consts::SIFT_COL_PAD;
pub use crate::consts::{SIFT_COLZ_CONST, SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW};
use crate::core::ctest::SiftColPredC;
use crate::core::{SIFT_PAGEMASK_WORDS, SiftCZoneC, intern_text};
use crate::leaf::scan_visibility::{hf_ignore_tombs, hf_taken_add};
use crate::pagg::types::SiftCHistDimC;
use crate::scan::prune_point::scan_point_count_impl;
use crate::scan::view_mem::{col_hf_block_any_impl, col_hf_block_gone_impl};
use crate::scan::{
    COLO_TABLE, ColCursorC, ColInlineC, ColUnitC, INL_ID_FLAG, SIFT_COLENC_ISTR, SIFT_COLZ_NOSUM, SIFT_SUPER_MAX_FAN,
    SIFT_SUPER_MIN_FAN, SiftColRangeC, bit_test, cseg_dict_counted, cseg_dirty_any_try, cseg_gorder_each_exact_try,
    cseg_gorder_group, cseg_gorder_strkeys_try, cseg_keyed, cseg_page_mask_try, cseg_page_masks_try, cseg_super_at,
    cseg_super_fan, cseg_super_of, cseg_super_range, cseg_unit_fill_try, cseg_unit_sb, hf_on_pg_try, hf_stamped_pg,
    jitter, result_to_status, sb_pages, tomb_deleted_in_try, vis_has_heap, vis_sb_mask_try,
};
use crate::seg::net::{live_dead, net_has};
use crate::seg::segment::Segment;
use crate::table::col::dict::{SiftCDictC, SiftColValueC, sift_cdict_create};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::format::{SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::chunk::Chunk;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[inline]
pub(crate) const fn col_nwords(n: u32) -> usize {
    (n as usize).div_ceil(512) * 8
}

/// Borrowed open unit together with its scan source, allocated apart from each other.
pub(crate) struct ScanUnit<'a> {
    src: &'a mut SiftColSourceC,
    cu: &'a mut ColUnitC,
}
impl<'a> ScanUnit<'a> {
    /// Borrows the open source and unit behind a C unit handle.
    ///
    /// # Safety
    /// `unit` must come from an active `sift_rs_col_next` call on a live scan source whose
    /// per-unit arena has not been reset, with no aliasing mutable borrow of the source or unit.
    #[inline]
    pub(crate) unsafe fn from_unit(unit: &'a SiftColUnitC) -> Self {
        unsafe {
            let src = &mut *unit.src.cast::<SiftColSourceC>();
            let cu = &mut *unit.priv_ptr.cast::<ColUnitC>();
            Self { src, cu }
        }
    }
    /// Borrows a live scan source and its separately allocated unit state.
    ///
    /// # Safety
    /// `src` and `cu` must be live, initialized scan and unit records allocated apart from each other.
    #[inline]
    pub(crate) unsafe fn from_parts(src: &'a mut SiftColSourceC, cu: &'a mut ColUnitC) -> Self {
        Self { src, cu }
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
    pub(in crate::scan) fn cu(&self) -> &ColUnitC {
        self.cu
    }
    #[inline]
    pub(in crate::scan) fn cu_mut(&mut self) -> &mut ColUnitC {
        self.cu
    }
    #[inline]
    pub(in crate::scan) fn parts_mut(&mut self) -> (&mut SiftColSourceC, &mut ColUnitC) {
        (self.src, self.cu)
    }
    fn segment(&self) -> Option<Segment<'a>> {
        unsafe { self.cu.seg.as_ref().map(|s| Segment::from_ref(s)) }
    }
    pub(crate) fn dict_id(&self, col: c_int) -> u64 {
        unsafe {
            if !self.cu.istr.is_null() && !(*self.cu.istr.add(col as usize)).dict.is_null() {
                return (*self.cu.istr.add(col as usize)).id;
            }
            if !self.cu.seg.is_null() {
                ((*self.cu.seg).entry.seg_gen << 8) | (col as u64)
            } else {
                (1u64 << 63) | ((self.cu.memid as u64) << 8) | (col as u64)
            }
        }
    }
    pub(crate) fn chunk_raw(&mut self, col: c_int) -> Result<Option<Chunk<'a>>, SiftError> {
        unsafe {
            let ci = col as usize;
            if !self.cu.loaded.is_null() && *self.cu.loaded.add(ci) == 0 && *self.cu.v.chunk_len.add(ci) > 0 {
                host_result!(cseg_unit_fill_try(
                    Segment::from_ref(&*self.cu.seg),
                    self.cu.u,
                    *self.cu.v.chunk_off.add(ci),
                    *self.cu.v.chunk_len.add(ci)
                ))?;
                *self.cu.loaded.add(ci) = 1;
                if self.src.chunk_units.is_null() {
                    let ncols = Segment::from_ref(&*self.cu.seg).schema().ncols();
                    self.src.chunk_units = alloc_zero_in_typed::<u32>(self.src.mcxt, ncols)?;
                }
                *self.src.chunk_units.add(ci) += 1;
            }
            crate::core::unit_read::unit_chunk(&self.cu.v, ci)
        }
    }
    /// The chunk of a leaf, with codes in the place of inline texts. `rows` are those the caller reads, all for `None`.
    pub(crate) fn chunk_sel(&mut self, col: c_int, rows: Option<&[u32]>) -> Result<Option<Chunk<'a>>, SiftError> {
        let Some(chunk) = self.chunk_raw(col)? else {
            return Ok(None);
        };
        if chunk.enc != SIFT_COLENC_ISTR {
            return Ok(Some(chunk));
        }
        unsafe {
            let arena = McxtRef::from_raw(self.src.arena);
            if self.cu.istr.is_null() {
                self.cu.istr = alloc_zero_in_typed::<ColInlineC>(self.src.arena, (*self.src.schema).ncols())?;
            }
            let inl = &mut *self.cu.istr.add(col as usize);
            let has = |row: &u32| bit_test(inl.have, *row);
            if inl.dict.is_null() || !inl.have.is_null() && !rows.is_some_and(|rows| rows.iter().all(has)) {
                let (dict, codes) = intern_texts(&chunk, arena, rows)?;
                inl.dict = dict;
                inl.codes = codes.as_mut_ptr();
                self.src.inl_seq += 1;
                inl.id = INL_ID_FLAG | (self.src.inl_seq << 8) | (col as u64);
                inl.have = ptr::null_mut();
                if let Some(rows) = rows {
                    let have = alloc_zero_in_typed::<u64>(self.src.arena, col_nwords(chunk.n))?;
                    let bits = opt_slice_mut(have, col_nwords(chunk.n));
                    rows.iter().for_each(|&row| bits[(row / 64) as usize] |= 1 << (row % 64));
                    inl.have = have;
                }
            }
            Ok(Some(chunk.with_codes(opt_slice(inl.codes.cast(), chunk.n as usize * size_of::<u32>()))))
        }
    }
    pub(crate) fn chunk(&mut self, col: c_int) -> Result<Option<Chunk<'a>>, SiftError> {
        self.chunk_sel(col, None)
    }
    pub(crate) fn is_inline(&self, col: c_int) -> Result<bool, SiftError> {
        if self.cu.seg.is_null() {
            return Ok(false);
        }
        unsafe {
            if (*(*self.src.schema).cols_ptr().add(col as usize)).store != SIFT_COLS_STR {
                return Ok(false);
            }
            let mut z = SiftCZoneC::default();
            host_result!(cseg_zone_try(self.cu.seg, col, self.cu.u, &mut z))?;
            Ok((z.flags & SIFT_COLZ_INLINE) != 0)
        }
    }
    pub(crate) fn dict(
        &mut self,
        col: c_int,
    ) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'a, SiftCDictC>>, SiftError> {
        unsafe {
            if (*(*self.src.schema).cols_ptr().add(col as usize)).store != SIFT_COLS_STR {
                return Ok(None);
            }
            let d = if self.cu.seg.is_null() {
                *(*self.cu.batch).dict.add(col as usize)
            } else if !self.is_inline(col)? {
                crate::seg::hooks::seg_checked(Segment::from_ref(&*self.cu.seg), |s| {
                    crate::seg::dict::cseg_dict(s, col)
                })?
                .map_or(core::ptr::null_mut(), core::cell::Cell::as_ptr)
            } else {
                self.chunk(col)?;
                if self.cu.istr.is_null() {
                    return Ok(None);
                }
                (*self.cu.istr.add(col as usize)).dict
            };
            Ok(sift_pg_base::pg::borrow::PgRef::from_raw(d))
        }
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
                if !self.cu.lane
                    && col_range_allvisible_impl(self.src, self.segment(), self.cu.v.kblk0, self.cu.v.kblk1)?
                    && !(!self.cu.seg.is_null() && (flags & COLO_TABLE) == 0 && !segments_current_impl(self.src)?)
                {
                    self.cu.avk = ptr::null_mut();
                    self.cu.av_ready = true;
                    return Ok(());
                }
                self.cu.marked = !self.cu.lane && hf_seg_impl(self.src, self.segment())?;
                crate::core::unit::keyed_load_inner(&mut self.cu.v)?;
                let nw = self.cu.v.npages.div_ceil(64).max(1) as usize;
                let bytes = nw * size_of::<u64>();
                self.cu.avk = alloc_zero_in_typed::<u64>(self.src.arena, nw)?;
                if !self.cu.lane && vis_has_heap(self.src) {
                    col_blocks_allvisible_impl(
                        self.src,
                        self.segment(),
                        opt_slice(self.cu.v.blocks, self.cu.v.npages as usize),
                        opt_slice_mut(self.cu.avk, (self.cu.v.npages as usize).div_ceil(64)),
                    )?;
                }
                if !self.cu.seg.is_null() && (flags & COLO_TABLE) == 0 && !segments_current_impl(self.src)? {
                    sift_pg_base::zero::zero_slice(self.cu.avk as *mut u8, bytes);
                }
                self.cu.av_ready = true;
            }
            Ok(())
        }
    }
    pub(crate) fn allvisible_vm(&mut self) -> Result<(), SiftError> {
        if self.cu.v.keyed {
            return self.allvisible();
        }
        unsafe {
            if !self.cu.avvm_ready {
                let flags = self.src.flags;
                if !self.cu.lane {
                    let vis = &self.src.visibility;
                    vis_sb_mask_try(vis, self.cu.sb, &mut self.cu.avvm)?;
                }
                clear_stale_av_mask(self.src, !self.cu.seg.is_null(), flags, &mut self.cu.avvm)?;
                self.cu.avvm_ready = true;
            }
            Ok(())
        }
    }
    pub(crate) fn allvisible(&mut self) -> Result<(), SiftError> {
        if self.cu.v.keyed {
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
                        if (self.cu.v.pagemask[w] & !self.cu.av[w]) != 0 && hf_seg_impl(self.src, self.segment())? {
                            self.cu.marked = true;
                        }
                    }
                }
                clear_stale_av_mask(self.src, !self.cu.seg.is_null(), flags, &mut self.cu.av)?;
                self.cu.av_ready = true;
            }
            Ok(())
        }
    }
    pub(crate) fn is_clean(&mut self) -> Result<bool, SiftError> {
        if !self.cu.clean_ready {
            self.allvisible_vm()?;
            unsafe {
                jitter();
                let dirty =
                    crate::seg::core::unit_dirty(crate::seg::segment::Segment::from_ref(&*self.cu.seg), self.cu.u)?;
                self.cu.clean = !dirty;
            }
            self.cu.clean_ready = true;
        }
        Ok(self.cu.clean)
    }
    pub(crate) fn pages_allvisible(&mut self) -> Result<bool, SiftError> {
        unsafe {
            let flags = self.src.flags;
            if !self.cu.v.keyed
                && !self.cu.av_ready
                && !self.cu.lane
                && !(!self.cu.seg.is_null() && (flags & COLO_TABLE) == 0 && !segments_current_impl(self.src)?)
            {
                self.allvisible_vm()?;
                return col_sb_covers_impl(
                    self.src,
                    self.segment(),
                    self.cu.sb,
                    Some(&self.cu.avvm),
                    &self.cu.v.pagemask,
                );
            }
            self.allvisible()?;
            if self.cu.v.keyed {
                let Some(words) = self.cu.visible_pages(false) else { return Ok(true) };
                return Ok((0..self.cu.v.npages).all(|p| words[p as usize / 64] & (1u64 << (p % 64)) != 0));
            }
            Ok(self.cu.v.pagemask.iter().zip(self.cu.av).all(|(&pages, visible)| pages & !visible == 0))
        }
    }
    pub(crate) fn net_rows(&mut self, nrows: u32) -> Result<c_int, SiftError> {
        if self.cu.lane || self.is_clean()? || !self.pages_allvisible()? {
            return Ok(-1);
        }
        unsafe {
            if self.cu.live.is_null() {
                self.cu.live = alloc_zero_in_typed::<u64>(self.src.arena, col_nwords(nrows))?;
                let seg = crate::seg::segment::Segment::from_ref(&*self.cu.seg);
                let dead = live_dead(seg, self.cu.u, crate::guard::opt_slice_mut(self.cu.live, col_nwords(nrows)))?;
                if net_has(seg, self.cu.u, dead)? {
                    self.cu.net_dead = dead;
                }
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
    unsafe {
        let dirbuf: c_int = src.dirbuf;
        let v = crate::store::directory_exports::sift_dir_version_peek(dirbuf);
        let checked: u32 = src.dir_checked;
        if v != checked {
            let index = src.storage();
            let now = crate::store::ops::Directory::read_segments(index)?;
            let dir = &*src.dir;
            let entries = crate::guard::opt_slice(dir.segs_ptr(), dir.nsegs.max(0) as usize);
            src.dir_current = entries
                .iter()
                .all(|s| s.kind != SIFT_SEG_IMMUTABLE || now.segments().iter().any(|n| n.generation == s.r#gen));
            src.dir_checked = v;
        }
        Ok(src.dir_current)
    }
}
pub(crate) unsafe fn segments_pin_impl(src: &mut SiftColSourceC, flags: u32) -> Result<(), SiftError> {
    unsafe {
        src.dir_checked = (*src.dir).version;
        src.dir_current = true;
        let dirbuf =
            if (flags & COLO_TABLE) != 0 { 0 } else { crate::store::directory_exports::dir_pin_rs(src.storage())? };
        src.dirbuf = dirbuf;
        Ok(())
    }
}
unsafe fn hf_stamped_impl(src: &mut SiftColSourceC, stamp: u32) -> Result<bool, SiftError> {
    unsafe {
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
    left: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let mut gone = [0u64; SIFT_OFFMASK_WORDS];
        if !col_hf_block_gone_impl(src, blk, &mut gone)? {
            return Ok(false);
        }
        let mut n = 0i32;
        for (word, gw) in offmask.iter_mut().zip(gone) {
            *word &= !gw;
            n += word.count_ones() as i32;
        }
        *left = n;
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
            vis_sb_mask_try(&src.visibility, sb, &mut mine)?;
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
        if crate::host::vis_range_visible(&raw mut (*src).vis, lo, hi)? {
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
        crate::host::vis_visible_blocks(&raw mut src.vis, list, words)?;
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
    unsafe { (*unit.priv_ptr.cast::<ColUnitC>()).net_dead }
}
pub mod seg;
pub use seg::*;

impl ColUnitC {
    pub(in crate::scan) fn visible_pages(&self, vm_only: bool) -> Option<&[u64]> {
        if self.v.keyed {
            // SAFETY: the unit arena keeps the keyed page bitmap live until the unit is reset.
            (!self.avk.is_null()).then(|| unsafe { opt_slice(self.avk, (self.v.npages as usize).div_ceil(64)) })
        } else if vm_only {
            Some(&self.avvm)
        } else {
            Some(&self.av)
        }
    }
}
