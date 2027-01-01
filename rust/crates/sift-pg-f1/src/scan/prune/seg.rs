use super::*;
use crate::seg::segment::Segment;
use sift_abi::bits::{bit_set, bit_test, words_for};
pub(in crate::scan) unsafe fn scan_keep_cached_impl(
    src: &mut SiftColSourceC,
    tree: Pruning<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let (cols, flags) = (src.schema().cols(), src.flags);
        if !tree.preds.is_empty() && flags & SIFT_COLO_POINTS != 0 && flags & SIFT_COLO_POINT_ROWS == 0
            || tree.preds.iter().any(|p| sift_colw_is_wide_pred(&cols[p.col as usize], p))
        {
            return Ok(false);
        }
        if src.sig_gen > 0 && src.sig.matches(tree) {
            return Ok(true);
        }
        let sig = ZoneKey::capture(tree, cols);
        if src.sigcx.is_null() {
            src.sigcx = crate::common::allocset_create(src.mcxt.as_ref(), c"sift column keep cache")?.into_raw();
        } else {
            sift_r3_mcxt_reset(src.sigcx);
        }
        src.sig = sig;
        src.sig_gen += 1;
        Ok(true)
    }
}
unsafe fn prune_points_once(
    src: &mut SiftColSourceC,
    seg: Segment<'_>,
    c: &mut ColCursor,
    preds: &[SiftColPredC],
) -> Result<(), SiftError> {
    unsafe {
        let sigcx = src.sigcx;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sigcx);
        let mut keep = core::mem::take(&mut c.cache.keep);
        let res = (|| -> Result<(), SiftError> {
            let scols = seg.columns();

            for (i, pi) in preds.iter().enumerate() {
                let def = &scols[pi.col as usize];
                if cseg_point_count(seg, pi.col) == 0 || sift_colw_is_wide_pred(def, pi) {
                    continue;
                }
                let t = prune_test(src, seg, pi, Some(i))?;
                if scan_prune_point_impl(src, seg, c, i as i32, pi.col, &t, &mut keep)? && def.parent < 0 {
                    break;
                }
            }
            if c.prow.is_none() && !c.ptids {
                let mut ranges = vec![None; preds.len()];
                for (i, pi) in preds.iter().enumerate() {
                    let def = &scols[pi.col as usize];
                    if def.store == SIFT_COLS_STR || sift_colw_is_wide_pred(def, pi) {
                        continue;
                    }
                    let t = prune_test(src, seg, pi, Some(i))?;
                    ranges[i] = bounds(&t);
                }
                let combined = range_cols(scols.len(), preds, &ranges);
                prune_groups(src, c, preds, &ranges, &combined, &mut keep)?;
            }
            Ok(())
        })();
        c.cache.keep = keep;
        res
    }
}
unsafe fn prune_new_words(
    src: &mut SiftColSourceC,
    seg: Segment<'_>,
    c: &mut ColCursor,
    tree: Pruning<'_>,
    w0: u32,
    w1: u32,
) -> Result<(), SiftError> {
    let nsb = seg.nsb;
    let mut w = w0;
    loop {
        if w >= w1 {
            break;
        }
        if bit_test(&c.done, w as usize) {
            w += 1;
            continue;
        }
        let mut e = w;
        for k in w..w1 {
            if bit_test(&c.done, k as usize) {
                break;
            }
            bit_set(&mut c.done, k as usize);
            e = k + 1;
        }
        let mut br = PruneRange { ulo: w * 64, uhi: (e * 64).min(nsb), setcut: &mut c.cache.setcut };
        unsafe { tree.apply(src, seg, &mut c.cache.keep, &mut br, None, true)? };
        w = e;
    }
    Ok(())
}
pub(in crate::scan) unsafe fn scan_prune_segment_impl(
    src: &mut SiftColSourceC,
    c: &mut ColCursor,
    tree: Pruning<'_>,
    sb_lo: u32,
    sb_hi: u32,
    cached: bool,
) -> Result<(), SiftError> {
    unsafe {
        let seg = Segment::from_ref(c.segment.as_ref());
        let (nsb, seg_gen, flags, sig_gen) = (seg.nsb, seg.entry.seg_gen, src.flags, src.sig_gen);
        let was_cached = core::mem::replace(&mut c.cached, cached);
        let ulo = crate::seg::core::sift_cseg_unit_lower_bound(&*seg, sb_lo);
        let uhi = if sb_hi == u32::MAX { nsb } else { crate::seg::core::sift_cseg_unit_lower_bound(&*seg, sb_hi) };
        src.hvalid = false;
        c.cur = ulo;
        c.end = uhi;
        c.lazy = None;
        let cache_miss = !was_cached || !cached || c.cgen != sig_gen || c.cseg_gen != seg_gen;
        if cache_miss {
            c.prow = None;
            c.ptids = false;
            c.ptidv = None;
        }

        if cached {
            if cache_miss {
                c.cache.reset(nsb);
                c.done.clear();
                c.done.resize(words_for(words_for(nsb as usize)), 0);
                c.cgen = sig_gen;
                c.cseg_gen = seg_gen;
                if (flags & SIFT_COLO_POINT_ROWS) != 0 {
                    let listed = tree.preds.iter().any(|p| cseg_point_count(seg, p.col) > 0);
                    if listed {
                        prune_new_words(src, seg, c, tree, 0, nsb.div_ceil(64))?;
                    }
                    prune_points_once(src, seg, c, tree.preds)?;
                }
            }
            prune_new_words(src, seg, c, tree, ulo / 64, uhi.div_ceil(64))?;
            return Ok(());
        }
        let mut masks = core::mem::take(&mut c.scan);
        masks.reset(nsb);
        let mut pr = PruneRange { ulo, uhi, setcut: &mut masks.setcut };
        let top = (flags & SIFT_COLO_POINTS != 0).then_some(&mut *c);
        tree.apply(src, seg, &mut masks.keep, &mut pr, top, false)?;
        c.scan = masks;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_zone_rows(
    src: &SiftColSourceC,
    tests_sl: &[SiftColZoneTestC],
    col: c_int,
    desc: bool,
    want: u64,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let scols = src.schema().cols();
        let ranked = scols[col as usize].store == SIFT_COLS_INT;

        let mut zu = Vec::<(i64, i64, u32)>::new();
        let mut rows = 0u64;
        for cur in &src.cursors {
            let seg = cur.segment();
            for (uu, sb) in seg.units().iter().enumerate() {
                let u = uu as u32;
                let mut kept = true;
                for tt in tests_sl {
                    if scols[tt.col as usize].store != SIFT_COLS_INT {
                        continue;
                    }
                    let z = cseg_zone(seg, tt.col, u)?;
                    let hit =
                        tt.nvals == 0 || tt.vals[..tt.nvals.max(0) as usize].iter().any(|&v| v >= z.min && v <= z.max);
                    if !(hit && z.min <= tt.hi && z.max >= tt.lo) {
                        kept = false;
                        break;
                    }
                }
                if !kept {
                    continue;
                }
                let z = cseg_zone(seg, col, u)?;
                let urows = sb.nrows;
                if z.nvals == 0 || !ranked {
                    rows += u64::from(urows);
                } else {
                    let lo_v = if desc { !z.max } else { z.min };
                    let hi_v = if desc { !z.min } else { z.max };
                    zu.push((lo_v, hi_v, urows));
                }
            }
        }
        sift_host::sort::sort_by_key(&mut zu[..], |&(_, hi_v, _)| hi_v);
        let mut before = 0u64;
        let mut cut = i64::MAX;
        for &(_, hi_v, urows) in &zu {
            if before >= want {
                break;
            }
            before += u64::from(urows);
            cut = hi_v;
        }
        for &(lo_v, _, urows) in &zu {
            if before < want || lo_v <= cut {
                rows += u64::from(urows);
            }
        }
        for m in &src.mem {
            rows += u64::from(m.b.as_ref().nrows);
        }
        *out = rows;
        Ok(())
    }
}
