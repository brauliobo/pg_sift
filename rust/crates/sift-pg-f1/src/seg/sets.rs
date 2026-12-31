//! The small-set summaries, sorted runs and sketches of the units of a segment.
use crate::abi::bm::{
    HLL_MAGIC, RUNS_IDENT, RUNS_MAGIC, RUNS_ORD, SETS_BLOOM, SETS_EXACT, SETS_MAGIC, SETS_PRES, SIFT_COL_FORMAT_HLL,
    SIFT_COL_FORMAT_KTAB, SIFT_COL_FORMAT_RUNS, SIFT_COL_FORMAT_SETS, SetsHeaderC, SetsLeafC, sift_r3_mcxt_create,
};
use crate::common::align8_u64;
use crate::core::ctest::{COL_TEST_LUT, COL_TEST_RANGE, COL_TEST_SET, SiftCTestC};
use crate::core::{SIFT_COLZ_INLINE, SIFT_COLZ_OVERFLOW, bit_test};
use crate::host::{sift_cseg_sets_find, sift_cseg_sets_keep};
use crate::seg::blob::{Blob, BlobSection, read_offsets};
use crate::seg::pagg::{pagg_start, seg_pagg_header_impl, seg_within};
use crate::seg::segment::Segment;
use crate::seg::zone_prune::leaf_zones;
use crate::seg::{
    HLL_DENSE, HLL_LIST, LeafBlobs, SIFT_CRUN_HDR, SIFT_CSET_EXACT_K, SIFT_CSET_LIMIT_MAX, SIFT_CSET_PROBES, SegPriv,
    as_cells, head_cached, seg_corrupt,
};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::runs::{SiftCRunC, sift_crun_head, sift_crun_leaf_ok};
use crate::table::col::setsum::{SiftCSetC, sift_cset_leaf_ok};
use crate::table::col::setsum_query::{sift_cset_may_hold, sift_cset_members, sift_cset_open, sift_cset_span};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::sys::hll::sift_hll_leaf_ok;
const SET_PROBE_KEYS: usize = 64;
const SET_PROBE_WORK: u64 = 4 * 1024 * 1024;
const SET_OPEN_MAX: u64 = 1 << 20;
const SET_MEMO_N: usize = 4;
/// The small-set summary of a unit.
#[derive(Copy, Clone)]
enum UnitSet {
    Unseen,
    Missing,
    Open(SiftCSetC),
}
/// The small-set summaries of all units of a leaf, which the backend keeps for later uses of the segment.
struct OpenSets<'c> {
    starts: &'c [u64],
    blobs: &'c [u8],
    units: &'c [Cell<UnitSet>],
    /// For each of `ranges` and each unit: 0 not tested, 1 may hold a key of the range, 2 holds none.
    memo: &'c [Cell<u8>],
    ranges: [Cell<(i64, i64)>; SET_MEMO_N],
    next_range: Cell<usize>,
}
/// A part of the pre-aggregates that has a blob for each unit of some leaves.
pub(crate) struct LeafPart {
    what: &'static str,
    magic: u32,
    flags: u32,
    format: u8,
    version: u32,
    slot: usize,
    leaf_ok: unsafe fn(*const SiftColSchema, *const SiftColDef) -> bool,
    kept: for<'a, 's> fn(&'a SegPriv<'s>) -> &'a LeafBlobs<'s>,
}
unsafe fn hll_leaf_ok_wrap(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    unsafe { sift_hll_leaf_ok(s.cast(), d) }
}
pub(crate) const SETS: LeafPart = LeafPart {
    what: "small-set summaries",
    magic: SETS_MAGIC,
    flags: SETS_EXACT | SETS_BLOOM | SETS_PRES,
    format: SIFT_COL_FORMAT_SETS,
    version: 3,
    slot: 2,
    leaf_ok: sift_cset_leaf_ok,
    kept: |state| &state.sets,
};
pub(crate) const RUNS: LeafPart = LeafPart {
    what: "sorted runs",
    magic: RUNS_MAGIC,
    flags: RUNS_ORD | RUNS_IDENT,
    format: SIFT_COL_FORMAT_RUNS,
    version: 5,
    slot: 6,
    leaf_ok: sift_crun_leaf_ok,
    kept: |state| &state.runs,
};
pub(crate) const SKETCHES: LeafPart = LeafPart {
    what: "sketches",
    magic: HLL_MAGIC,
    flags: HLL_LIST | HLL_DENSE,
    format: SIFT_COL_FORMAT_HLL,
    version: 7,
    slot: 12,
    leaf_ok: hll_leaf_ok_wrap,
    kept: |state| &state.sketches,
};
#[inline]
pub(crate) fn crun_bytes(kind: u8, n: u32) -> u64 {
    if kind == 1 {
        let w: u64 = if n <= 256 {
            1
        } else if n <= 65536 {
            2
        } else {
            4
        };
        (SIFT_CRUN_HDR as u64) + u64::from(n) * w
    } else {
        SIFT_CRUN_HDR as u64
    }
}
pub(super) unsafe fn create_small_mcxt(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
) -> Result<*mut HostMemCtx, SiftError> {
    unsafe { sift_r3_mcxt_create(parent, name, true) }
}
/// How far a part is behind the header of the pre-aggregates, and its bytes. None: the segment does not have it.
fn part_span(seg: Segment<'_>, format: u8, version: u32, slot: usize) -> Result<Option<(u64, u64)>, SiftError> {
    if seg.entry.format < format {
        return Ok(None);
    }
    let h = seg_pagg_header_impl(seg)?;
    if h.version < version {
        return Ok(None);
    }
    let at = h.ncols as usize + slot;
    Ok(Some((h.lagg_off(at), h.lagg_off(at + 1))).filter(|&(off, _)| off != 0))
}
/// Where the key tables are in the stream, and their bytes.
pub(crate) fn key_tables_span(seg: Segment<'_>) -> Result<Option<(u64, u64)>, SiftError> {
    Ok(part_span(seg, SIFT_COL_FORMAT_KTAB, 8, 14)?.map(|(off, bytes)| (pagg_start(seg) + off, bytes)))
}
#[cfg(feature = "testing")]
pub(crate) fn super_span(seg: Segment<'_>) -> Result<Option<(u64, u64)>, SiftError> {
    Ok(part_span(seg, 0, 4, 4)?.map(|(off, bytes)| (pagg_start(seg) + off, bytes)))
}
impl LeafPart {
    #[cfg(feature = "testing")]
    pub(crate) fn span(&self, seg: Segment<'_>) -> Result<Option<(u64, u64)>, SiftError> {
        part_span(seg, self.format, self.version, self.slot)
    }
    /// Reads the records of the leaves; `off` is where the part starts behind the header, `room` its bytes.
    fn read_records<'s>(&self, seg: Segment<'s>, off: u64, room: u64) -> Result<&'s [SetsLeafC], SiftError> {
        let (what, columns) = (self.what, seg.columns());
        let at = pagg_start(seg) + off;
        let sh: SetsHeaderC = seg.read_one(at)?;
        let records_end = size_of::<SetsHeaderC>() as u64 + u64::from(sh.nleaves) * size_of::<SetsLeafC>() as u64;
        if sh.magic != self.magic
            || sh.version != 1
            || sh.nsb != seg.nsb
            || sh.nleaves < 1
            || sh.nleaves as usize > columns.len()
            || records_end > room
        {
            return Err(seg_corrupt(format!(
                "The {what} start with 0x{:08x}, version {}, {} leaves, {} units.",
                sh.magic, sh.version, sh.nleaves, sh.nsb
            )));
        }
        let mut rec = vec![SetsLeafC::default(); sh.nleaves as usize];
        seg.read(at + size_of::<SetsHeaderC>() as u64, &mut rec)?;
        let out = seg.memory().alloc_slice(&vec![SetsLeafC::default(); columns.len()])?;
        let starts_bytes = u64::from(seg.nsb + 1) * 8;
        let (mut lowest, mut prev) = (off + records_end, -1i64);
        for (i, r) in rec.iter().enumerate() {
            let valid_leaf = (r.leaf as usize) < columns.len()
                && i64::from(r.leaf) > prev
                && r.flags != 0
                && (r.flags & !self.flags) == 0
                // SAFETY: an open segment has its schema, and the leaf is one of its leaves.
                && unsafe { (self.leaf_ok)(seg.schema, &columns[r.leaf as usize]) };
            if !valid_leaf {
                return Err(seg_corrupt(format!(
                    "The {what} record {i} names leaf {}, which cannot have one.",
                    r.leaf
                )));
            }
            if r.dir_off < lowest
                || !r.dir_off.is_multiple_of(8)
                || !seg_within(room, r.dir_off.wrapping_sub(off), starts_bytes, r.bytes)
            {
                return Err(seg_corrupt(format!(
                    "The {what} of leaf {} ({} bytes at {}) lie outside the section.",
                    r.leaf, r.bytes, r.dir_off
                )));
            }
            lowest = align8_u64(r.dir_off + starts_bytes + r.bytes);
            prev = i64::from(r.leaf);
            out[r.leaf as usize] = *r;
        }
        if lowest != off + room {
            return Err(seg_corrupt(format!("The {what} end at {lowest}, not at the {} the section has.", off + room)));
        }
        Ok(out)
    }
    /// The record of leaf `col`. None: the leaf has no blobs.
    pub(crate) fn leaf(&self, seg: Segment<'_>, col: c_int) -> Result<Option<SetsLeafC>, SiftError> {
        let Some((off, bytes)) = part_span(seg, self.format, self.version, self.slot)? else {
            return Ok(None);
        };
        let kept = (self.kept)(seg.state());
        let records = match kept.records.get() {
            Some(records) => records,
            None => {
                let records = self.read_records(seg, off, bytes)?;
                kept.starts.set(as_cells(seg.memory().alloc_slice(&vec![None; records.len()])?));
                kept.records.set(Some(records));
                records
            }
        };
        Ok(Some(records[col as usize]).filter(|record| record.dir_off != 0))
    }
    /// The kinds of blobs that leaf `col` has.
    pub(crate) fn kinds(&self, seg: Segment<'_>, col: c_int) -> Result<u32, SiftError> {
        Ok(self.leaf(seg, col)?.map_or(0, |record| record.flags))
    }
    /// The blob of leaf `col` for unit `u`, empty when there is none.
    pub(crate) fn blob<'s>(&self, seg: Segment<'s>, col: c_int, u: u32) -> Result<Blob<'s>, SiftError> {
        let kept = (self.kept)(seg.state());
        let Some(SetsLeafC { dir_off, bytes, .. }) = self.leaf(seg, col)? else {
            return Ok(Blob::empty(&kept.room));
        };
        let starts = &kept.starts.get()[col as usize];
        let blob = BlobSection { count: seg.nsb, dir_off, bytes }.read(seg, u, 0..u64::MAX, starts, &kept.room)?;
        let end = starts.get().and_then(<[u64]>::last).copied();
        match end.filter(|&end| end != bytes) {
            Some(end) => Err(seg_corrupt(format!(
                "The directory of the {} of leaf {col} ends at {end}, not at {bytes}.",
                self.what
            ))),
            None => Ok(blob),
        }
    }
}
/// The sorted run of leaf `col` in unit `u`, and where it is in the stream.
pub(crate) fn unit_run(seg: Segment<'_>, col: c_int, u: u32) -> Result<Option<(SiftCRunC, u64)>, SiftError> {
    let Some(rl) = RUNS.leaf(seg, col)? else {
        return Ok(None);
    };
    let base = pagg_start(seg) + rl.dir_off;
    let slot = &seg.state().runs.starts.get()[col as usize];
    let starts = match slot.get() {
        Some(starts) => starts,
        None => {
            let label = format!("sorted-run directory of leaf {col}");
            let starts = read_offsets(seg, base, seg.nsb, rl.bytes, &label)?;
            slot.set(Some(starts));
            starts
        }
    };
    let (first, end) = (starts[u as usize], starts[u as usize + 1]);
    if first == end {
        return Ok(None);
    }
    let (at, len) = (base + u64::from(seg.nsb + 1) * 8 + first, end - first);
    if len > u64::from(u32::MAX) {
        return Err(seg_corrupt(format!("The sorted run of leaf {col} in unit {u} is {len} bytes.")));
    }
    let mut head = [0u8; SIFT_CRUN_HDR as usize];
    seg.read(at, &mut head[..(SIFT_CRUN_HDR as u64).min(len) as usize])?;
    let Some(run) = sift_crun_head(&head, len as u32, seg.units()[u as usize].nrows) else {
        return Err(seg_corrupt(format!("The sorted run of leaf {col} in unit {u} is malformed.")));
    };
    Ok(Some((run, at)))
}
/// The small-set summary in `blob`, which points into it.
pub(crate) fn open_set(blob: &[u8], col: c_int, u: u32) -> Result<SiftCSetC, SiftError> {
    let mut set = SiftCSetC::default();
    // SAFETY: the bytes are those of `blob`.
    if !unsafe { sift_cset_open(blob.as_ptr(), blob.len() as u32, &mut set) } {
        return Err(seg_corrupt(format!("The small-set summary of leaf {col} in unit {u} is malformed.")));
    }
    Ok(set)
}
/// # Safety
/// The bytes of `s` and the lists of `t` are there.
unsafe fn set_may_pass(s: &SiftCSetC, t: &SiftCTestC, codes: Option<&[i64]>) -> bool {
    unsafe {
        match t.kind {
            COL_TEST_RANGE => sift_cset_may_hold(s, t.lo, t.hi),
            COL_TEST_SET => {
                let (mut lo, mut hi) = (0i64, 0i64);
                let span = sift_cset_span(s, &mut lo, &mut hi);
                let slice = crate::guard::opt_slice(t.set, t.nset as usize);
                let start = if span { slice.partition_point(|&v| v < lo) } else { 0 };
                for &val in &slice[start..] {
                    if span && val > hi {
                        break;
                    }
                    if sift_cset_may_hold(s, val, val) {
                        return true;
                    }
                }
                false
            }
            _ => {
                if let Some(codes) = codes {
                    return codes.iter().any(|&code| sift_cset_may_hold(s, code, code));
                }
                if s.kind == SIFT_CSET_EXACT_K {
                    let mut member = [0i64; SIFT_CSET_LIMIT_MAX as usize];
                    sift_cset_members(s, member.as_mut_ptr());
                    for &m in member.iter().take(s.n as usize) {
                        if m >= 0 && (m as u64) < u64::from(t.lutbits) && bit_test(t.lut, m as u32) {
                            return true;
                        }
                    }
                    return false;
                }
                true
            }
        }
    }
}
fn read_open_sets(seg: Segment<'_>, col: c_int, record: &SetsLeafC) -> Result<*mut c_void, SiftError> {
    SETS.blob(seg, col, 0)?;
    let starts = seg.state().sets.starts.get()[col as usize].get().unwrap_or_default();
    let nsb = seg.nsb as usize;
    // SAFETY: the context of the segment is alive, and so is the new one, which it or the cache of the backend owns.
    let (cx, memory) = unsafe {
        let cx = create_small_mcxt(seg.mcxt, c"sift cache small-set summaries")?;
        (cx, McxtRef::from_raw(cx))
    };
    let blobs = memory.alloc_zeroed_slice::<u8>(record.bytes as usize)?;
    seg.read(pagg_start(seg) + record.dir_off + u64::from(seg.nsb + 1) * 8, blobs)?;
    let open = memory.alloc(OpenSets {
        starts: memory.alloc_slice(starts)?,
        blobs,
        units: as_cells(memory.alloc_slice(&vec![UnitSet::Unseen; nsb])?),
        memo: as_cells(memory.alloc_zeroed_slice(SET_MEMO_N * nsb)?),
        ranges: [const { Cell::new((1, 0)) }; SET_MEMO_N],
        next_range: Cell::new(0),
    })?;
    let open: *mut c_void = ptr::from_mut(open).cast();
    if head_cached() {
        // SAFETY: the segment is open, and the cache takes `cx` with all that is in it.
        unsafe { sift_cseg_sets_keep(seg.as_ptr().cast(), col, cx, open) };
    }
    Ok(open)
}
/// The summaries of all units of leaf `col`. None: they are too many bytes to keep.
fn open_sets<'s>(seg: Segment<'s>, col: c_int, record: &SetsLeafC) -> Result<Option<&'s OpenSets<'s>>, SiftError> {
    let mut open = seg.state().leaf(col as usize).set_open;
    if open.is_null() && record.bytes <= SET_OPEN_MAX {
        if head_cached() {
            // SAFETY: the segment is open.
            open = unsafe { sift_cseg_sets_find(seg.as_ptr().cast(), col) };
        }
        if open.is_null() {
            open = read_open_sets(seg, col, record)?;
        }
        seg.state().change_leaf(col as usize, |leaf| leaf.set_open = open);
    }
    // SAFETY: only `read_open_sets` makes what the state and the cache hold, and it stays while the segment is open.
    Ok(unsafe { open.cast::<OpenSets<'s>>().as_ref() })
}
/// The summary of leaf `col` in unit `u`: good until the next one is read.
fn unit_set(seg: Segment<'_>, col: c_int, open: Option<&OpenSets<'_>>, u: u32) -> Result<Option<SiftCSetC>, SiftError> {
    let Some(open) = open else {
        let blob = SETS.blob(seg, col, u)?;
        return if blob.is_empty() { Ok(None) } else { open_set(&blob, col, u).map(Some) };
    };
    let slot = &open.units[u as usize];
    if let UnitSet::Unseen = slot.get() {
        let blob = &open.blobs[open.starts[u as usize] as usize..open.starts[u as usize + 1] as usize];
        slot.set(if blob.is_empty() { UnitSet::Missing } else { UnitSet::Open(open_set(blob, col, u)?) });
    }
    Ok(if let UnitSet::Open(set) = slot.get() { Some(set) } else { None })
}
impl<'c> OpenSets<'c> {
    /// What is known of each unit for the keys `lo` to `hi`.
    fn range_memo(&self, lo: i64, hi: i64) -> &'c [Cell<u8>] {
        let nsb = self.units.len();
        let known = self.ranges.iter().position(|range| range.get() == (lo, hi));
        let slot = known.unwrap_or_else(|| self.next_range.get());
        let memo = &self.memo[slot * nsb..(slot + 1) * nsb];
        if known.is_none() {
            memo.iter().for_each(|unit| unit.set(0));
            self.ranges[slot].set((lo, hi));
            self.next_range.set((slot + 1) % SET_MEMO_N);
        }
        memo
    }
}
/// The codes that the bitmap of `t` holds. None: more than are worth a probe.
///
/// # Safety
/// The bitmap of `t` is there.
unsafe fn bitmap_codes(t: &SiftCTestC) -> Option<Vec<i64>> {
    let range = t.lo.max(0)..=t.hi.min(i64::from(t.lutbits) - 1);
    // SAFETY: the codes are below `lutbits`.
    let codes = range.filter(|&code| unsafe { bit_test(t.lut, code as u32) });
    let codes: Vec<i64> = codes.take(SET_PROBE_KEYS + 1).collect();
    (codes.len() <= SET_PROBE_KEYS).then_some(codes)
}
/// Clears the bits of `keep` for the units `ulo` to `uhi` whose summary holds no key of `t`, and sets them in `setcut`.
///
/// # Safety
/// The lists of `t` are there.
pub(crate) unsafe fn prune_sets(
    seg: Segment<'_>,
    col: c_int,
    t: &SiftCTestC,
    keep: &mut [u64],
    ulo: u32,
    uhi: u32,
    setcut: &mut [u64],
) -> Result<(), SiftError> {
    if t.kind != COL_TEST_RANGE && t.kind != COL_TEST_SET && t.kind != COL_TEST_LUT {
        return Ok(());
    }
    let is_lut = t.kind == COL_TEST_LUT && t.lo <= t.hi;
    // SAFETY: the caller has the bitmap.
    let codes = if is_lut { unsafe { bitmap_codes(t) } } else { None };
    let Some(sl) = SETS.leaf(seg, col)? else {
        return Ok(());
    };
    if (sl.flags & (SETS_EXACT | SETS_PRES)) == 0
        && ((t.kind == COL_TEST_RANGE && (t.hi as u64).wrapping_sub(t.lo as u64) >= SIFT_CSET_PROBES)
            || (t.kind == COL_TEST_LUT && codes.is_none()))
    {
        return Ok(());
    }
    let kept = |keep: &[u64], u: u32| (keep[u as usize / 64] >> (u % 64)) & 1;
    let todo: u64 = (ulo..uhi).map(|u| kept(keep, u)).sum();
    if t.kind == COL_TEST_SET && (t.nset as u64) * todo > SET_PROBE_WORK {
        return Ok(());
    }
    let z = leaf_zones(seg, col)?;
    let open = open_sets(seg, col, &sl)?;
    let memo = open.filter(|_| t.kind == COL_TEST_RANGE).map(|open| open.range_memo(t.lo, t.hi));
    for u in ulo..uhi {
        let unit = u as usize;
        let within = |key: i64| key >= t.lo && key <= t.hi;
        if kept(keep, u) == 0
            || (z.flags[unit] & (SIFT_COLZ_OVERFLOW | SIFT_COLZ_INLINE)) != 0
            || z.nnull[unit] >= z.nvals[unit]
            || (t.kind == COL_TEST_RANGE && (within(z.min[unit]) || within(z.max[unit])))
        {
            continue;
        }
        let pass = match memo.map_or(0, |memo| memo[unit].get()) {
            0 => {
                let Some(set) = unit_set(seg, col, open, u)? else {
                    continue;
                };
                // SAFETY: no other summary was read since, and the caller has the lists.
                let pass = unsafe { set_may_pass(&set, t, codes.as_deref()) };
                if let Some(memo) = memo {
                    memo[unit].set(if pass { 1 } else { 2 });
                }
                pass
            }
            known => known == 1,
        };
        if !pass {
            keep[unit / 64] &= !(1 << (u % 64));
            if let Some(word) = setcut.get_mut(unit / 64) {
                *word |= 1 << (u % 64);
            }
        }
    }
    Ok(())
}
