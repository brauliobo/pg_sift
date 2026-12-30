use crate::abi::bm::{
    SIFT_COL_MAX_COLS, SIFT_COLD_SCOPE, SIFT_PAGG_KEYGROUP_MINMAX_GROUPS,
    SIFT_PAGG_KEYGROUP_PERMILLE, SIFT_SUPER_KEY_ROWS, SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN,
    sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_reset, sift_r3_si_init,
};
use crate::common::{check_host_st, zero_si};
use crate::core::f1_limit;
use crate::pagg::build::sift_cpagg_cube;
use crate::pagg::read::sift_cpagg_decode;
use crate::pagg::super_leaf::sift_cpagg_super_cube;
use crate::pagg::types::{
    SIFT_CAL_DAY, SIFT_PAGG_CAL, SIFT_PAGG_CUBE_GROUPS, SIFT_PAGG_KEYGROUP_CAL_GROUPS,
    SIFT_PAGG_MAX_DIMS, SiftCHistC, SiftCPaggSpecC, sift_cdsets_build, sift_cdsets_leaves,
    sift_cdsets_ordinal,
};
use crate::seg_write::ColSegWriter;
use crate::table::col::api::{
    SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use crate::table::col::gorder::StringInfoDataC;
use crate::table::col::runs::SiftCPaggColC;
use crate::table::host_helpers::{host_alloc, host_free, host_realloc, si_append, si_reset};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
const KG_ROWS_MIN: u32 = 1024;
#[inline]
pub(crate) const fn super_x(merged: usize, extra: usize, rollup: bool, sets: u32) -> u64 {
    (merged as u64)
        | ((extra as u64) << 32)
        | ((sets as u64) << 56)
        | (if rollup { 1u64 << 63 } else { 0 })
}
#[derive(Debug)]
pub(crate) struct KeyGroups {
    pub cx: *mut HostMemCtx,
    pub spec: SiftCPaggSpecC,
    pub calspec: SiftCPaggSpecC,
    pub nleaf: usize,
    pub leaf: [usize; SIFT_COL_MAX_COLS],
    pub vals: *mut *mut i64,
    pub valcap: u32,
    pub nulls: *mut *mut u64,
    pub ovf: *mut *mut u64,
    pub anynull: *mut bool,
    pub anyovf: *mut bool,
    pub ready: *mut bool,
    pub first: u32,
    pub nunits: u32,
    pub rows: u32,
    pub key: i64,
    pub ng: u32,
    pub cap: u32,
    pub gfirst: *mut u32,
    pub gn: *mut u32,
    pub xsplit: *mut u64,
    pub cubeoff: *mut u64,
    pub cube: StringInfoDataC,
    pub setsoff: *mut u64,
    pub sets: StringInfoDataC,
}
fn kg_spec(w: &ColSegWriter, g: &mut KeyGroups) {
    unsafe {
        let s = &*w.schema;
        let ncols = s.ncols as usize;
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
        let scols = opt_slice(s.cols, ncols);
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
                g.leaf[g.nleaf] = c;
                g.nleaf += 1;
            }
        }
    }
}
fn kg_room(g: &mut KeyGroups, nrows: u32) {
    if g.rows + nrows <= g.valcap {
        return;
    }
    g.valcap = (g.valcap * 2).max(g.rows + nrows).min(SIFT_SUPER_KEY_ROWS);
    let bytes = (g.valcap as usize) * size_of::<i64>();
    unsafe {
        for slot in opt_slice_mut(g.vals, g.nleaf) {
            *slot = host_realloc((*slot).cast(), bytes).cast();
        }
    }
}
fn kg_begin(w: &mut ColSegWriter) -> Result<bool, SiftError> {
    unsafe {
        if !w.keyed || w.keycol < 0 || w.pagg.super_fan == 0 || w.pagg.off || w.pagg.ndims == 0 {
            return Ok(false);
        }
        let key_flags = opt_slice((*w.schema).cols, w.keycol as usize + 1)[w.keycol as usize].flags;
        if (key_flags & SIFT_COLD_SCOPE) == 0 {
            return Ok(false);
        }
        let words = (SIFT_SUPER_KEY_ROWS as usize) / 64 + 2;
        let mut g = Box::new(KeyGroups {
            cx: ptr::null_mut(),
            spec: w.pagg,
            calspec: w.pagg,
            nleaf: 0,
            leaf: [0; SIFT_COL_MAX_COLS],
            vals: ptr::null_mut(),
            valcap: KG_ROWS_MIN,
            nulls: ptr::null_mut(),
            ovf: ptr::null_mut(),
            anynull: ptr::null_mut(),
            anyovf: ptr::null_mut(),
            ready: ptr::null_mut(),
            first: 0,
            nunits: 0,
            rows: 0,
            key: 0,
            ng: 0,
            cap: 16,
            gfirst: ptr::null_mut(),
            gn: ptr::null_mut(),
            xsplit: ptr::null_mut(),
            cubeoff: ptr::null_mut(),
            cube: zero_si(),
            setsoff: ptr::null_mut(),
            sets: zero_si(),
        });
        kg_spec(w, &mut g);
        if g.spec.ndims == 0 {
            return Ok(false);
        }
        let nl = g.nleaf.max(1);
        let cap = g.cap as usize;
        g.vals = host_alloc(w.mcxt, nl * size_of::<*mut i64>(), 8, false).cast();
        g.nulls = host_alloc(w.mcxt, nl * size_of::<*mut u64>(), 8, false).cast();
        g.ovf = host_alloc(w.mcxt, nl * size_of::<*mut u64>(), 8, false).cast();
        g.anynull = host_alloc(w.mcxt, nl * size_of::<bool>(), 1, true).cast();
        g.anyovf = host_alloc(w.mcxt, nl * size_of::<bool>(), 1, true).cast();
        g.ready = host_alloc(w.mcxt, nl * size_of::<bool>(), 1, false).cast();
        let vals = opt_slice_mut(g.vals, g.nleaf);
        let nulls = opt_slice_mut(g.nulls, g.nleaf);
        let ovf = opt_slice_mut(g.ovf, g.nleaf);
        let ready = opt_slice_mut(g.ready, g.nleaf);
        for i in 0..g.nleaf {
            vals[i] =
                host_alloc(w.mcxt, (KG_ROWS_MIN as usize) * size_of::<i64>(), 8, false).cast();
            nulls[i] = host_alloc(w.mcxt, words * size_of::<u64>(), 8, true).cast();
            ovf[i] = host_alloc(w.mcxt, words * size_of::<u64>(), 8, true).cast();
            ready[i] = true;
        }
        g.gfirst = host_alloc(w.mcxt, cap * size_of::<u32>(), 4, false).cast();
        g.gn = host_alloc(w.mcxt, cap * size_of::<u32>(), 4, false).cast();
        g.xsplit = host_alloc(w.mcxt, cap * size_of::<u64>(), 8, false).cast();
        g.cubeoff = host_alloc(w.mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
        *g.cubeoff = 0;
        g.setsoff = host_alloc(w.mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
        *g.setsoff = 0;
        host_result!(sift_r3_mcxt_create(
            w.mcxt,
            c"sift col key groups".as_ptr(),
            false,
            &mut g.cx
        ))?;
        sift_r3_si_init(w.mcxt, &mut g.cube)?;
        sift_r3_si_init(w.mcxt, &mut g.sets)?;
        w.kg = Some(g);
        Ok(true)
    }
}
fn kg_reset(g: &mut KeyGroups) {
    let words = (g.rows as usize) / 64 + 2;
    unsafe {
        let anynull = opt_slice_mut(g.anynull, g.nleaf);
        let anyovf = opt_slice_mut(g.anyovf, g.nleaf);
        let ready = opt_slice_mut(g.ready, g.nleaf);
        let nulls = opt_slice(g.nulls, g.nleaf);
        let ovf = opt_slice(g.ovf, g.nleaf);
        for i in 0..g.nleaf {
            if anynull[i] {
                sift_pg_base::zero::zero_slice(nulls[i], words);
            }
            if anyovf[i] {
                sift_pg_base::zero::zero_slice(ovf[i], words);
            }
            anynull[i] = false;
            anyovf[i] = false;
            ready[i] = true;
        }
    }
    g.nunits = 0;
    g.rows = 0;
}
fn kg_merged(w: &ColSegWriter, first: u32, n: u32, merged: &mut StringInfoDataC) {
    unsafe {
        let nu = n as usize;
        let mut blobs = vec![ptr::null::<u8>(); nu];
        let mut lens = vec![0u32; nu];
        let mut anycube = false;
        let offs = opt_slice(w.cubeoff, first as usize + nu + 1);
        for i in 0..nu {
            let u = (first as usize) + i;
            let (off0, off1) = (offs[u], offs[u + 1]);
            let blen = (off1 - off0) as u32;
            blobs[i] = w.cube.data.cast::<u8>().add(off0 as usize);
            lens[i] = blen;
            anycube |= blen > 0;
        }
        let ok = anycube
            && sift_cpagg_super_cube(
                w.schema,
                &blobs,
                &lens,
                n,
                ptr::from_mut(merged).cast(),
            );
        if !ok {
            si_reset(ptr::from_mut(merged).cast());
        }
    }
}
fn kg_cols(w: &ColSegWriter, g: &KeyGroups) -> Vec<SiftCPaggColC> {
    unsafe {
        let ncols = (*w.schema).ncols as usize;
        let empty_col = SiftCPaggColC {
            key: ptr::null(),
            nulls: ptr::null(),
            ovf: ptr::null(),
            n: 0,
            ready: false,
            ranged: false,
            lo: 0,
            hi: 0,
        };
        let mut cols = vec![empty_col; ncols];
        let vals = opt_slice(g.vals, g.nleaf);
        let anynull = opt_slice(g.anynull, g.nleaf);
        let nulls = opt_slice(g.nulls, g.nleaf);
        let anyovf = opt_slice(g.anyovf, g.nleaf);
        let ovf = opt_slice(g.ovf, g.nleaf);
        let ready = opt_slice(g.ready, g.nleaf);
        for i in 0..g.nleaf {
            cols[g.leaf[i]] = SiftCPaggColC {
                key: vals[i],
                nulls: if anynull[i] { nulls[i] } else { ptr::null() },
                ovf: if anyovf[i] { ovf[i] } else { ptr::null() },
                n: g.rows,
                ready: ready[i],
                ranged: false,
                lo: 0,
                hi: 0,
            };
        }
        cols
    }
}
fn kg_sets(w: &ColSegWriter, g: &KeyGroups, part: &mut StringInfoDataC) -> Result<u32, SiftError> {
    unsafe {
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
        let unit_bytes: usize = opt_slice(w.sbdir, g.first as usize + g.nunits as usize)
            [g.first as usize..]
            .iter()
            .map(|e| e.len as usize)
            .sum();
        let mut days = zero_si();
        let mut none = zero_si();
        let mut sets = zero_si();
        let cur = sift_r3_mcxt_current();
        for si in [&mut days, &mut none, &mut sets] {
            sift_r3_si_init(cur, si)?;
        }
        let cols = kg_cols(w, g);
        sift_cpagg_cube(
            w.schema,
            &g.calspec,
            cols.as_ptr(),
            g.rows,
            unit_bytes,
            (&raw mut days).cast(),
            (&raw mut none).cast(),
        );
        let mut mask = 0u32;
        if days.len > 0 {
            let mut h: SiftCHistC = FromZeros::new_zeroed();
            let decoded = sift_cpagg_decode(
                w.schema,
                opt_slice(days.data.cast(), (days.len as u32) as usize),
                days.len as u32,
                cur,
                &mut h,
            );
            if decoded
                && h.ndims == 1
                && h.dim[0].leaf == i32::from(g.calspec.dim[0].leaf) + SIFT_CAL_DAY * SIFT_PAGG_CAL
            {
                sift_cdsets_build(
                    w.schema,
                    cols.as_ptr(),
                    g.rows,
                    i32::from(g.calspec.dim[0].leaf),
                    leaf.as_ptr(),
                    n as i32,
                    (&raw mut sets).cast(),
                );
            }
        }
        if sets.len > 0 {
            let mut cal = 0i32;
            let nleaves = sift_cdsets_leaves(
                w.schema,
                sets.data.cast(),
                sets.len as u32,
                &mut cal,
                leaf.as_mut_ptr(),
            );
            for &lf in leaf.iter().take(nleaves.max(0) as usize) {
                let ord = sift_cdsets_ordinal(w.schema, lf);
                mask |= 1u32 << ord;
            }
            let dlen = days.len as u64;
            let p_ptr = core::ptr::from_mut(part).cast::<u8>();
            let _ = si_append(p_ptr.cast(), &dlen.to_ne_bytes());
            let _ = si_append(
                p_ptr.cast(),
                crate::guard::opt_slice(days.data.cast::<u8>(), days.len.max(0) as usize),
            );
            let rem = (part.len as usize) % size_of::<u64>();
            if rem != 0 {
                let zeros = [0u8; 8];
                let _ = si_append(p_ptr.cast(), &zeros[..(size_of::<u64>() - rem)]);
            }
            let _ = si_append(
                p_ptr.cast(),
                crate::guard::opt_slice(sets.data.cast::<u8>(), sets.len.max(0) as usize),
            );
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
) {
    unsafe {
        let mut h: SiftCHistC = FromZeros::new_zeroed();
        let cur = sift_r3_mcxt_current();
        if merged.len > 0 {
            let ok = sift_cpagg_decode(
                w.schema,
                opt_slice(merged.data.cast(), (merged.len as u32) as usize),
                merged.len as u32,
                cur,
                &mut h,
            );
            if !ok {
                h.ndims = 0;
            }
        }
        let mut xs = g.spec;
        xs.ndims = 0;
        for d in 0..(g.spec.ndims as usize) {
            if !h.dim[..h.ndims as usize]
                .iter()
                .any(|hd| hd.leaf == i32::from(g.spec.dim[d].leaf))
            {
                xs.dim[xs.ndims as usize] = g.spec.dim[d];
                xs.ndims += 1;
            }
        }
        let unit_bytes: usize = opt_slice(w.sbdir, g.first as usize + g.nunits as usize)
            [g.first as usize..]
            .iter()
            .map(|e| e.len as usize)
            .sum();
        let cols = kg_cols(w, g);
        sift_cpagg_cube(
            w.schema,
            &xs,
            cols.as_ptr(),
            g.rows,
            unit_bytes,
            core::ptr::from_mut(extra).cast(),
            core::ptr::from_mut(rollup).cast(),
        );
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
) {
    unsafe {
        if g.ng == g.cap {
            g.cap *= 2;
            let cap = g.cap as usize;
            g.gfirst = host_realloc(g.gfirst.cast(), cap * size_of::<u32>()).cast();
            g.gn = host_realloc(g.gn.cast(), cap * size_of::<u32>()).cast();
            g.xsplit = host_realloc(g.xsplit.cast(), cap * size_of::<u64>()).cast();
            g.cubeoff = host_realloc(g.cubeoff.cast(), (cap + 1) * size_of::<u64>()).cast();
            g.setsoff = host_realloc(g.setsoff.cast(), (cap + 1) * size_of::<u64>()).cast();
        }
        {
            let append_si = |dst: &mut StringInfoDataC, src: &StringInfoDataC| {
                if src.len > 0 {
                    let _ = si_append(
                        core::ptr::from_mut(dst).cast(),
                        crate::guard::opt_slice(src.data.cast::<u8>(), src.len.max(0) as usize),
                    );
                }
            };
            append_si(&mut g.cube, merged);
            append_si(&mut g.cube, extra);
            append_si(&mut g.cube, rollup);
            append_si(&mut g.sets, sets);
            let ng = g.ng as usize;
            let cap = g.cap as usize;
            opt_slice_mut(g.gfirst, cap)[ng] = first;
            opt_slice_mut(g.gn, cap)[ng] = n;
            opt_slice_mut(g.xsplit, cap)[ng] = super_x(
                merged.len as usize,
                if rollup.len > 0 {
                    extra.len as usize
                } else {
                    0
                },
                rollup.len > 0,
                setmask,
            );
            opt_slice_mut(g.setsoff, cap + 1)[ng + 1] = g.sets.len as u64;
            g.ng += 1;
            opt_slice_mut(g.cubeoff, cap + 1)[g.ng as usize] = g.cube.len as u64;
        }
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
                let mut eb = SiftErrBuf::default();
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(g.cx);
                let inner_res = (|| -> Result<(), SiftError> {
                    let mut sis = [zero_si(); 5];
                    super::init_si_array(g.cx, &mut sis)?;
                    let [mut merged, mut extra, mut rollup, mut sets, none] = sis;
                    kg_merged(w, g.first, g.nunits, &mut merged);
                    kg_extra(w, &g, &merged, &mut extra, &mut rollup);
                    let setmask = kg_sets(w, &g, &mut sets)?;
                    let (g_first, g_nunits) = (g.first, g.nunits);
                    kg_push(
                        &mut g, g_first, g_nunits, &merged, &extra, &sets, setmask, &rollup,
                    );
                    let (fan, mut at) = (u32::from(w.pagg.super_fan), 0u32);
                    while g_nunits > fan && at + SIFT_SUPER_MIN_FAN <= g_nunits {
                        let n = fan.min(g_nunits - at);
                        si_reset((&raw mut merged).cast());
                        kg_merged(w, g_first + at, n, &mut merged);
                        kg_push(&mut g, g_first + at, n, &merged, &none, &none, 0, &none);
                        at += fan;
                    }
                    Ok(())
                })();
                drop(_old_mcxt);
                let st = sift_r3_mcxt_reset(g.cx, &mut eb);
                inner_res?;
                check_host_st(st, &eb)?;
            }
            kg_reset(&mut g);
            Ok(())
        })();
        w.kg = Some(g);
        res
    }
}
pub(crate) fn segw_kg_add(
    w: &mut ColSegWriter,
    cols: &[SiftCPaggColC],
    nrows: u32,
) -> Result<(), SiftError> {
    unsafe {
        if !w.kg_known {
            let _ = kg_begin(w)?;
            w.kg_known = true;
        }
        if w.kg.is_none() {
            return Ok(());
        }
        let ncols = (*w.schema).ncols as usize;
        let keycol = w.keycol.max(0) as usize;
        let z_idx = (w.nsb as usize) * ncols + keycol;
        let z = opt_slice(w.zones, z_idx + 1)[z_idx];
        let one = z.nnull == 0 && z.min == z.max;
        let fan_max = f1_limit(c"super_fan_max", SIFT_SUPER_MAX_FAN as i64) as u32;
        let need_close = if let Some(ref g) = w.kg {
            g.nunits > 0
                && !(one
                    && z.min == g.key
                    && g.nunits < fan_max
                    && g.rows + nrows <= SIFT_SUPER_KEY_ROWS)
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
        kg_room(g, nrows);
        let rows_off = g.rows as usize;
        let ready = opt_slice_mut(g.ready, g.nleaf);
        let vals = opt_slice(g.vals, g.nleaf);
        let nulls = opt_slice(g.nulls, g.nleaf);
        let ovf = opt_slice(g.ovf, g.nleaf);
        let anynull = opt_slice_mut(g.anynull, g.nleaf);
        let anyovf = opt_slice_mut(g.anyovf, g.nleaf);
        for i in 0..g.nleaf {
            let c = &cols[g.leaf[i]];
            ready[i] = ready[i] && c.ready && c.n == nrows;
            let vdst = vals[i].add(rows_off);
            if c.key.is_null() || c.n != nrows {
                ready[i] = false;
                sift_pg_base::zero::zero_slice(vdst, nrows as usize);
            } else {
                sift_pg_base::guard::copy_opt(c.key, vdst, nrows as usize);
            }
            for (bits, mask, present) in [
                (c.nulls, nulls[i], &mut anynull[i]),
                (c.ovf, ovf[i], &mut anyovf[i]),
            ] {
                if !bits.is_null() {
                    let src = opt_slice(bits, nrows.div_ceil(64) as usize);
                    let words = (rows_off + nrows as usize) / 64 + 2;
                    let dst = opt_slice_mut(mask, words);
                    crate::common::append_bitmap(dst, g.rows, src, nrows);
                    *present = true;
                }
            }
        }
        g.nunits += 1;
        g.rows += nrows;
        Ok(())
    }
}
