use crate::f2::cube::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_MEAS_ASIDE, SIFT_SCOPE_MEAS_CAP, SIFT_SLA_SKIP, SiftMeasMaskC, SiftScopeCubeAccC,
    SiftScopeDayBlockEntryC, SiftScopeDayEntryC, SiftScopeLeafAggC, SiftScopeMonthTableC, SiftScopeRowsC,
    SiftScopeShapeC, SiftScopeYearEntryC, SiftScopeYearTableC,
};
pub use crate::f2::cube::common::SIFT_AGG_USECS_PER_DAY;
use crate::f2::cube::cube::{
    scope_month_of, scube_init_inner, scube_merge_inner, sift_rs_f2a_smonth_merge_cube, sift_scope_month_first,
    sift_scope_shape_compatible, sift_scube_free_tables, sift_smonth_free, sift_smonth_sort,
};
use crate::f2::cube::cubewire::{scube_read_slice, scube_write_ex_vec};
use crate::f2::cube::dayblock_sparse::{
    lz4_wrap_write_alg_vec, read_day_block, sparse_analyze_inner, sparse_key_walk_inner, sparse_merge_day_mask_inner,
    sparse_read_day_inner, sparse_read_header_inner, sparse_write_day_vec, sparse_write_header_vec,
};
use crate::f2::cube::extrema::{
    leaf_add_val, leaf_at, leaf_flags, leaf_merge, mm_all, mm_eq, mm_test, time_add_one, time_merge,
};
use crate::f2::cube::wire::{
    SIFT_EXT_TOP2_MIN_ROWS, WireCursor, lz4_decompress_exact, lz4_try_compress, put_var, require_lz4, scope_inner_lz4,
    wire_unzig, wire_zig,
};
use crate::f2::cube::{pfree, try_regrow_in};
use crate::host::sift_sday_null_leaves;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

/// Owned per-day accumulator table backed by PostgreSQL memory-context allocations.
#[repr(C)]
#[derive(Debug, Default)]
pub struct SiftScopeDayTableC {
    pub n: u32,
    pub cap: u32,
    pub last: u32,
    pub unsorted: bool,
    pub shape: SiftScopeShapeC,
    ht: *mut u32,
    ht_cap: u32,
    pub bytes: usize,
    e: *mut SiftScopeDayEntryC,
    meas: *mut SiftScopeLeafAggC,
}
sift_pg_base::from_zeros!(SiftScopeDayTableC);

