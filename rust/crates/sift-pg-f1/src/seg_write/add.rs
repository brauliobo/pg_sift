use crate::abi::bm::{
    RUNS_IDENT, RUNS_ORD, SETS_BLOOM, SETS_EXACT, SETS_PRES, SIFT_COL_FORMAT_PRESENCE,
    SIFT_CPOINT_SEG_ROWS, SIFT_CPOINT_TID_MAXOFF, SIFT_CRUN_ORD, SIFT_CSET_EXACT,
    SIFT_CSET_FILTER_PCT, SIFT_CSET_LIMIT, SIFT_CSET_PRES_PCT, SIFT_CSET_RUNS, SIFT_HLL_MAX_BYTES,
    SiftMemTrackerC, VU_FROZEN, VU_VEC, sift_r3_mem_init_sub,
};
use crate::common::xid_precedes;
use crate::core::spool::sift_eset_init;
use crate::core::ver::sift_cver_encode;
use crate::core::{SiftColBatchC, bit_test, f1_limit};
use crate::pagg::build::{sift_cpagg_cube, sift_cpagg_excepts, sift_cpagg_leaf_in};
use crate::seg_write::groups::segw_kg_add;
use crate::seg_write::points::segw_drop_spool;
use crate::seg_write::{
    ColSegWriter, PAGG_ECUBE_MINOR, PointAcc, eset_add, segw_elem_point, segw_gorder_grouped,
    segw_set_rows, tid_code,
};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR};
use crate::table::col::gorder::meta::sift_cgord_leaf_text;
use crate::table::col::ktab::sift_ktab_add;
use crate::table::col::runs::{SiftCPaggColC, sift_crun_build};
use crate::table::col::setsum::{
    sift_cset_build, sift_cset_build_filter, sift_cset_build_pres, sift_cset_keys,
};
use crate::table::host_helpers::{host_alloc, host_realloc, si_append};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::sys::hll::sift_hll_build_buf;
#[inline]
fn track_order(a: &mut PointAcc, key: i64, tid: u64) {
    a.unordered |= a.n > 0 && (key < a.last_key || tid < a.last_tid);
    a.last_key = key;
    a.last_tid = tid;
}
#[inline]
fn grow_cap(cap: u32, need: u32) -> u32 {
    (cap + cap / 4).max(4096).max(need)
}
#[inline]
fn grow_ncap(ncap: u32, need: u32) -> u32 {
    (ncap * 2).max(1024).max(need)
}
#[inline]
unsafe fn bits_any(bits: *const u64, n: u32) -> bool {
    unsafe {
        if bits.is_null() || n == 0 {
            return false;
        }
        let words = (n as usize) / 64;
        if opt_slice(bits, words).iter().any(|&w| w != 0) {
            return true;
        }
        let rem = (n as usize) % 64;
        rem != 0 && (opt_slice(bits, words + 1)[words] & ((1u64 << rem) - 1)) != 0
    }
}
unsafe fn regrow_in<T>(cx: *mut sift_abi::HostMemCtx, ptr_ref: &mut *mut T, count: usize) {
    let bytes = count * size_of::<T>();
    unsafe {
        if ptr_ref.is_null() {
            *ptr_ref = host_alloc(cx, bytes, align_of::<T>(), false).cast();
        } else {
            *ptr_ref = host_realloc((*ptr_ref).cast(), bytes).cast();
        }
    }
}
unsafe fn add_spooled(a: &mut PointAcc, v: &SiftCPaggColC, rowkeys: *const u64) {
    unsafe {
        if a.n + v.n > a.cap {
            a.cap = grow_cap(a.cap, a.n + v.n);
        }
        if !v.nulls.is_null() && a.nn + v.n > a.ncap {
            a.ncap = grow_ncap(a.ncap, a.nn + v.n);
        }
        let vn = v.n as usize;
        let rks = opt_slice(rowkeys, vn);
        let keys = opt_slice(v.key, vn);
        for (i, &rk) in rks.iter().enumerate() {
            if (rk & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                a.bad = true;
                return;
            }
            let code = tid_code(rk);
            if bit_test(v.nulls, i as u32) {
                eset_add(&mut a.nulls, 0, code);
                a.nn += 1;
                continue;
            }
            let k = keys[i];
            track_order(a, k, rk);
            eset_add(&mut a.vals, k, code);
            a.n += 1;
        }
    }
}
pub(super) fn init_writer_sub_tracker(
    w: &ColSegWriter,
    name: &'static core::ffi::CStr,
) -> Result<SiftMemTrackerC, SiftError> {
    sift_pg_base::guard::host_out(SiftMemTrackerC::default(), |output, eb| unsafe {
        sift_r3_mem_init_sub(output, name.as_ptr(), w.scxt, w.tracker.budget, eb)
    })
}
fn add_points(
    w: &mut ColSegWriter,
    b: &SiftColBatchC,
    cols: &[SiftCPaggColC],
) -> Result<(), SiftError> {
    unsafe {
        let mut mt = init_writer_sub_tracker(w, c"col_writer_spool")?;
        if !w.pt.is_null() {
            let schema = &*w.schema;
            let ncols = schema.ncols as usize;
            let scols = opt_slice(schema.cols, ncols);
            let inl = opt_slice(w.inl, ncols);
            let bcols = opt_slice(b.col, ncols);
            let rowkeys = b.keys;
            let set_rows = segw_set_rows(w);
            let (scxt, pcxt) = (w.scxt, w.pcxt);
            for (c, v) in cols.iter().enumerate().take(ncols) {
                let a = &mut opt_slice_mut(w.pt, ncols)[c];
                if !(a.want || a.ord) || a.bad {
                    continue;
                }
                let wt = a.tids || a.ord;
                let grouped = a.ord && segw_gorder_grouped(w, c);
                let gv = if grouped {
                    Some(&cols[(w.pagg.gorder_group - 1) as usize])
                } else {
                    None
                };
                a.spool = a.ord && !a.want && gv.is_none();
                if a.spool && a.vals.cxt.is_null() {
                    let is_text = sift_cgord_leaf_text(&scols[c]);
                    sift_eset_init(&mut a.vals, scxt, !is_text, set_rows);
                    sift_eset_init(&mut a.nulls, scxt, true, set_rows);
                }
                if a.ord && inl[c] {
                    a.bad = true;
                }
                if bits_any(v.ovf, v.n) || gv.is_some_and(|g| bits_any(g.ovf, g.n)) {
                    a.bad = true;
                }
                if !v.ready
                    || gv.is_some_and(|g| !g.ready)
                    || a.bad
                    || w.rows + u64::from(v.n) >= SIFT_CPOINT_SEG_ROWS
                {
                    a.bad = true;
                    segw_drop_spool(a);
                    continue;
                }
                if a.spool {
                    add_spooled(a, v, rowkeys);
                    if a.bad {
                        segw_drop_spool(a);
                    }
                    continue;
                }
                let is_elem = segw_elem_point(w, c);
                if a.n + v.n > a.cap {
                    a.cap = grow_cap(a.cap, a.n + v.n);
                    let cap = a.cap as usize;
                    regrow_in(pcxt, &mut a.key, cap);
                    if (a.want && !a.tids) || is_elem {
                        regrow_in(pcxt, &mut a.row, cap);
                    }
                    if wt {
                        regrow_in(pcxt, &mut a.tid, cap);
                    }
                }
                if a.ord && !v.nulls.is_null() && a.nn + v.n > a.ncap {
                    a.ncap = grow_ncap(a.ncap, a.nn + v.n);
                    let ncap = a.ncap as usize;
                    regrow_in(pcxt, &mut a.ntid, ncap);
                    if gv.is_some() {
                        regrow_in(pcxt, &mut a.ngk, ncap);
                        regrow_in(pcxt, &mut a.ngok, ncap);
                    }
                }
                if gv.is_some() && a.n + v.n > a.gcap {
                    a.gcap = a.cap;
                    let gcap = a.gcap as usize;
                    regrow_in(pcxt, &mut a.gk, gcap);
                    regrow_in(pcxt, &mut a.gok, gcap);
                }
                let vkeys = opt_slice(v.key, v.n as usize);
                let akeys = opt_slice_mut(a.key, a.cap as usize);
                let arows = opt_slice_mut(a.row, a.cap as usize);
                if is_elem {
                    let parent = scols[c].parent as usize;
                    let eoff = opt_slice(bcols[parent].eoff, b.nrows as usize + 1);
                    for r in 0..b.nrows {
                        let (j0, j1) = (eoff[r as usize], eoff[r as usize + 1]);
                        for j in j0..j1 {
                            if bit_test(v.nulls, j) {
                                continue;
                            }
                            let idx = a.n as usize;
                            akeys[idx] = vkeys[j as usize];
                            arows[idx] = (w.rows as u32) + r;
                            a.n += 1;
                        }
                    }
                    continue;
                }
                let rks = if wt {
                    opt_slice(rowkeys, v.n as usize)
                } else {
                    &[]
                };
                let atids = opt_slice_mut(a.tid, a.cap as usize);
                let antids = opt_slice_mut(a.ntid, a.ncap as usize);
                let angok = opt_slice_mut(a.ngok, a.ncap as usize);
                let angk = opt_slice_mut(a.ngk, a.ncap as usize);
                let agok = opt_slice_mut(a.gok, a.gcap as usize);
                let agk = opt_slice_mut(a.gk, a.gcap as usize);
                let gkeys = gv.map_or(&[][..], |g| opt_slice(g.key, g.n as usize));
                for i in 0..v.n {
                    let ii = i as usize;
                    let rk = if wt { rks[ii] } else { 0 };
                    if wt && (rk & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                        a.bad = true;
                        break;
                    }
                    if bit_test(v.nulls, i) {
                        if a.ord {
                            let ni = a.nn as usize;
                            if let Some(g) = gv {
                                let gnull = bit_test(g.nulls, i);
                                angok[ni] = u8::from(!gnull);
                                angk[ni] = if gnull { 0 } else { gkeys[ii] };
                            }
                            antids[ni] = rk;
                            a.nn += 1;
                        }
                        continue;
                    }
                    let idx = a.n as usize;
                    if let Some(g) = gv {
                        let gnull = bit_test(g.nulls, i);
                        agok[idx] = u8::from(!gnull);
                        agk[idx] = if gnull { 0 } else { gkeys[ii] };
                    }
                    let k = vkeys[ii];
                    if a.ord {
                        track_order(a, k, rk);
                    }
                    akeys[idx] = k;
                    if wt {
                        atids[idx] = rk;
                    }
                    if !arows.is_empty() {
                        arows[idx] = (w.rows as u32) + i;
                    }
                    a.n += 1;
                }
            }
        }
        crate::leaf::segment_callbacks::mem_assert_within(&mut mt)?;
        Ok(())
    }
}
fn add_sets(w: &mut ColSegWriter, cols: &[SiftCPaggColC], unit_bytes: usize) {
    unsafe {
        if w.set.is_null() {
            return;
        }
        let ncols = (*w.schema).ncols as usize;
        let pres_pct = f1_limit(c"presence_pct", SIFT_CSET_PRES_PCT).max(0) as usize;
        let mut left = (unit_bytes / 100) * pres_pct;
        let mut keys: Vec<i64> = Vec::new();
        let mut filter: Vec<bool> = Vec::new();
        let nsb = w.nsb as usize;
        let sets = opt_slice_mut(w.set, ncols);
        for (c, (col, a)) in cols.iter().zip(sets.iter_mut()).enumerate() {
            if a.blobs.data.is_null() {
                continue;
            }
            let offs = opt_slice_mut(a.off, nsb + 2);
            let had = a.blobs.len as usize;
            offs[nsb] = had as u64;
            if col.ready && col.n > 1 {
                if w.pagg.pres[c] && sift_cset_build_pres(col, left, (&raw mut a.blobs).cast()) {
                    let added = (a.blobs.len as usize) - had;
                    left -= added;
                    a.any = true;
                    w.anysets = true;
                    w.anypres = true;
                    a.kinds |= SETS_PRES;
                    if opt_slice(a.blobs.data.cast::<u8>(), had + 1)[had] == SIFT_CSET_RUNS {
                        w.anyrunl = true;
                    }
                } else if w.pagg.pres[c] && w.pagg.keyauto {
                    if filter.is_empty() {
                        filter.resize(ncols, false);
                    }
                    filter[c] = true;
                } else if w.pagg.set[c] && !w.pagg.keyauto {
                    if keys.len() < col.n as usize {
                        keys.resize(col.n as usize, 0);
                    }
                    let nd = sift_cset_keys(col, keys.as_mut_ptr());
                    let lim = f1_limit(c"set_keys", SIFT_CSET_LIMIT) as u32;
                    if sift_cset_build(keys.as_ptr(), nd, lim, (&raw mut a.blobs).cast()) {
                        a.any = true;
                        w.anysets = true;
                        let tag = opt_slice(a.blobs.data.cast::<u8>(), had + 1)[had];
                        a.kinds |= if tag == SIFT_CSET_EXACT {
                            SETS_EXACT
                        } else {
                            SETS_BLOOM
                        };
                    }
                }
            }
            offs[nsb + 1] = a.blobs.len as u64;
        }
        left += (unit_bytes / 100) * SIFT_CSET_FILTER_PCT.saturating_sub(pres_pct);
        for (c, (col, a)) in cols.iter().zip(sets.iter_mut()).enumerate() {
            if filter.get(c).copied() != Some(true) {
                continue;
            }
            let had = a.blobs.len as usize;
            if keys.len() < col.n as usize {
                keys.resize(col.n as usize, 0);
            }
            let nd = sift_cset_keys(col, keys.as_mut_ptr());
            if sift_cset_build_filter(keys.as_ptr(), nd, left, (&raw mut a.blobs).cast()) {
                left -= (a.blobs.len as usize) - had;
                a.any = true;
                w.anysets = true;
                a.kinds |= SETS_BLOOM;
                opt_slice_mut(a.off, nsb + 2)[nsb + 1] = a.blobs.len as u64;
            }
        }
    }
}
unsafe fn add_runs(
    w: &mut ColSegWriter,
    cols: &[SiftCPaggColC],
    addr: *const u64,
    unit_bytes: usize,
) {
    unsafe {
        if w.run.is_null() {
            return;
        }
        let ncols = (*w.schema).ncols as usize;
        let pres_pct = f1_limit(c"presence_pct", SIFT_CSET_PRES_PCT).max(0) as usize;
        let mut left = (unit_bytes / 100) * pres_pct;
        let nsb = w.nsb as usize;
        let heads = !w.keyed && w.setting >= SIFT_COL_FORMAT_PRESENCE as u8;
        let runs = opt_slice_mut(w.run, ncols);
        let scols = opt_slice((*w.schema).cols, ncols);
        for ((col, a), sdef) in cols.iter().zip(runs.iter_mut()).zip(scols) {
            if a.blobs.data.is_null() {
                continue;
            }
            let offs = opt_slice_mut(a.off, nsb + 2);
            let had = a.blobs.len as usize;
            offs[nsb] = had as u64;
            if sift_crun_build(sdef, col, addr, heads, (&raw mut a.blobs).cast()) {
                let len = (a.blobs.len as usize) - had;
                if w.pagg.table && len > left {
                    a.blobs.len = had as i32;
                } else {
                    left -= len.min(left);
                    a.any = true;
                    w.anyruns = true;
                    let hdr = &opt_slice(a.blobs.data.cast::<u8>(), had + 3)[had..];
                    w.anyheads |= hdr[2] != 0;
                    a.kinds |= if hdr[0] == SIFT_CRUN_ORD {
                        RUNS_ORD
                    } else {
                        RUNS_IDENT
                    };
                }
            }
            offs[nsb + 1] = a.blobs.len as u64;
        }
    }
}
fn add_hll(w: &mut ColSegWriter, cols: &[SiftCPaggColC]) {
    unsafe {
        if w.hll.is_null() {
            return;
        }
        let (ncols, nsb) = ((*w.schema).ncols as usize, w.nsb as usize);
        let scols = opt_slice((*w.schema).cols, ncols);
        let dicts = opt_slice(w.dict, ncols);
        let hlls = opt_slice_mut(w.hll, ncols);
        let mut tmp = vec![0u8; SIFT_HLL_MAX_BYTES];
        for (c, (col, a)) in cols.iter().zip(hlls.iter_mut()).enumerate() {
            if a.blobs.data.is_null() {
                continue;
            }
            let offs = opt_slice_mut(a.off, nsb + 2);
            offs[nsb] = a.blobs.len as u64;
            let n = sift_hll_build_buf(
                &scols[c],
                ptr::from_ref(col).cast(),
                dicts[c].cast(),
                tmp.as_mut_ptr(),
                SIFT_HLL_MAX_BYTES as u32,
            );
            if n > 0 {
                let _ = si_append((&raw mut a.blobs).cast(), &tmp[..(n as usize)]);
                a.any = true;
                w.anyhll = true;
                a.kinds |= u32::from(tmp[0]);
            }
            offs[nsb + 1] = a.blobs.len as u64;
        }
    }
}
fn add_excepts(
    w: &mut ColSegWriter,
    b: &SiftColBatchC,
    cols: &[SiftCPaggColC],
    cubeat: usize,
    ecubeat: usize,
) {
    unsafe {
        let (ncols, nsb) = ((*w.schema).ncols as usize, w.nsb as usize);
        let scols = opt_slice((*w.schema).cols, ncols);
        let bcols = opt_slice(b.col, ncols);
        let mut eoff = vec![ptr::null::<u32>(); ncols];
        let xcubeoff = opt_slice_mut(w.xcubeoff, nsb + 2);
        let xecubeoff = opt_slice_mut(w.xecubeoff, nsb + 2);
        xcubeoff[nsb] = w.xcube.len as u64;
        xecubeoff[nsb] = w.xecube.len as u64;
        for (slot, sdef) in eoff.iter_mut().zip(scols) {
            if sdef.parent >= 0 {
                *slot = bcols[sdef.parent as usize].eoff;
            }
        }
        if w.excepts {
            let got = sift_cpagg_excepts(
                w.schema,
                &w.pagg,
                cols.as_ptr(),
                eoff.as_ptr(),
                b.nrows,
                -1,
                w.cube.data.cast::<u8>().add(cubeat),
                ((w.cube.len as usize) - cubeat) as u32,
                w.ecube.data.cast::<u8>().add(ecubeat),
                ((w.ecube.len as usize) - ecubeat) as u32,
                (&raw mut w.xcube).cast(),
                (&raw mut w.xecube).cast(),
            );
            if got {
                w.anyexc = true;
            }
        }
        xcubeoff[nsb + 1] = w.xcube.len as u64;
        xecubeoff[nsb + 1] = w.xecube.len as u64;
    }
}
pub(crate) fn segw_add_preagg(
    w: &mut ColSegWriter,
    b: &SiftColBatchC,
    unit_bytes: usize,
) -> Result<(), SiftError> {
    unsafe {
        let schema = &*w.schema;
        let ncols = schema.ncols as usize;
        let scols = opt_slice(schema.cols, ncols);
        let inl = opt_slice(w.inl, ncols);
        let sets = opt_slice(w.set, ncols);
        let hlls = opt_slice(w.hll, ncols);
        let pts = opt_slice(w.pt, ncols);
        let dictmaps = opt_slice(w.dictmap, ncols);
        let nsb = w.nsb as usize;
        let zones = opt_slice(w.zones, (nsb + 1) * ncols);
        let mut dim = vec![false; ncols];
        for d in 0..(w.pagg.ndims as usize) {
            dim[w.pagg.dim[d].leaf as usize] = true;
        }
        for r in 0..(w.pagg.nrollups as usize) {
            for d in 0..(w.pagg.rollup[r].ndims as usize) {
                dim[w.pagg.rollup[r].dim[d] as usize] = true;
            }
        }
        let mut tk: Vec<Vec<i64>> = (0..ncols).map(|_| Vec::new()).collect();
        let mut cols: Vec<SiftCPaggColC> = Vec::with_capacity(ncols);
        for (c, v) in opt_slice(b.col, ncols).iter().enumerate() {
            let (def, is_inl) = (&scols[c], inl[c]);
            let mut col = SiftCPaggColC {
                key: v.key,
                nulls: v.nulls,
                ovf: v.ovf,
                n: v.n,
                ready: def.store != SIFT_COLS_VAR && !is_inl,
                ranged: false,
                lo: 0,
                hi: 0,
            };
            let need_remap = def.store == SIFT_COLS_STR
                && !is_inl
                && (dim[c]
                    || (!sets.is_empty() && !sets[c].blobs.data.is_null())
                    || (!hlls.is_empty() && !hlls[c].blobs.data.is_null())
                    || (!pts.is_empty() && (pts[c].want || pts[c].ord)));
            if need_remap {
                let mut remapped = vec![0i64; (v.n as usize).max(1)];
                let dmap = dictmaps[c];
                let vkeys = opt_slice(v.key, v.n as usize);
                for (i, &vk) in vkeys.iter().enumerate() {
                    remapped[i] = if bit_test(v.nulls, i as u32) {
                        0
                    } else {
                        i64::from(opt_slice(dmap, vk as usize + 1)[vk as usize])
                    };
                }
                col.key = remapped.as_ptr();
                tk[c] = remapped;
            }
            if def.store == SIFT_COLS_INT {
                let z = &zones[nsb * ncols + c];
                col.ranged = z.nvals > z.nnull;
                col.lo = z.min;
                col.hi = z.max;
                sift_cpagg_leaf_in(&col, z.min, z.max, w.lagg.add(nsb * ncols + c));
            }
            cols.push(col);
        }
        let cubeat = w.cube.len as usize;
        let ecubeat = w.ecube.len as usize;
        opt_slice_mut(w.cubeoff, nsb + 2)[nsb] = cubeat as u64;
        opt_slice_mut(w.ecubeoff, nsb + 2)[nsb] = ecubeat as u64;
        let scaled_bytes = if w.keyed && b.nrows < w.aim_rows {
            ((unit_bytes as u64) * u64::from(w.aim_rows) / u64::from(b.nrows)) as usize
        } else {
            unit_bytes
        };
        let ecube_ptr = if w.format >= PAGG_ECUBE_MINOR as u8 {
            (&raw mut w.ecube).cast()
        } else {
            ptr::null_mut()
        };
        sift_cpagg_cube(
            w.schema,
            &w.pagg,
            cols.as_ptr(),
            b.nrows,
            scaled_bytes,
            (&raw mut w.cube).cast(),
            ecube_ptr,
        );
        opt_slice_mut(w.cubeoff, nsb + 2)[nsb + 1] = w.cube.len as u64;
        opt_slice_mut(w.ecubeoff, nsb + 2)[nsb + 1] = w.ecube.len as u64;
        w.anymeaslen |= w.pagg.measlen && (w.ecube.len as usize) > ecubeat;
        add_excepts(w, b, &cols, cubeat, ecubeat);
        add_sets(w, &cols, unit_bytes);
        add_runs(w, &cols, b.keys, unit_bytes);
        add_hll(w, &cols);
        if !w.kt.is_null() {
            sift_ktab_add(w.kt, cols.as_ptr(), b.nrows);
        }
        add_points(w, b, &cols)?;
        segw_kg_add(w, &cols, b.nrows)?;
        drop(tk);
        Ok(())
    }
}
pub(crate) fn segw_add_vers(w: &mut ColSegWriter, b: &SiftColBatchC) {
    unsafe {
        if !b.hasver {
            return;
        }
        let nsb = w.nsb as usize;
        let vu = &mut opt_slice_mut(w.vunit, nsb + 1)[nsb];
        let mut first = true;
        let nr = b.nrows as usize;
        for (&x, &cm) in opt_slice(b.xmin, nr).iter().zip(opt_slice(b.cmin, nr)) {
            if x == 0 {
                vu.flags |= VU_FROZEN;
                continue;
            }
            if first || xid_precedes(x, vu.xmin_lo) {
                vu.xmin_lo = x;
            }
            if first || xid_precedes(vu.xmin_hi, x) {
                vu.xmin_hi = x;
            }
            if cm > vu.cmin_hi {
                vu.cmin_hi = cm;
            }
            first = false;
        }
        if first {
            return;
        }
        vu.flags |= VU_VEC;
        vu.off = w.vblob.len as u64;
        sift_cver_encode(b.xmin, b.nrows, (&raw mut w.vblob).cast());
        vu.xlen = ((w.vblob.len as u64) - vu.off) as u32;
        sift_cver_encode(b.cmin, b.nrows, (&raw mut w.vblob).cast());
        vu.clen = ((w.vblob.len as u64) - vu.off - u64::from(vu.xlen)) as u32;
        if !w.anyver || xid_precedes(vu.xmin_lo, w.vmin) {
            w.vmin = vu.xmin_lo;
        }
        if !w.anyver || xid_precedes(w.vmax, vu.xmin_hi) {
            w.vmax = vu.xmin_hi;
        }
        w.anyver = true;
    }
}
