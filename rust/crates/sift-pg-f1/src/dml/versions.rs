//! The insert versions of rows in segments that are not frozen yet.
use crate::abi::src::SiftDirSnapshotC;
use crate::dml::c_prims::small_mcxt;
use crate::dml::core_orch::F1TblRel;
use crate::dml::gcache::with_gcache;
use crate::dml::leaf::SIFT_SB_PAGES;
use crate::dml::mvcc::unit_inserts;
use crate::dml::seg_layout::seg_is_unfrozen;
use crate::dml::seg_maint::segs_of;
use crate::dml::segment::OpenSegment;
use crate::store::types::CSiftSegEntry;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_table_f1::gcache_engine::F1VerGroup;
use sift_table_f1::mvcc::VerState;
use sift_table_f1::relcache::PageVersions;
use std::rc::Rc;
#[derive(Debug)]
struct VersionGroup {
    entry: CSiftSegEntry,
    units: Rc<F1VerGroup>,
}
/// The unfrozen segments of one directory. It reads the versions of one unit at a time.
#[derive(Debug)]
pub(crate) struct SegmentVersions {
    rel: *mut HostRel,
    cxt: *mut HostMemCtx,
    groups: Vec<VersionGroup>,
    open: Option<(usize, OpenSegment)>,
    unit: Option<(usize, u32)>,
    xmin: Vec<u32>,
    cmin: Vec<u32>,
}
fn is_unfrozen(s: &CSiftSegEntry) -> bool {
    seg_is_unfrozen(u32::from(s.kind), u32::from(s.flags), u32::from(s.format), s.reserved)
}
fn read_group(rel: &HostRel, entry: &CSiftSegEntry) -> Result<F1VerGroup, SiftError> {
    let cx = small_mcxt(c"sift_table versions")?;
    // SAFETY: `rel` is open, `cx` is new, and the segment closes before `cx` is dropped.
    let mut seg = unsafe { OpenSegment::open(rel.as_ptr(), entry, cx.mcxt().as_ptr())? };
    let sbs: Vec<u32> = seg.units().iter().map(|u| u.id).collect();
    let sums = (0..sbs.len() as u32).map(|u| seg.version_summary(u)).collect::<Result<_, _>>()?;
    Ok(F1VerGroup { gen_id: entry.generation, sbs, sums })
}
impl SegmentVersions {
    /// The versions of the segments of `dir`, kept in `cxt`.
    pub(crate) fn build(
        rel: &HostRel,
        st: &F1TblRel,
        dir: &SiftDirSnapshotC,
        cxt: &HostMemCtx,
    ) -> Result<*mut Self, SiftError> {
        let (st_raw, segs, current) = (st.as_host(), segs_of(dir), st.dir_segs_copy());
        let mut groups = Vec::new();
        for entry in segs.iter().filter(|s| is_unfrozen(s)) {
            let units = match with_gcache(st_raw, |gc| gc.ver_group(entry.generation).cloned()) {
                Some(units) => units,
                None => {
                    let group = read_group(rel, entry)?;
                    with_gcache(st_raw, |gc| gc.insert_ver_group(group))
                }
            };
            groups.push(VersionGroup { entry: *entry, units });
        }
        let live: Vec<u64> = segs.iter().chain(&current).map(|s| s.generation).collect();
        with_gcache(st_raw, |gc| gc.retain_ver_groups(&live));
        let versions = Self {
            rel: rel.as_ptr(),
            cxt: cxt.as_ptr(),
            groups,
            open: None,
            unit: None,
            xmin: Vec::new(),
            cmin: Vec::new(),
        };
        // SAFETY: the context drops the value before its memory goes.
        unsafe { Ok(crate::pg::mcxt::pg_own_box(cxt.as_ptr(), versions)?.0) }
    }
    fn find(&self, sb: u32) -> Option<(usize, u32)> {
        let unit = |g: &VersionGroup| g.units.sbs.binary_search(&sb).ok();
        self.groups.iter().enumerate().find_map(|(i, g)| Some((i, unit(g)? as u32)))
    }
    /// What the snapshot makes of all inserts of a superblock.
    pub(crate) fn superblock_state(&self, snap: Option<&HostSnap>, sb: u32) -> Result<VerState, SiftError> {
        let Some((g, u)) = self.find(sb) else {
            return Ok(VerState::All);
        };
        // SAFETY: the relation stays open as long as the context of this value.
        unit_inserts(unsafe { &*self.rel }, snap, &self.groups[g].units.sums[u as usize])
    }
    fn segment(&mut self, group: usize) -> Result<&mut OpenSegment, SiftError> {
        if self.open.as_ref().is_none_or(|(g, _)| *g != group) {
            self.open = None;
            // SAFETY: the relation stays open as long as the context of this value.
            let seg = unsafe { OpenSegment::open(self.rel, &self.groups[group].entry, self.cxt) }?;
            return Ok(&mut self.open.insert((group, seg)).1);
        }
        self.open.as_mut().map(|(_, seg)| seg).ok_or_else(|| SiftError::invariant("no open segment"))
    }
    /// The versions of the rows of one block.
    pub(crate) fn page(&mut self, vblock: u32) -> Result<PageVersions<'_>, SiftError> {
        let Some((group, unit)) = self.find(vblock / SIFT_SB_PAGES) else {
            return Ok(PageVersions::default());
        };
        if !self.groups[group].units.sums[unit as usize].any {
            return Ok(PageVersions::default());
        }
        if self.unit != Some((group, unit)) {
            self.unit = None;
            let (mut xmin, mut cmin) = (core::mem::take(&mut self.xmin), core::mem::take(&mut self.cmin));
            self.segment(group)?.read_versions(unit, &mut xmin, &mut cmin)?;
            (self.xmin, self.cmin, self.unit) = (xmin, cmin, Some((group, unit)));
        }
        let Some((first, offmask)) = self.segment(group)?.block_rows(unit, vblock)? else {
            return Ok(PageVersions::default());
        };
        Ok(PageVersions { xmin: &self.xmin, cmin: &self.cmin, first, offmask })
    }
}
