//! Format 1 column segment writer (`src/col/f1/seg_write/*.c` live Rust cutover).
//!
//! Replaces all 7 C files of `src/col/f1/seg_write/`:
//! `seg_write.c`, `add.c`, `dict.c`, `groups.c`, `mirror.c`, `points.c`, `summary.c`.

pub mod add;
pub mod begin;
pub mod dict;
pub mod finish;
pub mod groups;
pub mod points;
pub mod summary;
pub mod types;

pub use types::ColSegWriter;
pub(crate) use types::{CountAcc, MirrorPiece, MirrorPrio, OrdBlock, PointAcc, SetAcc};

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{
    SIFT_COLS_STR, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SiftColSchema,
};
use crate::am_table_ffi::f1_dict::sift_rs_cdict_intern;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::f1_gorder_meta::{sift_cgord_leaf_ok, sift_cgord_leaf_text};
use crate::am_table_ffi::f1_ktab::sift_ktab_begin;
use crate::am_table_ffi::host_helpers::{cstr_bytes, host_alloc, host_realloc, si_reset};
use crate::f1::abi::bm::{
    SIFT_BLOB_MIN, SIFT_COL_DICT_MAX_BYTES, SIFT_COL_FORMAT_CALENDAR, SIFT_COL_FORMAT_CONN,
    SIFT_COL_FORMAT_CONTAIN, SIFT_COL_FORMAT_DICTIDX, SIFT_COL_FORMAT_KINDS,
    SIFT_COL_FORMAT_MINMAX, SIFT_COL_FORMAT_PRESENCE, SIFT_COL_FORMAT_ROWS, SIFT_COL_FORMAT_RUNS,
    SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_SCOPEKEY, SIFT_COL_FORMAT_SETS, SIFT_COL_FORMAT_SUPER,
    SIFT_COL_FORMAT_TAGS, SIFT_COL_FORMAT_WIDE, SIFT_COLD_SCOPE, SIFT_COLK_GROUP, SIFT_COLK_SCALAR,
    SIFT_ESET_ROWS, SIFT_PAGG_SCOPE_DIM_ROWS, SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN, SiftColFillC,
    SiftColSBRefC, VersUnitC, sift_r3_fill_batch, sift_r3_first_unit_cb, sift_r3_mcxt_switch,
    sift_r3_si_init, sift_r3_sw_write, sift_sw_tell,
};
use crate::f1::common::align8_u64;
use crate::f1::common::corrupt_err;
use crate::f1::common::err_from_buf;
use crate::f1::common::status_from_u32;
use crate::f1::core::SIFT_PAGEMASK_WORDS;
use crate::f1::core::SiftCZoneC;
use crate::f1::core::SiftColBatchC;
use crate::f1::core::batch_copy::sift_cbatch_kinds_exact;
use crate::f1::core::batch_dead::{sift_cfound_done, sift_cfound_view};
use crate::f1::core::bit_test;
use crate::f1::core::enc::{sift_cbatch_str_inline, sift_rs_cunit_encode};
use crate::f1::core::f1_limit;
use crate::f1::core::spool::{SiftEntC, SiftEntSetC, sift_rs_eset_grow};
use crate::f1::pagg::types::{SiftCLeafAggC, SiftCPaggSpecC};
use crate::f1::seg_write::add::{segw_add_preagg, segw_add_vers};
pub(crate) use crate::f1::seg_write::finish::{segw_mirror, segw_write_mirrored};

pub(crate) const PAGG_ECUBE_MINOR: u8 = 4;
pub(crate) const CDICT_LOOKUP_MIN: i64 = 1024;
pub(crate) const CDICT_CODES_PCT: i32 = 75;
pub(crate) const LST_MIN_UNITS: i64 = 64;

#[unsafe(no_mangle)]
pub static sift_col_table_lookup: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_col_table_key_table: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(true);

#[inline]
pub(crate) const fn tid_code(key: u64) -> u64 {
    ((key >> 16) << 9) | (key & 0xFFFF)
}