impl SiftScopeDayTableC {
    #[inline]
    pub fn entries(&self) -> &[SiftScopeDayEntryC] {
        unsafe { opt_slice(self.e, self.n as usize) }
    }
    #[inline]
    pub fn entries_mut(&mut self) -> &mut [SiftScopeDayEntryC] {
        unsafe { opt_slice_mut(self.e, self.n as usize) }
    }
    #[inline]
    pub fn leaf_slice(&self, slot: u32) -> &[SiftScopeLeafAggC] {
        let nm = usize::from(self.shape.nmeas);
        if nm == 0 || slot >= self.cap {
            return &[];
        }
        let start = (slot as usize) * nm;
        // SAFETY: `self.meas` holds `self.cap * nm` elements.
        unsafe { &opt_slice(self.meas, (self.cap as usize) * nm)[start..start + nm] }
    }
    #[inline]
    pub fn leaf_slice_mut(&mut self, slot: u32) -> &mut [SiftScopeLeafAggC] {
        let nm = usize::from(self.shape.nmeas);
        if nm == 0 || slot >= self.cap {
            return &mut [];
        }
        let start = (slot as usize) * nm;
        // SAFETY: `self.meas` holds `self.cap * nm` elements.
        unsafe { &mut opt_slice_mut(self.meas, (self.cap as usize) * nm)[start..start + nm] }
    }
    #[inline]
    pub(crate) fn leaf_ptr_mut(&self, slot: u32) -> *mut SiftScopeLeafAggC {
        let nm = usize::from(self.shape.nmeas);
        if nm == 0 || slot >= self.cap {
            return ptr::null_mut();
        }
        let start = (slot as usize) * nm;
        // SAFETY: `self.meas` holds `self.cap * nm` elements.
        unsafe { opt_slice_mut(self.meas, (self.cap as usize) * nm)[start..].as_mut_ptr() }
    }
    #[inline]
    pub fn meas_all(&self) -> &[SiftScopeLeafAggC] {
        let nm = usize::from(self.shape.nmeas);
        unsafe { opt_slice(self.meas, (self.n as usize) * nm) }
    }
    #[inline]
    pub fn has_alloc(&self) -> bool {
        !self.e.is_null() || !self.meas.is_null() || !self.ht.is_null()
    }
    #[inline]
    pub fn entry_and_leaves_mut(&mut self, idx: usize) -> (&mut SiftScopeDayEntryC, &mut [SiftScopeLeafAggC]) {
        unsafe {
            let de = &mut opt_slice_mut(self.e, self.n as usize)[idx];
            let nm = usize::from(self.shape.nmeas);
            let leaves = if nm == 0 || de.slot >= self.cap {
                &mut []
            } else {
                let start = (de.slot as usize) * nm;
                &mut opt_slice_mut(self.meas, (self.cap as usize) * nm)[start..start + nm]
            };
            (de, leaves)
        }
    }
    pub fn retain_nonzero(&mut self) {
        let s = self.entries_mut();
        let mut w = 0usize;
        for j in 0..s.len() {
            if s[j].row_count > 0 {
                s[w] = s[j];
                w += 1;
            }
        }
        self.n = w as u32;
    }
    #[inline]
    pub(crate) fn idix(&mut self) -> crate::f2::cube::topk::IdixTable<'_, SiftScopeDayEntryC> {
        crate::f2::cube::topk::IdixTable {
            unsorted: &mut self.unsorted,
            ht: &mut self.ht,
            ht_cap: &mut self.ht_cap,
            entries: self.e,
            n: self.n,
        }
    }
    pub fn clear(&mut self) {
        self.n = 0;
        self.last = 0;
        self.unsorted = false;
        self.bytes = (self.cap as usize)
            * (size_of::<SiftScopeDayEntryC>() + usize::from(self.shape.nmeas) * size_of::<SiftScopeLeafAggC>());
    }
    pub fn reset(&mut self) {
        self.clear();
        unsafe {
            pfree(self.e);
            pfree(self.meas);
            pfree(self.ht);
        }
        self.e = ptr::null_mut();
        self.meas = ptr::null_mut();
        self.ht = ptr::null_mut();
        self.ht_cap = 0;
        self.cap = 0;
        self.bytes = 0;
        self.shape = SiftScopeShapeC::default();
    }
    pub fn sort(&mut self) {
        let entries = unsafe { opt_slice_mut(self.e, self.n as usize) };
        crate::f2::cube::sort_lazy_table(entries, &mut self.unsorted, &mut self.last, |e| e.day_id);
    }
    pub fn widen(&mut self, to: &SiftScopeShapeC) -> Result<(), SiftError> {
        unsafe {
            let from = u32::from(self.shape.nmeas);
            let kept = crate::f2::cube::extrema::mm_low_bits(from);
            let grown =
                crate::f2::cube::extrema::mm_andnot(crate::f2::cube::extrema::mm_low_bits(u32::from(to.nmeas)), kept);
            let new_nmeas = usize::from(to.nmeas);
            let bytes = (self.cap as usize) * new_nmeas * size_of::<SiftScopeLeafAggC>();
            let meas = { try_regrow_in(sift_pg_base::pg::context(ptr::null_mut()), ptr::null_mut(), bytes, false)? }
                .as_ptr()
                .cast::<SiftScopeLeafAggC>();
            self.shape.nmeas = to.nmeas;
            self.shape.float_meas = crate::f2::cube::extrema::mm_or(
                crate::f2::cube::extrema::mm_and(self.shape.float_meas, kept),
                crate::f2::cube::extrema::mm_and(to.float_meas, grown),
            );
            self.shape.bin_meas = crate::f2::cube::extrema::mm_or(
                crate::f2::cube::extrema::mm_and(self.shape.bin_meas, kept),
                crate::f2::cube::extrema::mm_and(to.bin_meas, grown),
            );
            {
                let entries = opt_slice(self.e, self.n as usize);
                let old_all = if from > 0 && !self.meas.is_null() {
                    opt_slice(self.meas, (self.cap as usize) * (from as usize))
                } else {
                    &[]
                };
                let new_all = opt_slice_mut(
                    meas.cast::<core::mem::MaybeUninit<SiftScopeLeafAggC>>(),
                    (self.cap as usize) * new_nmeas,
                );
                for entry in entries {
                    let s = entry.slot as usize;
                    let leaf = &mut new_all[s * new_nmeas..(s + 1) * new_nmeas];
                    if !old_all.is_empty() {
                        let old_start = s * (from as usize);
                        for (dst, &src) in
                            leaf[..from as usize].iter_mut().zip(&old_all[old_start..old_start + from as usize])
                        {
                            dst.write(src);
                        }
                    }
                    sift_sday_null_leaves(&self.shape, leaf, from, entry.row_count);
                }
                pfree(self.meas);
            }
            self.meas = meas;
            self.bytes += (self.cap as usize) * (new_nmeas - from as usize) * size_of::<SiftScopeLeafAggC>();
            Ok(())
        }
    }
}

