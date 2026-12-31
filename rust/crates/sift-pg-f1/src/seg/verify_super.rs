use crate::abi::F1SchemaView;
use crate::abi::bm::{
    SIFT_COL_MAX_COLS, SIFT_COLD_SCOPE, SIFT_SUPER_KEY_ROWS, SIFT_SUPER_MAX_FAN, SUPER_KMAGIC, SiftColSBRefC,
    SuperHeaderC, sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_si_init,
};
use crate::common::host_out;
use crate::common::zero_si;
use crate::core::{SIFT_COLENC_ISTR, SIFT_PAGEMASK_WORDS, SiftCChunkC, SiftCUnitViewC};
use crate::pagg::rollup_read::{sift_cpagg_check, sift_cpagg_leaves};
use crate::pagg::super_leaf::{sift_cpagg_super_cube, sift_cpagg_super_leaf};
use crate::pagg::types::{
    SIFT_CAGG_SUMSQ_OVF, SiftCAggC, SiftCSuperLeafC, sift_cdsets_build, sift_cdsets_leaves, sift_cdsets_ordinal,
};
use crate::pg::mcxt::host_mcxt_reset;
use crate::seg::core::cseg_unit;
use crate::seg::pagg::{unit_agg, unit_cube};
use crate::seg::pagg_super::{
    SuperPart, group_has_rollup, group_set_kinds, group_sets, read_page_masks, super_blob, super_header, super_leaf_ok,
    super_range,
};
use crate::seg::pagg_super_exports::super_agg;
use crate::seg::segment::Segment;
use crate::seg::zone_prune::leaf_zones;
use crate::seg::{SIFT_COL_PAD, seg_corrupt, sift_r3_cchunk_decode, sift_r3_cunit_chunk};
use crate::table::col::api::{SIFT_COLS_INT, SiftColDef};
use crate::table::col::runs::SiftCPaggColC;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
#[allow(clippy::too_many_arguments)]
fn verify_merged_cube_matches(
    s: Segment<'_>,
    cx: sift_pg_base::pg::McxtRef<'_>,
    k: u32,
    first: u32,
    n: u32,
    require_multi: bool,
    err_label: &str,
) -> Result<(), SiftError> {
    unsafe {
        let cx = cx.as_ptr();
        let unit_cubes =
            (first..first + n).map(|u| Ok(unit_cube(s, u)?.to_vec())).collect::<Result<Vec<_>, SiftError>>()?;
        let anycube = unit_cubes.iter().any(|cube| !cube.is_empty());
        let ptrs: Vec<*const u8> =
            unit_cubes.iter().map(|v| if v.is_empty() { ptr::null() } else { v.as_ptr() }).collect();
        let lens: Vec<u32> = unit_cubes.iter().map(|v| v.len() as u32).collect();
        let mut want = zero_si();
        sift_r3_si_init(cx, &mut want)?;
        if (require_multi && n < 2)
            || !anycube
            || !sift_cpagg_super_cube(
                F1SchemaView::from_ptr(s.schema),
                opt_slice(ptrs.as_ptr(), n as usize),
                opt_slice(lens.as_ptr(), n as usize),
                n,
                (&raw mut want).cast(),
            )?
        {
            want.len = 0;
        }
        let got = super_blob(s, k, SuperPart::Merged)?;
        let same = (want.len as usize) == got.len()
            && (got.is_empty() || crate::guard::opt_slice(want.data.cast::<u8>(), want.len.max(0) as usize) == &*got);
        if !same {
            return Err(seg_corrupt(format!("The {err_label} {k} differs from the cubes of its units.")));
        }
        Ok(())
    }
}
fn alloc_needed_vecs<T: Clone + Default>(ncols: usize, need: &[bool], len: usize) -> Vec<Vec<T>> {
    (0..ncols).map(|c| if need[c] { vec![T::default(); len] } else { Vec::new() }).collect()
}
fn verify_key_cube(
    s: Segment<'_>,
    k: u32,
    first: u32,
    units: &[SiftColSBRefC],
    defs: &[SiftColDef],
    rows: u32,
) -> Result<(), SiftError> {
    unsafe {
        use sift_pg_base::pg::McxtOps;
        let (n, ncols) = (units.len() as u32, defs.len());
        let schema_view = F1SchemaView::from_ptr(s.schema);
        let cur = sift_pg_base::pg::McxtRef::from_raw(sift_r3_mcxt_current());
        verify_merged_cube_matches(s, cur, k, first, n, false, "merged part of the cube of key group")?;
        let read = |part| Ok::<_, SiftError>(super_blob(s, k, part)?.to_vec());
        let (x, e) = (read(SuperPart::Extra)?, read(SuperPart::Rollup)?);
        let sets = group_sets(s, k)?;
        let (dc, ds) = sets.as_ref().map_or((&[][..], &[][..]), |sets| (sets.days(), sets.sets()));
        let (has_rollup, dset_mask) = (group_has_rollup(s, k)?, group_set_kinds(s, k)?);
        let has_sets = dset_mask != 0;
        if has_rollup != !e.is_empty() {
            return Err(seg_corrupt(format!(
                "The rollup of the rows of key group {k} is flagged and absent, or present and not flagged."
            )));
        }
        if has_sets != !ds.is_empty() || ds.is_empty() != dc.is_empty() {
            return Err(seg_corrupt(format!(
                "The id sets of key group {k} are flagged and absent, or present and not flagged, or have no cells of days."
            )));
        }
        if x.is_empty() && e.is_empty() && ds.is_empty() {
            return Ok(());
        }
        let mut need = [false; SIFT_COL_MAX_COLS];
        let mut sleaf = [0i32; SIFT_COL_MAX_COLS];
        let (mut scal, mut ns) = (-1i32, 0i32);
        if (!x.is_empty() || !e.is_empty()) && !sift_cpagg_leaves(schema_view, &x, &e, need.as_mut_ptr()) {
            return Err(seg_corrupt(format!("The cube of key group {k} does not decode.")));
        }
        if !ds.is_empty() {
            ns = sift_cdsets_leaves(schema_view, ds.as_ptr(), ds.len() as u32, &mut scal, sleaf.as_mut_ptr());
            if ns < 0 {
                return Err(seg_corrupt(format!("The id sets of key group {k} do not decode.")));
            }
        }
        if !sift_cpagg_leaves(schema_view, dc, &[], need.as_mut_ptr()) {
            return Err(seg_corrupt(format!("The cells of days of key group {k} do not decode.")));
        }
        let mut want_mask = 0u32;
        for &lf in sleaf.iter().take(ns.max(0) as usize) {
            need[lf as usize] = true;
            want_mask |= 1u32 << sift_cdsets_ordinal(schema_view, lf);
        }
        if want_mask != dset_mask {
            return Err(seg_corrupt(format!(
                "The leaves of the id sets of key group {k} are not those its word says."
            )));
        }
        if ns > 0 {
            need[scal as usize] = true;
        }
        let words = (rows as usize) / 64 + 2;
        let mut val_vecs: Vec<Vec<i64>> = alloc_needed_vecs(ncols, &need, (rows as usize) + SIFT_COL_PAD / 8);
        let mut null_vecs: Vec<Vec<u64>> = alloc_needed_vecs(ncols, &need, words);
        let mut ovf_vecs: Vec<Vec<u64>> = alloc_needed_vecs(ncols, &need, words);
        let mut ready = [true; SIFT_COL_MAX_COLS];
        let mut at = 0u32;
        for (i, unit) in units.iter().enumerate() {
            let u = first + i as u32;
            let nrows = unit.nrows;
            let record = cseg_unit(s, u)?;
            let mut v = SiftCUnitViewC::default();
            if !record.parse(&mut v) {
                return Err(seg_corrupt(format!("Unit {u} of key group {k} does not parse.")));
            }
            for (c, def) in defs.iter().enumerate() {
                if !need[c] {
                    continue;
                }
                let mut ch = SiftCChunkC::default();
                let ok_ch = host_out(false, |output, err| sift_r3_cunit_chunk(&v, c as i32, &mut ch, output, err))?;
                if !ok_ch || ch.n != nrows {
                    return Err(seg_corrupt(format!(
                        "Unit {u} of key group {k} has no chunk of {nrows} rows for leaf {c}, which its cube reads."
                    )));
                }
                sift_pg_base::host_result!(sift_r3_cchunk_decode(&ch, val_vecs[c][at as usize..].as_mut_ptr()))?;
                let words = nrows.div_ceil(64) as usize;
                for (dst, src) in [(&mut null_vecs[c], ch.nulls), (&mut ovf_vecs[c], ch.ovf)] {
                    let bitmap = opt_slice(src, words);
                    crate::common::append_bitmap(dst, at, bitmap, nrows);
                }
                let store = def.store;
                ready[c] = ready[c] && store != crate::table::col::api::SIFT_COLS_VAR && ch.enc != SIFT_COLENC_ISTR;
            }
            at += nrows;
        }
        let mut cols: Vec<SiftCPaggColC> = Vec::with_capacity(ncols);
        for c in 0..ncols {
            if need[c] {
                cols.push(SiftCPaggColC {
                    key: val_vecs[c].as_ptr(),
                    nulls: null_vecs[c].as_ptr(),
                    ovf: ovf_vecs[c].as_ptr(),
                    n: rows,
                    ready: ready[c],
                    ranged: false,
                    lo: 0,
                    hi: 0,
                });
            } else {
                cols.push(SiftCPaggColC {
                    key: ptr::null(),
                    nulls: ptr::null(),
                    ovf: ptr::null(),
                    n: 0,
                    ready: false,
                    ranged: false,
                    lo: 0,
                    hi: 0,
                });
            }
        }
        if (!x.is_empty() || !e.is_empty())
            && !sift_cpagg_check(
                schema_view,
                cols.as_ptr(),
                rows,
                x.as_ptr(),
                x.len() as u32,
                e.as_ptr(),
                e.len() as u32,
                i32::from(s.entry.format),
            )
        {
            return Err(seg_corrupt(format!(
                "The dims and the rollup of the rows of key group {k} differ from the rows of its units."
            )));
        }
        if !dc.is_empty()
            && !sift_cpagg_check(
                schema_view,
                cols.as_ptr(),
                rows,
                dc.as_ptr(),
                dc.len() as u32,
                ptr::null(),
                0,
                i32::from(s.entry.format),
            )
        {
            return Err(seg_corrupt(format!("The cells of days of key group {k} differ from the rows of its units.")));
        }
        if ns > 0 {
            let mut built = zero_si();
            sift_r3_si_init(cur.as_ptr(), &mut built)?;
            sift_cdsets_build(schema_view, cols.as_ptr(), rows, scal, sleaf.as_ptr(), ns, (&raw mut built).cast())?;
            let same_ds = (built.len as usize) == ds.len()
                && crate::guard::opt_slice(built.data.cast::<u8>(), built.len.max(0) as usize) == ds;
            if !same_ds {
                return Err(seg_corrupt(format!("The id sets of key group {k} differ from the rows of its units.")));
            }
        }
        Ok(())
    }
}
fn verify_key_units(
    k: u32,
    first: u32,
    units: &[SiftColSBRefC],
    nulls: &[u32],
    mins: &[i64],
    maxs: &[i64],
) -> Result<u32, SiftError> {
    let mut rows = 0u64;
    for (i, unit) in units.iter().enumerate() {
        let u = first as usize + i;
        if nulls[u] != 0 || mins[u] != maxs[u] || mins[u] != mins[first as usize] {
            return Err(seg_corrupt(format!(
                "Unit {u} of key group {k} does not hold the scope key of the group alone."
            )));
        }
        rows += u64::from(unit.nrows);
    }
    if rows > u64::from(SIFT_SUPER_KEY_ROWS) {
        return Err(seg_corrupt(format!("The key group {k} holds {rows} rows.")));
    }
    Ok(rows as u32)
}
pub(crate) fn verify_super(s: Segment<'_>) -> Result<(), SiftError> {
    unsafe {
        use sift_pg_base::pg::McxtOps;
        let Some(SuperHeaderC { magic, nsu: count, .. }) = super_header(s)?.map(|units| units.header) else {
            return Ok(());
        };
        let keyed = magic == SUPER_KMAGIC;
        let cur = sift_r3_mcxt_current();
        let cx = sift_r3_mcxt_create(cur, c"sift col verify superunits", false)?;
        let cx_ref = sift_pg_base::pg::McxtRef::from_raw(cx);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res = (|| -> Result<(), SiftError> {
            let (defs, directory) = (s.columns(), s.units());
            let scope_key = defs.iter().rposition(|def| def.flags & SIFT_COLD_SCOPE != 0);
            for u in 0..s.nsb {
                let record = cseg_unit(s, u)?;
                let mut pm = [[0u64; SIFT_PAGEMASK_WORDS]];
                read_page_masks(s, u, &mut pm)?;
                let [pm] = pm;
                let mut v = SiftCUnitViewC::default();
                let ok_pm = record.parse(&mut v)
                    && if v.keyed {
                        let tail_zero = pm[1..].iter().all(|&w| w == 0);
                        pm[0] == ((u64::from(v.kblk1) << 32) | u64::from(v.kblk0)) && tail_zero
                    } else {
                        v.pagemask == pm
                    };
                if !ok_pm {
                    return Err(seg_corrupt(format!(
                        "The page mask of unit {u} in the superunit block is not the unit's."
                    )));
                }
                crate::pg::error::check_interrupts()?;
            }
            let mut ua = vec![SiftCAggC::default(); SIFT_SUPER_MAX_FAN];
            for k in 0..count {
                let (first, n) = super_range(s, k)?;
                for (c, def) in defs.iter().enumerate() {
                    if !super_leaf_ok(def) {
                        continue;
                    }
                    for (i, ua_i) in ua.iter_mut().enumerate().take(n as usize) {
                        *ua_i = unit_agg(s, c as i32, first + (i as u32))?;
                    }
                    let mut want_leaf = SiftCSuperLeafC::default();
                    let want_ok = n >= 2
                        && sift_cpagg_super_leaf(
                            opt_slice(ua.as_ptr(), n as usize),
                            def.store == SIFT_COLS_INT,
                            &mut want_leaf,
                        );
                    let got_leaf = super_agg(s, c as i32, k)?;
                    let got_ok = got_leaf.is_some();
                    let got_leaf = got_leaf.unwrap_or_default();
                    let mismatch = want_ok != got_ok
                        || (want_ok
                            && (got_leaf.nvals != want_leaf.nvals
                                || got_leaf.nnull != want_leaf.nnull
                                || got_leaf.min != want_leaf.min
                                || got_leaf.max != want_leaf.max
                                || got_leaf.sum.lo != want_leaf.sum_lo
                                || (got_leaf.sum.hi as u64) != want_leaf.sum_hi
                                || got_leaf.sumsq.lo != want_leaf.sumsq_lo
                                || (got_leaf.sumsq.hi as u64) != want_leaf.sumsq_hi
                                || got_leaf.flags != (want_leaf.flags & SIFT_CAGG_SUMSQ_OVF)
                                || got_leaf.zflags != want_leaf.zflags));
                    if mismatch {
                        return Err(seg_corrupt(format!(
                            "The summary of leaf {c} in superunit {k} differs from its units."
                        )));
                    }
                }
                if keyed {
                    let key =
                        scope_key.ok_or_else(|| seg_corrupt("The segment has key groups and no derived scope key."))?;
                    let units = &directory[first as usize..][..n as usize];
                    let z = leaf_zones(s, key as i32)?;
                    let rows = verify_key_units(k, first, units, z.nnull, z.min, z.max)?;
                    verify_key_cube(s, k, first, units, defs, rows)?;
                } else {
                    verify_merged_cube_matches(s, cx_ref, k, first, n, true, "cube of superunit")?;
                }
                host_mcxt_reset(cx)?;
                crate::pg::error::check_interrupts()?;
            }
            Ok(())
        })();
        drop(_old_mcxt);
        pg_mcxt_delete(cx);
        res
    }
}
