use super::gran::{gran_read_filled, gran_read_stored};
use super::{PREAGG_SPAN_BYTES, SIFT_SEC_BLOCK_SIZE, empty_preagg_gran, granule_dir};
use crate::f2::storage::abi::base::{PG_MAX_ALLOC_SIZE, SIFT_SEC_FLAG_BLOCKED, sift_f2d_part_section};
use crate::f2::storage::common::{part_section_length, pg_alloc_cur};
use crate::f2::storage::preagg::types::{SiftPreaggDistRef, SiftPreaggReadSpec, read_spec_to_rust};
use crate::f2::storage::preagg::v2_wire::{
    CPreaggGran, CPreaggPart, CPreaggRead, CPreaggSpan, SIFT_PAG_WIRE_SOA, corrupt, gran_wire_range, is_byte_dir,
    open_embedded, preagg_read_bytes, sec_within,
};
use crate::host::{CPart, SiftPreaggGranNulls};
use core::convert::Infallible;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_preagg::soa::prune::soa_try_skip;
use sift_f2_preagg::wire::{PreaggCubeDesc, SIFT_PAG_HAS_DIM_NULLS, SIFT_PCUBE_ROLLUP_ELIDED, SIFT_PDIST_PATCHED};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::{SiftError, SiftErrorKind};
use sift_pg_base::pg::guard;
use sift_pg_col::host::types::CSiftPart;

/// Granules below this cell count are read whatever their work is.
const BUDGET_MIN_CELLS: u32 = 64;

/// An open pre-aggregate section with the relation that its part is read through.
#[derive(Clone, Copy, Debug)]
pub struct PreaggSection<'a> {
    rel: &'a HostRel,
    part: &'a CPreaggPart,
}

/// Names the damaged part of `rel` in a corruption error without a report of its own; other errors stay as they are.
#[cold]
unsafe fn name_part(rel: Option<&HostRel>, part: *const CSiftPart, error: SiftError) -> SiftError {
    let unnamed = matches!(error.kind(), SiftErrorKind::CorruptIndex { .. }) && error.report().is_none();
    if !unnamed || rel.is_none() || part.is_null() {
        return error;
    }
    let text = format!("{}\0", error.damage_text());
    // SAFETY: as for `PreaggSection::new`; `text` is NUL-terminated and dropped by this frame.
    let raised: Result<Infallible, _> = unsafe {
        let part_gen = (*part.cast::<CPart>()).hdr().part_gen;
        guard(|| {
            (crate::host::bindings().preagg.sift_host_derived_seg_corrupt)(
                rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                part_gen,
                text.as_ptr().cast(),
            )
        })
    };
    match raised {
        Err(named) => named.into(),
    }
}

/// Opens the section `tag` of `part`; null when the part has none.
///
/// # Safety
/// `part` is an open part of the open relation `rel`. The result lives in the current memory context.
pub unsafe fn open_section(rel: &HostRel, part: *const CSiftPart, tag: u16) -> Result<*mut CPreaggPart, SiftError> {
    // SAFETY: as required of the caller.
    unsafe {
        let section = sift_f2d_part_section(part, tag);
        if section.is_null() {
            return Ok(ptr::null_mut());
        }
        let len = guard(|| part_section_length(&*rel, &*part, tag))?;
        open_within(rel, part, tag, 0, len, 0)
    }
}

/// Opens the pre-aggregates of `part`; null when it has none.
///
/// # Safety
/// As [`open_section`].
pub unsafe fn open_preagg(rel: &HostRel, part: *const CSiftPart) -> Result<*mut CPreaggPart, SiftError> {
    // SAFETY: as required of the caller.
    unsafe { open_section(rel, part, SiftSectionTag::SecPreagg as u16) }
}

/// Opens the pre-aggregates stored in `off..off + len` of the section `tag`, which may group by `nvirtual` virtual leaves.
///
/// # Safety
/// As [`open_section`].
pub unsafe fn open_within(
    rel: &HostRel,
    part: *const CSiftPart,
    tag: u16,
    off: u64,
    len: u64,
    nvirtual: c_int,
) -> Result<*mut CPreaggPart, SiftError> {
    // SAFETY: as required of the caller.
    unsafe { open_embedded(rel, part, tag, off, len, nvirtual).map_err(|e| name_part(Some(rel), part, e)) }
}

impl<'a> PreaggSection<'a> {
    /// # Safety
    /// `part` was opened through `rel` by [`open_section`]. Both stay open for `'a`, and only this backend reads `part`.
    #[inline]
    pub unsafe fn new(rel: &'a HostRel, part: &'a CPreaggPart) -> Self {
        // SAFETY: as required of the caller.
        Self { rel, part }
    }

