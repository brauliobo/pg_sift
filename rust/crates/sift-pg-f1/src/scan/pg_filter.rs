use crate::c::CAbiHost;
use crate::col::pg_prim::{sift_cpg_palloc, sift_cpg_shared_blks_read, sift_cpg_strinfo_init};
use crate::common::host_out;
use crate::consts::{SIFT_COLZ_INLINE, SIFT_CRUN_ORD};
use crate::core::ctest::SiftCTestC;
use crate::core::enc::{sift_rs_cunit_encode, stored_in};
use crate::core::unit_read::sift_cunit_parse;
use crate::core::{SiftCZoneC, SiftColImageC};
use crate::host::{sift_cseg_lens_find, sift_cseg_lens_keep};
use crate::scan::unit::ScanUnit;
use crate::scan::{
    COL_TEST_RANGE, ColCursorC, ColMemC, SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_PREFIX, SIFT_COL_CMP_SUFFIX,
    SIFT_COLENC_CC,
};
use crate::seg::core_exports::{cseg_unit_plan, sift_rs_cseg_unit_view};
use crate::seg::segment::Segment;
use crate::seg::sets::unit_run;
use crate::seg::sets_exports::read_run_rows;
use crate::seg::unitbuf::unit_give_back;
use crate::seg::zone_prune::leaf_zone;
use crate::shred::{SiftLikeNeedle, SiftLikeShape, sift_like_dict, sift_like_needle_borrow};
use crate::table::col::gorder::StringInfoDataC;
use crate::table::col::runs::sift_crun_entries;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLS_INT;
use sift_codec::CcChunk;
use sift_f1_store::chunk::Chunk;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
pub(crate) use sift_pg_col::host::types::SiftCLensC;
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
    let mut needle: SiftLikeNeedle = FromZeros::new_zeroed();
    // SAFETY: `constant` is a live byte slice for the duration of `needle`.
    unsafe { sift_like_needle_borrow(&raw mut needle, constant.as_ptr(), constant.len() as u32, false) };
    if op == SIFT_COL_CMP_CONTAINS as i32 {
        let mut matched = vec![0u64; bits.len().max(1)];
        // SAFETY: there are `n + 1` ends inside `bytes`, and a bit for each of the `n` texts.
        unsafe {
            sift_like_dict(&needle, chunk.n, ends.as_ptr(), bytes.as_ptr(), matched.as_mut_ptr(), ptr::null_mut());
        }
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
impl ScanUnit<'_> {
    /// Keeps in `bits` the rows in the range of `test` through a sorted run of the leaf, and says whether it did.
    pub(crate) fn filter_run_window(
        &mut self,
        col: c_int,
        test: &SiftCTestC,
        chunk: &Chunk<'_>,
        bits: &mut [u64],
    ) -> Result<bool, SiftError> {
        let (src, unit) = self.parts_mut();
        if unit.seg.is_null()
            || test.kind != COL_TEST_RANGE
            || !chunk.ovf.is_empty()
            || chunk.n < 1024
            || bits.iter().map(|word| word.count_ones()).sum::<u32>() < 64
        {
            return Ok(false);
        }
        // SAFETY: the unit is open, so its source, its schema and its segment are alive, and `col` is a leaf.
        unsafe {
            if (*(*src.schema).cols_ptr().add(col as usize)).store != SIFT_COLS_INT {
                return Ok(false);
            }
            let z = leaf_zone(Segment::from_ref(&*unit.seg), col, unit.u)?;
            if (z.flags & SIFT_COLZ_INLINE) == 0
                && z.max > z.min
                && ((test.hi.min(z.max) as f64) - (test.lo.max(z.min) as f64)) * 4.0 > (z.max as f64) - (z.min as f64)
            {
                return Ok(false);
            }
            if !unit.run.known || unit.run.col != col {
                unit.run.col = col;
                unit.run.known = true;
                let run = unit_run(Segment::from_ref(&*unit.seg), col, unit.u)?;
                unit.run.found = run.is_some();
                (unit.run.r, unit.run.at) = run.unwrap_or_default();
            }
        }
        let run = &unit.run.r;
        if !unit.run.found || run.n != chunk.n {
            return Ok(false);
        }
        let width = usize::from(run.width);
        let mut rows: Vec<u8> = Vec::new();
        if run.kind == SIFT_CRUN_ORD {
            rows.resize(run.nvals as usize * width + 1, 0);
            // SAFETY: the buffer has room for the entries of the run.
            unsafe { read_run_rows(Segment::from_ref(&*unit.seg), unit.run.at, run, &mut rows) }?;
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
        let entries = if rows.is_empty() { ptr::null() } else { rows[first as usize * width..].as_ptr() };
        // SAFETY: the entries from `first` to `last` are in `rows`, and `ords` has room for each.
        if !unsafe { sift_crun_entries(run, entries, first, last - first, ords.as_mut_ptr()) } {
            return Err(SiftError::corrupt_index("The sorted run entries are not rows of their unit."));
        }
        let mut mask = vec![0u64; bits.len()];
        ords[..(last - first) as usize].iter().for_each(|ord| mask[(ord / 64) as usize] |= 1 << (ord % 64));
        bits.iter_mut().zip(mask).for_each(|(bits, mask)| *bits &= mask);
        src.cnt.run_windows += 1;
        Ok(true)
    }
    pub(crate) fn ensure_group_loaded(&mut self, group: c_int) -> Result<(), SiftError> {
        unsafe {
            let chunk = self.chunk(group)?;
            let (src, cur) = self.parts_mut();
            let g = &mut *cur.grp.add(group as usize);
            let arena = src.arena;
            let n = cur.v.nrows;
            let kept = if !cur.seg.is_null() {
                sift_cseg_lens_find(cur.seg, cur.u, group, arena).cast::<SiftCLensC>()
            } else {
                ptr::null()
            };
            let cap_counts = ((n as usize + 15) & !15) + 17;
            let cap_eoff = ((n as usize + 16) & !15) + 16;
            let (mut lead_raw, mut eoff_raw) = (ptr::null_mut(), ptr::null_mut());
            sift_pg_base::host_result!(sift_cpg_palloc(arena, cap_counts * size_of::<u32>(), true, &mut lead_raw))?;
            sift_pg_base::host_result!(sift_cpg_palloc(arena, cap_eoff * size_of::<u32>(), true, &mut eoff_raw))?;
            let lead = lead_raw.cast::<u32>();
            g.counts = lead.add(1);
            g.eoff = eoff_raw.cast::<u32>();
            let cx = sift_pg_base::pg::context(arena);
            let masks = chunk.unwrap_or_default();
            g.nulls = stored_in(cx, masks.nulls)?.map_or(ptr::null(), <[u64]>::as_ptr);
            g.ovf = stored_in(cx, masks.ovf)?.map_or(ptr::null(), <[u64]>::as_ptr);
            if !kept.is_null() && chunk.is_some_and(|chunk| chunk.n == n) {
                let (kr, mut acc) = (&*kept, 0u32);
                let nu = n as usize;
                let kr_counts = opt_slice(kr.counts, nu);
                let g_counts = opt_slice_mut(g.counts, nu);
                let g_eoff = opt_slice_mut(g.eoff, nu + 1);
                g_eoff[0] = 0;
                for (i, &c16) in kr_counts.iter().enumerate() {
                    let v = u32::from(c16);
                    g_counts[i] = v;
                    acc = acc.wrapping_add(v);
                    g_eoff[i + 1] = acc;
                }
                g.nelems = kr.nelems;
                g.ready = true;
            } else {
                if let Some(ch) = chunk {
                    if ch.n != n {
                        return Err(SiftError::corrupt_index(format!(
                            "The counts of group {group} hold {} values for {n} rows.",
                            ch.n
                        )));
                    }
                    ch.codes_into(&CAbiHost, opt_slice_mut(g.counts, n as usize))?;
                    src.cnt.bytes_decoded += ch.payload.len() as u64;
                }
                let mut total = 0u64;
                let nu = n as usize;
                let g_eoff = opt_slice_mut(g.eoff, nu + 1);
                g_eoff[0] = 0;
                for (i, &v) in opt_slice(g.counts, nu).iter().enumerate() {
                    total += u64::from(v);
                    g_eoff[i + 1] = total as u32;
                }
                if total != u64::from(g_eoff[nu]) {
                    return Err(SiftError::corrupt_index(format!(
                        "The counts of group {group} add up to more than {} elements.",
                        u32::MAX
                    )));
                }
                g.nelems = total as u32;
                if chunk.is_some() && !cur.seg.is_null() {
                    sift_cseg_lens_keep(cur.seg, cur.u, group, n, g.counts, g.nelems);
                }
                g.ready = true;
            }
            Ok(())
        }
    }
    pub(crate) unsafe fn load_stored(&mut self, cr: &ColCursorC, u: u32, next_kept: u32) -> Result<(), SiftError> {
        unsafe {
            let (src, cur) = self.parts_mut();
            let seg = cr.seg;
            let seg_ref = &*seg;
            let reads = sift_cpg_shared_blks_read();
            if !src.unit_seg.is_null() && src.unit_seg != seg.cast() {
                unit_give_back((*src.unit_seg.cast::<crate::seg::SiftColSegmentC>()).state());
            }
            src.unit_seg = seg.cast();
            cur.seg = seg;
            cur.u = u;
            cur.sb = opt_slice(seg_ref.sbdir, seg_ref.nsb as usize)[u as usize].id;
            let ok = host_out(false, |output, err| sift_rs_cseg_unit_view(seg, u, &mut cur.v, output, err))?;
            if !ok {
                return Err(SiftError::corrupt_index(format!(
                    "Unit {u} of segment {} does not parse.",
                    seg_ref.entry.seg_gen
                )));
            }
            if reads != sift_cpg_shared_blks_read() {
                src.plan_cold = true;
            }
            #[cfg(feature = "testing")]
            if sift_test_ahead_cold {
                src.plan_cold = true;
            }
            let ncols = (*seg_ref.schema).ncols();
            if src.plan_cold && !src.chunk_units.is_null() && src.units_loaded > 0 {
                if src.plan_want.is_null() {
                    let p = host_out(ptr::null_mut(), |output, err| {
                        sift_cpg_palloc(src.mcxt, ncols.max(1), false, output, err)
                    })?;
                    src.plan_want = p.cast();
                }
                let ul = src.units_loaded;
                for (dst, &cu_val) in
                    opt_slice_mut(src.plan_want, ncols).iter_mut().zip(opt_slice(src.chunk_units, ncols))
                {
                    *dst = u8::from(cu_val == ul);
                }
                let handle = Segment::from_ref(&*seg);
                let planned = cseg_unit_plan(
                    handle,
                    u,
                    &cur.v,
                    opt_slice(src.plan_want.cast::<u8>(), handle.columns().len()),
                    next_kept,
                )?;
                src.plan_cold = planned > 0;
            }
            src.units_loaded += 1;
            let ld =
                host_out(ptr::null_mut(), |output, err| sift_cpg_palloc(src.arena, ncols.max(1), true, output, err))?;
            cur.loaded = ld.cast();
            Ok(())
        }
    }
    pub(crate) unsafe fn load_memory(&mut self, mr: &ColMemC) -> Result<(), SiftError> {
        unsafe {
            let cur = self.cu_mut();
            let b = mr.b;
            let br = &mut *b;
            let mut im = br.image;
            if im.is_null() {
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(br.mcxt);
                let enc_res = (|| -> Result<*mut SiftColImageC, SiftError> {
                    let mut buf = StringInfoDataC { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0 };
                    sift_pg_base::host_result!(sift_cpg_strinfo_init((&raw mut buf).cast()))?;
                    let im_raw = host_out(ptr::null_mut(), |output, err| {
                        sift_cpg_palloc(ptr::null_mut(), size_of::<SiftColImageC>(), false, output, err)
                    })?;
                    let ncols = (*br.schema).ncols();
                    let zones_raw = host_out(ptr::null_mut(), |output, err| {
                        sift_cpg_palloc(ptr::null_mut(), ncols.max(1) * size_of::<SiftCZoneC>(), false, output, err)
                    })?;
                    #[cfg(feature = "testing")]
                    {
                        sift_col_mem_encodes += 1;
                    }
                    let start = host_out(0usize, |output, eb| {
                        sift_rs_cunit_encode(
                            b,
                            ptr::null(),
                            ptr::null(),
                            ptr::null(),
                            true,
                            false,
                            ptr::null(),
                            (&raw mut buf).cast(),
                            output,
                            zones_raw.cast(),
                            eb,
                        )
                    })?;
                    let imp_ptr = im_raw.cast::<SiftColImageC>();
                    let imp = &mut *imp_ptr;
                    imp.buf = buf.data;
                    imp.off = start;
                    imp.len = (buf.len as usize).saturating_sub(start);
                    imp.zones = zones_raw.cast();
                    Ok(imp_ptr)
                })();
                drop(_old_mcxt);
                im = enc_res?;
                br.image = im;
            }
            let imr = &*im;
            cur.mzones = imr.zones;
            if !sift_cunit_parse(imr.buf.cast::<u8>().add(imr.off), imr.len as u32, br.schema, &mut cur.v) {
                return Err(SiftError::invariant("sift_col: an in-memory unit does not parse"));
            }
            cur.batch = b;
            cur.sb = br.sb;
            cur.memid = mr.id;
            cur.lane = mr.lane;
            cur.xstamp = mr.xstamp;
            cur.roots = mr.roots;
            cur.clean_ready = true;
            cur.clean = br.ndead == 0;
            if !cur.clean {
                let nw = cur.v.nrows.div_ceil(64) as usize;
                let alloc_nw = crate::abi::ws::col_nwords(cur.v.nrows as usize).max(1);
                let live_raw = host_out(ptr::null_mut(), |output, err| {
                    sift_cpg_palloc(ptr::null_mut(), alloc_nw * size_of::<u64>(), true, output, err)
                })?;
                cur.live = live_raw.cast();
                let dnw = (br.deadrows / 64) as usize;
                let dead = opt_slice(br.dead, dnw);
                let live = opt_slice_mut(cur.live, nw);
                for (w, slot) in live.iter_mut().enumerate() {
                    *slot = !dead.get(w).copied().unwrap_or(0);
                }
                if (cur.v.nrows & 63) != 0 {
                    live[nw - 1] &= (1u64 << (cur.v.nrows & 63)) - 1;
                }
            }
            Ok(())
        }
    }
}
