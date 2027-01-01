//! The small-set summaries, sorted runs and sketches of the units of a segment.
use crate::abi::bm::{
    HLL_MAGIC, RUNS_IDENT, RUNS_MAGIC, RUNS_ORD, SETS_BLOOM, SETS_EXACT, SETS_MAGIC, SETS_PRES, SIFT_COL_FORMAT_HLL,
    SIFT_COL_FORMAT_KTAB, SIFT_COL_FORMAT_RUNS, SIFT_COL_FORMAT_SETS, SetsHeaderC, SetsLeafC,
};
use crate::common::align8_u64;
use crate::core::ctest::{COL_TEST_LUT, COL_TEST_RANGE, COL_TEST_SET, SiftCTestC};
use crate::core::{SIFT_COLZ_INLINE, SIFT_COLZ_OVERFLOW};
use crate::guard::opt_slice;
use crate::host::{sift_cseg_sets_find, sift_cseg_sets_keep};
use crate::seg::blob::{Blob, BlobSection, read_offsets};
use crate::seg::pagg::{pagg_start, seg_pagg_header_impl, seg_within};
use crate::seg::points::bit_test;
use crate::seg::segment::Segment;
use crate::seg::zone_prune::leaf_zones;
use crate::seg::{
    HLL_DENSE, HLL_LIST, LeafBlobs, SIFT_CRUN_HDR, SIFT_CSET_EXACT_K, SIFT_CSET_HDR, SIFT_CSET_LIMIT_MAX,
    SIFT_CSET_PROBES, SegPriv, as_cells, head_cached, seg_corrupt,
};
use crate::table::col::api::SiftColDef;
use crate::table::col::runs::{SiftCRunC, sift_crun_head, sift_crun_leaf_ok};
use crate::table::col::setsum::{SiftCSetC, sift_cset_leaf_ok};
use crate::table::col::setsum_query::{sift_cset_may_hold, sift_cset_members, sift_cset_open, sift_cset_span};
use core::cell::Cell;
use core::ffi::{CStr, c_int};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
use sift_pg_col::host::types::{OpenSets, SET_MEMO_N, SetSummary};
use sift_pg_core::sys::hll::sift_hll_leaf_ok;
const SET_PROBE_KEYS: usize = 64;
const SET_PROBE_WORK: u64 = 4 * 1024 * 1024;
const SET_OPEN_MAX: u64 = 1 << 20;
/// A part of the pre-aggregates that has a blob for each unit of some leaves.
pub(crate) struct LeafPart {
    what: &'static str,
    magic: u32,
    flags: u32,
    format: u8,
    version: u32,
    slot: usize,
    leaf_ok: fn(Segment<'_>, &SiftColDef) -> bool,
    kept: for<'a, 's> fn(&'a SegPriv<'s>) -> &'a LeafBlobs<'s>,
}
pub(crate) const SETS: LeafPart = LeafPart {
    what: "small-set summaries",
    magic: SETS_MAGIC,
    flags: SETS_EXACT | SETS_BLOOM | SETS_PRES,
    format: SIFT_COL_FORMAT_SETS,
    version: 3,
    slot: 2,
    leaf_ok: |seg, d| unsafe { sift_cset_leaf_ok(Some(seg.schema()), d) },
    kept: |state| &state.sets,
};
pub(crate) const RUNS: LeafPart = LeafPart {
    what: "sorted runs",
    magic: RUNS_MAGIC,
    flags: RUNS_ORD | RUNS_IDENT,
    format: SIFT_COL_FORMAT_RUNS,
    version: 5,
    slot: 6,
    leaf_ok: |_, d| unsafe { sift_crun_leaf_ok(d) },
    kept: |state| &state.runs,
};
pub(crate) const SKETCHES: LeafPart = LeafPart {
    what: "sketches",
    magic: HLL_MAGIC,
    flags: HLL_LIST | HLL_DENSE,
    format: SIFT_COL_FORMAT_HLL,
    version: 7,
    slot: 12,
    leaf_ok: |seg, d| unsafe { sift_hll_leaf_ok(ptr::from_ref(seg.schema()).cast(), d) },
    kept: |state| &state.sketches,
};
pub(super) fn cache_memory<'s>(seg: Segment<'s>, name: &'static CStr) -> Result<McxtRef<'s>, SiftError> {
    let child = PgMemCtx::small(seg.memory(), name)?;
    // SAFETY: the parent owns the child until a cache pin takes over for the life of the segment.
    Ok(unsafe { McxtRef::from_raw(child.into_raw()) })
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
                && (self.leaf_ok)(seg, &columns[r.leaf as usize]);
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
fn summary(blob: &[u8], col: c_int, u: u32) -> Result<SetSummary<'_>, SiftError> {
    let SiftCSetC { kind, aux, n, base, nbits, .. } = open_set(blob, col, u)?;
    Ok(SetSummary { kind, aux, n, base, nbits, data: &blob[SIFT_CSET_HDR..] })
}
pub(super) enum SetProbe<'a> {
    Range(i64, i64),
    Keys(&'a [i64]),
    Codes(Vec<i64>),
    Bitmap(&'a [u64], u32),
}
impl<'a> SetProbe<'a> {
    pub(super) unsafe fn from_test(t: &'a SiftCTestC) -> Option<Self> {
        // SAFETY: the caller holds the active list or bitmap for the lifetime of the test.
        match t.kind {
            COL_TEST_RANGE => Some(Self::Range(t.lo, t.hi)),
            COL_TEST_SET => Some(Self::Keys(unsafe { opt_slice(t.set, t.nset as usize) })),
            COL_TEST_LUT => {
                let bits = unsafe { opt_slice(t.lut, t.lutbits.div_ceil(64) as usize) };
                let range = t.lo.max(0)..=t.hi.min(i64::from(t.lutbits) - 1);
                let codes = range.filter(|&k| bit_test(bits, k as u32)).take(SET_PROBE_KEYS + 1).collect::<Vec<_>>();
                Some(if t.lo <= t.hi && codes.len() <= SET_PROBE_KEYS {
                    Self::Codes(codes)
                } else {
                    Self::Bitmap(bits, t.lutbits)
                })
            }
            _ => None,
        }
    }
    fn may_pass(&self, set: SetSummary<'_>) -> bool {
        let SetSummary { kind, aux, n, base, nbits, data } = set;
        let s = &SiftCSetC { kind, aux, n, base, nbits, data: data.as_ptr(), dlen: data.len() as u32 };
        // SAFETY: the summary borrows the validated payload through the probe.
        unsafe {
            match *self {
                Self::Range(lo, hi) => sift_cset_may_hold(s, lo, hi),
                Self::Codes(ref keys) => keys.iter().any(|&v| sift_cset_may_hold(s, v, v)),
                Self::Keys(keys) => {
                    let (mut lo, mut hi) = (0, 0);
                    let span = sift_cset_span(s, &mut lo, &mut hi);
                    let start = if span { keys.partition_point(|&v| v < lo) } else { 0 };
                    keys[start..].iter().take_while(|&&v| !span || v <= hi).any(|&v| sift_cset_may_hold(s, v, v))
                }
                Self::Bitmap(bits, n) if s.kind == SIFT_CSET_EXACT_K => {
                    let mut member = [0i64; SIFT_CSET_LIMIT_MAX as usize];
                    sift_cset_members(s, member.as_mut_ptr());
                    member[..s.n as usize].iter().any(|&m| (m as u64) < u64::from(n) && bit_test(bits, m as u32))
                }
                Self::Bitmap(..) => true,
            }
        }
    }
}
fn read_open_sets<'s>(seg: Segment<'s>, col: c_int, record: &SetsLeafC) -> Result<&'s OpenSets<'s>, SiftError> {
    SETS.blob(seg, col, 0)?;
    let starts = seg.state().sets.starts.get()[col as usize].get().unwrap_or_default();
    let nsb = seg.nsb as usize;
    let memory = cache_memory(seg, c"sift cache small-set summaries")?;
    let blobs = memory.alloc_zeroed_slice::<u8>(record.bytes as usize)?;
    seg.read(pagg_start(seg) + record.dir_off + u64::from(seg.nsb + 1) * 8, blobs)?;
    let open = memory.alloc(OpenSets {
        starts: memory.alloc_slice(starts)?,
        blobs,
        units: as_cells(memory.alloc_slice(&vec![None; nsb])?),
        memo: as_cells(memory.alloc_zeroed_slice(SET_MEMO_N * nsb)?),
        ranges: [const { Cell::new((1, 0)) }; SET_MEMO_N],
        next_range: Cell::new(0),
    })?;
    if head_cached() {
        let owner = core::ptr::from_ref(seg.record()).cast();
        unsafe { sift_cseg_sets_keep(owner, col, memory.as_ptr(), ptr::from_mut(open).cast()) };
    }
    Ok(open)
}
/// The summaries of all units of leaf `col`. None: they are too many bytes to keep.
fn open_sets<'s>(seg: Segment<'s>, col: c_int, record: &SetsLeafC) -> Result<Option<&'s OpenSets<'s>>, SiftError> {
    let open = seg.leaf(col).set_open;
    if record.bytes > SET_OPEN_MAX || open.is_some() {
        return Ok(open);
    }
    // SAFETY: the backend pins only OpenSets records created by read_open_sets.
    let cached = head_cached()
        .then(|| unsafe {
            sift_cseg_sets_find(core::ptr::from_ref(seg.record()).cast_mut().cast(), col)
                .cast::<OpenSets<'s>>()
                .as_ref()
        })
        .flatten();
    let open = match cached {
        Some(open) => open,
        None => read_open_sets(seg, col, record)?,
    };
    seg.change_leaf(col, |leaf| leaf.set_open = Some(open));
    Ok(Some(open))
}
fn probe_unit(
    seg: Segment<'_>,
    col: c_int,
    open: Option<&OpenSets<'_>>,
    u: u32,
    probe: &SetProbe<'_>,
) -> Result<Option<bool>, SiftError> {
    let Some(open) = open else {
        let blob = SETS.blob(seg, col, u)?;
        return if blob.is_empty() { Ok(None) } else { Ok(Some(probe.may_pass(summary(&blob, col, u)?))) };
    };
    let i = u as usize;
    let slot = &open.units[i];
    let set = match slot.get() {
        Some(set) => set,
        None => {
            let blob = &open.blobs[open.starts[i] as usize..open.starts[i + 1] as usize];
            if blob.is_empty() {
                return Ok(None);
            }
            let set = summary(blob, col, u)?;
            slot.set(Some(set));
            set
        }
    };
    Ok(Some(probe.may_pass(set)))
}
pub(crate) unsafe fn prune_sets(
    seg: Segment<'_>,
    col: c_int,
    t: &SiftCTestC,
    keep: &mut [u64],
    ulo: u32,
    uhi: u32,
    setcut: &mut [u64],
) -> Result<(), SiftError> {
    // SAFETY: the direct scan holds the test and its lists until the probe returns.
    let Some(probe) = (unsafe { SetProbe::from_test(t) }) else { return Ok(()) };
    prune_summaries(seg, col, t, &probe, keep, ulo..uhi, setcut)
}
pub(super) fn prune_summaries(
    seg: Segment<'_>,
    col: c_int,
    t: &SiftCTestC,
    probe: &SetProbe<'_>,
    keep: &mut [u64],
    units: core::ops::Range<u32>,
    setcut: &mut [u64],
) -> Result<(), SiftError> {
    let Some(sl) = SETS.leaf(seg, col)? else {
        return Ok(());
    };
    if (sl.flags & (SETS_EXACT | SETS_PRES)) == 0
        && ((t.kind == COL_TEST_RANGE && (t.hi as u64).wrapping_sub(t.lo as u64) >= SIFT_CSET_PROBES)
            || matches!(probe, SetProbe::Bitmap(..)))
    {
        return Ok(());
    }
    let kept = |keep: &[u64], u: u32| (keep[u as usize / 64] >> (u % 64)) & 1;
    let todo: u64 = units.clone().map(|u| kept(keep, u)).sum();
    if t.kind == COL_TEST_SET && (t.nset as u64) * todo > SET_PROBE_WORK {
        return Ok(());
    }
    let z = leaf_zones(seg, col)?;
    let open = open_sets(seg, col, &sl)?;
    let memo = open.filter(|_| t.kind == COL_TEST_RANGE).map(|open| open.range_memo(t.lo, t.hi));
    for u in units {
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
                let Some(pass) = probe_unit(seg, col, open, u, probe)? else { continue };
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
