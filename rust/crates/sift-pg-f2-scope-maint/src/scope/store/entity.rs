//! The changes since a summary, as the readers of its cubes ask for them.
use super::caches::CSiftScopeSpan;
use super::common::host_palloc;
use super::dims::ent_slot::{sift_rs_f2b_has_u16_row, sift_rs_f2b_mark_dead_flags};
use super::dims::slot_ent::sift_rs_f2b_gather_dead_rows;
use super::dv_rt::slot_dirty;
use super::ent_batch::sift_rs_f2b_span_rows;
use super::ent_cb_rt::{sift_scube_init, with_reset_gcx};
use super::ent_rt::{
    SIFT_F2S_NEED_ALL, SIFT_F2S_NEED_MEMBER, SIFT_F2S_NEED_TIME, decode_sel, parts_pairs, sift_f2s_owns,
};
use super::list::lineage::opt_some_slice;
use super::members_scan_rt::sift_f2s_members_cubes;
use super::over::dv::sift_rs_f2b_gone_cube;
use super::over::rt::{key_runs, sift_f2s_added_cube};
use super::slot_abi::{
    CTimeStride, scale_time_i64, sift_pg_w5a_part_read_tstride, sift_pg_w5a_store_time_cols, sift_pg_w5a_tstride_build,
    slot_part_open,
};
use super::slot_meta_rt::{sift_f2s_granule_excl, sift_f2s_granule_gone, sift_f2s_slot_gdesc, sift_f2s_slot_zone};
use super::slot_rt::{sift_f2s_slot_of, sift_f2s_slot_of_gen};
use super::structs::{CScopeParts, CScopeSlot};
use crate::cube::abi::{SiftScopeCubeAccC, SiftScopeNeedMaskC, SiftScopeNewestC, SiftScopeRowsFullC, SiftScopeSpanC};
use crate::f2::consts::SIFT_GRANULE_STRIDES;
use crate::f2::cube::cube::ops::sift_rs_f2a_scube_add_row;
use crate::f2::cube::cube::sift_scube_free;
use crate::f2::cube::pairmap::sift_rs_f2a_spm_owns_key;
use crate::f2::cube::route_api::rs_ret;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_ZONE_NONE;
use sift_f2_scope_store::dims_slot_ent_exec::{
    EntColumns, scan_ring_entries, scan_stride_entries, select_granule_cube_rows,
};
use sift_f2_scope_store::over_exec::collect_added_months;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{PgMcxtGuard, pg_try_call};
use sift_pg_base::zero::FromZeros;
/// The rows changed since the summary of an open scope, and who owns them now.
#[derive(Copy, Clone, Debug)]
pub struct ScopeEntity<'a> {
    parts: &'a CScopeParts,
}
/// What a reader wants of the rows of a granule: the excluded rows told apart, only some columns, only a span.
#[derive(Debug, Copy, Clone, Default)]
pub struct RowsAsked {
    pub filter: bool,
    pub need: Option<SiftScopeNeedMaskC>,
    pub span: Option<SiftScopeSpanC>,
}
/// The rows of a granule that a ring or a stride is searched in.
struct GranuleSearch<'a> {
    key: i64,
    parts: &'a CScopeParts,
    gone: &'a [u16],
}
pub const fn store_span(span: SiftScopeSpanC) -> CSiftScopeSpan {
    CSiftScopeSpan { all: span.all, hi_open: span.hi_open, pad: [0; 6], lo: span.lo, hi: span.hi }
}
type Newest = Vec<(i64, u32, u32)>;
impl GranuleSearch<'_> {
    /// # Safety
    /// `rows` holds what a decode of the granule filled, and `vals` and `nulls` are columns of it.
    unsafe fn newest(
        &self,
        rows: &SiftScopeRowsFullC,
        (vals, nulls): (*const i64, *const u8),
        scan: impl FnOnce(&EntColumns<'_>, &mut dyn FnMut(i64) -> Result<bool, SiftError>) -> Result<Newest, SiftError>,
        out: &mut [SiftScopeNewestC],
    ) -> Result<u32, SiftError> {
        let n = rows.n as usize;
        // SAFETY: the caller's promise.
        let columns = unsafe {
            EntColumns {
                vals: opt_slice(vals, n),
                val_null: opt_slice(nulls, n),
                excluded: opt_some_slice(sift_pg_base::guard::some_slice(rows.excluded, n)),
                dead: self.gone,
                members: opt_slice(rows.member, n),
                member_null: opt_slice(rows.member_null, n),
            }
        };
        // SAFETY: the parts are those of an open scope, whose pairs live as long as it.
        let pairs = unsafe { parts_pairs(self.parts) };
        let owns = &mut |member| {
            let mut owns = false;
            // SAFETY: as above.
            unsafe { sift_rs_f2a_spm_owns_key(pairs, member, self.key, &mut owns) }?;
            Ok(owns)
        };
        let found = scan(&columns, owns)?;
        for (row, &(time, gidx, row_ord)) in out[..found.len()].iter_mut().zip(&found) {
            *row = SiftScopeNewestC { time, gidx, row_ord };
        }
        Ok(found.len() as u32)
    }
}
unsafe fn slot_at(p: &CScopeParts, gidx: u32) -> (&CScopeSlot, u32) {
    let mut g = 0;
    // SAFETY: the parts are those of an open scope.
    let slot = unsafe { sift_f2s_slot_of(p, gidx, &mut g) };
    (slot, g)
}
/// The rows of a granule that the scope no longer counts; the next read of another granule frees them.
unsafe fn gone_rows<'a>(p: &CScopeParts, s: &CScopeSlot, g: u32) -> &'a [u16] {
    let mut rows = ptr::null();
    // SAFETY: `s` holds granule `g`, and the array has as many rows as the read says.
    unsafe {
        let n = sift_f2s_granule_gone(p, s, g, &mut rows);
        opt_slice(rows, n as usize)
    }
}
/// The rows of a granule that the summary does not count or the scope no longer does.
unsafe fn excluded_rows<'a>(p: &CScopeParts, s: &CScopeSlot, g: u32) -> &'a [u16] {
    let mut rows = ptr::null();
    // SAFETY: as in `gone_rows`.
    unsafe {
        let n = sift_f2s_granule_excl(p, s, g, &mut rows);
        opt_slice(rows, n as usize)
    }
}
unsafe fn stride_rows(p: &CScopeParts, s: &CScopeSlot, g: u32) -> Result<SiftScopeRowsFullC, SiftError> {
    // SAFETY: `s` is a slot of `p` and holds granule `g`.
    unsafe {
        let slot = p.slot_index(s);
        p.stride_rows.get(p, c"sift scope stride granule", (slot, g), || {
            let mut r: SiftScopeRowsFullC = FromZeros::new_zeroed();
            decode_sel(p, s, g, None, SIFT_F2S_NEED_MEMBER | SIFT_F2S_NEED_TIME, 0, &mut r);
            r
        })
    }
}
/// The time strides of a granule, and the unit their times are still in; the next read frees them.
unsafe fn read_strides(p: &CScopeParts, gidx: u32) -> Result<(*mut CTimeStride, i32, i64), SiftError> {
    // SAFETY: the parts are those of an open scope.
    unsafe {
        let sc = p.cfg();
        let (s, g) = slot_at(p, gidx);
        let (mut tc0, mut tc1, mut time_col) = (0, 0, 0);
        sift_pg_w5a_store_time_cols(p.store_ptr().cast(), &mut tc0, &mut tc1, &mut time_col);
        let _mcxt = PgMcxtGuard::switch(p.scx.reset(p, c"sift scope strides")?);
        let (mut st, mut n) = (ptr::null_mut::<CTimeStride>(), 0);
        if time_col == sc.time_leaf + 1 {
            n = sift_pg_w5a_part_read_tstride(sift_pg_base::pg::held(p.rel), slot_part_open(p, s), g, &mut st)?;
        }
        if !st.is_null() {
            return Ok((st, n, sc.time_unit));
        }
        let r = stride_rows(p, s, g)?;
        st = host_palloc(SIFT_GRANULE_STRIDES * size_of::<CTimeStride>(), false)?.cast();
        sift_pg_w5a_tstride_build(r.time, r.time_null, r.n, st, &mut n)?;
        Ok((st, n, 1))
    }
}
/// The deleted rows of a granule, kept with the parts.
unsafe fn read_dead_rows(p: &CScopeParts, gidx: u32) -> Result<SiftScopeRowsFullC, SiftError> {
    // SAFETY: the parts are those of an open scope, and `dead_rows` has an entry per granule.
    unsafe {
        let (s, g) = slot_at(p, gidx);
        let cx = p.dcx.get(p, c"sift scope dead rows")?;
        if p.dead_rows.get().is_null() {
            let granules = p.base_slots().last().map_or(1, |last| last.base + last.ng) as usize;
            let _mcxt = PgMcxtGuard::switch(cx);
            p.dead_rows.set(host_palloc(granules * size_of::<*mut SiftScopeRowsFullC>(), true)?.cast());
        }
        let entry = p.dead_rows.get().add(gidx as usize);
        if (*entry).is_null() {
            let gone = gone_rows(p, s, g);
            let n = gone.len() as u32;
            let few = n * 8 < u32::from((*sift_f2s_slot_gdesc(p, s, g)).nrows);
            let mut all: SiftScopeRowsFullC = FromZeros::new_zeroed();
            all.want_filter = p.meta_excl_covered;
            with_reset_gcx(p, || decode_sel(p, s, g, few.then_some(gone), SIFT_F2S_NEED_ALL, 0, &mut all));
            let shape = p.cfg().shape;
            let mut gathered = ptr::null_mut();
            let _mcxt = PgMcxtGuard::switch(cx);
            sift_rs_f2b_gather_dead_rows(
                &*(&raw const all).cast(),
                gone,
                n,
                few,
                shape.ndims,
                shape.nmeas,
                &mut gathered,
            )?;
            *entry = gathered.cast();
        }
        Ok(**entry)
    }
}
unsafe fn read_granule(
    p: &CScopeParts,
    gidx: u32,
    asked: RowsAsked,
) -> Result<(SiftScopeRowsFullC, *const u8), SiftError> {
    let mut rows: SiftScopeRowsFullC = FromZeros::new_zeroed();
    (rows.want_filter, rows.has_need) = (asked.filter, asked.need.is_some());
    rows.need = asked.need.unwrap_or(rows.need);
    let (r, span) = (&mut rows, asked.span.map(store_span));
    // SAFETY: the parts are those of an open scope, and the rows keep no pointer to the span.
    let dead = unsafe {
        let (s, g) = slot_at(p, gidx);
        let gone = gone_rows(p, s, g);
        with_reset_gcx(p, || -> Result<*const u8, SiftError> {
            if let Some(span) = span.as_ref().filter(|_| p.cfg().time_leaf >= 0) {
                let mut dead = ptr::null();
                r.span = ptr::from_ref(span).cast();
                sift_rs_f2b_span_rows(p, s, g, &mut *ptr::from_mut(r).cast(), &gone, &mut dead)?;
                r.span = ptr::null();
                return Ok(dead);
            }
            decode_sel(p, s, g, None, SIFT_F2S_NEED_ALL, 0, r);
            if gone.is_empty() {
                return Ok(ptr::null());
            }
            let flags = host_palloc(r.n.max(1) as usize, false)?.cast::<u8>();
            sift_rs_f2b_mark_dead_flags(gone, opt_slice_mut(flags, r.n as usize), r.n);
            Ok(flags.cast_const())
        })
    }?;
    Ok((rows, dead))
}
unsafe fn read_granule_cube(p: &CScopeParts, gidx: u32, month: i32) -> Result<Option<SiftScopeCubeAccC>, SiftError> {
    // SAFETY: the parts are those of an open scope, and the decode fills columns of `n` rows.
    unsafe {
        let sc = p.cfg();
        let (s, g) = slot_at(p, gidx);
        let mut r: SiftScopeRowsFullC = FromZeros::new_zeroed();
        with_reset_gcx(p, || decode_sel(p, s, g, None, SIFT_F2S_NEED_ALL, 0, &mut r));
        let n = r.n as usize;
        let excluded = opt_some_slice(sift_pg_base::guard::some_slice(r.excluded, n));
        let sel = select_granule_cube_rows(n, month, excluded, opt_slice(r.time, n), opt_slice(r.time_null, n));
        let mut cube = SiftScopeCubeAccC::default();
        sift_scube_init(&mut cube, sc.shape);
        let added = sel.into_iter().try_for_each(|row| {
            sift_rs_f2a_scube_add_row(&mut cube, &*((&raw const r).cast()), row, sc.bin_cut.as_ptr())
        });
        if added.is_err() || cube.row_count == 0 {
            sift_scube_free(&mut cube);
        }
        added?;
        Ok((cube.row_count > 0).then_some(cube))
    }
}
impl<'a> ScopeEntity<'a> {
    /// # Safety
    /// `parts` are those of an open scope: its relations stay open and its snapshot live for `'a`.
    pub(crate) unsafe fn new(parts: &'a CScopeParts) -> Self {
        Self { parts }
    }
    /// Runs a read that raises its errors.
    fn call<T>(self, read: impl FnOnce(&'a CScopeParts) -> T) -> Result<T, SiftError> {
        // SAFETY: the reads hold no Rust value over a call that raises.
        unsafe { pg_try_call(|| read(self.parts)) }
    }
    /// Runs a read whose errors name the relation.
    fn read<T>(self, read: impl FnOnce(&'a CScopeParts) -> Result<T, SiftError>) -> Result<T, SiftError> {
        // SAFETY: the relation stays open, and nothing is held when the error is raised.
        self.call(|p| unsafe { crate::pg_result_val(p.rel.cast::<sift_abi::HostRel>().as_ref(), || read(p)) })
    }
    /// Whether some part has rows the summary counts and the scope does not.
    pub fn any_dirty(self) -> bool {
        self.parts.any_dirty
    }
    /// Whether the summary keeps apart the rows that the filter of the query excludes.
    pub fn meta_excl_covered(self) -> bool {
        self.parts.meta_excl_covered
    }
    pub fn part_dirty(self, part_gen: u64) -> Result<bool, SiftError> {
        // SAFETY: `new` ties the parts to an open scope, here and below.
        self.read(|p| unsafe {
            match sift_f2s_slot_of_gen(p, part_gen) {
                Some(slot) => slot_dirty(p, slot),
                None => Ok(false),
            }
        })
    }
    /// Whether row `row` of the granule still counts.
    pub fn live(self, gidx: u32, row: u32) -> Result<bool, SiftError> {
        self.call(|p| unsafe {
            let (s, g) = slot_at(p, gidx);
            !sift_rs_f2b_has_u16_row(gone_rows(p, s, g), row)
        })
    }
    /// Whether `member` belongs to `key` now.
    pub fn owns(self, member: i64, key: i64) -> Result<bool, SiftError> {
        self.call(|p| unsafe { sift_f2s_owns(p, member, key) })
    }
    /// Whether `member` belonged to `key` in the summary; none when the pairs do not tell.
    pub fn old_owns(self, member: i64, key: i64) -> Result<Option<bool>, SiftError> {
        let p = self.parts;
        let pairs = p.pm_object.get();
        // SAFETY: the pairs hold `npair_unknown` members they do not know.
        let unknown = unsafe { opt_slice(p.pair_unknown.get(), p.npair_unknown.get() as usize) };
        if pairs.is_null() || unknown.binary_search(&member).is_ok() {
            return Ok(None);
        }
        let mut owns = false;
        // SAFETY: the pairs are read once and live as long as the scope.
        self.read(|_| unsafe { sift_rs_f2a_spm_owns_key(pairs.cast(), member, key, &mut owns) })?;
        Ok(Some(owns))
    }
    /// The rows the summary counts in a granule, and how many of them no longer count.
    pub fn dead_count(self, gidx: u32) -> Result<(u32, u32), SiftError> {
        self.call(|p| unsafe {
            let (s, g) = slot_at(p, gidx);
            let stored = u32::from((*sift_f2s_slot_gdesc(p, s, g)).nrows);
            let nrows = stored - super::absorb::sift_f2s_absorbed_count(p, s, g);
            (nrows, gone_rows(p, s, g).len() as u32)
        })
    }
    /// The rows of a granule deleted since the summary; they live as long as the scope.
    pub fn dead_rows(self, gidx: u32) -> Result<SiftScopeRowsFullC, SiftError> {
        self.read(|p| unsafe { read_dead_rows(p, gidx) })
    }
    /// The rows of a granule, and a flag per row that is set for the dead ones, or null when none is.
    /// The next read of a granule frees both.
    pub fn granule_rows(self, gidx: u32, asked: RowsAsked) -> Result<(SiftScopeRowsFullC, *const u8), SiftError> {
        self.read(|p| unsafe { read_granule(p, gidx, asked) })
    }
    /// The cube of all the rows of a granule in `month`; none when it has no such rows.
    pub fn granule_cube(self, gidx: u32, month: i32) -> Result<Option<SiftScopeCubeAccC>, SiftError> {
        self.call(|p| unsafe { rs_ret(|| read_granule_cube(p, gidx, month)) })
    }
    /// Reads the rows of `key` that no longer count into `out`; the answer is one of `SIFT_GONE_*`.
    pub fn gone_cube(self, key: i64, month: i32, out: &mut SiftScopeCubeAccC) -> Result<u32, SiftError> {
        self.call(|p| unsafe { rs_ret(|| Ok(sift_rs_f2b_gone_cube(p, key, month, out)? as u32)) })
    }
    /// The cube of the rows added to `key` since the summary.
    pub fn added_cube(self, key: i64, span: CSiftScopeSpan) -> Result<Option<SiftScopeCubeAccC>, SiftError> {
        if self.parts.added.get().is_null() {
            return Ok(None);
        }
        let mut cube = SiftScopeCubeAccC::default();
        let out = &raw mut cube;
        let found = self.call(|p| unsafe { sift_f2s_added_cube(p, key, span, &mut *out) })?;
        Ok(found.then_some(cube))
    }
    /// The added runs that hold rows of `key`.
    pub fn added_runs(self, key: i64) -> Result<Vec<u32>, SiftError> {
        let Some(added) = (unsafe { self.parts.added.get().as_ref() }) else { return Ok(Vec::new()) };
        unsafe { key_runs(self.parts, added, key) }
    }
    /// The months of the rows added to `key`.
    pub fn added_months(self, key: i64) -> Result<Vec<i32>, SiftError> {
        // SAFETY: the rows added since the summary are read once and live as long as the scope.
        let Some(added) = (unsafe { self.parts.added.get().as_ref() }) else { return Ok(Vec::new()) };
        if added.time.is_null() || added.time_null.is_null() {
            return Ok(Vec::new());
        }
        let runs = self.added_runs(key)?;
        // SAFETY: the set has a time and a null flag per row, and one more bound than runs.
        let (first, time, null) = unsafe {
            let n = added.n as usize;
            let first = opt_slice(added.run_first, added.nruns as usize + 1);
            (first, opt_slice(added.time, n), opt_slice(added.time_null, n))
        };
        Ok(collect_added_months(&runs, first, time, null))
    }
    /// Reads the cube of each member; `has` tells which have rows, and the caller frees those.
    pub fn members_cubes(
        self,
        members: &[i64],
        span: CSiftScopeSpan,
        out: &mut [SiftScopeCubeAccC],
        has: &mut [bool],
    ) -> Result<(), SiftError> {
        let n = members.len();
        let (out, has) = (&mut out[..n], &mut has[..n]);
        has.fill(false);
        let (out, has) = (out.as_mut_ptr(), has.as_mut_ptr());
        self.call(|p| unsafe { sift_f2s_members_cubes(p, members, n as u32, span, &mut *out, has) })
    }
    /// The time strides of a granule.
    pub fn strides(self, gidx: u32) -> Result<Vec<CTimeStride>, SiftError> {
        let (strides, n, unit) = self.read(|p| unsafe { read_strides(p, gidx) })?;
        // SAFETY: the read gives `n` strides, which live until the next one.
        let strides = unsafe { opt_slice(strides, n.max(0) as usize) };
        let scaled = |s: &CTimeStride| CTimeStride {
            time_min: scale_time_i64(s.time_min, unit),
            time_max: scale_time_i64(s.time_max, unit),
        };
        Ok(strides.iter().map(scaled).collect())
    }
    /// Writes the rows of `key` in a stride of a granule to the start of `out`.
    pub fn scan_stride(
        self,
        gidx: u32,
        stride: u32,
        impure: bool,
        key: i64,
        out: &mut [SiftScopeNewestC],
    ) -> Result<u32, SiftError> {
        self.read(|parts| unsafe {
            let (s, g) = slot_at(parts, gidx);
            let searched = GranuleSearch { key, parts, gone: excluded_rows(parts, s, g) };
            let r = stride_rows(parts, s, g)?;
            let scan = |cols: &EntColumns<'_>, owns: &mut dyn FnMut(i64) -> Result<bool, SiftError>| {
                scan_stride_entries(gidx, stride, impure, cols, owns)
            };
            searched.newest(&r, (r.time, r.time_null), scan, out)
        })
    }
    /// The least and the greatest value of a ring in a granule, when the granule keeps them.
    pub fn ring_zone(self, gidx: u32, ring: u32) -> Result<Option<(i64, i64)>, SiftError> {
        self.call(|p| unsafe {
            let (sc, at) = (p.cfg(), (ring - 1) as usize);
            let (s, g) = slot_at(p, gidx);
            let (zone, unit) = (sift_f2s_slot_zone(p, s, sc.ring_leaf[at], g), sc.ring_unit[at]);
            let bounds = (scale_time_i64(zone.lo_bits as i64, unit), scale_time_i64(zone.hi_bits as i64, unit));
            (zone.flags & SIFT_ZONE_NONE == 0).then_some(bounds)
        })
    }
    /// Writes the rows of `key` in a granule whose value of `ring` is in `lo..=hi` to the start of `out`.
    pub fn scan_ring(
        self,
        gidx: u32,
        ring: u32,
        impure: bool,
        key: i64,
        (lo, hi): (i64, i64),
        out: &mut [SiftScopeNewestC],
    ) -> Result<u32, SiftError> {
        self.read(|parts| unsafe {
            let at = (ring - 1) as usize;
            let (s, g) = slot_at(parts, gidx);
            let searched = GranuleSearch { key, parts, gone: excluded_rows(parts, s, g) };
            with_reset_gcx(parts, || {
                let mut r: SiftScopeRowsFullC = FromZeros::new_zeroed();
                r.want_extra = 1u8 << at;
                decode_sel(parts, s, g, None, if impure { SIFT_F2S_NEED_MEMBER } else { 0 }, 0, &mut r);
                let scan = |cols: &EntColumns<'_>, owns: &mut dyn FnMut(i64) -> Result<bool, SiftError>| {
                    scan_ring_entries(gidx, impure, lo, hi, cols, owns)
                };
                searched.newest(&r, (r.extra[at], r.extra_null[at]), scan, out)
            })
        })
    }
}
