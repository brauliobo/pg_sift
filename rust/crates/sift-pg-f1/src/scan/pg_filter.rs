use crate::c::CAbiHost;
use crate::common::host_out;
use crate::consts::{SIFT_COLZ_INLINE, SIFT_CRUN_ORD};
use crate::core::ctest::SiftCTestC;
use crate::core::enc::{sift_rs_cunit_encode, stored_in};
use crate::core::{SiftCZoneC, SiftColImageC};
use crate::host::{sift_cseg_lens_find, sift_cseg_lens_keep};
use crate::scan::unit::ScanUnit;
use crate::scan::unit::{ColRun, GroupElements, UnitView};
use crate::scan::{
    COL_TEST_RANGE, SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_PREFIX, SIFT_COL_CMP_SUFFIX, SIFT_COLENC_CC, ScanBatch,
};
use crate::seg::core_exports::cseg_unit_plan;
use crate::seg::segment::Segment;
use crate::seg::sets::unit_run;
use crate::seg::sets_exports::read_run_rows;

use crate::seg::zone_prune::leaf_zone;
use crate::shred::{SiftLikeNeedle, SiftLikeShape};
use crate::table::col::gorder::StringInfoDataC;
use crate::table::col::runs::sift_crun_entries;
use core::ffi::c_int;
use core::ptr;
use sift_abi::bits::{RowMask, mask_words};
use sift_abi::col::SIFT_COLS_INT;
use sift_codec::CcChunk;
use sift_f1_store::chunk::Chunk;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::externs::initStringInfo;
use sift_pg_base::pg::externs::pgBufferUsage;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_ahead_cold: bool;
    static mut sift_col_mem_encodes: u64;
}
/// Keeps in `bits` the rows whose inline text passes a comparison with `constant`.
pub(crate) fn filter_inline_text(
    chunk: &Chunk<'_>,
    op: c_int,
    constant: &[u8],
    negate: bool,
    bits: &mut [u64],
) -> Result<(), SiftError> {
    let bits = &mut bits[..chunk.n.div_ceil(64) as usize];
    let (ends, bytes) = chunk.texts(&CAbiHost)?;
    let needle = SiftLikeNeedle::borrow(constant, false).unwrap_or_else(SiftLikeNeedle::zero);
    if op == SIFT_COL_CMP_CONTAINS as i32 {
        let mut matched = vec![0u64; bits.len().max(1)];
        needle.dict(&ends, &bytes, &mut matched, None);
        let flip = if negate { u64::MAX } else { 0 };
        for (at, (bits, matched)) in bits.iter_mut().zip(matched).enumerate() {
            *bits &= ((matched ^ flip) & !chunk.nulls.word(at)) | chunk.ovf.word(at);
        }
        return Ok(());
    }
    let shape = if op == SIFT_COL_CMP_PREFIX as i32 {
        SiftLikeShape::Prefix
    } else if op == SIFT_COL_CMP_SUFFIX as i32 {
        SiftLikeShape::Suffix
    } else {
        SiftLikeShape::Equal
    };
    for (at, bits) in bits.iter_mut().enumerate() {
        let mut left = *bits & !chunk.ovf.word(at);
        *bits &= !(left & chunk.nulls.word(at));
        left &= *bits;
        while left != 0 {
            let row = at * 64 + left.trailing_zeros() as usize;
            let text = &bytes[ends[row] as usize..ends[row + 1] as usize];
            if needle.shape_holds(shape, text) == negate {
                *bits &= !(left & left.wrapping_neg());
            }
            left &= left - 1;
        }
    }
    Ok(())
}
/// The values of a chunk in the order of a sorted run.
struct RunProbe<'a> {
    chunk: &'a Chunk<'a>,
    packed: Option<CcChunk<'a>>,
    /// The row of each position, `width` bytes each, or nothing when the run has the order of the rows.
    rows: Option<&'a [u8]>,
    width: usize,
    nvals: u32,
}
impl RunProbe<'_> {
    fn key(&self, pos: u32) -> Result<i64, SiftError> {
        let row = match self.rows {
            Some(rows) => {
                let entry = &rows[pos as usize * self.width..][..self.width];
                entry.iter().rev().fold(0, |row, &byte| row << 8 | u32::from(byte))
            }
            None => pos,
        };
        if row >= self.chunk.n {
            return Err(SiftError::corrupt_index("The sorted run holds a row past the end of its unit."));
        }
        if let Some(packed) = &self.packed {
            return packed.get(row);
        }
        let mut key = [0];
        self.chunk.keys_at(&CAbiHost, &[row], &mut key)?;
        Ok(key[0])
    }
    fn bound(&self, lo: u32, key: i64, upper: bool) -> Result<u32, SiftError> {
        Ok(sift_host::sort::try_partition_point_usize(lo as usize, self.nvals as usize, |mid| {
            let mk = self.key(mid as u32)?;
            Ok(if upper { mk <= key } else { mk < key })
        })? as u32)
    }
}
impl ScanUnit<'_, '_> {
    /// Keeps in `bits` the rows in the range of `test` through a sorted run of the leaf, and says whether it did.
    pub(crate) fn filter_run_window(
        &mut self,
        col: c_int,
        test: &SiftCTestC,
        chunk: &Chunk<'_>,
        bits: &mut [u64],
    ) -> Result<bool, SiftError> {
        let (src, unit) = self.parts_mut();
        let Some(seg) = unit.seg else { return Ok(false) };
        if test.kind != COL_TEST_RANGE
            || !chunk.ovf.is_empty()
            || chunk.n < 1024
            || bits.iter().map(|word| word.count_ones()).sum::<u32>() < 64
        {
            return Ok(false);
        }
        // SAFETY: the unit is open, so its source, its schema and its segment are alive, and `col` is a leaf.
        let found = {
            if src.schema().cols()[col as usize].store != SIFT_COLS_INT {
                return Ok(false);
            }
            let z = leaf_zone(seg, col, unit.u)?;
            if (z.flags & SIFT_COLZ_INLINE) == 0
                && z.max > z.min
                && ((test.hi.min(z.max) as f64) - (test.lo.max(z.min) as f64)) * 4.0 > (z.max as f64) - (z.min as f64)
            {
                return Ok(false);
            }
            match unit.run.filter(|run| run.col == col) {
                Some(run) => run.found,
                None => {
                    let found = unit_run(seg, col, unit.u)?;
                    unit.run = Some(ColRun { col, found });
                    found
                }
            }
        };
        let Some((run, at)) = found.filter(|(run, _)| run.n == chunk.n) else {
            return Ok(false);
        };
        let run = &run;
        let width = usize::from(run.width);
        let mut rows: Vec<u8> = Vec::new();
        if run.kind == SIFT_CRUN_ORD {
            rows.resize(run.nvals as usize * width + 1, 0);
            read_run_rows(seg, at, run, &mut rows)?;
        }
        let packed =
            (chunk.enc == SIFT_COLENC_CC).then(|| CcChunk::open_rows(chunk.payload, false, chunk.n, &CAbiHost));
        let probe = RunProbe {
            chunk,
            packed: packed.transpose()?,
            rows: (!rows.is_empty()).then_some(&rows),
            width,
            nvals: run.nvals,
        };
        let first = probe.bound(0, test.lo, false)?;
        let probe_end = first + chunk.n / 8;
        let last = if probe_end >= run.nvals || probe.key(probe_end)? > test.hi {
            probe.bound(first, test.hi, true)?
        } else {
            run.nvals
        };
        if last - first > chunk.n / 8 {
            return Ok(false);
        }
        let mut ords = vec![0u32; ((last - first) as usize).max(1)];
        if !sift_crun_entries(run, &rows, first, &mut ords[..(last - first) as usize]) {
            return Err(SiftError::corrupt_index("The sorted run entries are not rows of their unit."));
        }
        let mut mask = vec![0u64; bits.len()];
        ords[..(last - first) as usize].iter().for_each(|ord| mask[(ord / 64) as usize] |= 1 << (ord % 64));
        bits.iter_mut().zip(mask).for_each(|(bits, mask)| *bits &= mask);
        src.cnt.run_windows += 1;
        Ok(true)
    }
    pub(crate) fn ensure_group_loaded(&mut self, group: c_int) -> Result<(), SiftError> {
        let chunk = self.chunk(group)?;
        let cx = self.arena;
        let (src, cur) = self.parts_mut();
        let n = cur.v.nrows();
        let nu = n as usize;
        // SAFETY: a stored unit has an open segment; the cache copies the counts into the arena.
        let kept = cur.seg.as_ref().and_then(|seg| unsafe { sift_cseg_lens_find(seg, cur.u, group, cx.as_ptr()) });
        let counts = cx.alloc_zeroed_slice::<u32>(nu)?;
        let starts = cx.alloc_zeroed_slice::<u32>(nu + 1)?;
        let masks = chunk.unwrap_or_default();
        let (nulls, ovf) = (stored_in(cx, masks.nulls)?, stored_in(cx, masks.ovf)?);
        let kept = kept.filter(|_| chunk.is_some_and(|chunk| chunk.n == n));
        let nelems = if let Some(kept) = kept {
            // SAFETY: a kept entry holds one count for each row.
            let stored = unsafe { opt_slice(kept.counts, nu) };
            let mut total = 0u32;
            for ((&count, out), next) in stored.iter().zip(counts.iter_mut()).zip(&mut starts[1..]) {
                *out = u32::from(count);
                total = total.wrapping_add(*out);
                *next = total;
            }
            kept.nelems
        } else {
            if let Some(ch) = chunk {
                if ch.n != n {
                    return Err(SiftError::corrupt_index(format!(
                        "The counts of group {group} hold {} values for {n} rows.",
                        ch.n
                    )));
                }
                ch.codes_into(&CAbiHost, counts)?;
                src.cnt.bytes_decoded += ch.payload.len() as u64;
            }
            let mut total = 0u64;
            for (&count, next) in counts.iter().zip(&mut starts[1..]) {
                total += u64::from(count);
                *next = total as u32;
            }
            if total != u64::from(starts[nu]) {
                return Err(SiftError::corrupt_index(format!(
                    "The counts of group {group} add up to more than {} elements.",
                    u32::MAX
                )));
            }
            if chunk.is_some()
                && let Some(seg) = cur.seg.as_ref()
            {
                // SAFETY: a stored unit has an open segment.
                unsafe { sift_cseg_lens_keep(seg, cur.u, group, counts, total as u32) };
            }
            total as u32
        };
        cur.groups[group as usize].elements = Some(GroupElements { counts, starts, nelems, nulls, ovf });
        Ok(())
    }
    pub(crate) unsafe fn load_stored(&mut self, index: usize, u: u32, next_kept: u32) -> Result<(), SiftError> {
        unsafe {
            let arena = self.arena;
            let (src, cur) = self.parts_mut();
            let reads = pgBufferUsage.shared_blks_read;
            if src.unit.cursor != Some(index) {
                src.release_unit();
                src.unit.cursor = Some(index);
            }
            let seg_ref = src.cursors[index].segment.as_ref();
            let seg_handle = Segment::from_ref(seg_ref);
            cur.seg = Some(seg_handle);
            cur.u = u;
            cur.sb = seg_handle.units()[u as usize].id;
            cur.v = UnitView::open_segment(seg_handle, u)?.ok_or_else(|| {
                SiftError::corrupt_index(format!("Unit {u} of segment {} does not parse.", seg_ref.entry.seg_gen))
            })?;
            if reads != pgBufferUsage.shared_blks_read {
                src.plan_cold = true;
            }
            #[cfg(feature = "testing")]
            if sift_test_ahead_cold {
                src.plan_cold = true;
            }
            let ncols = seg_handle.columns().len();
            if src.plan_cold && !src.chunk_units.is_empty() && src.units_loaded > 0 {
                src.plan_want.clear();
                src.plan_want.extend(src.chunk_units.iter().map(|&count| u8::from(count == src.units_loaded)));
                src.plan_cold = cseg_unit_plan(seg_handle, u, &cur.v, &src.plan_want, next_kept)? > 0;
            }
            src.units_loaded += 1;
            cur.loaded = arena.alloc_zeroed_slice(ncols)?;
            Ok(())
        }
    }
    pub(crate) unsafe fn load_memory(&mut self, mr: &ScanBatch) -> Result<(), SiftError> {
        unsafe {
            let arena = self.arena;
            let cur = self.cu_mut();
            let br = mr.b.as_ref();
            let schema = &*br.schema;
            let imr = if let Some(image) = br.image.get().as_ref() {
                image
            } else {
                let cx = McxtRef::from_raw(br.mcxt);
                let image = cx.switch(|| -> Result<_, SiftError> {
                    let mut buf = StringInfoDataC { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0 };
                    guard(|| initStringInfo((&raw mut buf).cast()))?;
                    let zones = cx.alloc_zeroed_slice::<SiftCZoneC>(schema.ncols())?;
                    #[cfg(feature = "testing")]
                    {
                        sift_col_mem_encodes += 1;
                    }
                    let start = host_out(0usize, |output, eb| {
                        sift_rs_cunit_encode(
                            br,
                            ptr::null(),
                            ptr::null(),
                            ptr::null(),
                            true,
                            false,
                            ptr::null(),
                            (&raw mut buf).cast(),
                            output,
                            zones.as_mut_ptr(),
                            eb,
                        )
                    })?;
                    cx.alloc(SiftColImageC {
                        buf: buf.data,
                        off: start,
                        len: (buf.len as usize).saturating_sub(start),
                        zones: zones.as_mut_ptr(),
                    })
                })?;
                br.image.set(image);
                &*image
            };
            cur.zones = opt_slice(imr.zones, schema.ncols());
            let rec = opt_slice(imr.buf.cast::<u8>().add(imr.off), imr.len);
            cur.v = UnitView::parse(rec, schema)
                .ok_or_else(|| SiftError::invariant("sift_col: an in-memory unit does not parse"))?;
            cur.batch = Some(br);
            cur.sb = br.sb;
            cur.memid = mr.id;
            cur.lane = mr.lane;
            cur.xstamp = mr.xstamp;
            cur.clean = Some(br.ndead == 0);
            if br.ndead != 0 {
                let nrows = cur.v.nrows();
                let nw = nrows.div_ceil(64) as usize;
                let alloc_nw = mask_words(nrows as usize).max(1);
                let live = arena.alloc_zeroed_slice::<u64>(alloc_nw)?;
                let dnw = (br.deadrows / 64) as usize;
                let dead = opt_slice(br.dead, dnw);
                for (w, slot) in live[..nw].iter_mut().enumerate() {
                    *slot = !dead.get(w).copied().unwrap_or(0);
                }
                if (nrows & 63) != 0 {
                    live[nw - 1] &= (1u64 << (nrows & 63)) - 1;
                }
                cur.live = RowMask::new(live, nrows as usize);
            }
            Ok(())
        }
    }
}