    /// The descriptor, the granule directory and the read state of `cube`.
    fn cube(&self, cube: c_int) -> Result<(&'a PreaggCubeDesc, &'a [u32], *mut CPreaggRead), SiftError> {
        if cube < 0 || cube >= c_int::from(self.part.hdr.ncubes) {
            return Err(corrupt("a cube number"));
        }
        let desc = &self.part.cube[cube as usize];
        // SAFETY: an open section has one read state for each of its cubes.
        unsafe {
            let read = self.part.read.add(cube as usize);
            Ok((desc, granule_dir(self.rel, self.part, desc, &mut *read)?, read))
        }
    }

    /// The stored bytes of granule `g` of `cube`.
    fn range(&self, cube: c_int, g: u32) -> Result<(u64, u64), SiftError> {
        let (desc, dir, _) = self.cube(cube)?;
        Ok(gran_wire_range(desc, self.part.wire_layout, dir, g))
    }

    fn named<T>(&self, result: Result<T, SiftError>) -> Result<T, SiftError> {
        // SAFETY: by `new`.
        result.map_err(|e| unsafe { name_part(Some(self.rel), self.part.part, e) })
    }

    /// Reads granule `g` of `cube`. With `borrow` its cells live in the section until all readers let them go,
    /// otherwise in the current memory context.
    pub fn granule(
        &self,
        cube: c_int,
        g: u32,
        borrow: bool,
        spec: Option<&SiftPreaggReadSpec>,
    ) -> Result<CPreaggGran, SiftError> {
        let mut gran = empty_preagg_gran(Some(self.rel), self.part, None, g);
        let spec = spec.map_or(ptr::null(), ptr::from_ref);
        self.named(self.cube(cube).and_then(|(desc, ..)| {
            let filled = cube > 0 && desc.flags & SIFT_PCUBE_ROLLUP_ELIDED != 0;
            let read = if filled { gran_read_filled } else { gran_read_stored };
            read(self.rel, self.part, cube, g, borrow, spec, &mut gran)
        }))?;
        Ok(gran)
    }

    /// The dimensions that are NULL in granule `g` of `cube`, when the section records them.
    pub fn null_dims(&self, cube: c_int, g: u32) -> Result<Option<SiftPreaggGranNulls>, SiftError> {
        let hdr = &self.part.hdr;
        if hdr.flags & SIFT_PAG_HAS_DIM_NULLS == 0 || cube < 0 || cube >= c_int::from(hdr.ncubes) || g >= hdr.ngranules
        {
            return Ok(None);
        }
        let slot = cube as u64 * u64::from(hdr.ngranules) + u64::from(g);
        let off = hdr.cubes_off
            + u64::from(hdr.ncubes) * size_of::<PreaggCubeDesc>() as u64
            + slot * size_of::<SiftPreaggGranNulls>() as u64;
        let mut nulls = SiftPreaggGranNulls::default();
        let len = size_of::<SiftPreaggGranNulls>() as u64;
        self.named(preagg_read_bytes(self.rel, self.part, off, len, (&raw mut nulls).cast()))?;
        Ok(Some(nulls))
    }

    /// The stored size of granule `g` of `cube`; zero past the last granule.
    pub fn granule_len(&self, cube: c_int, g: u32) -> Result<u64, SiftError> {
        if g >= self.part.hdr.ngranules {
            return Ok(0);
        }
        self.named(self.range(cube, g)).map(|(from, to)| to.saturating_sub(from))
    }

    /// How many granules of `cube` store no cells.
    pub fn empty_granules(&self, cube: c_int) -> Result<u32, SiftError> {
        let (_, dir, _) = self.named(self.cube(cube))?;
        Ok(dir.windows(2).filter(|w| w[0] == w[1]).count() as u32)
    }

    /// Whether the cells that `spec` keeps of granule `g` of `cube` cost more than its budget.
    pub fn exceeds_budget(&self, cube: c_int, g: u32, spec: &SiftPreaggReadSpec) -> Result<bool, SiftError> {
        if spec.max_stored_work <= 0.0 {
            return Ok(false);
        }
        self.named(self.budget_exceeded(cube, g, spec))
    }

    fn budget_exceeded(&self, cube: c_int, g: u32, spec: &SiftPreaggReadSpec) -> Result<bool, SiftError> {
        if g >= self.part.hdr.ngranules {
            return Err(corrupt("a granule number"));
        }
        let (desc, dir, read) = self.cube(cube)?;
        let (from, to) = gran_wire_range(desc, self.part.wire_layout, dir, g);
        let len = to.saturating_sub(from);
        if len == 0 {
            return Ok(false);
        }
        // SAFETY: the output pointers of a specification are null or writable, and a span holds
        // the section bytes `from..to` of its read state.
        unsafe {
            if let Some(out) = spec.slice_wlen.as_mut() {
                *out = len;
            }
            let read = &*read;
            if !is_byte_dir(self.part.wire_layout) {
                let ncells = dir[g as usize + 1] - dir[g as usize];
                let work = f64::from(ncells) * spec.cell_work;
                let exceeded = ncells >= BUDGET_MIN_CELLS && work >= spec.max_stored_work;
                if exceeded {
                    spec.report_budget(work, true);
                }
                return Ok(exceeded);
            }
            if self.part.wire_layout != SIFT_PAG_WIRE_SOA {
                return Ok(false);
            }
            let mut peek = [0u8; 256];
            let head = if !read.span.is_null() && from >= read.from && to <= read.to {
                let data = read.span.cast::<u8>().add(size_of::<CPreaggSpan>() + (from - read.from) as usize);
                sift_pg_base::guard::opt_slice(data, len as usize)
            } else {
                let n = (len as usize).min(peek.len());
                preagg_read_bytes(self.rel, self.part, from, n as u64, peek.as_mut_ptr())?;
                &peek[..n]
            };
            let verdict = soa_try_skip(desc, head, len, &read_spec_to_rust(spec))
                .map_err(|_| corrupt("the cells of a granule"))?;
            if verdict.budget_exceeded {
                spec.report_budget(verdict.budget_work, verdict.budget_all_blocks);
            }
            Ok(verdict.budget_exceeded)
        }
    }

