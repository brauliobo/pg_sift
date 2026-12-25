//! Key groups for Format 1 scope segments (`seg_write/groups.c` cutover).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{
    SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::f1_runs::SiftCPaggColC;
use crate::am_table_ffi::host_helpers::{host_alloc, host_free, host_realloc, si_append, si_reset};
use crate::flip2_f1::f1_limit;
use crate::flip2_f1::pagg_build::sift_cpagg_cube;
use crate::flip2_f1::pagg_read::sift_cpagg_decode;
use crate::flip2_f1::pagg_super::sift_cpagg_super_cube;
use crate::flip2_f1::pagg_types::{
    SIFT_CAL_DAY, SIFT_PAGG_CAL, SIFT_PAGG_CUBE_GROUPS, SIFT_PAGG_KEYGROUP_CAL_GROUPS,
    SIFT_PAGG_MAX_DIMS, SiftCHistC, SiftCPaggSpecC, sift_cdsets_build, sift_cdsets_leaves,
    sift_cdsets_ordinal,
};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_MAX_COLS, SIFT_COLD_SCOPE, SIFT_PAGG_KEYGROUP_MINMAX_GROUPS,
    SIFT_PAGG_KEYGROUP_PERMILLE, SIFT_SUPER_KEY_ROWS, SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN,
    sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_reset, sift_r3_mcxt_switch,
    sift_r3_si_init,
};
use crate::r3_f1_bm_ffi::seg_write::ColSegWriter;
use crate::r3_f1_bm_ffi::{check_host_st, zero_si};

const KG_ROWS_MIN: u32 = 1024;

#[inline]
pub(crate) const fn super_x(merged: usize, extra: usize, rollup: bool, sets: u32) -> u64 {
    (merged as u64)
        | ((extra as u64) << 32)
        | ((sets as u64) << 56)
        | (if rollup { 1u64 << 63 } else { 0 })
}

#[inline]
unsafe fn seg_bits_put(dst: *mut u64, at: u32, src: *const u64, n: u32) {
    let sh = at % 64;
    let base = (at / 64) as usize;
    let mut i = 0u32;
    while i * 64 < n {
        // SAFETY: caller guarantees `src` covers `n` bits and `dst` has room for `at + n` bits + 1 word.
        let mut v = unsafe { *src.add(i as usize) };
        if (i + 1) * 64 > n && !n.is_multiple_of(64) {
            v &= (1u64 << (n % 64)) - 1;
        }
        // SAFETY: within allocated words of `dst`.
        unsafe {
            *dst.add(base + i as usize) |= v << sh;
            if sh != 0 {
                *dst.add(base + i as usize + 1) |= v >> (64 - sh);
            }
        }
        i += 1;
    }
}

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

