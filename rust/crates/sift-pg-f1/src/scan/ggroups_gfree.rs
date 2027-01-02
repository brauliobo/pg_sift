use crate::abi::consts::SIFT_COL_MAX_COLS;
use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{sift_host_current_mcxt, sift_r3_mcxt_delete};
use crate::c::CAbiHost;
use crate::common::allocset_create;
use crate::core::unit_view::UnitView;
use crate::leaf::scan_visibility::damage_data_try;
use crate::scan::gmem::{gkept_find_free_impl, gord_mem_rows_impl, store_order};
use crate::scan::gorder::{ColGOrdMemC, MemKey, gorder_cx_impl};
use core::ptr::NonNull;

use crate::scan::view_mem::sift_rs_scan_load_wbuf;
use crate::scan::{
    GFreeTokC, GOrdPairC, SIFT_CPOINT_TID_MAXOFF, SIFT_GORD_PIN_MAX, cgord_free_cap, cgord_mem_cap, collate_is_c,
    cseg_decode_unit_leaves_try, cseg_gorder_group, cseg_gorder_has, cseg_gorder_ngroups, cseg_gorder_slot,
    cseg_live_try, gkept_stat_bump, host_fail,
};
use crate::seg::segment::Segment;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::cbatch_create_try;
use core::ffi::c_int;
use sift_abi::bits::mask_words;
use sift_abi::col::SIFT_COLS_INT;
use sift_f1_store::chunk::Chunk;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice, PgVec};

const GFREE_HASH: usize = 64;
#[derive(Debug, Copy, Clone)]
struct GroupSeg {
    segment: NonNull<crate::seg::SiftColSegmentC>,
    slot: c_int,
    ngroups: u32,
    at: i64,
    head: i64,
    ok: bool,
}
/// The groups of a column in order, from the segments that list them and the rows that no segment orders.
#[derive(Debug)]
pub struct SiftColGroupsC {
    desc: bool,
    only: Option<i64>,
    segs: Option<PgSlice<'static, GroupSeg>>,
    mem: Option<PgSlice<'static, i64>>,
    memat: i64,
}
struct GOrdSlot<'a> {
    values: PgVec<'a, GOrdPairC>,
    nulls: PgVec<'a, u64>,
}
struct GOrdFree<'a> {
    leaf: c_int,
    gleaf: c_int,
    vals: [i64; SIFT_GORD_PIN_MAX],
    hash: [u8; GFREE_HASH],
    slot: [GOrdSlot<'a>; SIFT_GORD_PIN_MAX],
}