    /// Reads `len` bytes at `off` of the distinct and sketch values into the current memory context.
    pub fn values(&self, off: u64, len: u64) -> Result<*mut u8, SiftError> {
        if len == 0 {
            return Ok(ptr::null_mut());
        }
        let base = self.part.hdr.dist_off;
        if base == 0 || !sec_within(base, off, len, self.part.sec_len) || len as usize > PG_MAX_ALLOC_SIZE {
            return self.named(Err(corrupt("a set of distinct values")));
        }
        let out = pg_alloc_cur(len as usize, false)?;
        self.named(preagg_read_bytes(self.rel, self.part, base + off, len, out))?;
        Ok(out)
    }

    /// The most bytes that one read of distinct values may span: a compressed section is read by whole blocks.
    fn values_span(&self) -> u64 {
        // SAFETY: by `new`.
        let section = unsafe { sift_f2d_part_section(self.part.part, self.part.sec_tag).as_ref() };
        let blocked = section.is_some_and(|s| s.flags & SIFT_SEC_FLAG_BLOCKED != 0);
        if blocked { SIFT_SEC_BLOCK_SIZE } else { PREAGG_SPAN_BYTES }
    }
}

/// The bytes that a distinct reference names in its granule after corrections; null for a stored or empty one.
fn patched_values(gran: &CPreaggGran, r: &SiftPreaggDistRef) -> *mut u8 {
    if r.len == 0 || r.mode & SIFT_PDIST_PATCHED == 0 {
        return ptr::null_mut();
    }
    gran.dist.data.wrapping_add(r.off as usize)
}

/// The distinct values that `r`, a reference of a cell of `gran`, names; null when it has none.
///
/// # Safety
/// `gran` was read by [`PreaggSection::granule`], its section is still open, and `r` belongs to one of its cells.
pub unsafe fn distinct_values(gran: &CPreaggGran, r: &SiftPreaggDistRef) -> Result<*mut u8, SiftError> {
    if r.mode & SIFT_PDIST_PATCHED != 0 {
        return Ok(patched_values(gran, r));
    }
    // SAFETY: as required of the caller.
    unsafe { PreaggSection::new(sift_pg_base::pg::held(gran.rel), &*gran.pp) }
        .values(u64::from(r.off), u64::from(r.len))
}

/// [`distinct_values`] of many cells, read together where they are stored together. Null references give null.
///
/// # Safety
/// As [`distinct_values`]; `out` is as long as `refs`, and each of `refs` is null or readable.
pub unsafe fn distinct_values_batch(
    gran: &CPreaggGran,
    refs: &[*const SiftPreaggDistRef],
    out: &mut [*const u8],
) -> Result<(), SiftError> {
    // SAFETY: as required of the caller.
    let (section, refs) =
        unsafe { (PreaggSection::new(sift_pg_base::pg::held(gran.rel), &*gran.pp), |i: usize| refs[i].as_ref()) };
    let n = out.len();
    let stored = |i: usize| {
        refs(i)
            .filter(|r| r.len > 0 && r.mode & SIFT_PDIST_PATCHED == 0)
            .map(|r| (u64::from(r.off), u64::from(r.off) + u64::from(r.len)))
    };
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = refs(i).map_or(ptr::null_mut(), |r| patched_values(gran, r));
    }
    let max_span = section.values_span();
    let mut at = 0;
    while let Some(first) = (at..n).find(|&i| stored(i).is_some()) {
        let (mut lo, mut hi) = (u64::MAX, 0);
        at = (first..n)
            .find(|&i| {
                let Some((from, to)) = stored(i) else { return false };
                let grown = (lo.min(from), hi.max(to));
                let full = i > first && grown.1 - grown.0 > max_span;
                if !full {
                    (lo, hi) = grown;
                }
                full
            })
            .unwrap_or(n);
        let data = section.values(lo, hi - lo)?;
        for (i, slot) in (first..).zip(&mut out[first..at]) {
            if let Some((from, _)) = stored(i) {
                *slot = data.wrapping_add((from - lo) as usize);
            }
        }
    }
    Ok(())
}