impl Drop for SiftScopeDayTableC {
    fn drop(&mut self) {
        self.reset();
    }
}
pub const SIFT_DAYBLOCK_KEY_PACK_MAX_RAW: usize = 4096;
pub const DAYBLOCK_LZ4_MAX_RATIO: u64 = 255;
const SDAY_SORTED_MAX: u32 = 16;
pub const SIFT_DAYBLOCK_LZ4: u8 = 1 << 0;
pub const SIFT_DAYBLOCK_SPARSE: u8 = 1 << 1;
pub use crate::f2::consts::SIFT_DAYBLOCK_KEY_PACK;
pub const SIFT_DAYBLOCK_KNOWN: u8 = SIFT_DAYBLOCK_LZ4 | SIFT_DAYBLOCK_SPARSE | SIFT_DAYBLOCK_KEY_PACK;
#[unsafe(no_mangle)]
pub static sift_test_scope_force_dense: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
use crate::f2::cube::cube::floor_div as floor_div64;
pub fn sift_scope_day_of(ts: i64) -> i32 {
    floor_div64(ts, SIFT_AGG_USECS_PER_DAY) as i32
}
pub(crate) fn sift_scope_day_start(day_id: i32) -> i64 {
    if day_id <= sift_scope_day_of(i64::MIN) {
        return i64::MIN;
    }
    if day_id >= sift_scope_day_of(i64::MAX) {
        return i64::MAX;
    }
    i64::from(day_id) * SIFT_AGG_USECS_PER_DAY
}
pub(crate) fn sift_scope_day_end(day_id: i32) -> i64 {
    if day_id < sift_scope_day_of(i64::MIN) {
        return i64::MIN;
    }
    if day_id >= sift_scope_day_of(i64::MAX) {
        return i64::MAX;
    }
    (i64::from(day_id) + 1) * SIFT_AGG_USECS_PER_DAY
}
#[inline]
pub const fn sift_day_time_ok(ts: i64) -> bool {
    ts >= i64::MIN + 40 * SIFT_AGG_USECS_PER_DAY && ts <= i64::MAX - 40 * SIFT_AGG_USECS_PER_DAY
}
pub(crate) fn sift_scope_year_of(month_id: i32) -> i32 {
    2000 + floor_div64(i64::from(month_id), 12) as i32
}
pub fn sift_scope_month_start(month_id: i32) -> i64 {
    if month_id >= scope_month_of(i64::MAX) { i64::MAX } else { sift_scope_month_first(month_id) }
}
pub fn sift_scope_month_end(month_id: i32) -> i64 {
    if month_id >= scope_month_of(i64::MAX) { i64::MAX } else { sift_scope_month_first(month_id + 1) }
}
pub fn sift_sday_init(slot: &mut core::mem::MaybeUninit<SiftScopeDayTableC>) -> &mut SiftScopeDayTableC {
    slot.write(SiftScopeDayTableC::default())
}
pub(crate) fn sift_sday_clear(t: &mut SiftScopeDayTableC) {
    (*t).clear();
}
pub fn sift_sday_free(t: &mut SiftScopeDayTableC) {
    t.reset();
}
pub fn sift_sday_sort(t: &mut SiftScopeDayTableC) {
    t.sort();
}
fn sday_slot(tr: &mut SiftScopeDayTableC, day_id: i32, shape: SiftScopeShapeC) -> Result<usize, sift_host::SiftError> {
    unsafe {
        if tr.cap > 0 && shape.nmeas > tr.shape.nmeas {
            tr.widen(&shape)?;
        } else if tr.n == 0 && tr.cap == 0 {
            tr.shape = SiftScopeShapeC {
                nmeas: shape.nmeas,
                float_meas: shape.float_meas,
                bin_meas: shape.bin_meas,
                minmax: shape.minmax,
                ..SiftScopeShapeC::default()
            };
        }
        if tr.last < tr.n && tr.entries()[tr.last as usize].day_id == day_id {
            return Ok(tr.last as usize);
        }
        let esz = size_of::<SiftScopeDayEntryC>();
        let (found, mut at) = tr.idix().lookup(day_id);
        if found {
            tr.last = at;
            return Ok(at as usize);
        }
        if tr.n == tr.cap {
            let stride = esz + usize::from(tr.shape.nmeas) * size_of::<SiftScopeLeafAggC>();
            let old = (tr.cap as usize) * stride;
            let new_cap = if tr.cap == 0 {
                1
            } else if tr.cap >= 256 {
                tr.cap + tr.cap / 4
            } else {
                tr.cap * 2
            };
            let new_e = try_regrow_in(
                sift_pg_base::pg::context(ptr::null_mut()),
                tr.e.cast(),
                (new_cap as usize) * esz,
                false,
            )?
            .as_ptr()
            .cast::<SiftScopeDayEntryC>();
            tr.e = new_e;
            if tr.shape.nmeas > 0 {
                let msz = (new_cap as usize) * usize::from(tr.shape.nmeas) * size_of::<SiftScopeLeafAggC>();
                let new_meas = try_regrow_in(sift_pg_base::pg::context(ptr::null_mut()), tr.meas.cast(), msz, false)?
                    .as_ptr()
                    .cast::<SiftScopeLeafAggC>();
                tr.meas = new_meas;
            }
            tr.cap = new_cap;
            tr.bytes += (tr.cap as usize) * stride - old;
        }
        let slot = tr.n;
        tr.idix().prepare_insert(&mut at, SDAY_SORTED_MAX)?;
        tr.n += 1;
        opt_slice_mut(tr.e, tr.cap as usize)[at as usize] =
            SiftScopeDayEntryC { day_id, slot, ..SiftScopeDayEntryC::default() };
        if tr.shape.nmeas > 0 {
            let nm = usize::from(tr.shape.nmeas);
            let start = (slot as usize) * nm;
            let leaves = &mut opt_slice_mut(tr.meas, (tr.cap as usize) * nm)[start..start + nm];
            for (idx, leaf) in leaves.iter_mut().enumerate() {
                *leaf = SiftScopeLeafAggC { zflags: leaf_flags(&tr.shape, idx as u32), ..SiftScopeLeafAggC::default() };
            }
        }
        tr.idix().after_insert(at)?;
        tr.last = at;
        Ok(at as usize)
    }
}
fn sday_add_leaf_row(t: &mut SiftScopeDayTableC, index: usize, r: &SiftScopeRowsC, row: u32, bin_cut: &[[f64; 2]]) {
    unsafe {
        let shape = t.shape;
        let (de, leaves) = t.entry_and_leaves_mut(index);
        for (m, l) in leaves.iter_mut().enumerate() {
            let is_aside = r.meas[m].is_null()
                || (!r.meas_null[m].is_null()
                    && sift_pg_base::guard::opt_slice(r.meas_null[m], r.n as usize)[row as usize] == SIFT_MEAS_ASIDE);
            if is_aside {
                l.zflags |= SIFT_SLA_SKIP;
                continue;
            }
            if !r.meas_null[m].is_null()
                && sift_pg_base::guard::opt_slice(r.meas_null[m], r.n as usize)[row as usize] != 0
            {
                l.nnull += 1;
                continue;
            }
            let v = sift_pg_base::guard::opt_slice(r.meas[m], r.n as usize)[row as usize];
            leaf_add_val(&shape, bin_cut, l, m as u32, de.row_count == l.nnull, v);
        }
        let (mut tnn, mut tlo) = (u64::from(de.time_nn), u64::from(de.time_min_cnt));
        let mut thi = u64::from(de.time_max_cnt);
        let ts = sift_pg_base::guard::opt_slice(r.time, r.n as usize)[row as usize];
        time_add_one(&mut de.has_time, &mut de.time_min, &mut de.time_max, &mut tnn, &mut tlo, &mut thi, ts);
        de.time_nn = if tnn <= u64::from(u32::MAX) { tnn as u32 } else { 0 };
        de.time_min_cnt = if tlo <= u64::from(u32::MAX) { tlo as u32 } else { 0 };
        de.time_max_cnt = if thi <= u64::from(u32::MAX) { thi as u32 } else { 0 };
        de.row_count += 1;
    }
}
pub fn sift_rs_f2a_sday_add_rows(
    t: &mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    r: &SiftScopeRowsC,
    selected: impl IntoIterator<Item = u32>,
    bin_cut: &[[f64; 2]],
) -> Result<(), sift_host::SiftError> {
    let t = &mut *t;
    crate::f2::cube::for_each_timed_row(r, selected, |row, ts| {
        if !sift_day_time_ok(ts) {
            return Ok(());
        }
        let de = sday_slot(t, sift_scope_day_of(ts), shape)?;
        sday_add_leaf_row(t, de, r, row, bin_cut);
        Ok(())
    })
}
fn sday_merge_leaves(
    t: &mut SiftScopeDayTableC,
    index: usize,
    src_rows: u64,
    src_has_time: bool,
    src_tmin: i64,
    src_tmax: i64,
    src_tnn: u64,
    src_tmin_c: u64,
    src_tmax_c: u64,
    src_nmeas: usize,
    source: impl Fn(usize) -> SiftScopeLeafAggC,
    meas_mask: SiftMeasMaskC,
) {
    let shape = t.shape;
    let (de, dst) = t.entry_and_leaves_mut(index);
    for (m, dl) in dst.iter_mut().enumerate() {
        if !mm_test(meas_mask, m as u32) {
            continue;
        }
        let sl = if m < src_nmeas {
            source(m)
        } else {
            SiftScopeLeafAggC { zflags: leaf_flags(&shape, m as u32), nnull: src_rows, ..Default::default() }
        };
        leaf_merge(&shape, m as u32, dl, de.row_count, &sl, src_rows);
    }
    if src_has_time {
        let (mut tnn, mut tlo) = (u64::from(de.time_nn), u64::from(de.time_min_cnt));
        let mut thi = u64::from(de.time_max_cnt);
        time_merge(
            &mut de.has_time,
            &mut de.time_min,
            &mut de.time_max,
            &mut tnn,
            &mut tlo,
            &mut thi,
            true,
            src_tmin,
            src_tmax,
            src_tnn,
            src_tmin_c,
            src_tmax_c,
        );
        de.time_nn = if tnn <= u64::from(u32::MAX) { tnn as u32 } else { 0 };
        de.time_min_cnt = if tlo <= u64::from(u32::MAX) { tlo as u32 } else { 0 };
        de.time_max_cnt = if thi <= u64::from(u32::MAX) { thi as u32 } else { 0 };
    }
    de.row_count += src_rows;
}
pub(crate) fn sday_merge_cube_mask_inner(
    t: &mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    day_id: i32,
    src: &SiftScopeCubeAccC,
    meas_mask: SiftMeasMaskC,
) -> Result<(), sift_host::SiftError> {
    let pick_sh = if src.shape.nmeas > shape.nmeas { src.shape } else { shape };
    let de = sday_slot(t, day_id, pick_sh)?;
    sday_merge_leaves(
        t,
        de,
        src.row_count,
        src.has_time,
        src.time_min,
        src.time_max,
        src.time_nn,
        src.time_min_cnt,
        src.time_max_cnt,
        usize::from(src.shape.nmeas),
        |m| leaf_at(src, m as u32),
        meas_mask,
    );
    Ok(())
}
pub fn sift_rs_f2a_sday_merge_cube(
    t: &mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    day_id: i32,
    src: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    sday_merge_cube_mask_inner(t, shape, day_id, src, mm_all())
}
pub(crate) fn sday_merge_slices(
    dst: &mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    src_shape: SiftScopeShapeC,
    entries: &[SiftScopeDayEntryC],
    leaves: &[SiftScopeLeafAggC],
) -> Result<(), SiftError> {
    let snm = usize::from(src_shape.nmeas);
    let pick_sh = if src_shape.nmeas > shape.nmeas { src_shape } else { shape };
    for se in entries {
        let de = sday_slot(dst, se.day_id, pick_sh)?;
        let start = se.slot as usize * snm;
        sday_merge_leaves(
            dst,
            de,
            se.row_count,
            se.has_time,
            se.time_min,
            se.time_max,
            u64::from(se.time_nn),
            u64::from(se.time_min_cnt),
            u64::from(se.time_max_cnt),
            snm,
            |m| leaves[start + m],
            mm_all(),
        );
    }
    Ok(())
}
pub fn sift_rs_f2a_sday_merge(
    dst: &mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    src: &SiftScopeDayTableC,
) -> Result<(), sift_host::SiftError> {
    sday_merge_slices(dst, shape, src.shape, src.entries(), src.meas_all())
}
pub fn sift_sday_bytes(t: &SiftScopeDayTableC) -> usize {
    let tr = &*t;
    tr.bytes + (tr.ht_cap as usize) * size_of::<u32>()
}
pub(crate) mod pack;
pub(crate) mod unpack;
pub use pack::*;
pub(crate) use pack::{dayblock_pack_month_vec, dayblock_raw_inner, sday_write_cube_vec};
pub use unpack::*;
pub(in crate::cube) use unpack::{l1_excl_fold_days_range_inner, l1_excl_fold_inner};
