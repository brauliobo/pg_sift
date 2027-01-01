use crate::abi::F1SchemaView;
use crate::abi::bm::{
    RUNS_IDENT, RUNS_ORD, SETS_BLOOM, SETS_EXACT, SETS_PRES, SIFT_COL_FORMAT_PRESENCE, SIFT_CPOINT_SEG_ROWS,
    SIFT_CPOINT_TID_MAXOFF, SIFT_CRUN_ORD, SIFT_CSET_EXACT, SIFT_CSET_FILTER_PCT, SIFT_CSET_LIMIT, SIFT_CSET_PRES_PCT,
    SIFT_CSET_RUNS, SIFT_HLL_MAX_BYTES, SiftMemTrackerC, VU_FROZEN, VU_VEC, pg_mem_init_sub,
};
use crate::common::xid_precedes;
use crate::core::spool::EntrySet;
use crate::core::ver::sift_cver_encode;
use crate::core::{SiftColBatchC, f1_limit};
use crate::pagg::build::{sift_cpagg_cube, sift_cpagg_excepts, sift_cpagg_leaf_in};
use crate::seg_write::groups::segw_kg_add;
use crate::seg_write::points::segw_drop_spool;
use crate::seg_write::{
    ColSegWriter, PAGG_ECUBE_MINOR, PointAcc, segw_elem_point, segw_gorder_grouped, segw_set_rows, tid_code,
};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR};
use crate::table::col::gorder::meta::sift_cgord_leaf_text;
use crate::table::col::ktab::sift_ktab_add;
use crate::table::col::runs::{PaggColumn, sift_crun_build};
use crate::table::col::setsum::{sift_cset_build, sift_cset_build_filter, sift_cset_build_pres, sift_cset_keys};
use crate::table::host_helpers::si_append;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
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
fn add_spooled(
    cx: &sift_abi::HostMemCtx,
    a: &mut PointAcc,
    v: &PaggColumn<'_>,
    rowkeys: &[u64],
) -> Result<(), SiftError> {
    if a.n + v.n > a.cap {
        a.cap = grow_cap(a.cap, a.n + v.n);
    }
    if v.nulls.is_some() && a.nn + v.n > a.ncap {
        a.ncap = grow_ncap(a.ncap, a.nn + v.n);
    }
    let keys = v.keys;
    for (i, &rk) in rowkeys.iter().enumerate() {
        if (rk & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
            a.bad = true;
            return Ok(());
        }
        let code = tid_code(rk);
        if v.is_null(i) {
            a.nulls.add(cx, 0, code)?;
            a.nn += 1;
            continue;
        }
        let k = keys[i];
        track_order(a, k, rk);
        a.vals.add(cx, k, code)?;
        a.n += 1;
    }
    Ok(())
}
pub(super) fn init_writer_sub_tracker(
    w: &ColSegWriter,
    name: &'static core::ffi::CStr,
) -> Result<SiftMemTrackerC, SiftError> {
    let mut mt = SiftMemTrackerC::default();
    pg_mem_init_sub(&mut mt, name, unsafe { w.scxt.as_ref() }, w.tracker.budget)?;
    Ok(mt)
}
fn add_points(w: &mut ColSegWriter, b: &SiftColBatchC, cols: &[PaggColumn<'_>]) -> Result<(), SiftError> {
    unsafe {
        let mut mt = init_writer_sub_tracker(w, c"col_writer_spool")?;
        if !w.pt.is_empty() {
            let schema = &w.schema;
            let ncols = schema.ncols();
            let scols = schema.cols();
            let inl = w.inl.as_slice();
            let bcols = opt_slice(b.col, ncols);
            let rowkeys = b.keys;
            let set_rows = segw_set_rows(w);
            let (scxt, pcxt) = (w.scxt.as_ptr(), w.pcxt.as_ptr());
            for (c, v) in cols.iter().enumerate().take(ncols) {
                let is_elem = segw_elem_point(w, c);
                let grouped = w.pt[c].ord && segw_gorder_grouped(w, c);
                let a = &mut w.pt[c];
                if !(a.want || a.ord) || a.bad {
                    continue;
                }
                let wt = a.tids || a.ord;
                let gv = if grouped { Some(&cols[(w.pagg.gorder_group - 1) as usize]) } else { None };
                a.spool = a.ord && !a.want && gv.is_none();
                if a.spool && !a.vals.initialized() {
                    let is_text = sift_cgord_leaf_text(&scols[c]);
                    a.vals = EntrySet::new(!is_text, set_rows);
                    a.nulls = EntrySet::new(true, set_rows);
                }
                if a.ord && inl[c] {
                    a.bad = true;
                }
                if v.has_ovf() || gv.is_some_and(PaggColumn::has_ovf) {
                    a.bad = true;
                }
                if !v.ready || gv.is_some_and(|g| !g.ready) || a.bad || w.rows + u64::from(v.n) >= SIFT_CPOINT_SEG_ROWS
                {
                    a.bad = true;
                    segw_drop_spool(a);
                    continue;
                }
                if a.spool {
                    add_spooled(&*scxt, a, v, opt_slice(rowkeys, v.n as usize))?;
                    if a.bad {
                        segw_drop_spool(a);
                    }
                    continue;
                }
                if a.n + v.n > a.cap {
                    a.cap = grow_cap(a.cap, a.n + v.n);
                    let cap = a.cap as usize;
                    a.key.grow(&*pcxt, cap)?;
                    if (a.want && !a.tids) || is_elem {
                        a.row.grow(&*pcxt, cap)?;
                    }
                    if wt {
                        a.tid.grow(&*pcxt, cap)?;
                    }
                }
                if a.ord && v.nulls.is_some() && a.nn + v.n > a.ncap {
                    a.ncap = grow_ncap(a.ncap, a.nn + v.n);
                    let ncap = a.ncap as usize;
                    a.ntid.grow(&*pcxt, ncap)?;
                    if gv.is_some() {
                        a.ngk.grow(&*pcxt, ncap)?;
                        a.ngok.grow(&*pcxt, ncap)?;
                    }
                }
                if gv.is_some() && a.n + v.n > a.gcap {
                    a.gcap = a.cap;
                    let gcap = a.gcap as usize;
                    a.gk.grow(&*pcxt, gcap)?;
                    a.gok.grow(&*pcxt, gcap)?;
                }
                let vkeys = v.keys;
                if is_elem {
                    let parent = scols[c].parent as usize;
                    let eoff = opt_slice(bcols[parent].eoff, b.nrows as usize + 1);
                    for r in 0..b.nrows {
                        let (j0, j1) = (eoff[r as usize], eoff[r as usize + 1]);
                        for j in j0..j1 {
                            if v.is_null(j as usize) {
                                continue;
                            }
                            let idx = a.n as usize;
                            a.key[idx] = vkeys[j as usize];
                            a.row[idx] = (w.rows as u32) + r;
                            a.n += 1;
                        }
                    }
                    continue;
                }
                let rks = if wt { opt_slice(rowkeys, v.n as usize) } else { &[] };
                let gkeys = gv.map_or(&[][..], |g| g.keys);
                for i in 0..v.n {
                    let ii = i as usize;
                    let rk = if wt { rks[ii] } else { 0 };
                    if wt && (rk & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                        a.bad = true;
                        break;
                    }
                    if v.is_null(i as usize) {
                        if a.ord {
                            let ni = a.nn as usize;
                            if let Some(g) = gv {
                                let gnull = g.is_null(i as usize);
                                a.ngok[ni] = u8::from(!gnull);
                                a.ngk[ni] = if gnull { 0 } else { gkeys[ii] };
                            }
                            a.ntid[ni] = rk;
                            a.nn += 1;
                        }
                        continue;
                    }
                    let idx = a.n as usize;
                    if let Some(g) = gv {
                        let gnull = g.is_null(i as usize);
                        a.gok[idx] = u8::from(!gnull);
                        a.gk[idx] = if gnull { 0 } else { gkeys[ii] };
                    }
                    let k = vkeys[ii];
                    if a.ord {
                        track_order(a, k, rk);
                    }
                    a.key[idx] = k;
                    if wt {
                        a.tid[idx] = rk;
                    }
                    if !a.row.is_empty() {
                        a.row[idx] = (w.rows as u32) + i;
                    }
                    a.n += 1;
                }
            }
        }
        crate::leaf::segment_callbacks::pg_mem_assert_within(&mut mt)?;
        Ok(())
    }
}
fn add_sets(w: &mut ColSegWriter, cols: &[PaggColumn<'_>], unit_bytes: usize) -> Result<(), SiftError> {
    unsafe {
        if w.set.is_empty() {
            return Ok(());
        }
        let ncols = w.schema.ncols();
        let pres_pct = f1_limit(c"presence_pct", SIFT_CSET_PRES_PCT).max(0) as usize;
        let mut left = (unit_bytes / 100) * pres_pct;
        let mut keys: Vec<i64> = Vec::new();
        let mut filter: Vec<bool> = Vec::new();
        let nsb = w.nsb as usize;
        let sets = &mut w.set[..];
        for (c, (col, a)) in cols.iter().zip(sets.iter_mut()).enumerate() {
            if a.blobs.data.is_null() {
                continue;
            }
            let offs = &mut a.off;
            offs[nsb] = a.blobs.len as u64;
            if col.ready && col.n > 1 {
                if w.pagg.pres[c]
                    && let Some(set) = sift_cset_build_pres(col, left)
                {
                    si_append((&raw mut a.blobs).cast(), &set)?;
                    left -= set.len();
                    a.any = true;
                    w.anysets = true;
                    w.anypres = true;
                    a.kinds |= SETS_PRES;
                    if set[0] == SIFT_CSET_RUNS {
                        w.anyrunl = true;
                    }
                } else if w.pagg.pres[c] && w.pagg.keyauto {
                    if filter.is_empty() {
                        filter.resize(ncols, false);
                    }
                    filter[c] = true;
                } else if w.pagg.set[c] && !w.pagg.keyauto {
                    sift_cset_keys(col, &mut keys);
                    let lim = f1_limit(c"set_keys", SIFT_CSET_LIMIT) as u32;
                    if let Some(set) = sift_cset_build(&keys, lim) {
                        si_append((&raw mut a.blobs).cast(), &set)?;
                        a.any = true;
                        w.anysets = true;
                        a.kinds |= if set[0] == SIFT_CSET_EXACT { SETS_EXACT } else { SETS_BLOOM };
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
            sift_cset_keys(col, &mut keys);
            if let Some(set) = sift_cset_build_filter(&keys, left) {
                si_append((&raw mut a.blobs).cast(), &set)?;
                left -= set.len();
                a.any = true;
                w.anysets = true;
                a.kinds |= SETS_BLOOM;
                a.off[nsb + 1] = a.blobs.len as u64;
            }
        }
        Ok(())
    }
}
unsafe fn add_runs(
    w: &mut ColSegWriter,
    cols: &[PaggColumn<'_>],
    addr: Option<&[u64]>,
    unit_bytes: usize,
) -> Result<(), SiftError> {
    unsafe {
        if w.run.is_empty() {
            return Ok(());
        }
        let pres_pct = f1_limit(c"presence_pct", SIFT_CSET_PRES_PCT).max(0) as usize;
        let mut left = (unit_bytes / 100) * pres_pct;
        let nsb = w.nsb as usize;
        let heads = !w.keyed && w.setting >= SIFT_COL_FORMAT_PRESENCE as u8;
        let runs = &mut w.run[..];
        let scols = w.schema.cols();
        for ((col, a), sdef) in cols.iter().zip(runs.iter_mut()).zip(scols) {
            if a.blobs.data.is_null() {
                continue;
            }
            let offs = &mut a.off;
            let had = a.blobs.len as usize;
            offs[nsb] = had as u64;
            let addresses = if heads { addr.unwrap_or_default() } else { &[] };
            if let Some(run) = sift_crun_build(sdef, col, addresses)
                && (!w.pagg.table || run.len() <= left)
            {
                si_append((&raw mut a.blobs).cast(), &run)?;
                left = left.saturating_sub(run.len());
                a.any = true;
                w.anyruns = true;
                w.anyheads |= run[2] != 0;
                a.kinds |= if run[0] == SIFT_CRUN_ORD { RUNS_ORD } else { RUNS_IDENT };
            }
            offs[nsb + 1] = a.blobs.len as u64;
        }
        Ok(())
    }
}
/// # Safety
/// The column and optional dictionary must own readable arrays of their advertised lengths.
pub(crate) unsafe fn unit_hll(
    def: &crate::table::col::api::SiftColDef,
    col: &PaggColumn<'_>,
    dict: Option<&crate::table::col::dict::SiftCDictC>,
) -> Option<Vec<u8>> {
    unsafe {
        if !col.ready || col.has_ovf() {
            return None;
        }
        let keys = col.keys;
        let data = if def.store == SIFT_COLS_STR && !keys.is_empty() {
            let d = dict.filter(|d| !d.off.is_null() && !d.bytes.is_null())?;
            Some((opt_slice(d.off, d.n as usize + 1), opt_slice(d.bytes, d.nbytes)))
        } else {
            None
        };
        sift_hll_build_buf(def, keys, col.nulls.unwrap_or_default(), data)
    }
}
fn add_hll(w: &mut ColSegWriter, cols: &[PaggColumn<'_>]) -> Result<(), SiftError> {
    unsafe {
        if w.hll.is_empty() {
            return Ok(());
        }
        let nsb = w.nsb as usize;
        let scols = w.schema.cols();
        let dicts = w.dict.as_slice();
        let hlls = &mut w.hll[..];
        for (c, (col, a)) in cols.iter().zip(hlls.iter_mut()).enumerate() {
            if a.blobs.data.is_null() {
                continue;
            }
            let offs = &mut a.off;
            offs[nsb] = a.blobs.len as u64;
            if let Some(tmp) = unit_hll(&scols[c], col, dicts[c].map(|p| p.as_ref()))
                .filter(|v| !v.is_empty() && v.len() <= SIFT_HLL_MAX_BYTES)
            {
                si_append((&raw mut a.blobs).cast(), &tmp)?;
                a.any = true;
                w.anyhll = true;
                a.kinds |= u32::from(tmp[0]);
            }
            offs[nsb + 1] = a.blobs.len as u64;
        }
        Ok(())
    }
}
fn add_excepts(
    w: &mut ColSegWriter,
    b: &SiftColBatchC,
    cols: &[PaggColumn<'_>],
    cubeat: usize,
    ecubeat: usize,
) -> Result<(), SiftError> {
    unsafe {
        let (ncols, nsb) = (w.schema.ncols(), w.nsb as usize);
        let scols = w.schema.cols();
        let bcols = opt_slice(b.col, ncols);
        let mut eoff: Vec<Option<&[u32]>> = vec![None; ncols];
        let xcubeoff = &mut w.xcubeoff;
        let xecubeoff = &mut w.xecubeoff;
        xcubeoff[nsb] = w.xcube.len as u64;
        xecubeoff[nsb] = w.xecube.len as u64;
        for (slot, sdef) in eoff.iter_mut().zip(scols) {
            if sdef.parent >= 0 {
                let p = bcols[sdef.parent as usize].eoff;
                if !p.is_null() {
                    *slot = Some(opt_slice(p, b.nrows as usize + 1));
                }
            }
        }
        if w.excepts {
            let cbytes = opt_slice(w.cube.data.cast::<u8>().add(cubeat), (w.cube.len as usize) - cubeat);
            let ebytes = opt_slice(w.ecube.data.cast::<u8>().add(ecubeat), (w.ecube.len as usize) - ecubeat);
            let got = sift_cpagg_excepts(
                Some(F1SchemaView::from_ref(&w.schema)),
                &w.pagg,
                cols,
                &eoff,
                b.nrows,
                -1,
                cbytes,
                ebytes,
                &mut *(&raw mut w.xcube).cast(),
                &mut *(&raw mut w.xecube).cast(),
            )?;
            if got {
                w.anyexc = true;
            }
        }
        xcubeoff[nsb + 1] = w.xcube.len as u64;
        xecubeoff[nsb + 1] = w.xecube.len as u64;
        Ok(())
    }
}
pub(crate) fn segw_add_preagg(w: &mut ColSegWriter, b: &SiftColBatchC, unit_bytes: usize) -> Result<(), SiftError> {
    unsafe {
        let schema = &w.schema;
        let ncols = schema.ncols();
        let scols = schema.cols();
        let inl = w.inl.as_slice();
        let sets = &w.set[..];
        let hlls = &w.hll[..];
        let pts = w.pt.as_slice();
        let dictmaps = w.dictmap.as_slice();
        let nsb = w.nsb as usize;
        let zones = &w.zones;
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
        let mut cols: Vec<PaggColumn<'_>> = Vec::with_capacity(ncols);
        for (c, (v, remapped)) in opt_slice(b.col, ncols).iter().zip(&mut tk).enumerate() {
            let (def, is_inl) = (&scols[c], inl[c]);
            let mut col = PaggColumn {
                keys: opt_slice(v.key, v.n as usize),
                nulls: v.nulls.words(v.n),
                ovf: v.ovf.words(v.n),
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
                remapped.resize(v.n as usize, 0);
                let dmap = &dictmaps[c];
                let vkeys = col.keys;
                for (i, &vk) in vkeys.iter().enumerate() {
                    remapped[i] = if v.nulls.get(i as u32) { 0 } else { i64::from(dmap[vk as usize]) };
                }
                col.keys = remapped;
            }
            if def.store == SIFT_COLS_INT {
                let z = &zones[nsb * ncols + c];
                col.ranged = z.nvals > z.nnull;
                col.lo = z.min;
                col.hi = z.max;
                sift_cpagg_leaf_in(&col, z.min, z.max, &mut w.lagg[nsb * ncols + c]);
            }
            cols.push(col);
        }
        let cubeat = w.cube.len as usize;
        let ecubeat = w.ecube.len as usize;
        w.cubeoff[nsb] = cubeat as u64;
        w.ecubeoff[nsb] = ecubeat as u64;
        let scaled_bytes = if w.keyed && b.nrows < w.aim_rows {
            ((unit_bytes as u64) * u64::from(w.aim_rows) / u64::from(b.nrows)) as usize
        } else {
            unit_bytes
        };
        let ecube_opt = (w.format >= PAGG_ECUBE_MINOR as u8).then(|| &mut *(&raw mut w.ecube).cast());
        sift_cpagg_cube(
            Some(F1SchemaView::from_ref(&w.schema)),
            &w.pagg,
            &cols,
            b.nrows,
            scaled_bytes,
            &mut *(&raw mut w.cube).cast(),
            ecube_opt,
        )?;
        w.cubeoff[nsb + 1] = w.cube.len as u64;
        w.ecubeoff[nsb + 1] = w.ecube.len as u64;
        w.anymeaslen |= w.pagg.measlen && (w.ecube.len as usize) > ecubeat;
        add_excepts(w, b, &cols, cubeat, ecubeat)?;
        add_sets(w, &cols, unit_bytes)?;
        let addr = (!b.keys.is_null()).then(|| opt_slice(b.keys, b.nrows as usize));
        add_runs(w, &cols, addr, unit_bytes)?;
        add_hll(w, &cols)?;
        if let Some(kt) = w.kt.map(|mut p| p.as_mut()) {
            sift_ktab_add(kt, &cols, b.nrows)?;
        }
        add_points(w, b, &cols)?;
        segw_kg_add(w, &cols, b.nrows)?;
        drop(tk);
        Ok(())
    }
}
pub(crate) fn segw_add_vers(w: &mut ColSegWriter, b: &SiftColBatchC) -> Result<(), SiftError> {
    unsafe {
        if !b.hasver {
            return Ok(());
        }
        let nsb = w.nsb as usize;
        let vu = &mut w.vunit[nsb];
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
            return Ok(());
        }
        vu.flags |= VU_VEC;
        vu.off = w.vblob.len as u64;
        si_append((&raw mut w.vblob).cast(), &sift_cver_encode(opt_slice(b.xmin, nr)))?;
        vu.xlen = ((w.vblob.len as u64) - vu.off) as u32;
        si_append((&raw mut w.vblob).cast(), &sift_cver_encode(opt_slice(b.cmin, nr)))?;
        vu.clen = ((w.vblob.len as u64) - vu.off - u64::from(vu.xlen)) as u32;
        if !w.anyver || xid_precedes(vu.xmin_lo, w.vmin) {
            w.vmin = vu.xmin_lo;
        }
        if !w.anyver || xid_precedes(w.vmax, vu.xmin_hi) {
            w.vmax = vu.xmin_hi;
        }
        w.anyver = true;
        Ok(())
    }
}
