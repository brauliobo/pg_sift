use super::types::WriterArray;
use crate::abi::F1SchemaView;
use crate::abi::bm::{
    SIFT_COL_MAX_COLS, SIFT_COLD_SCOPE, SIFT_PAGG_KEYGROUP_MINMAX_GROUPS, SIFT_PAGG_KEYGROUP_PERMILLE,
    SIFT_SUPER_KEY_ROWS, SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN, sift_r3_mcxt_current, sift_r3_si_init,
};
use crate::common::zero_si;
use crate::core::f1_limit;
use crate::pagg::build::sift_cpagg_cube;
use crate::pagg::read::sift_cpagg_decode;
use crate::pagg::super_leaf::sift_cpagg_super_cube;
use crate::pagg::types::{
    SIFT_CAL_DAY, SIFT_PAGG_CAL, SIFT_PAGG_CUBE_GROUPS, SIFT_PAGG_KEYGROUP_CAL_GROUPS, SIFT_PAGG_MAX_DIMS, SiftCHistC,
    SiftCPaggSpecC, sift_cdsets_build, sift_cdsets_leaves, sift_cdsets_ordinal,
};
use crate::seg_write::ColSegWriter;
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ};
use crate::table::col::gorder::StringInfoDataC;
use crate::table::col::runs::PaggColumn;
use crate::table::host_helpers::{host_free, si_append, si_pad, si_reset};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::zero::FromZeros;
const KG_ROWS_MIN: u32 = 1024;
#[inline]
pub(crate) const fn super_x(merged: usize, extra: usize, rollup: bool, sets: u32) -> u64 {
    (merged as u64) | ((extra as u64) << 32) | ((sets as u64) << 56) | (if rollup { 1u64 << 63 } else { 0 })
}
#[derive(Debug, Default)]
struct GroupColumn {
    leaf: usize,
    values: WriterArray<i64>,
    nulls: WriterArray<u64>,
    ovf: WriterArray<u64>,
    ready: bool,
    anynull: bool,
    anyovf: bool,
}
#[derive(Debug)]
pub(crate) struct KeyGroups {
    pub spec: SiftCPaggSpecC,
    pub calspec: SiftCPaggSpecC,
    columns: Vec<GroupColumn>,
    pub first: u32,
    pub nunits: u32,
    pub rows: u32,
    pub key: i64,
    pub gfirst: Vec<u32>,
    pub gn: Vec<u32>,
    pub xsplit: Vec<u64>,
    pub cubeoff: Vec<u64>,
    pub cube: StringInfoDataC,
    pub setsoff: Vec<u64>,
    pub sets: StringInfoDataC,
}
fn kg_spec(w: &ColSegWriter, g: &mut KeyGroups) {
    let s = &w.schema;
    let ncols = s.ncols();
    let mut seen = [false; SIFT_COL_MAX_COLS];
    g.spec = w.pagg;
    g.spec.ndims = 0;
    g.spec.nrollups = 0;
    for r in 0..(w.pagg.nrollups as usize) {
        if w.pagg.rollup[r].list < 0 {
            let dst_idx = g.spec.nrollups as usize;
            g.spec.nrollups += 1;
            let ru = w.pagg.rollup[r];
            g.spec.rollup[dst_idx] = ru;
            for d in 0..(ru.ndims as usize) {
                seen[ru.dim[d] as usize] = true;
            }
            for m in 0..(ru.nmeas as usize) {
                seen[ru.meas[m] as usize] = true;
            }
        }
    }
    g.spec.permille = SIFT_PAGG_KEYGROUP_PERMILLE;
    g.spec.max_groups = f1_limit(c"explicit_groups", SIFT_PAGG_CUBE_GROUPS as i64) as u32;
    g.spec.minmax_groups = SIFT_PAGG_KEYGROUP_MINMAX_GROUPS;
    g.calspec = g.spec;
    g.calspec.ndims = 0;
    g.calspec.nrollups = 0;
    g.calspec.cal_groups = SIFT_PAGG_KEYGROUP_CAL_GROUPS;
    let scols = s.cols();
    for d in 0..(w.pagg.ndims as usize) {
        let mut dim = w.pagg.dim[d];
        let leaf_idx = dim.leaf as usize;
        let def = &scols[leaf_idx];
        if dim.cal && g.calspec.ndims == 0 {
            let mut cdim = dim;
            cdim.grain = SIFT_CAL_DAY as u8;
            cdim.nmeas = 0;
            g.calspec.dim[g.calspec.ndims as usize] = cdim;
            g.calspec.ndims += 1;
            seen[leaf_idx] = true;
        }
        if dim.cal
            || def.parent >= 0
            || def.col_type == SIFT_COLT_DATE
            || def.col_type == SIFT_COLT_TIMESTAMP
            || def.col_type == SIFT_COLT_TIMESTAMPTZ
        {
            continue;
        }
        dim.nmeas = 0;
        for m in 0..(w.pagg.dim[d].nmeas as usize) {
            let ml = w.pagg.dim[d].meas[m];
            let mdef = &scols[ml as usize];
            if mdef.store == SIFT_COLS_INT && mdef.parent < 0 {
                dim.meas[dim.nmeas as usize] = ml;
                dim.nmeas += 1;
            }
        }
        g.spec.dim[g.spec.ndims as usize] = dim;
        g.spec.ndims += 1;
        seen[leaf_idx] = true;
        for m in 0..(dim.nmeas as usize) {
            seen[dim.meas[m] as usize] = true;
        }
    }
    for (c, &is_seen) in seen.iter().enumerate().take(ncols) {
        if is_seen {
            g.columns.push(GroupColumn { leaf: c, ready: true, ..Default::default() });
        }
    }
}
fn kg_begin(w: &mut ColSegWriter) -> Result<bool, SiftError> {
    unsafe {
        if !w.keyed || w.keycol < 0 || w.pagg.super_fan == 0 || w.pagg.off || w.pagg.ndims == 0 {
            return Ok(false);
        }
        let key_flags = opt_slice(w.schema.cols_ptr(), w.keycol as usize + 1)[w.keycol as usize].flags;
        if (key_flags & SIFT_COLD_SCOPE) == 0 {
            return Ok(false);
        }
        let mut g = Box::new(KeyGroups {
            spec: w.pagg,
            calspec: w.pagg,
            columns: Vec::new(),
            first: 0,
            nunits: 0,
            rows: 0,
            key: 0,
            gfirst: Vec::new(),
            gn: Vec::new(),
            xsplit: Vec::new(),
            cubeoff: vec![0],
            cube: zero_si(),
            setsoff: vec![0],
            sets: zero_si(),
        });
        kg_spec(w, &mut g);
        if g.spec.ndims == 0 {
            return Ok(false);
        }
        let cx = w.mcxt.as_ref();
        let words = (SIFT_SUPER_KEY_ROWS as usize) / 64 + 2;
        for col in &mut g.columns {
            col.values.grow(cx, KG_ROWS_MIN as usize)?;
            col.nulls.grow(cx, words)?;
            col.ovf.grow(cx, words)?;
        }
        sift_r3_si_init(cx, &mut g.cube)?;
        sift_r3_si_init(cx, &mut g.sets)?;
        w.kg = Some(g);
        Ok(true)
    }
}
fn kg_reset(g: &mut KeyGroups) {
    for col in &mut g.columns {
        if col.anynull {
            col.nulls.fill(0);
        }
        if col.anyovf {
            col.ovf.fill(0);
        }
        col.anynull = false;
        col.anyovf = false;
        col.ready = true;
    }
    g.nunits = 0;
    g.rows = 0;
}
fn kg_merged(w: &ColSegWriter, first: u32, n: u32, merged: &mut StringInfoDataC) -> Result<(), SiftError> {
    unsafe {
        let nu = n as usize;
        let offs = &w.cubeoff;
        let blobs: Vec<&[u8]> = (0..nu)
            .map(|i| {
                let u = (first as usize) + i;
                let (off0, off1) = (offs[u], offs[u + 1]);
                opt_slice(w.cube.data.cast::<u8>().add(off0 as usize), (off1 - off0) as usize)
            })
            .collect();
        let anycube = blobs.iter().any(|b| !b.is_empty());
        let ok = anycube
            && sift_cpagg_super_cube(
                Some(F1SchemaView::from_ref(&w.schema)),
                &blobs,
                &mut *ptr::from_mut(merged).cast(),
            )?;
        if !ok {
            si_reset(ptr::from_mut(merged).cast());
        }
        Ok(())
    }
}
fn kg_cols<'a>(w: &ColSegWriter, g: &'a KeyGroups) -> Vec<PaggColumn<'a>> {
    let mut cols = vec![PaggColumn::default(); w.schema.ncols()];
    for col in &g.columns {
        let words = g.rows.div_ceil(64) as usize;
        cols[col.leaf] = PaggColumn {
            keys: &col.values[..g.rows as usize],
            nulls: col.anynull.then(|| &col.nulls[..words]),
            ovf: col.anyovf.then(|| &col.ovf[..words]),
            n: g.rows,
            ready: col.ready,
            ranged: false,
            lo: 0,
            hi: 0,
        };
    }
    cols
}
fn kg_sets(w: &ColSegWriter, g: &KeyGroups, part: &mut StringInfoDataC) -> Result<u32, SiftError> {
    unsafe {
        let schema_view = Some(F1SchemaView::from_ref(&w.schema));
        si_reset(core::ptr::from_mut(part).cast());
        let mut leaf = [0i32; SIFT_PAGG_MAX_DIMS];
        let mut n = 0usize;
        for d in 0..(g.spec.ndims as usize) {
            let dl = g.spec.dim[d].leaf as usize;
            if w.pagg.dsets[dl] {
                leaf[n] = dl as i32;
                n += 1;
            }
        }
        if g.calspec.ndims == 0 || n == 0 {
            return Ok(0);
        }
        let unit_bytes: usize =
            w.sbdir[g.first as usize..g.first as usize + g.nunits as usize].iter().map(|e| e.len as usize).sum();
        let mut days = zero_si();
        let mut none = zero_si();
        let mut sets = zero_si();
        let cur = sift_r3_mcxt_current();
        for si in [&mut days, &mut none, &mut sets] {
            sift_r3_si_init(sift_pg_base::pg::context(cur), si)?;
        }
        let cols = kg_cols(w, g);
        sift_cpagg_cube(
            schema_view,
            &g.calspec,
            &cols,
            g.rows,
            unit_bytes,
            &mut *(&raw mut days).cast(),
            Some(&mut *(&raw mut none).cast()),
        )?;
        let mut mask = 0u32;
        if days.len > 0 {
            let mut h: SiftCHistC = FromZeros::new_zeroed();
            let decoded =
                sift_cpagg_decode(schema_view, opt_slice(days.data.cast(), (days.len as u32) as usize), &*cur, &mut h);
            if decoded
                && h.ndims == 1
                && h.dim[0].leaf == i32::from(g.calspec.dim[0].leaf) + SIFT_CAL_DAY * SIFT_PAGG_CAL
            {
                sift_cdsets_build(
                    schema_view,
                    &cols,
                    g.rows,
                    i32::from(g.calspec.dim[0].leaf),
                    &leaf[..n],
                    &mut *(&raw mut sets).cast(),
                )?;
            }
        }
        if sets.len > 0 {
            let mut cal = 0i32;
            let nleaves = sift_cdsets_leaves(
                schema_view,
                crate::guard::opt_slice(sets.data.cast(), sets.len.max(0) as usize),
                &mut cal,
                &mut leaf,
            );
            for &lf in leaf.iter().take(nleaves.max(0) as usize) {
                let ord = sift_cdsets_ordinal(schema_view, lf);
                mask |= 1u32 << ord;
            }
            let dlen = days.len as u64;
            let p_ptr = core::ptr::from_mut(part);
            si_append(p_ptr.cast(), &dlen.to_ne_bytes())?;
            si_append(p_ptr.cast(), crate::guard::opt_slice(days.data.cast::<u8>(), days.len.max(0) as usize))?;
            si_pad(p_ptr.cast(), 0, size_of::<u64>())?;
            si_append(p_ptr.cast(), crate::guard::opt_slice(sets.data.cast::<u8>(), sets.len.max(0) as usize))?;
        }
        host_free(days.data);
        host_free(none.data);
        host_free(sets.data);
        Ok(mask)
    }
}
fn kg_extra(
    w: &ColSegWriter,
    g: &KeyGroups,
    merged: &StringInfoDataC,
    extra: &mut StringInfoDataC,
    rollup: &mut StringInfoDataC,
) -> Result<(), SiftError> {
    unsafe {
        let schema_view = Some(F1SchemaView::from_ref(&w.schema));
        let mut h: SiftCHistC = FromZeros::new_zeroed();
        let cur = sift_r3_mcxt_current();
        if merged.len > 0 {
            let ok = sift_cpagg_decode(
                schema_view,
                opt_slice(merged.data.cast(), (merged.len as u32) as usize),
                &*cur,
                &mut h,
            );
            if !ok {
                h.ndims = 0;
            }
        }
        let mut xs = g.spec;
        xs.ndims = 0;
        for d in 0..(g.spec.ndims as usize) {
            if !h.dim[..h.ndims as usize].iter().any(|hd| hd.leaf == i32::from(g.spec.dim[d].leaf)) {
                xs.dim[xs.ndims as usize] = g.spec.dim[d];
                xs.ndims += 1;
            }
        }
        let unit_bytes: usize =
            w.sbdir[g.first as usize..g.first as usize + g.nunits as usize].iter().map(|e| e.len as usize).sum();
        let cols = kg_cols(w, g);
        sift_cpagg_cube(
            schema_view,
            &xs,
            &cols,
            g.rows,
            unit_bytes,
            &mut *core::ptr::from_mut(extra).cast(),
            Some(&mut *core::ptr::from_mut(rollup).cast()),
        )
    }
}
#[allow(clippy::too_many_arguments)]
fn kg_push(
    g: &mut KeyGroups,
    first: u32,
    n: u32,
    merged: &StringInfoDataC,
    extra: &StringInfoDataC,
    sets: &StringInfoDataC,
    setmask: u32,
    rollup: &StringInfoDataC,
) -> Result<(), SiftError> {
    unsafe {
        {
            let append_si = |dst: &mut StringInfoDataC, src: &StringInfoDataC| {
                si_append(
                    core::ptr::from_mut(dst).cast(),
                    crate::guard::opt_slice(src.data.cast::<u8>(), src.len.max(0) as usize),
                )
            };
            append_si(&mut g.cube, merged)?;
            append_si(&mut g.cube, extra)?;
            append_si(&mut g.cube, rollup)?;
            append_si(&mut g.sets, sets)?;
            g.gfirst.push(first);
            g.gn.push(n);
            g.xsplit.push(super_x(
                merged.len as usize,
                if rollup.len > 0 { extra.len as usize } else { 0 },
                rollup.len > 0,
                setmask,
            ));
            g.setsoff.push(g.sets.len as u64);
            g.cubeoff.push(g.cube.len as u64);
        }
        Ok(())
    }
}
pub(crate) fn segw_kg_close(w: &mut ColSegWriter) -> Result<(), SiftError> {
    unsafe {
        let Some(mut g) = w.kg.take() else {
            return Ok(());
        };
        let res = (|| -> Result<(), SiftError> {
            if g.nunits == 0 {
                return Ok(());
            }
            if g.nunits >= SIFT_SUPER_MIN_FAN {
                let cx = PgMemCtx::small(w.mcxt.as_ref(), c"sift col key groups")?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.mcxt().as_ptr());
                let inner_res = (|| -> Result<(), SiftError> {
                    let mut sis = [zero_si(); 5];
                    super::init_si_array(cx.mcxt(), &mut sis)?;
                    let [mut merged, mut extra, mut rollup, mut sets, none] = sis;
                    kg_merged(w, g.first, g.nunits, &mut merged)?;
                    kg_extra(w, &g, &merged, &mut extra, &mut rollup)?;
                    let setmask = kg_sets(w, &g, &mut sets)?;
                    let (g_first, g_nunits) = (g.first, g.nunits);
                    kg_push(&mut g, g_first, g_nunits, &merged, &extra, &sets, setmask, &rollup)?;
                    let (fan, mut at) = (u32::from(w.pagg.super_fan), 0u32);
                    while g_nunits > fan && at + SIFT_SUPER_MIN_FAN <= g_nunits {
                        let n = fan.min(g_nunits - at);
                        si_reset((&raw mut merged).cast());
                        kg_merged(w, g_first + at, n, &mut merged)?;
                        kg_push(&mut g, g_first + at, n, &merged, &none, &none, 0, &none)?;
                        at += fan;
                    }
                    Ok(())
                })();
                drop(_old_mcxt);
                inner_res?;
            }
            kg_reset(&mut g);
            Ok(())
        })();
        w.kg = Some(g);
        res
    }
}
pub(crate) fn segw_kg_add(w: &mut ColSegWriter, cols: &[PaggColumn<'_>], nrows: u32) -> Result<(), SiftError> {
    unsafe {
        if !w.kg_known {
            let _ = kg_begin(w)?;
            w.kg_known = true;
        }
        if w.kg.is_none() {
            return Ok(());
        }
        let ncols = w.schema.ncols();
        let keycol = w.keycol.max(0) as usize;
        let z_idx = (w.nsb as usize) * ncols + keycol;
        let z = w.zones[z_idx];
        let one = z.nnull == 0 && z.min == z.max;
        let fan_max = f1_limit(c"super_fan_max", SIFT_SUPER_MAX_FAN as i64) as u32;
        let need_close = if let Some(ref g) = w.kg {
            g.nunits > 0 && !(one && z.min == g.key && g.nunits < fan_max && g.rows + nrows <= SIFT_SUPER_KEY_ROWS)
        } else {
            false
        };
        if need_close {
            segw_kg_close(w)?;
        }
        if !one {
            return Ok(());
        }
        let Some(ref mut g) = w.kg else {
            return Ok(());
        };
        if g.nunits == 0 {
            g.first = w.nsb;
            g.key = z.min;
        }
        let cx = w.mcxt.as_ref();
        let start = g.rows as usize;
        let end = start + nrows as usize;
        let words = end / 64 + 2;
        for col in &mut g.columns {
            let c = &cols[col.leaf];
            if end > col.values.len() {
                let cap = end.max((2 * col.values.len()).max(KG_ROWS_MIN as usize).min(SIFT_SUPER_KEY_ROWS as usize));
                col.values.grow(cx, cap)?;
            }
            col.ready &= c.ready && c.n == nrows && c.keys.len() == nrows as usize;
            let dst = &mut col.values[start..end];
            if c.keys.len() != nrows as usize || c.n != nrows {
                dst.fill(0);
            } else {
                dst.copy_from_slice(c.keys);
            }
            for (bits, mask, present) in
                [(c.nulls, &mut col.nulls, &mut col.anynull), (c.ovf, &mut col.ovf, &mut col.anyovf)]
            {
                if bits.is_some() {
                    *present = true;
                }
                if *present {
                    mask.grow(cx, words)?;
                }
                if let Some(bits) = bits {
                    crate::common::append_bitmap(mask, g.rows, &bits[..nrows.div_ceil(64) as usize], nrows);
                }
            }
        }
        g.nunits += 1;
        g.rows += nrows;
        Ok(())
    }
}
