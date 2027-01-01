use crate::abi::consts::SIFT_COL_MAX_COLS;
use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{sift_host_current_mcxt, sift_r3_mcxt_delete};
use crate::c::CAbiHost;
use crate::common::allocset_create;
use crate::core::{SiftCUnitViewC, SiftColBatchC};
use crate::leaf::scan_visibility::damage_data_try;
use crate::scan::gmem::{gkept_find_free_impl, gkept_store_free_impl, gkept_use_impl, gord_mem_rows_impl};
use crate::scan::gorder::{ColGOrdMemC, MemKey, ctx_slice, gorder_cx_impl};
use crate::scan::source::seg_nsb;
use crate::scan::view_mem::sift_rs_scan_load_wbuf;
use crate::scan::{
    ColCursorC, GFreeTokC, GOrdPairC, SIFT_CPOINT_TID_MAXOFF, SIFT_GORD_PIN_MAX, bit_test, cbatch_dead, cgord_free_cap,
    cgord_mem_cap, collate_is_c, cseg_decode_unit_leaves_try, cseg_gorder_group, cseg_gorder_has, cseg_gorder_info_try,
    cseg_gorder_ngroups, cseg_gorder_slot, cseg_live_try, cseg_unit_fill_try, cseg_unit_view_try, gkept_stat_bump,
    host_fail,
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
use sift_pg_base::zero::FromZeros;
const GFREE_HASH: usize = 64;
#[derive(Debug, Copy, Clone)]
struct GroupSeg {
    slot: c_int,
    ngroups: u32,
    at: i64,
    head: i64,
    ok: bool,
}
/// The groups of a column in order, from the segments that list them and the rows that no segment orders.
#[derive(Debug)]
pub struct SiftColGroupsC {
    cursors: &'static [ColCursorC],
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
unsafe fn unit_leaf(view: &SiftCUnitViewC, col: c_int) -> Result<Option<(Chunk<'_>, Vec<i64>)>, SiftError> {
    // SAFETY: the caller holds the segment of the view, and has filled in the chunk of the leaf.
    let chunk = unsafe { crate::core::unit_read::unit_chunk(view, col as usize) }?;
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
pub(crate) unsafe fn open_unit_view(seg: Segment<'_>, u: u32) -> Result<SiftCUnitViewC, SiftError> {
    let mut view = <SiftCUnitViewC as FromZeros>::new_zeroed();
    let ok_view = cseg_unit_view_try(seg, u, &mut view)?;
    if !ok_view {
        return Err(host_fail(|eb| damage_data_try(c"invalid column unit: unit does not parse", eb)));
    }
    Ok(view)
}
pub(crate) unsafe fn fill_unit_chunk_if_present(
    seg: Segment<'_>,
    u: u32,
    view: &SiftCUnitViewC,
    col: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let len = *view.chunk_len.add(col as usize);
        if len > 0 {
            host_result!(cseg_unit_fill_try(seg, u, *view.chunk_off.add(col as usize), len))?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn seg_gorder_covers_all(
    seg: Segment<'_>,
    col: c_int,
    check_group: impl FnOnce(c_int) -> bool,
) -> Result<bool, SiftError> {
    unsafe {
        let slot = cseg_gorder_slot(seg, col, true);
        if slot < 0 || !check_group(slot) {
            return Ok(false);
        }
        let (mut entries, mut values, mut has) = (0u32, 0u32, false);
        cseg_gorder_info_try(seg, slot, &mut entries, &mut values, &mut has)?;
        Ok(has && entries == (*seg).entry.ndocs as u32)
    }
}
unsafe fn gord_load_unit(seg: Segment<'_>, u: u32, f: &mut GOrdFree<'_>) -> Result<bool, SiftError> {
    unsafe {
        let ref_u = &*(*seg).sbdir.add(u as usize);
        let mut view = open_unit_view(seg, u)?;
        let ncols = seg.schema().ncols_raw();
        for col in 0..ncols {
            if col == f.leaf || col == f.gleaf {
                fill_unit_chunk_if_present(seg, u, &view, col)?;
            }
        }
        let mut keys = vec![0u64; ref_u.nrows.max(1) as usize];
        let mut live = vec![0u64; mask_words(ref_u.nrows as usize).max(1)];
        crate::core::unit_read::unit_keys(&mut view, ref_u.id, &mut keys)?;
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
}
pub(crate) unsafe fn gord_free_group_values_impl(
    seg: Segment<'_>,
    gcol: c_int,
    vals: &mut PgVec<'_, i64>,
) -> Result<bool, SiftError> {
    unsafe {
        let nsb = seg_nsb(&*seg);
        for u in 0..nsb {
            let ref_u = &*(*seg).sbdir.add(u as usize);
            let view = open_unit_view(seg, u)?;
            fill_unit_chunk_if_present(seg, u, &view, gcol)?;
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
}
fn gfree_loaded(src: &SiftColSourceC, leaf: c_int, gleaf: c_int) -> bool {
    if !src.gfsrc || src.gf_leaf != leaf || src.gf_gleaf != gleaf {
        return false;
    }
    let n = src.gf_n as usize;
    gleaf < 0 || (src.gf_n == src.gpin_n && src.gf_vals[..n] == src.gpin_vals[..n])
}
unsafe fn gfree_open(src: &mut SiftColSourceC, leaf: c_int, gleaf: c_int) -> Result<bool, SiftError> {
    unsafe {
        let nseg: c_int = src.nseg;
        let segs: *mut ColCursorC = src.seg;
        let mut tok = Vec::new();
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if (*c).gfree {
                let live = crate::seg::seg_checked(Segment::from_ref(&*(*c).seg), crate::seg::core_exports::live_rows)?;
                tok.push(GFreeTokC { seg_gen: (*(*c).seg).entry.seg_gen, live });
            }
        }
        let gpin_n: c_int = src.gpin_n;
        let mut hit = [false; SIFT_GORD_PIN_MAX];
        for (v, hit_v) in hit.iter_mut().enumerate().take(gpin_n as usize) {
            let of = MemKey { leaf, gleaf, gval: if gleaf >= 0 { src.gpin_vals[v] } else { 0 } };
            if let Some(k) = gkept_find_free_impl(src, of, &tok) {
                *hit_v = true;
                gkept_stat_bump(0);
                src.gfmem[v] = gkept_use_impl(src, k)?.as_ptr();
            }
        }
        if hit[..gpin_n as usize].contains(&false) {
            let tmp = allocset_create(sift_host_current_mcxt().as_ref(), c"sift cache unordered segment rows")?;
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
            let loaded = (0..nseg as usize).map(|i| &*segs.add(i)).filter(|c| c.gfree).try_fold(true, |all, c| {
                (0..seg_nsb(&*c.seg)).try_fold(all, |all, u| {
                    Ok::<bool, SiftError>(all && gord_load_unit(Segment::from_ref(&*c.seg), u, &mut f)?)
                })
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
                let cx =
                    sift_pg_base::pg::context(allocset_create(Some(&*gcx), c"sift cache unordered segment order")?);
                let of = MemKey { leaf, gleaf, gval: if gleaf >= 0 { src.gpin_vals[v] } else { 0 } };
                let sl = &mut f.slot[v];
                sl.nulls.sort_unstable();
                let g = ColGOrdMemC::build(cx, of, &sl.values, sl.nulls.iter().copied(), None)?;
                gkept_stat_bump(2);
                gkept_store_free_impl(src, cx, g, of, &tok, v)?;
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
pub(crate) unsafe fn gord_mem_load_impl(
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
        } else if src.ngb > 0 && src.gb_leaf == leaf && src.gb_gleaf == gleaf {
            return Ok(true);
        }
        let nseg: c_int = src.nseg;
        let segs: *mut ColCursorC = src.seg;
        let (mut free_rows, mut units) = (0u64, 0u32);
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if (*c).gfree {
                free_rows += (*(*c).seg).entry.ndocs;
                units += seg_nsb(&*(*c).seg);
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
        src.ngb = 0;
        src.gfsrc = false;
        let mut want = [false; SIFT_COL_MAX_COLS];
        want[leaf as usize] = true;
        if gleaf >= 0 {
            want[gleaf as usize] = true;
        }
        let gb = sift_pg_base::pg::mem::alloc_typed_in::<*mut SiftColBatchC>(cx.as_ptr(), units as usize + 1, false)?;
        src.gb = gb;
        let mut ngb = 0usize;
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if !(*c).gfree {
                continue;
            }
            let nsb = seg_nsb(&*(*c).seg);
            for u in 0..nsb {
                let seg = Segment::from_ref(&*(*c).seg);
                let b = cbatch_create_try(cx, seg.schema())?;
                host_result!(cseg_decode_unit_leaves_try(seg, u, &want, b))?;
                *gb.add(ngb) = b;
                ngb += 1;
            }
        }
        src.ngb = ngb as i32;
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
            let seg = unsafe { Segment::from_ref(&*self.cursors[j].seg) };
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
        for j in 0..self.cursors.len() {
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
pub(crate) unsafe fn sift_rs_col_gorder_groups_open<'a>(
    src: &mut SiftColSourceC,
    gcol: c_int,
    kcol: c_int,
    only: Option<i64>,
    desc: bool,
    cxt: McxtRef<'static>,
) -> Result<Option<&'a mut SiftColGroupsC>, SiftError> {
    unsafe {
        let nseg: c_int = src.nseg;
        let cursors: &'static [ColCursorC] = sift_pg_base::guard::opt_slice(src.seg, nseg.max(0) as usize);
        let (mut freerows, mut nfree) = (0u64, 0);
        for cur in cursors {
            let seg = Segment::from_ref(&*cur.seg);
            if !cseg_gorder_has(seg, kcol) {
                nfree += 1;
                freerows += (*seg).entry.ndocs;
                continue;
            }
            if !seg_gorder_covers_all(seg, kcol, |slot| cseg_gorder_group(seg, slot) == gcol)? {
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
        let sv = crate::abi::F1SourceView::from_ref(src);
        for cm in sv.mems() {
            let bv = crate::abi::F1BatchView::from_ref(&*cm.b);
            let b = bv.raw();
            let gv = &bv.cols()[gcol as usize];
            for r in 0..(bv.rows() as u32) {
                if !cbatch_dead(b, r) && (bit_test(gv.ovf, r) || bit_test(gv.nulls, r)) {
                    return Ok(None);
                }
            }
            memrows += bv.rows() as u64;
        }
        let groups = SiftColGroupsC { cursors, desc, only, segs: None, mem: None, memat: 0 };
        let c = cxt.boxed(groups)?.leak();
        if only.is_some() {
            return Ok(Some(c));
        }
        let mut segs = ctx_slice(cxt, cursors.len(), GroupSeg { slot: 0, ngroups: 0, at: 0, head: 0, ok: false })?;
        for (s, cur) in segs.iter_mut().zip(cursors) {
            let seg = Segment::from_ref(&*cur.seg);
            if cseg_gorder_has(seg, kcol) {
                s.slot = cseg_gorder_slot(seg, kcol, true);
                s.ngroups = cseg_gorder_ngroups(seg, s.slot);
                s.at = if desc { i64::from(s.ngroups) - 1 } else { 0 };
            }
        }
        c.segs = Some(segs);
        for (j, cur) in cursors.iter().enumerate() {
            if cseg_gorder_has(Segment::from_ref(&*cur.seg), kcol) {
                c.seg_head(j)?;
            }
        }
        if memrows > 0 {
            let mut members = PgVec::with_capacity_in(cxt, memrows as usize)?;
            for cm in sv.mems() {
                let bv = crate::abi::F1BatchView::from_ref(&*cm.b);
                let b = bv.raw();
                let gv = &bv.cols()[gcol as usize];
                for r in 0..(bv.rows() as u32) {
                    if !cbatch_dead(b, r) {
                        members.push(*gv.key.add(r as usize))?;
                    }
                }
            }
            for cur in sv.segs() {
                let seg = Segment::from_ref(&*cur.seg);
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