#[inline]
fn gfree_home(g: i64) -> usize {
    (((g as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15u64)) >> 58) as usize
}
/// The chunk of a leaf and its keys.
fn unit_leaf<'a>(view: &UnitView<'a>, col: c_int) -> Result<Option<(Chunk<'a>, Vec<i64>)>, SiftError> {
    let chunk = view.chunk(col as usize)?;
    chunk.map(|chunk| Ok((chunk, chunk.keys(&CAbiHost)?))).transpose()
}
fn gfree_slot(f: &GOrdFree<'_>, g: i64) -> c_int {
    let mut h = gfree_home(g);
    while f.hash[h] != 0 {
        let idx = (f.hash[h] - 1) as usize;
        if f.vals[idx] == g {
            return idx as i32;
        }
        h = (h + 1) % GFREE_HASH;
    }
    -1
}
fn open_unit_view(seg: Segment<'_>, u: u32) -> Result<UnitView<'_>, SiftError> {
    UnitView::open_segment(seg, u)?
        .ok_or_else(|| host_fail(|eb| damage_data_try(c"invalid column unit: unit does not parse", eb)))
}
pub(crate) fn seg_gorder_covers_all(
    seg: Segment<'_>,
    col: c_int,
    check_group: impl FnOnce(c_int) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let slot = cseg_gorder_slot(seg, col, true)?;
    if slot < 0 || !check_group(slot)? {
        return Ok(false);
    }
    let info = crate::seg::seg_checked(seg, |seg| crate::seg::gorder::core_exports::gorder_info(seg, slot))?;
    Ok(info.is_some_and(|(entries, _)| entries == seg.entry.ndocs as u32))
}
fn gord_load_unit(seg: Segment<'_>, u: u32, f: &mut GOrdFree<'_>) -> Result<bool, SiftError> {
    let ref_u = &seg.units()[u as usize];
    let mut view = open_unit_view(seg, u)?;
    let ncols = seg.schema().ncols_raw();
    for col in 0..ncols {
        if col == f.leaf || col == f.gleaf {
            view.fill(seg, u, col as usize)?;
        }
    }
    let mut keys = vec![0u64; ref_u.nrows.max(1) as usize];
    let mut live = vec![0u64; mask_words(ref_u.nrows as usize).max(1)];
    view.keys(ref_u.id, &mut keys)?;
    let values = unit_leaf(&view, f.leaf)?;
    let groups = if f.gleaf >= 0 { unit_leaf(&view, f.gleaf)? } else { None };

    cseg_live_try(seg, u, &mut live)?;
    let is_ovf = |leaf: &Option<(Chunk<'_>, _)>, r| leaf.as_ref().is_some_and(|(chunk, _)| chunk.ovf.get(r));
    let value = |leaf: &Option<(Chunk<'_>, Vec<i64>)>, r: u32| {
        leaf.as_ref().filter(|(chunk, _)| !chunk.nulls.get(r)).map(|(_, keys)| keys[r as usize])
    };
    for (r, &tid) in (0..ref_u.nrows).zip(&keys) {
        if (live[(r / 64) as usize] >> (r % 64)) & 1 == 0 {
            continue;
        }
        if is_ovf(&values, r) || (tid & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF || is_ovf(&groups, r) {
            return Ok(false);
        }
        let si = if f.gleaf >= 0 {
            let Some(group) = value(&groups, r) else {
                continue;
            };
            let at = gfree_slot(f, group);
            if at < 0 {
                continue;
            }
            at as usize
        } else {
            0
        };
        let slots = &mut f.slot;
        match value(&values, r) {
            Some(key) => slots[si].values.push(GOrdPairC { key, tid })?,
            None => slots[si].nulls.push(tid)?,
        }
    }
    Ok(true)
}
pub(crate) fn gord_free_group_values_impl(
    seg: Segment<'_>,
    gcol: c_int,
    vals: &mut PgVec<'_, i64>,
) -> Result<bool, SiftError> {
    let nsb = seg.nsb;
    for u in 0..nsb {
        let ref_u = &seg.units()[u as usize];
        let view = open_unit_view(seg, u)?;
        view.fill(seg, u, gcol as usize)?;
        let mut live = vec![0u64; mask_words(ref_u.nrows as usize).max(1)];
        let leaf = unit_leaf(&view, gcol)?;
        cseg_live_try(seg, u, &mut live)?;
        for r in (0..ref_u.nrows).filter(|r| (live[(r / 64) as usize] >> (r % 64)) & 1 != 0) {
            let Some((chunk, keys)) = leaf.as_ref().filter(|(chunk, _)| !chunk.nulls.get(r)) else {
                return Ok(false);
            };
            if chunk.ovf.get(r) {
                return Ok(false);
            }
            vals.push(keys[r as usize])?;
        }
    }
    Ok(true)
}
fn gfree_loaded(src: &SiftColSourceC, leaf: c_int, gleaf: c_int) -> bool {
    if !src.gfsrc || src.gf_leaf != leaf || src.gf_gleaf != gleaf {
        return false;
    }
    let n = src.gf_n as usize;
    gleaf < 0 || (src.gf_n == src.gpin_n && src.gf_vals[..n] == src.gpin_vals[..n])
}
fn gfree_open(src: &mut SiftColSourceC, leaf: c_int, gleaf: c_int) -> Result<bool, SiftError> {
    unsafe {
        let mut tok = Vec::new();
        for c in &src.cursors {
            if c.gfree {
                let live = crate::seg::seg_checked(c.segment(), crate::seg::core_exports::live_rows)?;
                tok.push(GFreeTokC { seg_gen: c.segment().entry.seg_gen, live });
            }
        }
        let gpin_n: c_int = src.gpin_n;
        let mut hit = [false; SIFT_GORD_PIN_MAX];
        for (v, hit_v) in hit.iter_mut().enumerate().take(gpin_n as usize) {
            let of = MemKey { leaf, gleaf, gval: if gleaf >= 0 { src.gpin_vals[v] } else { 0 } };
            if let Some(pin) = gkept_find_free_impl(src, of, &tok) {
                *hit_v = true;
                gkept_stat_bump(0);
                src.gfmem[v] = Some(pin);
            }
        }
        if hit[..gpin_n as usize].contains(&false) {
            let tmp =
                allocset_create(sift_host_current_mcxt().as_ref(), c"sift cache unordered segment rows")?.into_raw();
            let scratch = sift_pg_base::pg::context(tmp);
            let mut f = GOrdFree {
                leaf,
                gleaf,
                vals: [0; SIFT_GORD_PIN_MAX],
                hash: [0; GFREE_HASH],
                slot: core::array::from_fn(|_| GOrdSlot {
                    values: PgVec::new_in(scratch),
                    nulls: PgVec::new_in(scratch),
                }),
            };
            for (i, &pv_val) in src.gpin_vals[..gpin_n as usize].iter().enumerate() {
                f.vals[i] = pv_val;
                let mut h = gfree_home(pv_val);
                while f.hash[h] != 0 {
                    h = (h + 1) % GFREE_HASH;
                }
                f.hash[h] = (i + 1) as u8;
            }
            let loaded = src.cursors.iter().filter(|c| c.gfree).try_fold(true, |all, c| {
                (0..c.segment().nsb)
                    .try_fold(all, |all, u| Ok::<bool, SiftError>(all && gord_load_unit(c.segment(), u, &mut f)?))
            })?;
            if !loaded {
                drop(f);
                sift_r3_mcxt_delete(tmp);
                return Ok(false);
            }
            for (v, &was_hit) in hit.iter().enumerate().take(gpin_n as usize) {
                if was_hit {
                    continue;
                }
                let gcx = gorder_cx_impl(src)?;
                let cx = sift_pg_base::pg::context(
                    allocset_create(Some(&*gcx), c"sift cache unordered segment order")?.into_raw(),
                );
                let of = MemKey { leaf, gleaf, gval: if gleaf >= 0 { src.gpin_vals[v] } else { 0 } };
                let sl = &mut f.slot[v];
                sl.nulls.sort_unstable();
                let g = ColGOrdMemC::build(cx, of, &sl.values, sl.nulls.iter().copied(), None)?;
                gkept_stat_bump(2);
                src.gfmem[v] = Some(store_order(src, cx, g, of, 0, Some(&tok))?);
            }
            drop(f);
            sift_r3_mcxt_delete(tmp);
        }
        src.gfsrc = true;
        src.gf_leaf = leaf;
        src.gf_gleaf = gleaf;
        src.gf_n = gpin_n;
        let n = gpin_n as usize;
        src.gf_vals[..n].copy_from_slice(&src.gpin_vals[..n]);
        Ok(true)
    }
}
pub(crate) fn gord_mem_load_impl(
    src: &mut SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
    rows: u64,
    collid: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let cx = gorder_cx_impl(src)?;
        let schema: *const SiftColSchema = (*src).schema;
        let direct = ((*schema).cols()[leaf as usize]).store == SIFT_COLS_INT
            && (gleaf < 0 || ((*schema).cols()[gleaf as usize]).store == SIFT_COLS_INT);
        if direct {
            if gfree_loaded(src, leaf, gleaf) {
                return Ok(true);
            }
        } else if !src.gb.is_empty() && src.gb_leaf == leaf && src.gb_gleaf == gleaf {
            return Ok(true);
        }
        let (mut free_rows, mut units) = (0u64, 0u32);
        for c in &src.cursors {
            if c.gfree {
                free_rows += c.segment().entry.ndocs;
                units += c.segment().nsb;
            }
        }
        let is_str = ((*schema).cols()[leaf as usize]).store != SIFT_COLS_INT;
        let non_c = collid != 0 && !collate_is_c(collid);
        if free_rows > cgord_free_cap(is_str) || free_rows + gord_mem_rows_impl(src) > cgord_mem_cap(non_c, rows) {
            return Ok(false);
        }
        if direct {
            return gfree_open(src, leaf, gleaf);
        }
        src.gb_leaf = leaf;
        src.gb_gleaf = gleaf;
        src.gb.clear();
        src.gfsrc = false;
        let mut want = [false; SIFT_COL_MAX_COLS];
        want[leaf as usize] = true;
        if gleaf >= 0 {
            want[gleaf as usize] = true;
        }
        src.gb.reserve(units as usize);
        for c in &src.cursors {
            if !c.gfree {
                continue;
            }
            let nsb = c.segment().nsb;
            for u in 0..nsb {
                let seg = c.segment();
                let b = cbatch_create_try(cx, seg.schema())?;
                host_result!(cseg_decode_unit_leaves_try(seg, u, &want, b))?;
                src.gb.push(NonNull::from(b));
            }
        }
        Ok(true)
    }
}
impl SiftColGroupsC {
    /// Reads the group the segment `j` is at.
    fn seg_head(&mut self, j: usize) -> Result<(), SiftError> {
        let Some(s) = self.segs.as_mut().map(|segs| &mut segs[j]) else { return Ok(()) };
        s.ok = s.at >= 0 && s.at < i64::from(s.ngroups);
        if s.ok {
            // SAFETY: the cursors are the segments of the open source.
            let seg = unsafe { Segment::from_ref(s.segment.as_ref()) };
            let (slot, at) = (s.slot, s.at as u32);
            s.head = crate::seg::seg_checked(seg, |seg| crate::seg::gorder::core::gorder_group_at(seg, slot, at))?.0;
        }
        Ok(())
    }
    fn mem_head(&self) -> Option<i64> {
        self.mem.as_ref().filter(|_| self.memat >= 0).and_then(|m| m.get(self.memat as usize).copied())
    }
    /// The next group in the order of the scan.
    pub(crate) fn next(&mut self) -> Result<Option<i64>, SiftError> {
        if let Some(only) = self.only.take() {
            return Ok(Some(only));
        }
        let Some(segs) = &self.segs else { return Ok(None) };
        let heads = segs.iter().filter(|s| s.ok).map(|s| s.head).chain(self.mem_head());
        let Some(best) = (if self.desc { heads.max() } else { heads.min() }) else { return Ok(None) };
        let step = if self.desc { -1 } else { 1 };
        for j in 0..segs.len() {
            let Some(s) = self.segs.as_mut().map(|segs| &mut segs[j]) else { break };
            if s.ok && s.head == best {
                s.at += step;
                self.seg_head(j)?;
            }
        }
        if self.mem_head() == Some(best) {
            self.memat += step;
        }
        Ok(Some(best))
    }
}
/// Opens the groups of `gcol` whose rows have an order of `kcol`, or `None` when the segments cannot give them.
pub(crate) fn sift_rs_col_gorder_groups_open<'a>(
    src: &mut SiftColSourceC,
    gcol: c_int,
    kcol: c_int,
    only: Option<i64>,
    desc: bool,
    cxt: McxtRef<'static>,
) -> Result<Option<&'a mut SiftColGroupsC>, SiftError> {
    unsafe {
        let nseg: c_int = src.cursors.len() as c_int;
        let (mut freerows, mut nfree) = (0u64, 0);
        for cur in &src.cursors {
            let seg = cur.segment();
            if !cseg_gorder_has(seg, kcol) {
                nfree += 1;
                freerows += (*seg).entry.ndocs;
                continue;
            }
            if !seg_gorder_covers_all(seg, kcol, |slot| Ok(cseg_gorder_group(seg, slot)? == gcol))? {
                return Ok(None);
            }
        }
        if nfree == nseg || freerows > cgord_free_cap(false) || src.mem_partial {
            return Ok(None);
        }
        if !src.mem_loaded {
            sift_rs_scan_load_wbuf(src)?;
        }
        let mut memrows = freerows;
        for cm in &src.mem {
            let bv = crate::abi::F1BatchView::from_ref(cm.b.as_ref());
            let gv = &bv.cols()[gcol as usize];
            for r in 0..(bv.rows() as u32) {
                if !bv.dead(r) && (gv.ovf.get(r) || gv.nulls.get(r)) {
                    return Ok(None);
                }
            }
            memrows += bv.rows() as u64;
        }
        let groups = SiftColGroupsC { desc, only, segs: None, mem: None, memat: 0 };
        let c = cxt.boxed(groups)?.leak();
        if only.is_some() {
            return Ok(Some(c));
        }
        let mut segs = PgVec::with_capacity_in(cxt, src.cursors.len())?;
        for cur in &src.cursors {
            let seg = cur.segment();
            if cseg_gorder_has(seg, kcol) {
                let slot = cseg_gorder_slot(seg, kcol, true)?;
                let ngroups = cseg_gorder_ngroups(seg, slot);
                let at = if desc { i64::from(ngroups) - 1 } else { 0 };
                segs.push(GroupSeg { segment: cur.segment, slot, ngroups, at, head: 0, ok: false })?;
            }
        }
        let count = segs.len();
        c.segs = Some(segs.into_slice()?);
        for j in 0..count {
            c.seg_head(j)?;
        }
        if memrows > 0 {
            let mut members = PgVec::with_capacity_in(cxt, memrows as usize)?;
            for cm in &src.mem {
                let bv = crate::abi::F1BatchView::from_ref(cm.b.as_ref());
                let keys = bv.column_keys(gcol as usize);
                for r in 0..(bv.rows() as u32) {
                    if !bv.dead(r) {
                        members.push(keys[r as usize])?;
                    }
                }
            }
            for cur in &src.cursors {
                let seg = cur.segment();
                if !cseg_gorder_has(seg, kcol) && !gord_free_group_values_impl(seg, gcol, &mut members)? {
                    return Ok(None);
                }
            }
            members.sort_unstable();
            let mut prev = None;
            let uniq = sift_pg_base::guard::retain_prefix(&mut members, |&v| prev.replace(v) != Some(v));
            c.memat = if desc { uniq as i64 - 1 } else { 0 };
            c.mem = Some(cxt.copy_slice(&members[..uniq])?);
        }
        Ok(Some(c))
    }
}