unsafe fn kg_spec(w: &ColSegWriter, g: &mut KeyGroups) {
    // SAFETY: `w.schema` and `s.cols` are valid for `ncols`.
    let s = unsafe { &*w.schema };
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

    for d in 0..(w.pagg.ndims as usize) {
        let mut dim = w.pagg.dim[d];
        let leaf_idx = dim.leaf as usize;
        // SAFETY: `leaf_idx < ncols`.
        let def = unsafe { &*s.cols.add(leaf_idx) };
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
            // SAFETY: `ml` is a valid column index in `s.cols`.
            let mdef = unsafe { &*s.cols.add(ml as usize) };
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

unsafe fn kg_room(g: &mut KeyGroups, nrows: u32) {
    if g.rows + nrows <= g.valcap {
        return;
    }
    g.valcap = (g.valcap * 2).max(g.rows + nrows).min(SIFT_SUPER_KEY_ROWS);
    for i in 0..g.nleaf {
        // SAFETY: `g.vals[i]` was allocated by host allocator in `mcxt`.
        unsafe {
            let cur = *g.vals.add(i);
            *g.vals.add(i) =
                host_realloc(cur.cast(), (g.valcap as usize) * size_of::<i64>()).cast();
        }
    }
}

unsafe fn kg_begin(w: &mut ColSegWriter) -> Result<bool, SiftError> {
    if !w.keyed || w.keycol < 0 || w.pagg.super_fan == 0 || w.pagg.off || w.pagg.ndims == 0 {
        return Ok(false);
    }
    // SAFETY: `w.schema` is valid and `w.keycol` is within `ncols`.
    let key_flags = unsafe { (*(*w.schema).cols.add(w.keycol as usize)).flags };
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
    // SAFETY: `w` is valid.
    unsafe { kg_spec(w, &mut g) };
    if g.spec.ndims == 0 {
        return Ok(false);
    }
    let nl = g.nleaf.max(1);
    let cap = g.cap as usize;
    // SAFETY: allocates arrays inside `w.mcxt` (current context during `sift_colw_add`).
    unsafe {
        g.vals = host_alloc(w.mcxt, nl * size_of::<*mut i64>(), 8, false).cast();
        g.nulls = host_alloc(w.mcxt, nl * size_of::<*mut u64>(), 8, false).cast();
        g.ovf = host_alloc(w.mcxt, nl * size_of::<*mut u64>(), 8, false).cast();
        g.anynull = host_alloc(w.mcxt, nl * size_of::<bool>(), 1, true).cast();
        g.anyovf = host_alloc(w.mcxt, nl * size_of::<bool>(), 1, true).cast();
        g.ready = host_alloc(w.mcxt, nl * size_of::<bool>(), 1, false).cast();
        for i in 0..g.nleaf {
            *g.vals.add(i) =
                host_alloc(w.mcxt, (KG_ROWS_MIN as usize) * size_of::<i64>(), 8, false).cast();
            *g.nulls.add(i) = host_alloc(w.mcxt, words * size_of::<u64>(), 8, true).cast();
            *g.ovf.add(i) = host_alloc(w.mcxt, words * size_of::<u64>(), 8, true).cast();
            *g.ready.add(i) = true;
        }
        g.gfirst = host_alloc(w.mcxt, cap * size_of::<u32>(), 4, false).cast();
        g.gn = host_alloc(w.mcxt, cap * size_of::<u32>(), 4, false).cast();
        g.xsplit = host_alloc(w.mcxt, cap * size_of::<u64>(), 8, false).cast();
        g.cubeoff = host_alloc(w.mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
        *g.cubeoff = 0;
        g.setsoff = host_alloc(w.mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
        *g.setsoff = 0;
    }
    crate::guard::host_try(|eb| {
        // SAFETY: creates child MemoryContext and StringInfos under `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_mcxt_create(
                w.mcxt,
                c"sift col key groups".as_ptr(),
                false,
                &mut g.cx,
                eb,
            )
        }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: initializes `g.cube` in `w.mcxt`.
        unsafe { sift_r3_si_init(w.mcxt, &mut g.cube, eb) }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: initializes `g.sets` in `w.mcxt`.
        unsafe { sift_r3_si_init(w.mcxt, &mut g.sets, eb) }
    })?;
    w.kg = Some(g);
    Ok(true)
}

unsafe fn kg_reset(g: &mut KeyGroups) {
    let words = (g.rows as usize) / 64 + 2;
    for i in 0..g.nleaf {
        // SAFETY: `g.anynull`, `g.anyovf`, `g.nulls`, `g.ovf`, `g.ready` are valid for `g.nleaf`.
        unsafe {
            if *g.anynull.add(i) {
                ptr::write_bytes(*g.nulls.add(i), 0, words);
            }
            if *g.anyovf.add(i) {
                ptr::write_bytes(*g.ovf.add(i), 0, words);
            }
            *g.anynull.add(i) = false;
            *g.anyovf.add(i) = false;
            *g.ready.add(i) = true;
        }
    }
    g.nunits = 0;
    g.rows = 0;
}

unsafe fn kg_merged(w: &ColSegWriter, first: u32, n: u32, merged: &mut StringInfoDataC) {
    let nu = n as usize;
    let mut blobs = vec![ptr::null::<u8>(); nu];
    let mut lens = vec![0u32; nu];
    let mut anycube = false;
    for i in 0..nu {
        let u = (first as usize) + i;
        // SAFETY: `u + 1 <= w.nsb` and offsets lie inside `w.cube.data`.
        let (off0, off1) = unsafe { (*w.cubeoff.add(u), *w.cubeoff.add(u + 1)) };
        let blen = (off1 - off0) as u32;
        // SAFETY: `w.cube.data` is valid up to `w.cube.len`.
        blobs[i] = unsafe { w.cube.data.cast::<u8>().add(off0 as usize) };
        lens[i] = blen;
        anycube |= blen > 0;
    }
    // SAFETY: `sift_cpagg_super_cube` is a Rust FFI helper.
    let ok = anycube
        // SAFETY: pointers and bounds validated by segment writer invariants.
        && unsafe {
            sift_cpagg_super_cube(
                w.schema,
                blobs.as_ptr(),
                lens.as_ptr(),
                n,
                (merged as *mut StringInfoDataC).cast(),
            )
        };
    if !ok {
        // SAFETY: `merged` is initialized.
        unsafe { si_reset((merged as *mut StringInfoDataC).cast()) };
    }
}

unsafe fn kg_cols(w: &ColSegWriter, g: &KeyGroups) -> Vec<SiftCPaggColC> {
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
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
    for i in 0..g.nleaf {
        // SAFETY: `i < g.nleaf` and `g.leaf[i] < ncols`.
        unsafe {
            cols[g.leaf[i]] = SiftCPaggColC {
                key: *g.vals.add(i),
                nulls: if *g.anynull.add(i) {
                    *g.nulls.add(i)
                } else {
                    ptr::null()
                },
                ovf: if *g.anyovf.add(i) {
                    *g.ovf.add(i)
                } else {
                    ptr::null()
                },
                n: g.rows,
                ready: *g.ready.add(i),
                ranged: false,
                lo: 0,
                hi: 0,
            };
        }
    }
    cols
}

unsafe fn kg_sets(
    w: &ColSegWriter,
    g: &KeyGroups,
    part: &mut StringInfoDataC,
) -> Result<u32, SiftError> {
    // SAFETY: `part` is initialized.
    unsafe { si_reset((part as *mut StringInfoDataC).cast()) };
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
    let mut unit_bytes = 0usize;
    for i in 0..(g.nunits as usize) {
        // SAFETY: `g.first + i < w.nsb`.
        unit_bytes += unsafe { (*w.sbdir.add((g.first as usize) + i)).len as usize };
    }
    let mut days = zero_si();
    let mut none = zero_si();
    let mut sets = zero_si();
    // SAFETY: initializes temporary StringInfos in current `g.cx`.
    let cur = unsafe { sift_r3_mcxt_current() };
    for si in [&mut days, &mut none, &mut sets] {
        crate::guard::host_try(|eb| {
            // SAFETY: `cur` is valid.
            unsafe { sift_r3_si_init(cur, si, eb) }
        })?;
    }
    // SAFETY: `w` and `g` are valid.
    let cols = unsafe { kg_cols(w, g) };
    // SAFETY: `sift_cpagg_cube` is a Rust FFI helper.
    unsafe {
        sift_cpagg_cube(
            w.schema,
            &g.calspec,
            cols.as_ptr(),
            g.rows,
            unit_bytes,
            (&mut days as *mut StringInfoDataC).cast(),
            (&mut none as *mut StringInfoDataC).cast(),
        );
    }
    let mut mask = 0u32;
    if days.len > 0 {
        // SAFETY: zero-initialized `SiftCHistC` is valid for `sift_cpagg_decode`.
        let mut h: SiftCHistC = unsafe { core::mem::zeroed() };
        // SAFETY: `days.data` has `days.len` bytes.
        let decoded =
            unsafe { sift_cpagg_decode(w.schema, days.data.cast(), days.len as u32, cur, &mut h) };
        if decoded
            && h.ndims == 1
            && h.dim[0].leaf == i32::from(g.calspec.dim[0].leaf) + SIFT_CAL_DAY * SIFT_PAGG_CAL
        {
            // SAFETY: `sift_cdsets_build` is a Rust FFI helper.
            unsafe {
                sift_cdsets_build(
                    w.schema,
                    cols.as_ptr(),
                    g.rows,
                    i32::from(g.calspec.dim[0].leaf),
                    leaf.as_ptr(),
                    n as i32,
                    (&mut sets as *mut StringInfoDataC).cast(),
                );
            }
        }
    }
    if sets.len > 0 {
        let mut cal = 0i32;
        // SAFETY: `sets.data` has `sets.len` bytes.
        let nleaves = unsafe {
            sift_cdsets_leaves(
                w.schema,
                sets.data.cast(),
                sets.len as u32,
                &mut cal,
                leaf.as_mut_ptr(),
            )
        };
        for &lf in leaf.iter().take(nleaves.max(0) as usize) {
            // SAFETY: `w.schema` is valid.
            let ord = unsafe { sift_cdsets_ordinal(w.schema, lf) };
            mask |= 1u32 << ord;
        }
        let dlen = days.len as u64;
        // SAFETY: `part`, `days`, `sets` are valid initialized StringInfos.
        unsafe {
            let p_ptr = (part as *mut StringInfoDataC).cast::<c_void>();
            let _ = si_append(p_ptr, &dlen.to_ne_bytes());
            let _ = si_append(
                p_ptr,
                core::slice::from_raw_parts(days.data.cast::<u8>(), days.len as usize),
            );
            let rem = (part.len as usize) % size_of::<u64>();
            if rem != 0 {
                let zeros = [0u8; 8];
                let _ = si_append(p_ptr, &zeros[..(size_of::<u64>() - rem)]);
            }
            let _ = si_append(
                p_ptr,
                core::slice::from_raw_parts(sets.data.cast::<u8>(), sets.len as usize),
            );
        }
    }
    // SAFETY: frees temporary StringInfo buffers.
    unsafe {
        host_free(days.data.cast());
        host_free(none.data.cast());
        host_free(sets.data.cast());
    }
    Ok(mask)
}

unsafe fn kg_extra(
    w: &ColSegWriter,
    g: &KeyGroups,
    merged: &StringInfoDataC,
    extra: &mut StringInfoDataC,
    rollup: &mut StringInfoDataC,
) {
    // SAFETY: zeroed `SiftCHistC` is valid for `sift_cpagg_decode`.
    let mut h: SiftCHistC = unsafe { core::mem::zeroed() };
    // SAFETY: current context is valid.
    let cur = unsafe { sift_r3_mcxt_current() };
    if merged.len > 0 {
        // SAFETY: `merged.data` has `merged.len` bytes.
        let ok = unsafe {
            sift_cpagg_decode(w.schema, merged.data.cast(), merged.len as u32, cur, &mut h)
        };
        if !ok {
            h.ndims = 0;
        }
    }
    let mut xs = g.spec;
    xs.ndims = 0;
    for d in 0..(g.spec.ndims as usize) {
        let mut k = 0usize;
        while k < (h.ndims as usize) && h.dim[k].leaf != i32::from(g.spec.dim[d].leaf) {
            k += 1;
        }
        if k == (h.ndims as usize) {
            xs.dim[xs.ndims as usize] = g.spec.dim[d];
            xs.ndims += 1;
        }
    }
    let mut unit_bytes = 0usize;
    for i in 0..(g.nunits as usize) {
        // SAFETY: `g.first + i < w.nsb`.
        unit_bytes += unsafe { (*w.sbdir.add((g.first as usize) + i)).len as usize };
    }
    // SAFETY: `w` and `g` are valid.
    let cols = unsafe { kg_cols(w, g) };
    // SAFETY: `sift_cpagg_cube` is a Rust FFI helper.
    unsafe {
        sift_cpagg_cube(
            w.schema,
            &xs,
            cols.as_ptr(),
            g.rows,
            unit_bytes,
            (extra as *mut StringInfoDataC).cast(),
            (rollup as *mut StringInfoDataC).cast(),
        );
    }
}

unsafe fn kg_push(
    g: &mut KeyGroups,
    first: u32,
    n: u32,
    merged: &StringInfoDataC,
    extra: &StringInfoDataC,
    sets: &StringInfoDataC,
    setmask: u32,
    rollup: &StringInfoDataC,
) {
    if g.ng == g.cap {
        g.cap *= 2;
        let cap = g.cap as usize;
        // SAFETY: arrays were allocated by host allocator in `w.mcxt`.
        unsafe {
            g.gfirst = host_realloc(g.gfirst.cast(), cap * size_of::<u32>()).cast();
            g.gn = host_realloc(g.gn.cast(), cap * size_of::<u32>()).cast();
            g.xsplit = host_realloc(g.xsplit.cast(), cap * size_of::<u64>()).cast();
            g.cubeoff = host_realloc(g.cubeoff.cast(), (cap + 1) * size_of::<u64>()).cast();
            g.setsoff = host_realloc(g.setsoff.cast(), (cap + 1) * size_of::<u64>()).cast();
        }
    }
    // SAFETY: all StringInfos are valid and initialized.
    unsafe {
        let append_si = |dst: &mut StringInfoDataC, src: &StringInfoDataC| {
            if src.len > 0 {
                let _ = si_append(
                    (dst as *mut StringInfoDataC).cast::<c_void>(),
                    core::slice::from_raw_parts(src.data.cast::<u8>(), src.len as usize),
                );
            }
        };
        append_si(&mut g.cube, merged);
        append_si(&mut g.cube, extra);
        append_si(&mut g.cube, rollup);
        append_si(&mut g.sets, sets);
        let ng = g.ng as usize;
        *g.gfirst.add(ng) = first;
        *g.gn.add(ng) = n;
        *g.xsplit.add(ng) = super_x(
            merged.len as usize,
            if rollup.len > 0 {
                extra.len as usize
            } else {
                0
            },
            rollup.len > 0,
            setmask,
        );
        *g.setsoff.add(ng + 1) = g.sets.len as u64;
        g.ng += 1;
        *g.cubeoff.add(g.ng as usize) = g.cube.len as u64;
    }
}

pub(crate) unsafe fn segw_kg_close(w: &mut ColSegWriter) -> Result<(), SiftError> {
    let Some(mut g) = w.kg.take() else {
        return Ok(());
    };
    let res = (|| -> Result<(), SiftError> {
        if g.nunits == 0 {
            return Ok(());
        }
        if g.nunits >= SIFT_SUPER_MIN_FAN {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: switches into `g.cx`, always restored before returning.
            let old = unsafe { sift_r3_mcxt_switch(g.cx) };
            let inner_res = (|| -> Result<(), SiftError> {
                let mut sis = [zero_si(); 5];
                // SAFETY: `g.cx` is valid.
                unsafe { super::init_si_array(g.cx, &mut sis)? };
                let [mut merged, mut extra, mut rollup, mut sets, none] = sis;
                // SAFETY: `w` and `g` are valid.
                unsafe { kg_merged(w, g.first, g.nunits, &mut merged) };
                // SAFETY: `w` and `g` are valid.
                unsafe { kg_extra(w, &g, &merged, &mut extra, &mut rollup) };
                // SAFETY: `w` and `g` are valid.
                let setmask = unsafe { kg_sets(w, &g, &mut sets) }?;
                let g_first = g.first;
                let g_nunits = g.nunits;
                // SAFETY: pushes closed group into `g`.
                unsafe {
                    kg_push(
                        &mut g, g_first, g_nunits, &merged, &extra, &sets, setmask, &rollup,
                    );
                }
                let fan = u32::from(w.pagg.super_fan);
                let mut at = 0u32;
                while g_nunits > fan && at + SIFT_SUPER_MIN_FAN <= g_nunits {
                    let n = fan.min(g_nunits - at);
                    // SAFETY: `merged` is initialized.
                    unsafe { si_reset((&mut merged as *mut StringInfoDataC).cast()) };
                    // SAFETY: `w` is valid.
                    unsafe { kg_merged(w, g_first + at, n, &mut merged) };
                    // SAFETY: pushes sub-group.
                    unsafe {
                        kg_push(&mut g, g_first + at, n, &merged, &none, &none, 0, &none);
                    }
                    at += fan;
                }
                Ok(())
            })();
            // SAFETY: restores previous MemoryContext.
            unsafe { sift_r3_mcxt_switch(old) };
            // SAFETY: resets `g.cx`.
            let st = unsafe { sift_r3_mcxt_reset(g.cx, &mut eb) };
            inner_res?;
            check_host_st(st, &eb)?;
        }
        // SAFETY: resets open group buffers.
        unsafe { kg_reset(&mut g) };
        Ok(())
    })();
    w.kg = Some(g);
    res
}

pub(crate) unsafe fn segw_kg_add(
    w: &mut ColSegWriter,
    cols: &[SiftCPaggColC],
    nrows: u32,
) -> Result<(), SiftError> {
    if !w.kg_known {
        // SAFETY: `w` is valid.
        let _ = unsafe { kg_begin(w) }?;
        w.kg_known = true;
    }
    if w.kg.is_none() {
        return Ok(());
    }
    // SAFETY: `w.schema` and `w.zones` are valid for `w.nsb`.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let keycol = w.keycol.max(0) as usize;
    // SAFETY: `w.nsb * ncols + keycol` is within `w.zones`.
    let z = unsafe { *w.zones.add((w.nsb as usize) * ncols + keycol) };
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
        // SAFETY: closes the current open key group.
        unsafe { segw_kg_close(w) }?;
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
    // SAFETY: grows `g.vals` to hold `g.rows + nrows`.
    unsafe { kg_room(g, nrows) };
    let rows_off = g.rows as usize;
    for i in 0..g.nleaf {
        let c = &cols[g.leaf[i]];
        // SAFETY: `i < g.nleaf` and `g.vals[i]` has room for `rows_off + nrows`.
        unsafe {
            let rptr = g.ready.add(i);
            *rptr = *rptr && c.ready && c.n == nrows;
            let vdst = (*g.vals.add(i)).add(rows_off);
            if c.key.is_null() || c.n != nrows {
                *rptr = false;
                ptr::write_bytes(vdst, 0, nrows as usize);
            } else {
                ptr::copy_nonoverlapping(c.key, vdst, nrows as usize);
            }
            if !c.nulls.is_null() {
                seg_bits_put(*g.nulls.add(i), g.rows, c.nulls, nrows);
                *g.anynull.add(i) = true;
            }
            if !c.ovf.is_null() {
                seg_bits_put(*g.ovf.add(i), g.rows, c.ovf, nrows);
                *g.anyovf.add(i) = true;
            }
        }
    }
    g.nunits += 1;
    g.rows += nrows;
    Ok(())
}
