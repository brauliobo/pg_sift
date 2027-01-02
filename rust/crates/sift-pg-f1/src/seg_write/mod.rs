pub mod add;
pub mod begin;
pub mod dict;
pub mod finish;
pub mod groups;
pub mod points;
pub mod summary;
pub mod types;
use crate::abi::bm::{
    SIFT_BLOB_MIN, SIFT_COL_DICT_MAX_BYTES, SIFT_COL_FORMAT_CALENDAR, SIFT_COL_FORMAT_CONN, SIFT_COL_FORMAT_CONTAIN,
    SIFT_COL_FORMAT_DICTIDX, SIFT_COL_FORMAT_KINDS, SIFT_COL_FORMAT_MINMAX, SIFT_COL_FORMAT_PRESENCE,
    SIFT_COL_FORMAT_ROWS, SIFT_COL_FORMAT_RUNS, SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_SCOPEKEY, SIFT_COL_FORMAT_SETS,
    SIFT_COL_FORMAT_SUPER, SIFT_COL_FORMAT_TAGS, SIFT_COL_FORMAT_WIDE, SIFT_COLD_SCOPE, SIFT_COLK_GROUP,
    SIFT_COLK_SCALAR, SIFT_ESET_ROWS, SIFT_PAGG_SCOPE_DIM_ROWS, SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN, SiftColFillC,
    SiftColSBRefC, sift_r3_si_init, sift_r3_sw_write,
};
use crate::common::{align8_u64, corrupt_err, err_from_buf, status_from_u32, zero_si};
use crate::core::batch_copy::sift_cbatch_kinds_exact;
use crate::core::enc::{sift_cbatch_str_inline, sift_rs_cunit_encode};
use crate::core::f1_limit;
use crate::core::order_bound::{OrderCtxC, SiftBoundC, sift_colk_batch_bound};
use crate::core::spool::SiftEntC;
use crate::core::{SIFT_PAGEMASK_WORDS, SiftColBatchC};
use crate::pagg::types::SiftCPaggSpecC;
pub(crate) use crate::seg::prune::PAGG_ECUBE_MINOR;
use crate::seg_write::add::{segw_add_preagg, segw_add_vers};
pub(crate) use crate::seg_write::finish::{segw_mirror, segw_write_mirrored};
use crate::seg_write::types::sift_colw_bytes;
use crate::table::col::api::{SIFT_COLS_STR, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SiftColSchema};
use crate::table::col::dict::sift_rs_cdict_intern;
use crate::table::col::gorder::StringInfoDataC;
use crate::table::col::gorder::meta::{sift_cgord_leaf_ok, sift_cgord_leaf_text};
use crate::table::col::ktab::sift_ktab_begin;
use crate::table::host_helpers::si_reset;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub use types::ColSegWriter;
pub(crate) use types::{CountAcc, MirrorPiece, MirrorPrio, OrdBlock, PointAcc, SetAcc};
pub(crate) const CDICT_LOOKUP_MIN: i64 = 1024;
pub(crate) use crate::keycols::gorder_point::CDICT_CODES_PCT;
pub(crate) const LST_MIN_UNITS: i64 = 64;
#[unsafe(no_mangle)]
pub static sift_col_table_lookup: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_col_table_key_table: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
#[inline]
pub(crate) const fn tid_code(key: u64) -> u64 {
    ((key >> 16) << 9) | (key & 0xFFFF)
}
pub(crate) fn segw_sw_pad8(sw: &mut CStreamWriter) -> Result<(), SiftError> {
    let pad = (align8_u64(sw.pos) - sw.pos) as usize;
    if pad > 0 {
        let zeros = [0u8; 8];
        sift_r3_sw_write(sw, &zeros[..pad])?;
    }
    Ok(())
}
pub(crate) fn segw_set_rows(w: &ColSegWriter) -> u32 {
    let ncols = w.schema.ncols_raw().max(1) as usize;
    let denom = ncols * 2 * size_of::<SiftEntC>();
    (w.tracker.budget / 4 / denom).clamp(128, SIFT_ESET_ROWS as usize) as u32
}
pub(crate) fn segw_blob_mem(w: &ColSegWriter) -> usize {
    let ncols = w.schema.ncols_raw().max(1) as usize;
    (w.tracker.budget / 4 / ncols).max(SIFT_BLOB_MIN)
}
pub(crate) fn col_write_minor(s: &SiftColSchema, setting: u8, kinds_exact: bool) -> u8 {
    let mut minor = setting;
    if minor >= SIFT_COL_FORMAT_KINDS as u8 {
        minor = if s.kinds && kinds_exact { SIFT_COL_FORMAT_KINDS as u8 } else { SIFT_COL_FORMAT_TAGS as u8 };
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
pub(crate) fn segw_elem_point(w: &ColSegWriter, c: usize) -> bool {
    {
        let s = &w.schema;
        let scols = s.cols();
        let d = &scols[c];
        if w.setting < SIFT_COL_FORMAT_PRESENCE as u8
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
        let p = &scols[d.parent as usize];
        if p.kind != SIFT_COLK_GROUP {
            return false;
        }
        let (ppath, dpath) = (p.path_bytes(), d.path_bytes());
        !ppath.windows(2).any(|w| w == b".*") && !dpath.windows(4).any(|w| w == b"#key")
    }
}
pub(crate) fn segw_gorder_grouped(w: &ColSegWriter, c: usize) -> bool {
    let def = &w.schema.cols()[c];
    w.pagg.gorder_group > 0
        && !sift_cgord_leaf_text(def)
        && (!w.pagg.gorder_group_auto
            || (w.setting >= SIFT_COL_FORMAT_PRESENCE as u8
                && sift_cgord_leaf_ok(def)
                && (!w.pagg.gorder_listed || w.pagg.gorder_only[c] || w.pagg.gorder_with[c])))
}
pub(crate) fn segw_gorder_plain(w: &ColSegWriter, c: usize) -> bool {
    w.pagg.gorder_group == 0 || w.pagg.gorder_group_auto || sift_cgord_leaf_text(&w.schema.cols()[c])
}
fn acc_new(w: &ColSegWriter, want: &[bool]) -> Result<Vec<SetAcc>, SiftError> {
    unsafe {
        let ncols = w.schema.ncols();
        if !want.iter().take(ncols).any(|&wanted| wanted) {
            return Ok(Vec::new());
        }
        let mut acc: Vec<SetAcc> =
            (0..ncols).map(|_| SetAcc { blobs: zero_si(), off: Default::default(), any: false, kinds: 0 }).collect();
        for (slot, _) in acc.iter_mut().zip(want).filter(|(_, wanted)| **wanted) {
            sift_r3_si_init(w.mcxt.as_ref(), &mut slot.blobs)?;
            slot.off.grow(w.mcxt.as_ref(), w.sbdir.len() + 1)?;
        }
        Ok(acc)
    }
}
fn map_dicts(w: &mut ColSegWriter, b: &SiftColBatchC) -> Result<(), SiftError> {
    unsafe {
        let ncols = w.schema.ncols();
        let inl = w.inl.as_slice();
        let bdicts = opt_slice(b.dict, ncols);
        let dictmaps = w.dictmap.as_mut_slice();
        let mut eb = SiftErrBuf::default();
        for (c, &seg_d) in w.dict.as_slice().iter().enumerate() {
            let Some(seg_d) = seg_d else { continue };
            if inl[c] {
                continue;
            }
            let bd = &*bdicts[c];
            let bn = bd.n as usize;
            dictmaps[c].grow(w.mcxt.as_ref(), bn.max(1))?;
            let offs = opt_slice(bd.off, bn + 1);
            let bd_bytes = opt_slice(bd.bytes, bd.nbytes);
            let dm = &mut dictmaps[c][..bn];
            for i in 0..bn {
                let (o0, o1) = (offs[i], offs[i + 1]);
                let code =
                    sift_rs_cdict_intern(seg_d.as_ptr(), bd_bytes[o0 as usize..].as_ptr().cast(), o1 - o0, &mut eb);
                if code == u32::MAX {
                    return Err(err_from_buf(status_from_u32(eb.status), &eb));
                }
                dm[i] = code;
            }
        }
        Ok(())
    }
}
fn count_rows(w: &mut ColSegWriter, b: &SiftColBatchC) -> Result<(), SiftError> {
    unsafe {
        if w.cnt.is_empty() {
            return Ok(());
        }
        let ncols = w.schema.ncols();
        let bcols = opt_slice(b.col, ncols);
        let dicts = w.dict.as_slice();
        let inl = w.inl.as_slice();
        let dictmaps = w.dictmap.as_slice();
        for (c, a) in w.cnt.as_mut_slice().iter_mut().enumerate() {
            if !w.pagg.count[c] || a.bad {
                continue;
            }
            let (v, dptr, is_inl) = (&bcols[c], dicts[c], inl[c]);
            let Some(dptr) = dptr else {
                a.bad = true;
                continue;
            };
            if is_inl || !v.ovf.is_absent() || v.n != b.nrows {
                a.bad = true;
                continue;
            }
            let n = dptr.as_ref().n;
            if a.rows.len() < n as usize {
                a.rows.grow(w.dcxt.as_ref(), (n as usize).max(2 * a.rows.len()))?;
            }
            let dmap = &dictmaps[c];
            let vkeys = opt_slice(v.key, v.n as usize);
            let rows = &mut a.rows;
            for (i, &vk) in vkeys.iter().enumerate() {
                if !v.nulls.get(i as u32) {
                    let code = dmap[vk as usize] as usize;
                    rows[code] += 1;
                }
            }
        }
        Ok(())
    }
}
fn grow_units(w: &mut ColSegWriter) -> Result<(), SiftError> {
    unsafe {
        let cap = (2 * w.sbdir.len()).max(64);
        let cx = w.mcxt.as_ref();
        w.zones.grow(cx, cap * w.schema.ncols())?;
        w.lagg.grow(cx, cap * w.schema.ncols())?;
        for off in [&mut w.cubeoff, &mut w.ecubeoff, &mut w.xcubeoff, &mut w.xecubeoff] {
            off.grow(cx, cap + 1)?;
        }
        for slot in w.set.iter_mut().chain(&mut w.run).chain(&mut w.hll) {
            if !slot.off.is_empty() {
                slot.off.grow(cx, cap + 1)?;
            }
        }
        w.pmask.grow(cx, cap * SIFT_PAGEMASK_WORDS)?;
        w.vunit.grow(cx, cap)?;
        w.sbdir.grow(cx, cap)?;
        Ok(())
    }
}
fn colw_add_inner(w: &mut ColSegWriter, b: &SiftColBatchC) -> Result<(), SiftError> {
    unsafe {
        let s = &w.schema;
        let ncols = s.ncols();
        if !sift_cbatch_kinds_exact(Some(b)) {
            if (w.format >= SIFT_COL_FORMAT_MINMAX && !(w.format == SIFT_COL_FORMAT_CALENDAR && !s.kinds))
                || !w.set.is_empty()
                || !w.run.is_empty()
                || !w.hll.is_empty()
            {
                let f = if !w.run.is_empty() {
                    SIFT_COL_FORMAT_RUNS
                } else if !w.set.is_empty() {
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
                w.format = col_write_minor(s, w.format.min(SIFT_COL_FORMAT_TAGS as u8), false);
            }
        }
        if w.keyed && w.nsb == 0 {
            let ctx = OrderCtxC { schema: &w.schema, leaf: w.cut.as_ptr(), nleaf: w.ncut as c_int };
            let mut first = SiftBoundC::new_zeroed();
            w.first_lo = sift_colk_batch_bound(&ctx, Some(b), false, Some(&mut first)).then_some(first);
        }
        if w.nsb > 0 {
            let prev_id = w.sbdir[(w.nsb - 1) as usize].id;
            if b.sb <= prev_id {
                return Err(corrupt_err(format!("sift_col: superblock {} added after {}", b.sb, prev_id)));
            }
        }
        if w.nsb as usize == w.sbdir.len() {
            grow_units(w)?;
        }
        let dict_max = f1_limit(c"dict_bytes", SIFT_COL_DICT_MAX_BYTES).max(0) as usize;
        let inl_sl = w.inl.as_mut_slice();
        for (c, &dptr) in w.dict.as_slice().iter().enumerate() {
            inl_sl[c] = dptr.is_some_and(|mut p| sift_cbatch_str_inline(Some(b), c as i32, Some(p.as_mut()), dict_max));
        }
        map_dicts(w, b)?;
        count_rows(w, b)?;
        si_reset((&raw mut w.buf).cast());
        let maps: Vec<_> =
            w.dictmap.iter().map(|m| m.data().map_or(ptr::null_mut(), |slice| slice.as_ptr().cast_mut())).collect();
        let policies = w.pol.map_or(ptr::null(), |p| p.cast().as_ptr());
        let start = sift_pg_base::guard::host_out(0usize, |output, eb| {
            sift_rs_cunit_encode(
                b,
                maps.as_ptr(),
                w.inl.as_ptr(),
                policies,
                w.format >= SIFT_COL_FORMAT_TAGS as u8,
                w.keyed && w.setting >= SIFT_COL_FORMAT_PRESENCE as u8,
                w.pagg.absent.as_ptr(),
                (&raw mut w.buf).cast(),
                output,
                w.zones[(w.nsb as usize) * ncols..].as_mut_ptr(),
                eb,
            )
        })?;
        let unit_len = (w.buf.len as usize) - start;
        segw_add_preagg(w, b, unit_len)?;
        let pm = &mut w.pmask[(w.nsb as usize) * SIFT_PAGEMASK_WORDS..][..SIFT_PAGEMASK_WORDS];
        let head_src = &opt_slice(w.buf.data.cast::<u8>(), w.buf.len as usize)[start + 4 * size_of::<u32>()..];
        if b.keyed {
            pm.fill(0);
            sift_pg_base::guard::copy_opt(head_src.as_ptr(), pm.as_mut_ptr().cast::<u8>(), 2 * size_of::<u32>());
        } else {
            sift_pg_base::guard::copy_opt(
                head_src.as_ptr(),
                pm.as_mut_ptr().cast::<u8>(),
                SIFT_PAGEMASK_WORDS * size_of::<u64>(),
            );
        }
        segw_add_vers(w, b)?;
        segw_sw_pad8(&mut *w.sw.as_ptr())?;
        let off = sift_colw_bytes(w);
        sift_r3_sw_write(
            &mut *w.sw.as_ptr(),
            &crate::guard::opt_slice(w.buf.data.cast::<u8>(), w.buf.len as usize)[start..start + unit_len],
        )?;
        w.sbdir[w.nsb as usize] =
            SiftColSBRefC { id: b.sb, nrows: b.nrows, off, rank_base: w.rows, len: unit_len as u32, pad: 0 };
        if w.nsb == 0 {
            w.sb_lo = b.sb;
        }
        w.sb_hi = b.sb;
        w.nsb += 1;
        w.rows += u64::from(b.nrows);
        Ok(())
    }
}
pub fn sift_rs_colw_set_preagg(w: &mut ColSegWriter, spec: &SiftCPaggSpecC) -> Result<(), SiftError> {
    unsafe {
        let s = &w.schema;
        let ncols = s.ncols();
        w.pagg = *spec;
        w.excepts = w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 && !spec.table;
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
        w.pagg.measlen = w.setting >= SIFT_COL_FORMAT_PRESENCE as u8;
        if w.setting < SIFT_COL_FORMAT_PRESENCE as u8 {
            w.pagg.pres = [false; 128];
        }
        if w.setting >= SIFT_COL_FORMAT_SETS && w.set.is_empty() {
            let mut want = [false; 128];
            for (c, slot) in want.iter_mut().enumerate().take(ncols) {
                *slot = spec.set[c] || w.pagg.pres[c];
            }
            w.set = acc_new(w, &want)?;
        }
        let fan_max = f1_limit(c"super_fan_max", SIFT_SUPER_MAX_FAN as i64) as u16;
        w.pagg.super_fan = if u32::from(spec.super_fan) >= SIFT_SUPER_MIN_FAN && w.setting >= SIFT_COL_FORMAT_SUPER {
            spec.super_fan.min(fan_max)
        } else {
            0
        };
        if w.pagg.super_fan != 0 {
            w.format = SIFT_COL_FORMAT_SUPER;
        }
        if w.setting >= SIFT_COL_FORMAT_RUNS && w.run.is_empty() {
            w.run = acc_new(w, &spec.run)?;
        }
        if w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 && w.hll.is_empty() {
            w.hll = acc_new(w, &spec.hll)?;
        }
        if w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 && w.kt.is_none() && spec.key_table {
            w.kt = sift_ktab_begin(&w.schema, &spec.set, w.mcxt.as_ref())?.map(ptr::NonNull::from);
        }
        if w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 && w.cnt.is_empty() && spec.count[..ncols].contains(&true) {
            w.cnt.resize_with(ncols, CountAcc::default);
        }
        if w.setting >= SIFT_COL_FORMAT_DICTIDX && w.pt.is_empty() {
            for c in 0..ncols {
                let want = !spec.lean && (spec.point_tid[c] || segw_elem_point(w, c));
                let ord = spec.gorder[c] && !spec.unordered;
                if want || ord {
                    if w.pt.is_empty() {
                        w.pt.resize_with(ncols, PointAcc::default);
                    }
                    let pa = &mut w.pt[c];
                    pa.want = want;
                    pa.ord = ord && w.setting >= SIFT_COL_FORMAT_PRESENCE as u8;
                    pa.tids = want && spec.point_tid[c] && w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 && !w.keyed;
                }
            }
        }
        Ok(())
    }
}
pub fn sift_rs_colw_set_keyed(w: &mut ColSegWriter, aim_rows: u32, cut: &[c_int]) -> Result<(), SiftError> {
    if w.nsb != 0 {
        return Err(corrupt_err("sift_col: a segment is keyed before its first unit"));
    }
    let keycol = cut.first().copied().unwrap_or(-1);
    w.keyed = true;
    w.aim_rows = aim_rows;
    w.keycol = keycol;
    w.ncut = cut.len();
    w.cut[..cut.len()].copy_from_slice(cut);
    for pa in w.pt.as_mut_slice() {
        pa.tids = false;
    }
    if keycol >= 0 && (w.schema.cols()[keycol as usize].flags & SIFT_COLD_SCOPE) != 0 {
        w.pagg.dim_rows = SIFT_PAGG_SCOPE_DIM_ROWS;
        for pa in w.pt.as_mut_slice() {
            pa.want = false;
            pa.ord = false;
        }
    }
    Ok(())
}
pub fn sift_rs_colw_set_arrival(w: &mut ColSegWriter) -> Result<(), SiftError> {
    if !w.keyed || w.nsb != 0 {
        return Err(corrupt_err("sift_col: the order of the units is set after the cut and before the first unit"));
    }
    w.arrival = true;
    Ok(())
}
pub fn sift_rs_colw_set_fill(w: &mut ColSegWriter, fill: Option<&mut SiftColFillC>) -> Result<(), SiftError> {
    let fill = fill.map(ptr::NonNull::from);
    let scoped = w.schema.scoped;
    if fill.is_some() && w.found.is_none() && !scoped {
        return Err(corrupt_err("sift_col: a fill for a segment without connection flags or scopes"));
    }
    w.fill = fill;
    Ok(())
}
pub fn sift_rs_colw_add(w: &mut ColSegWriter, b: &SiftColBatchC) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(w.mcxt.as_ptr());
        let Some(fill) = w.fill else { return colw_add_inner(w, b) };
        let Some(mut found) = w.found.take() else { return colw_add_inner(w, b) };
        let res = found.with_view(b, |view| {
            crate::leaf::pg::batch(&mut *fill.as_ptr().cast(), &mut *ptr::from_mut(view).cast())?;
            colw_add_inner(w, view)
        });
        w.found = Some(found);
        res
    }
}
pub(super) fn init_si_array(cx: &sift_abi::HostMemCtx, sis: &mut [StringInfoDataC]) -> Result<(), SiftError> {
    for si in sis {
        sift_r3_si_init(cx, si)?;
    }
    Ok(())
}
