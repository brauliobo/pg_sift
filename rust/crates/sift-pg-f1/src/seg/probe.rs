//! Probes the heap relation for exact keys of compact global-order entries.
use crate::abi::bm::SIFT_SEG_DIRTY;
use crate::leaf::segment_callbacks::{
    sift_r3_probe_check_heap, sift_r3_probe_close_rel, sift_r3_probe_open_rel, sift_r3_probe_read_key,
};
use crate::seg::core::{seg_is_keyed, unit_of_sb};
use crate::seg::dead::{dead_fits, unit_dead};
use crate::seg::segment::Segment;
use crate::seg::{GOrdLeafC, SIFT_SB_SHIFT, seg_corrupt};
use crate::table::col::api::{SIFT_COLT_DATE, SIFT_COLT_INT2, SIFT_COLT_INT4};
use crate::table::col::gorder::meta::sift_cgord_leaf_ok;
use core::cell::Cell;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{OpenRel, PgVec};
type ProbeDead<'s> = Cell<Option<&'s [u64]>>;
#[derive(Debug)]
pub(crate) struct SegmentHeapProbe<'s> {
    rel: OpenRel,
    seg: Segment<'s>,
    dead: &'s [ProbeDead<'s>],
    nblocks: u32,
    att: i16,
    wide: bool,
    two: bool,
}
unsafe extern "C" {
    static mut sift_col_probe_dead: i64;
}
pub(crate) fn probe_ok(seg: Segment<'_>, g: &mut GOrdLeafC, col: c_int) -> Result<bool, SiftError> {
    let ncols = seg.columns().len() as c_int;
    if col >= 2 * ncols {
        return Ok(false);
    }
    if (seg.entry.flags & SIFT_SEG_DIRTY) != 0 && !dead_fits(seg)? {
        return Ok(false);
    }
    let d = &seg.columns()[(col % ncols) as usize];
    if d.attno < 1 || !unsafe { sift_cgord_leaf_ok(seg.schema, d) } {
        return Ok(false);
    }
    // SAFETY: `seg.index` is open.
    let (hatt, hrel, ok) = unsafe { sift_r3_probe_check_heap(seg.index, d.attno, d.col_type)? };
    if hatt > 0 {
        g.hatt = hatt;
        g.hrel = hrel;
    }
    Ok(ok)
}
impl<'s> SegmentHeapProbe<'s> {
    fn dead_for(&self, blk: u32) -> Result<&'s [u64], SiftError> {
        let seg = self.seg;
        let keyed = seg_is_keyed(&seg.entry);
        let u = if keyed { 0 } else { unit_of_sb(seg, blk >> SIFT_SB_SHIFT) };
        let Some(slot) = self.dead.get(u as usize) else { return Ok(&[]) };
        if let Some(rows) = slot.get() {
            return Ok(rows);
        }
        let end = if keyed { seg.nsb } else { u + 1 };
        let (mut dead, mut n, mut room) = (ptr::null_mut(), 0, 0);
        // SAFETY: the segment owns this allocation. No reference escapes until the last growth.
        let rows = unsafe {
            for k in u..end {
                if !unit_dead(seg, k, seg.memory(), &mut dead, &mut n, &mut room)? {
                    return Err(seg_corrupt(format!("The head of unit {k} cannot be read.")));
                }
            }
            sift_col_probe_dead += i64::from(n);
            opt_slice_mut(dead, n as usize)
        };
        if keyed {
            rows.sort_unstable();
        }
        slot.set(Some(rows));
        Ok(rows)
    }
    /// # Safety
    /// The leaf belongs to this segment and has passed the heap check.
    pub(crate) unsafe fn open(seg: Segment<'s>, gr: &mut GOrdLeafC, col: c_int) -> Result<Option<Self>, SiftError> {
        let d = &seg.columns()[col as usize % seg.columns().len()];
        let two = d.col_type == SIFT_COLT_INT2;
        let wide = !two && d.col_type != SIFT_COLT_INT4 && d.col_type != SIFT_COLT_DATE;
        let dead = if (seg.entry.flags & SIFT_SEG_DIRTY) != 0 {
            let count = if seg_is_keyed(&seg.entry) { 1 } else { seg.nsb as usize };
            if gr.pdead.is_null() {
                let mut slots = PgVec::with_capacity_in(seg.memory(), count)?;
                for _ in 0..count {
                    slots.push(ProbeDead::new(None))?;
                }
                gr.pdead = slots.into_slice()?.leak().as_mut_ptr().cast();
            }
            // SAFETY: only probes of this leaf share these cells in the segment context.
            unsafe { opt_slice(gr.pdead.cast::<ProbeDead<'s>>(), count) }
        } else {
            &[]
        };
        // SAFETY: the checked heap stays open until the probe is consumed.
        let (rel, nblocks) = unsafe { sift_r3_probe_open_rel(gr.hrel)? };
        let Some(rel) = (unsafe { OpenRel::from_open(rel) }) else { return Ok(None) };
        Ok(Some(Self { rel, seg, dead, nblocks, att: gr.hatt, wide, two }))
    }
    pub(crate) fn close(self) -> Result<(), SiftError> {
        // SAFETY: consuming the probe releases its one relation pin.
        unsafe { sift_r3_probe_close_rel(self.rel.into_raw()) }
    }
    pub(crate) fn key(&self, addr: u64) -> Result<Option<i64>, SiftError> {
        let blk = (addr >> 16) as u32;
        if blk >= self.nblocks || (!self.dead.is_empty() && self.dead_for(blk)?.binary_search(&addr).is_ok()) {
            return Ok(None);
        }
        let mut key = 0;
        // SAFETY: the probe holds the relation pin and the checked attribute.
        let found = unsafe {
            sift_r3_probe_read_key(self.rel.as_ptr(), blk, addr as u16, self.att, self.wide, self.two, &mut key)?
        };
        Ok(found.then_some(key))
    }
}