#[inline]
pub(crate) unsafe fn eset_add(s: &mut SiftEntSetC, key: i64, code: u64) {
    if s.n == s.cap {
        // SAFETY: switches into `s.cxt`, grows `s`, restores context.
        unsafe {
            let old = sift_r3_mcxt_switch(s.cxt);
            sift_rs_eset_grow(s);
            sift_r3_mcxt_switch(old);
        }
    }
    // SAFETY: `s.n < s.cap` after grow.
    unsafe {
        *s.buf.add(s.n as usize) = SiftEntC { key, code };
    }
    s.n += 1;
    s.total += 1;
}

pub(crate) unsafe fn segw_sw_pad8(sw: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sw` is valid.
    let pos = unsafe { sift_sw_tell(sw) };
    let pad = (align8_u64(pos) - pos) as usize;
    if pad > 0 {
        let zeros = [0u8; 8];
        crate::guard::host_try(|eb| {
            // SAFETY: writes `pad <= 7` zero bytes to `sw`.
            unsafe { sift_r3_sw_write(sw, zeros.as_ptr().cast(), pad, eb) }
        })?;
    }
    Ok(())
}

pub(crate) unsafe fn segw_set_rows(w: &ColSegWriter) -> u32 {
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols }.max(1) as usize;
    let denom = ncols * 2 * size_of::<SiftEntC>();
    (w.tracker.budget / 4 / denom).clamp(128, SIFT_ESET_ROWS) as u32
}

pub(crate) unsafe fn segw_blob_mem(w: &ColSegWriter) -> usize {
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols }.max(1) as usize;
    (w.tracker.budget / 4 / ncols).max(SIFT_BLOB_MIN)
}

pub(crate) fn col_write_minor(s: &SiftColSchema, setting: u8, kinds_exact: bool) -> u8 {
    let mut minor = setting;
    if minor >= SIFT_COL_FORMAT_KINDS {
        minor = if s.kinds && kinds_exact {
            SIFT_COL_FORMAT_KINDS
        } else {
            SIFT_COL_FORMAT_TAGS
        };
    }
    if s.wide {
        minor = minor.max(SIFT_COL_FORMAT_WIDE);
    }
    if s.contain {
        minor = minor.max(SIFT_COL_FORMAT_CONTAIN);
    }
    if s.connected {
        minor = minor.max(SIFT_COL_FORMAT_CONN);
    }
    if s.scoped {
        minor = minor.max(SIFT_COL_FORMAT_SCOPE);
    }
    if s.coded {
        minor = minor.max(SIFT_COL_FORMAT_SCOPEKEY);
    }
    minor
}

pub(crate) unsafe fn segw_elem_point(w: &ColSegWriter, c: usize) -> bool {
    // SAFETY: `w.schema` is valid and `c < ncols`.
    let s = unsafe { &*w.schema };
    // SAFETY: pointers and bounds validated by segment writer invariants.
    let d = unsafe { &*s.cols.add(c) };
    if w.setting < SIFT_COL_FORMAT_PRESENCE
        || w.pagg.absent[c]
        || d.parent < 0
        || d.kind != SIFT_COLK_SCALAR
        || !(d.store == SIFT_COLS_STR
            || d.col_type == SIFT_COLT_INT2
            || d.col_type == SIFT_COLT_INT4
            || d.col_type == SIFT_COLT_INT8)
    {
        return false;
    }
    // SAFETY: `d.parent < ncols`.
    let p = unsafe { &*s.cols.add(d.parent as usize) };
    if p.kind != SIFT_COLK_GROUP {
        return false;
    }
    // SAFETY: `p.path` and `d.path` are NUL-terminated C strings.
    let ppath = unsafe { cstr_bytes(p.path) };
    // SAFETY: pointers and bounds validated by segment writer invariants.
    let dpath = unsafe { cstr_bytes(d.path) };
    !ppath.windows(2).any(|w| w == b".*") && !dpath.windows(4).any(|w| w == b"#key")
}

pub(crate) unsafe fn segw_gorder_grouped(w: &ColSegWriter, c: usize) -> bool {
    // SAFETY: `w.schema` is valid and `c < ncols`.
    let def = unsafe { (*w.schema).cols.add(c) };
    w.pagg.gorder_group > 0
        // SAFETY: pointers and bounds validated by segment writer invariants.
        && !unsafe { sift_cgord_leaf_text(def) }
        && (!w.pagg.gorder_group_auto
            || (w.setting >= SIFT_COL_FORMAT_PRESENCE
                // SAFETY: pointers and bounds validated by segment writer invariants.
                && unsafe { sift_cgord_leaf_ok(w.schema, def) }
                && (!w.pagg.gorder_listed || w.pagg.gorder_only[c] || w.pagg.gorder_with[c])))
}

pub(crate) unsafe fn segw_gorder_plain(w: &ColSegWriter, c: usize) -> bool {
    // SAFETY: `w.schema` is valid and `c < ncols`.
    w.pagg.gorder_group == 0
        || w.pagg.gorder_group_auto
        // SAFETY: pointers and bounds validated by segment writer invariants.
        || unsafe { sift_cgord_leaf_text((*w.schema).cols.add(c)) }
}

unsafe fn acc_new(w: &ColSegWriter, want: &[bool]) -> Result<*mut SetAcc, SiftError> {
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let mut acc: *mut SetAcc = ptr::null_mut();
    for (c, &wanted) in want.iter().enumerate().take(ncols) {
        if !wanted {
            continue;
        }
        if acc.is_null() {
            // SAFETY: allocates array in `w.mcxt`.
            acc = unsafe {
                host_alloc(
                    w.mcxt,
                    ncols * size_of::<SetAcc>(),
                    align_of::<SetAcc>(),
                    true,
                )
            }
            .cast();
        }
        // SAFETY: `c < ncols`.
        let slot = unsafe { &mut *acc.add(c) };
        crate::guard::host_try(|eb| {
            // SAFETY: initializes StringInfo in `w.mcxt`.
            unsafe { sift_r3_si_init(w.mcxt, &mut slot.blobs, eb) }
        })?;
        // SAFETY: allocates offset table in `w.mcxt`.
        slot.off = unsafe {
            host_alloc(
                w.mcxt,
                ((w.capsb as usize) + 1) * size_of::<u64>(),
                size_of::<u64>(),
                true,
            )
        }
        .cast();
    }
    Ok(acc)
}

unsafe fn map_dicts(w: &mut ColSegWriter, b: &SiftColBatchC) -> Result<(), SiftError> {
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let mut eb = SiftErrBuf::zeroed();
    for c in 0..ncols {
        // SAFETY: `w.dict`, `w.inl`, `b.dict` cover `ncols`.
        let seg_d = unsafe { *w.dict.add(c) };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        if seg_d.is_null() || unsafe { *w.inl.add(c) } {
            continue;
        }
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let bd = unsafe { &**b.dict.add(c) };
        let need = (bd.n as usize).max(1) * size_of::<u32>();
        // SAFETY: allocates or reallocates `w.dictmap[c]` in `w.mcxt`.
        let dm = unsafe {
            let cur = *w.dictmap.add(c);
            let p: *mut u32 = if cur.is_null() {
                host_alloc(w.mcxt, need, size_of::<u32>(), false).cast()
            } else {
                host_realloc(cur.cast(), need).cast()
            };
            *w.dictmap.add(c) = p;
            p
        };
        for i in 0..(bd.n as usize) {
            // SAFETY: `bd.off` has `bd.n + 1` entries and `bd.bytes` covers them.
            let (o0, o1) = unsafe { (*bd.off.add(i), *bd.off.add(i + 1)) };
            // SAFETY: pointers and bounds validated by segment writer invariants.
            let sptr = unsafe { bd.bytes.add(o0 as usize) };
            // SAFETY: pointers and bounds validated by segment writer invariants.
            let code = unsafe { sift_rs_cdict_intern(seg_d, sptr.cast(), o1 - o0, &mut eb) };
            if code == u32::MAX {
                return Err(err_from_buf(status_from_u32(eb.status), &eb));
            }
            // SAFETY: `i < bd.n`.
            unsafe { *dm.add(i) = code };
        }
    }
    Ok(())
}

unsafe fn count_rows(w: &mut ColSegWriter, b: &SiftColBatchC) {
    if w.cnt.is_null() {
        return;
    }
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    for c in 0..ncols {
        if !w.pagg.count[c] {
            continue;
        }
        // SAFETY: `c < ncols`.
        let a = unsafe { &mut *w.cnt.add(c) };
        if a.bad {
            continue;
        }
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let v = unsafe { &*b.col.add(c) };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let dptr = unsafe { *w.dict.add(c) };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let is_inl = unsafe { *w.inl.add(c) };
        if dptr.is_null() || is_inl || !v.ovf.is_null() || v.n != b.nrows {
            a.bad = true;
            continue;
        }
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let n = unsafe { (*dptr).n };
        if a.cap < n {
            let cap = n.max(2 * a.cap);
            // SAFETY: grows row count array in `w.dcxt` and zeroes new tail.
            unsafe {
                a.rows = if a.rows.is_null() {
                    host_alloc(w.dcxt, (cap as usize) * size_of::<u32>(), 4, false).cast()
                } else {
                    host_realloc(a.rows.cast(), (cap as usize) * size_of::<u32>()).cast()
                };
                ptr::write_bytes(a.rows.add(a.cap as usize), 0, (cap - a.cap) as usize);
            }
            a.cap = cap;
        }
        // SAFETY: `w.dictmap[c]` is valid for non-inline STR leaf.
        let dmap = unsafe { *w.dictmap.add(c) };
        for i in 0..v.n {
            // SAFETY: `v.nulls` and `v.key` cover `v.n`.
            if !unsafe { bit_test(v.nulls, i) } {
                // SAFETY: pointers and bounds validated by segment writer invariants.
                let code = unsafe { *dmap.add((*v.key.add(i as usize)) as usize) } as usize;
                // SAFETY: `code < n <= a.cap`.
                unsafe { *a.rows.add(code) += 1 };
            }
        }
    }
}

unsafe fn colw_add_inner(w: &mut ColSegWriter, b: &SiftColBatchC) -> Result<(), SiftError> {
    // SAFETY: `w.schema` is valid.
    let s = unsafe { &*w.schema };
    let ncols = s.ncols as usize;

    // SAFETY: `sift_cbatch_kinds_exact` is a Rust FFI helper.
    if !unsafe { sift_cbatch_kinds_exact(b) } {
        if (w.format >= SIFT_COL_FORMAT_MINMAX
            && !(w.format == SIFT_COL_FORMAT_CALENDAR && !s.kinds))
            || !w.set.is_null()
            || !w.run.is_null()
            || !w.hll.is_null()
        {
            let f = if !w.run.is_null() {
                SIFT_COL_FORMAT_RUNS
            } else if !w.set.is_null() {
                SIFT_COL_FORMAT_SETS
            } else {
                w.format
            };
            return Err(corrupt_err(format!(
                "sift_col: a unit without its kinds in a segment of column format {f}"
            )));
        }
        w.inexact = true;
        if w.format != SIFT_COL_FORMAT_CALENDAR || s.kinds {
            w.format = col_write_minor(s, w.format.min(SIFT_COL_FORMAT_TAGS), false);
        }
    }
    if w.first_fn.is_some() && w.nsb == 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: invokes user callback under `SIFT_HOST_TRY`.
            unsafe { sift_r3_first_unit_cb(w.first_fn, w.first_arg, b, eb) }
        })?;
    }
    if w.nsb > 0 {
        // SAFETY: `w.nsb - 1 < w.capsb`.
        let prev_id = unsafe { (*w.sbdir.add((w.nsb - 1) as usize)).id };
        if b.sb <= prev_id {
            return Err(corrupt_err(format!(
                "sift_col: superblock {} added after {}",
                b.sb, prev_id
            )));
        }
    }
    if w.nsb == w.capsb {
        let old_cap = w.capsb as usize;
        w.capsb *= 2;
        let cap = w.capsb as usize;
        // SAFETY: reallocates per-unit arrays inside `w.mcxt`.
        unsafe {
            w.zones = host_realloc(w.zones.cast(), cap * ncols * size_of::<SiftCZoneC>()).cast();
            w.lagg = host_realloc(w.lagg.cast(), cap * ncols * size_of::<SiftCLeafAggC>()).cast();
            w.cubeoff = host_realloc(w.cubeoff.cast(), (cap + 1) * size_of::<u64>()).cast();
            w.ecubeoff = host_realloc(w.ecubeoff.cast(), (cap + 1) * size_of::<u64>()).cast();
            w.xcubeoff = host_realloc(w.xcubeoff.cast(), (cap + 1) * size_of::<u64>()).cast();
            w.xecubeoff = host_realloc(w.xecubeoff.cast(), (cap + 1) * size_of::<u64>()).cast();
            grow_blob_off_arrays(w.set, ncols, cap);
            grow_blob_off_arrays(w.run, ncols, cap);
            grow_blob_off_arrays(w.hll, ncols, cap);
            w.pmask =
                host_realloc(w.pmask.cast(), cap * SIFT_PAGEMASK_WORDS * size_of::<u64>()).cast();
            w.sbdir = host_realloc(w.sbdir.cast(), cap * size_of::<SiftColSBRefC>()).cast();
            w.vunit = host_realloc(w.vunit.cast(), cap * size_of::<VersUnitC>()).cast();
            ptr::write_bytes(w.vunit.add(old_cap), 0, cap - old_cap);
        }
    }

    let dict_max = f1_limit(c"dict_bytes", SIFT_COL_DICT_MAX_BYTES).max(0) as usize;
    for c in 0..ncols {
        // SAFETY: `w.dict` and `w.inl` have `ncols` entries.
        let dptr = unsafe { *w.dict.add(c) };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let inl =
            !dptr.is_null() && unsafe { sift_cbatch_str_inline(b, c as c_int, dptr, dict_max) };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        unsafe { *w.inl.add(c) = inl };
    }
    // SAFETY: interns dictionaries and updates counts.
    unsafe {
        map_dicts(w, b)?;
        count_rows(w, b);
        si_reset((&mut w.buf as *mut StringInfoDataC).cast());
    }
    let mut start = 0usize;
    crate::guard::host_try(|eb| {
        // SAFETY: encodes unit into `w.buf` and writes zones into `w.zones[nsb * ncols..]`.
        unsafe {
            sift_rs_cunit_encode(
                b,
                w.dictmap,
                w.inl,
                w.pol,
                w.format >= SIFT_COL_FORMAT_TAGS,
                w.keyed && w.setting >= SIFT_COL_FORMAT_PRESENCE,
                w.pagg.absent.as_ptr(),
                (&mut w.buf as *mut StringInfoDataC).cast(),
                &mut start,
                w.zones.add((w.nsb as usize) * ncols),
                eb,
            )
        }
    })?;

    let unit_len = (w.buf.len as usize) - start;
    // SAFETY: accumulates pre-aggregates, points, sets, runs, hll, ktab, key groups.
    unsafe { segw_add_preagg(w, b, unit_len) }?;

    // SAFETY: copies pagemask / key-cut block span from unit header into `w.pmask`.
    unsafe {
        let pm_dst = w.pmask.add((w.nsb as usize) * SIFT_PAGEMASK_WORDS);
        let head_src = w.buf.data.cast::<u8>().add(start + 4 * size_of::<u32>());
        if b.keyed {
            ptr::write_bytes(pm_dst, 0, SIFT_PAGEMASK_WORDS);
            ptr::copy_nonoverlapping(head_src, pm_dst.cast::<u8>(), 2 * size_of::<u32>());
        } else {
            ptr::copy_nonoverlapping(
                head_src,
                pm_dst.cast::<u8>(),
                SIFT_PAGEMASK_WORDS * size_of::<u64>(),
            );
        }
        segw_add_vers(w, b);
        segw_sw_pad8(w.sw)?;
    }
    // SAFETY: writes encoded unit bytes to stream.
    let off = unsafe { sift_sw_tell(w.sw) };
    crate::guard::host_try(|eb| {
        // SAFETY: pointers and bounds validated by segment writer invariants.
        unsafe {
            sift_r3_sw_write(
                w.sw,
                w.buf.data.cast::<u8>().add(start).cast(),
                unit_len,
                eb,
            )
        }
    })?;
    // SAFETY: `w.nsb < w.capsb`.
    unsafe {
        *w.sbdir.add(w.nsb as usize) = SiftColSBRefC {
            id: b.sb,
            nrows: b.nrows,
            off,
            rank_base: w.rows,
            len: unit_len as u32,
            pad: 0,
        };
    }
    if w.nsb == 0 {
        w.sb_lo = b.sb;
    }
    w.sb_hi = b.sb;
    w.nsb += 1;
    w.rows += u64::from(b.nrows);
    Ok(())
}

/// FFI entrypoint for `sift_colw_set_preagg`.
///
/// # Safety
/// `w`, `spec`, and `err` must be valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colw_set_preagg(
    w: *mut ColSegWriter,
    spec: *const SiftCPaggSpecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller guarantees valid `w` and `spec`.
        let w = unsafe { &mut *w };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let spec = unsafe { &*spec };
        // SAFETY: `w.schema` is valid.
        let s = unsafe { &*w.schema };
        let ncols = s.ncols as usize;

        w.pagg = *spec;
        w.excepts = w.setting >= SIFT_COL_FORMAT_PRESENCE && !spec.table;
        w.pagg.minmax = spec.minmax && spec.ndims > 0 && w.setting >= SIFT_COL_FORMAT_MINMAX;
        if w.pagg.minmax {
            w.format = SIFT_COL_FORMAT_MINMAX;
        } else if w.format == SIFT_COL_FORMAT_CALENDAR {
            w.format = col_write_minor(s, w.setting, true);
        }
        w.pagg.ndims = 0;
        for d in 0..(spec.ndims as usize) {
            if spec.dim[d].cal && w.setting < SIFT_COL_FORMAT_CALENDAR {
                continue;
            }
            w.pagg.dim[w.pagg.ndims as usize] = spec.dim[d];
            w.pagg.ndims += 1;
            if spec.dim[d].cal {
                w.format = w.format.max(SIFT_COL_FORMAT_CALENDAR);
            }
        }
        if w.pagg.nrollups > 0 && w.pagg.rollup[0].list < 0 {
            if w.setting >= SIFT_COL_FORMAT_ROWS {
                w.format = SIFT_COL_FORMAT_ROWS;
            } else {
                w.pagg.nrollups -= 1;
                for i in 0..(w.pagg.nrollups as usize) {
                    w.pagg.rollup[i] = w.pagg.rollup[i + 1];
                }
            }
        }
        w.pagg.measlen = w.setting >= SIFT_COL_FORMAT_PRESENCE;
        if w.setting < SIFT_COL_FORMAT_PRESENCE {
            w.pagg.pres = [false; 128];
        }
        if w.setting >= SIFT_COL_FORMAT_SETS && w.set.is_null() {
            let mut want = [false; 128];
            for (c, slot) in want.iter_mut().enumerate().take(ncols) {
                *slot = spec.set[c] || w.pagg.pres[c];
            }
            // SAFETY: allocates `SetAcc` array in `w.mcxt`.
            w.set = unsafe { acc_new(w, &want) }?;
        }
        let fan_max = f1_limit(c"super_fan_max", SIFT_SUPER_MAX_FAN as i64) as u16;
        w.pagg.super_fan = if u32::from(spec.super_fan) >= SIFT_SUPER_MIN_FAN
            && w.setting >= SIFT_COL_FORMAT_SUPER
        {
            spec.super_fan.min(fan_max)
        } else {
            0
        };
        if w.pagg.super_fan != 0 {
            w.format = SIFT_COL_FORMAT_SUPER;
        }
        if w.setting >= SIFT_COL_FORMAT_RUNS && w.run.is_null() {
            // SAFETY: allocates `SetAcc` array in `w.mcxt`.
            w.run = unsafe { acc_new(w, &spec.run) }?;
        }
        if w.setting >= SIFT_COL_FORMAT_PRESENCE && w.hll.is_null() {
            // SAFETY: allocates `SetAcc` array in `w.mcxt`.
            w.hll = unsafe { acc_new(w, &spec.hll) }?;
        }
        if w.setting >= SIFT_COL_FORMAT_PRESENCE && w.kt.is_null() && spec.key_table {
            // SAFETY: `sift_ktab_begin` is a Rust FFI helper.
            w.kt = unsafe { sift_ktab_begin(w.schema, spec.set.as_ptr(), w.mcxt) };
        }
        if w.setting >= SIFT_COL_FORMAT_PRESENCE && w.cnt.is_null() {
            for c in 0..ncols {
                if spec.count[c] {
                    if w.cnt.is_null() {
                        // SAFETY: allocates `CountAcc` array in `w.mcxt`.
                        w.cnt = unsafe {
                            host_alloc(
                                w.mcxt,
                                ncols * size_of::<CountAcc>(),
                                align_of::<CountAcc>(),
                                true,
                            )
                        }
                        .cast();
                    }
                    break;
                }
            }
        }
        if w.setting >= SIFT_COL_FORMAT_DICTIDX && w.pt.is_null() {
            for c in 0..ncols {
                // SAFETY: `w` is valid.
                let want = !spec.lean && (spec.point_tid[c] || unsafe { segw_elem_point(w, c) });
                let ord = spec.gorder[c] && !spec.unordered;
                if want || ord {
                    if w.pt.is_null() {
                        // SAFETY: allocates `PointAcc` array in `w.mcxt`.
                        w.pt = unsafe {
                            host_alloc(
                                w.mcxt,
                                ncols * size_of::<PointAcc>(),
                                align_of::<PointAcc>(),
                                true,
                            )
                        }
                        .cast();
                    }
                    // SAFETY: `c < ncols`.
                    let pa = unsafe { &mut *w.pt.add(c) };
                    pa.want = want;
                    pa.ord = ord && w.setting >= SIFT_COL_FORMAT_PRESENCE;
                    pa.tids = want
                        && spec.point_tid[c]
                        && w.setting >= SIFT_COL_FORMAT_PRESENCE
                        && !w.keyed;
                }
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_colw_set_keyed`.
///
/// # Safety
/// `w`, `cut` (for `ncut` elements), and `err` must be valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colw_set_keyed(
    w: *mut ColSegWriter,
    aim_rows: u32,
    cut: *const c_int,
    ncut: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller guarantees valid `w`.
        let w = unsafe { &mut *w };
        if w.nsb != 0 {
            return Err(corrupt_err(
                "sift_col: a segment is keyed before its first unit",
            ));
        }
        let ncut_u = ncut.max(0) as usize;
        let keycol = if ncut_u > 0 {
            // SAFETY: `cut` has `ncut` entries.
            unsafe { *cut }
        } else {
            -1
        };
        w.keyed = true;
        w.aim_rows = aim_rows;
        w.keycol = keycol;
        w.ncut = ncut_u;
        for i in 0..ncut_u {
            // SAFETY: `i < ncut`.
            w.cut[i] = unsafe { *cut.add(i) };
        }
        // SAFETY: `w.schema` is valid.
        let ncols = unsafe { (*w.schema).ncols as usize };
        if !w.pt.is_null() {
            for c in 0..ncols {
                // SAFETY: `c < ncols`.
                unsafe { (*w.pt.add(c)).tids = false };
            }
        }
        if keycol >= 0
            // SAFETY: pointers and bounds validated by segment writer invariants.
            && (unsafe { (*(*w.schema).cols.add(keycol as usize)).flags } & SIFT_COLD_SCOPE) != 0
        {
            w.pagg.dim_rows = SIFT_PAGG_SCOPE_DIM_ROWS;
            if !w.pt.is_null() {
                for c in 0..ncols {
                    // SAFETY: `c < ncols`.
                    unsafe {
                        let pa = &mut *w.pt.add(c);
                        pa.want = false;
                        pa.ord = false;
                    }
                }
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_colw_set_arrival`.
///
/// # Safety
/// `w` and `err` must be valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colw_set_arrival(
    w: *mut ColSegWriter,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller guarantees valid `w`.
        let w = unsafe { &mut *w };
        if !w.keyed || w.nsb != 0 {
            return Err(corrupt_err(
                "sift_col: the order of the units is set after the cut and before the first unit",
            ));
        }
        w.arrival = true;
        Ok(())
    })
}

/// FFI entrypoint for `sift_colw_set_fill`.
///
/// # Safety
/// `w`, `fill` (if non-null), and `err` must be valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colw_set_fill(
    w: *mut ColSegWriter,
    fill: *mut SiftColFillC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller guarantees valid `w`.
        let w = unsafe { &mut *w };
        // SAFETY: `w.schema` is valid.
        let scoped = unsafe { (*w.schema).scoped };
        if !fill.is_null() && w.found.is_null() && !scoped {
            return Err(corrupt_err(
                "sift_col: a fill for a segment without connection flags or scopes",
            ));
        }
        w.fill = fill;
        Ok(())
    })
}

/// FFI entrypoint for `sift_colw_add`.
///
/// # Safety
/// `w`, `b`, and `err` must be valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colw_add(
    w: *mut ColSegWriter,
    b: *const SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller guarantees valid `w` and `b`.
        let w = unsafe { &mut *w };
        // SAFETY: switches into `w.mcxt`, always restored before returning.
        let old = unsafe { sift_r3_mcxt_switch(w.mcxt) };
        let res = if w.fill.is_null() || w.found.is_null() {
            // SAFETY: `b` is valid.
            unsafe { colw_add_inner(w, &*b) }
        } else {
            // SAFETY: wraps batch in found view, invokes fill callback, adds unit, releases view.
            let view = unsafe { sift_cfound_view(w.found, b) };
            // SAFETY: pointers and bounds validated by segment writer invariants.
            let fill_res =
                crate::guard::host_try(|eb| unsafe { sift_r3_fill_batch(w.fill, view, eb) });
            // SAFETY: pointers and bounds validated by segment writer invariants.
            let add_res = fill_res.and_then(|()| unsafe { colw_add_inner(w, &*view) });
            // SAFETY: pointers and bounds validated by segment writer invariants.
            unsafe { sift_cfound_done(w.found) };
            add_res
        };
        // SAFETY: restores previous MemoryContext.
        unsafe { sift_r3_mcxt_switch(old) };
        res
    })
}

pub(super) unsafe fn init_si_array(
    cx: *mut sift_abi::HostMemCtx,
    sis: &mut [StringInfoDataC],
) -> Result<(), SiftError> {
    for si in sis {
        crate::guard::host_try(|eb| {
            // SAFETY: initializes `StringInfoDataC` in `cx`.
            unsafe { sift_r3_si_init(cx, si, eb) }
        })?;
    }
    Ok(())
}

unsafe fn grow_blob_off_arrays(arr: *mut SetAcc, ncols: usize, cap: usize) {
    if arr.is_null() {
        return;
    }
    // SAFETY: reallocates non-null per-leaf offset arrays to `cap + 1`.
    unsafe {
        for c in 0..ncols {
            let slot = &mut (*arr.add(c)).off;
            if !slot.is_null() {
                *slot = host_realloc((*slot).cast(), (cap + 1) * size_of::<u64>()).cast();
            }
        }
    }
}
