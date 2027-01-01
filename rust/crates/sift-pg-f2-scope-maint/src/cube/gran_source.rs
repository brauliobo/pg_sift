use crate::cube::abi::{
    SIFT_GRANULE_ROW_BITS, SiftEntHomeC, SiftScopeGranCubeC, SiftScopeGranHeadC, SiftScopePairMapC,
    SiftScopePreaggCellC, SiftScopeRowsFullC, SiftScopeTailC,
};
use crate::cube::pairmap::sift_rs_f2a_spm_range_hits;
use crate::scope::store::structs::CScopeParts;
use core::ops::Range;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::{PgMcxtGuard, check_interrupts, pg_try_call};
pub type CellVisitor<'a> = &'a mut dyn FnMut(&SiftScopePreaggCellC) -> Result<(), SiftError>;
/// The reads of one kind of granule source. Every function takes the parts the source was made with.
#[derive(Debug)]
pub struct GranuleOps {
    pub head: unsafe fn(&CScopeParts, u32) -> Result<SiftScopeGranHeadC, SiftError>,
    pub rows: Option<unsafe fn(&CScopeParts, u32, &mut SiftScopeRowsFullC) -> Result<(), SiftError>>,
    pub cube: Option<unsafe fn(&CScopeParts, u32) -> Result<SiftScopeGranCubeC, SiftError>>,
    pub member_mask: Option<unsafe fn(&CScopeParts, &[i64], Range<u32>, &mut [bool]) -> Result<(), SiftError>>,
    pub members: Option<MemberOps>,
}
#[derive(Debug)]
pub struct MemberOps {
    pub runs: unsafe fn(&CScopeParts, u32, &mut [SiftEntHomeC]) -> Result<u32, SiftError>,
    pub tail_ring: unsafe fn(&CScopeParts, u32, u32, &mut [SiftScopeTailC]) -> Result<u32, SiftError>,
    pub part_preagg: unsafe fn(&CScopeParts, Range<u32>, CellVisitor<'_>) -> Result<bool, SiftError>,
}
#[derive(Debug)]
pub enum SourceOps {
    Scope(GranuleOps),
    #[cfg(feature = "testing")]
    Synthetic {
        head: unsafe fn(*const (), u32) -> Result<SiftScopeGranHeadC, SiftError>,
        rows: unsafe fn(*const (), u32, &mut SiftScopeRowsFullC) -> Result<(), SiftError>,
    },
}
/// Granules that a compaction renumbers: `ngranules` from `old_base` become those from `new_base`.
#[derive(Copy, Clone, Debug)]
pub struct GranuleMove {
    pub new_base: u32,
    pub old_base: u32,
    pub ngranules: u32,
}
/// Where the granules of a scope are read from.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeGranSourceC {
    data: *const (),
    ops: Option<&'static SourceOps>,
    moves: *const GranuleMove,
    nmoves: u64,
}
sift_pg_base::from_zeros!(SiftScopeGranSourceC);
impl SiftScopeGranSourceC {
    /// # Safety
    /// `parts` must be what the functions of `ops` take and must outlive the source and its copies.
    pub unsafe fn new(parts: &CScopeParts, ops: &'static SourceOps) -> Self {
        Self { data: core::ptr::from_ref(parts).cast(), ops: Some(ops), moves: core::ptr::null(), nmoves: 0 }
    }
    #[cfg(feature = "testing")]
    pub(super) unsafe fn synthetic<T>(data: &T, ops: &'static SourceOps) -> Self {
        Self { data: core::ptr::from_ref(data).cast(), ops: Some(ops), moves: core::ptr::null(), nmoves: 0 }
    }
    fn scope(&self) -> Option<&'static GranuleOps> {
        match self.ops {
            Some(SourceOps::Scope(ops)) => Some(ops),
            _ => None,
        }
    }
    /// The same granules under the numbers that `moves` gives them.
    ///
    /// # Safety
    /// `moves` must outlive the returned source.
    pub unsafe fn renumbered(self, moves: &[GranuleMove]) -> Self {
        Self { moves: moves.as_ptr(), nmoves: moves.len() as u64, ..self }
    }
    pub(crate) fn parts(&self) -> *mut CScopeParts {
        self.scope().map_or(core::ptr::null_mut(), |_| self.data.cast_mut().cast())
    }
    pub fn has_rows(&self) -> bool {
        #[cfg(feature = "testing")]
        if matches!(self.ops, Some(SourceOps::Synthetic { .. })) {
            return true;
        }
        self.scope().is_some_and(|ops| ops.rows.is_some())
    }
    pub fn has_cube(&self) -> bool {
        self.scope().is_some_and(|ops| ops.cube.is_some())
    }
    pub fn has_members(&self) -> bool {
        self.scope().is_some_and(|ops| ops.members.is_some())
    }
    fn stored(&self, granule: u32) -> Result<Range<u32>, SiftError> {
        if self.moves.is_null() {
            return Ok(granule..u32::MAX);
        }
        // SAFETY: `renumbered` takes a slice that outlives the source.
        let moves = unsafe { sift_pg_base::guard::opt_slice(self.moves, self.nmoves as usize) };
        moves
            .get(moves.partition_point(|m| m.new_base + m.ngranules <= granule))
            .filter(|m| granule >= m.new_base)
            .map(|m| m.old_base + (granule - m.new_base)..m.old_base + m.ngranules)
            .ok_or_else(|| {
                let msg = format!("scope refresh compact: granule {granule} out of range");
                crate::err_of(SiftStatus::ErrInvariant, &msg)
            })
    }
    fn read<T, F: Copy>(
        &self,
        op: impl FnOnce(&'static GranuleOps) -> Option<F>,
        call: impl FnOnce(F, &CScopeParts) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        let Some(op) = self.scope().and_then(op) else {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope granule source: a read it does not have"));
        };
        // SAFETY: the reads hold no Rust value over a call that raises.
        unsafe { pg_try_call(|| call(op, &*self.data.cast())) }?
    }
    pub fn head(&self, granule: u32) -> Result<SiftScopeGranHeadC, SiftError> {
        let g = self.stored(granule)?.start;
        #[cfg(feature = "testing")]
        if let Some(SourceOps::Synthetic { head, .. }) = self.ops {
            return unsafe { head(self.data, g) };
        }
        // SAFETY: `new` ties the parts to the functions, here and below.
        self.read(|ops| Some(ops.head), |head, parts| unsafe { head(parts, g) })
    }
    pub fn rows(&self, granule: u32, rows: &mut SiftScopeRowsFullC) -> Result<(), SiftError> {
        let g = self.stored(granule)?.start;
        #[cfg(feature = "testing")]
        if let Some(SourceOps::Synthetic { rows: read, .. }) = self.ops {
            return unsafe { read(self.data, g, rows) };
        }
        self.read(|ops| ops.rows, |read, parts| unsafe { read(parts, g, rows) })
    }
    pub fn cube(&self, granule: u32) -> Result<SiftScopeGranCubeC, SiftError> {
        let g = self.stored(granule)?.start;
        self.read(|ops| ops.cube, |cube, parts| unsafe { cube(parts, g) })
    }
    /// The entities of a granule with their home keys, at the start of `out`.
    pub fn runs<'a>(&self, granule: u32, out: &'a mut [SiftEntHomeC]) -> Result<&'a [SiftEntHomeC], SiftError> {
        let g = self.stored(granule)?.start;
        let n = self.read(|ops| ops.members.as_ref(), |ops, parts| unsafe { (ops.runs)(parts, g, out) })?;
        Ok(&out[..n as usize])
    }
    /// The newest rows of a ring, at the start of `out`.
    pub fn tail_ring(&self, granule: u32, ring: u32, out: &mut [SiftScopeTailC]) -> Result<u32, SiftError> {
        let g = self.stored(granule)?.start;
        self.read(|ops| ops.members.as_ref(), |ops, parts| unsafe { (ops.tail_ring)(parts, g, ring, out) })
    }
    /// Marks the granules from `first` that may hold one of `members`; false when the source cannot tell.
    pub fn member_mask(&self, members: &[i64], first: u32, mut keep: &mut [bool]) -> Result<bool, SiftError> {
        if self.scope().is_none_or(|ops| ops.member_mask.is_none()) {
            return Ok(false);
        }
        let mut granule = first;
        while !keep.is_empty() {
            let stored = self.stored(granule)?;
            let n = stored.len().min(keep.len());
            let (part, rest) = keep.split_at_mut(n);
            let range = stored.start..stored.start + n as u32;
            self.read(|ops| ops.member_mask, |mask, parts| unsafe { mask(parts, members, range, part) })?;
            granule += n as u32;
            keep = rest;
        }
        Ok(true)
    }
    /// Visits the stored aggregates of whole granules; false when there are none and nothing was visited.
    pub fn part_preagg(&self, granules: Range<u32>, visit: CellVisitor<'_>) -> Result<bool, SiftError> {
        if granules.is_empty() || !self.has_members() {
            return Ok(false);
        }
        let first = self.stored(granules.start)?.start;
        let stored = first..first + granules.len() as u32;
        self.read(|ops| ops.members.as_ref(), |ops, parts| unsafe { (ops.part_preagg)(parts, stored, visit) })
    }
    /// Visits the members of `granules`, some more than once, and leaves out granules that hold none of `pairs`.
    ///
    /// # Safety
    /// `pairs` must be an open pair map.
    pub unsafe fn visit_members(
        &self,
        pairs: *const SiftScopePairMapC,
        granules: Range<u32>,
        visit: &mut dyn FnMut(i64) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        if self.part_preagg(granules.clone(), &mut |cell| visit(cell.member))? {
            return Ok(());
        }
        let mut runs = Vec::new();
        for g in granules {
            check_interrupts()?;
            let head = self.head(g)?;
            let zone = head.member;
            if head.nrows == 0 {
                continue;
            }
            if zone.has_min_max {
                let mut hit = false;
                // SAFETY: the caller's pair map is open.
                unsafe { sift_rs_f2a_spm_range_hits(&*pairs, zone.min, zone.max, &mut hit) }?;
                if !hit {
                    continue;
                }
                if zone.nnull == 0 && zone.min == zone.max {
                    visit(zone.min)?;
                    continue;
                }
            }
            runs.resize(1 << SIFT_GRANULE_ROW_BITS, SiftEntHomeC::default());
            for run in self.runs(g, &mut runs)? {
                visit(run.entity_id)?;
            }
        }
        Ok(())
    }
}
/// Runs `f` with allocations in `cx`, or in the current context when `cx` is null.
///
/// # Safety
/// `cx` must be null or a live memory context.
pub unsafe fn in_context<T>(cx: *mut HostMemCtx, f: impl FnOnce() -> T) -> T {
    // SAFETY: the caller's context is live.
    let _switched = (!cx.is_null()).then(|| unsafe { PgMcxtGuard::switch(cx) });
    f()
}
