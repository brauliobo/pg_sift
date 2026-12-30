use super::*;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn scan_keep_cached_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
) -> Result<bool, SiftError> {
    unsafe {
        let (cols, flags, sig_gen, sigzone, mut sigcx, mcxt) = {
            let sp = &*src;
            (
                (*sp.schema).cols,
                sp.flags,
                sp.sig_gen,
                sp.sigzone,
                sp.sigcx,
                sp.mcxt,
            )
        };
        let n = npreds.max(0) as usize;
        let preds_sl = opt_slice(preds, n);
        for pi in preds_sl {
            if sift_colw_is_wide_pred(cols.add(pi.col as usize), pi) {
                return Ok(false);
            }
            if (flags & SIFT_COLO_POINTS) != 0 && (flags & SIFT_COLO_POINT_ROWS) == 0 {
                return Ok(false);
            }
        }
        if sig_gen > 0 && sigzone == zones && sig_same(src, preds, npreds) {
            return Ok(true);
        }
        if sigcx.is_null() {
            sift_pg_base::host_result!(allocset_create(
                mcxt,
                c"sift column keep cache".as_ptr(),
                &mut sigcx
            ))?;
            (*src).sigcx = sigcx;
        } else {
            sift_r3_mcxt_reset(sigcx);
        }
        let sig =
            pg_alloc(sigcx, n.max(1) * size_of::<SiftColPredC>(), 8, true)? as *mut SiftColPredC;
        let sigsrc = pg_alloc(sigcx, n.max(1) * size_of::<*const SiftColValueC>(), 8, true)?
            as *mut *const SiftColValueC;
        let sig_sl = opt_slice_mut(sig, n);
        let sigsrc_sl = opt_slice_mut(sigsrc, n);
        for (i, pi) in preds_sl.iter().enumerate() {
            let nv = pi.nvals.max(0) as usize;
            let v = pg_alloc(sigcx, nv.max(1) * size_of::<SiftColValueC>(), 8, true)?
                as *mut SiftColValueC;
            let v_sl = opt_slice_mut(v, nv);
            v_sl.copy_from_slice(opt_slice(pi.vals, nv));
            if pred_bytes(src, pi.col) {
                for vj in v_sl {
                    if vj.len > 0 {
                        let s = pg_alloc(sigcx, vj.len as usize, 1, false)? as *mut u8;
                        sift_pg_base::guard::copy_opt(vj.v as *const u8, s, vj.len as usize);
                        vj.v = s as usize;
                    }
                }
            }
            sig_sl[i] = SiftColPredC {
                col: pi.col,
                op: pi.op,
                nvals: pi.nvals,
                vals: v,
                collid: 0,
                exc_pass: false,
            };
            sigsrc_sl[i] = pi.vals;
        }
        let sigtest = pg_alloc(sigcx, n.max(1) * size_of::<*mut SiftCTestC>(), 8, true)?
            as *mut *mut SiftCTestC;
        let sp = &mut *src;
        sp.sig = sig;
        sp.sigsrc = sigsrc;
        sp.nsig = npreds;
        sp.sigtest = sigtest;
        sp.sigzone = zones;
        sp.sig_gen = sig_gen + 1;
        Ok(true)
    }
}
pub unsafe fn sift_rs_scan_keep_cached(
    src: *mut crate::abi::src::SiftColSourceC,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let r = unsafe { scan_keep_cached_impl(src, preds, npreds, zones)? };
    *out = r;
    Ok(())
}
unsafe fn prune_points_once(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    c: &mut ColCursorC,
    preds: *const SiftColPredC,
    npreds: usize,
) -> Result<(), SiftError> {
    unsafe {
        let sigcx = (*(src as *const SiftColSourceC)).sigcx;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sigcx);
        let res = (|| -> Result<(), SiftError> {
            let schema = &*(*seg).schema;
            let scols = opt_slice(schema.cols, schema.ncols as usize);
            let preds_sl = opt_slice(preds, npreds);
            for (i, pi) in preds_sl.iter().enumerate() {
                let def = &scols[pi.col as usize];
                if cseg_point_count(seg, pi.col) == 0 || sift_colw_is_wide_pred(def, pi) {
                    continue;
                }
                let mut t = SiftCTestC::default();
                if def.store == SIFT_COLS_STR {
                    seg_test_impl(src, seg, def, pi, &mut t)?;
                } else {
                    num_test(src, def, preds, i, true, &mut t)?;
                }
                if scan_prune_point_impl(src, seg, c, i as i32, pi.col, &t, c.ckeep)?
                    && def.parent < 0
                {
                    break;
                }
            }
            if c.prow.is_null() && !c.ptids {
                let mut lo = vec![0i64; npreds.max(1)];
                let mut hi = vec![0i64; npreds.max(1)];
                let mut range = vec![false; npreds.max(1)];
                let mut gdone = vec![false; npreds.max(1)];
                for (i, pi) in preds_sl.iter().enumerate() {
                    let def = &scols[pi.col as usize];
                    if def.store == SIFT_COLS_STR || sift_colw_is_wide_pred(def, pi) {
                        continue;
                    }
                    let mut t = SiftCTestC::default();
                    num_test(src, def, preds, i, true, &mut t)?;
                    range[i] = t.kind == COL_TEST_RANGE;
                    lo[i] = t.lo;
                    hi[i] = t.hi;
                }
                let c_ckeep = c.ckeep;
                prune_groups(
                    src, seg, c, preds, npreds, &lo, &hi, &range, c_ckeep, &mut gdone,
                )?;
            }
            Ok(())
        })();
        drop(_old_mcxt);
        res
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn prune_new_words(
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    preds: *const SiftColPredC,
    npreds: usize,
    zones: *const SiftColPruneC,
    nzones: usize,
    w0: u32,
    w1: u32,
) -> Result<(), SiftError> {
    unsafe {
        let seg = c.seg;
        let nsb = (*(seg as *const SiftColSegmentC)).nsb;
        let mut w = w0;
        loop {
            if w >= w1 {
                break;
            }
            if bit_test(c.cdone, w) {
                w += 1;
                continue;
            }
            let mut e = w;
            for k in w..w1 {
                if bit_test(c.cdone, k) {
                    break;
                }
                bit_set(c.cdone, k);
                e = k + 1;
            }
            let br = PruneRangeC {
                ulo: w * 64,
                uhi: (e * 64).min(nsb),
                setcut: c.csetcut,
                top: ptr::null_mut(),
            };
            prune_preds(src, seg, preds, npreds, c.ckeep, &br, true)?;
            for z in opt_slice(zones, nzones) {
                prune_zone(src, seg, z, c.ckeep, &br)?;
            }
            w = e;
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn scan_prune_segment_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
    nzones: c_int,
    sb_lo: u32,
    sb_hi: u32,
    cached: bool,
) -> Result<(), SiftError> {
    unsafe {
        let seg = c.seg;
        let (nsb, seg_gen, flags, sig_gen, sigcx) = {
            let sg = &*seg;
            let sp = &*src;
            (sg.nsb, sg.entry.seg_gen, sp.flags, sp.sig_gen, sp.sigcx)
        };
        let nw = col_nwords(nsb as usize);
        let ulo = crate::seg::core::sift_cseg_unit_lower_bound(&*seg, sb_lo);
        let uhi = if sb_hi == u32::MAX {
            nsb
        } else {
            crate::seg::core::sift_cseg_unit_lower_bound(&*seg, sb_hi)
        };
        (*src).hvalid = false;
        c.cur = ulo;
        c.end = uhi;
        c.ps = ptr::null_mut();
        let cache_miss = !cached || c.cgen != sig_gen || c.cseg != seg || c.cseg_gen != seg_gen;
        if cache_miss {
            c.prow = ptr::null_mut();
            c.ptids = false;
            c.ptidv = ptr::null_mut();
            c.nptidv = 0;
        }
        let np = npreds.max(0) as usize;
        let nz = nzones.max(0) as usize;
        if cached {
            if cache_miss {
                c.ckeep = pg_alloc(sigcx, nw * size_of::<u64>(), 8, false)?.cast();
                sift_pg_base::zero::fill_bytes(c.ckeep, 0xFF, nw);
                if (nsb % 64) != 0 {
                    opt_slice_mut(c.ckeep, nw)[(nsb / 64) as usize] = (1u64 << (nsb % 64)) - 1;
                }
                c.csetcut = pg_alloc(sigcx, nw * size_of::<u64>(), 8, true)?.cast();
                c.cdone = pg_alloc(sigcx, nw * size_of::<u64>(), 8, true)?.cast();
                c.cgen = sig_gen;
                c.cseg = seg;
                c.cseg_gen = seg_gen;
                if (flags & SIFT_COLO_POINT_ROWS) != 0 {
                    let listed = opt_slice(preds, np)
                        .iter()
                        .any(|p| cseg_point_count(seg, p.col) > 0);
                    if listed {
                        prune_new_words(src, c, preds, np, zones, nz, 0, nsb.div_ceil(64))?;
                    }
                    prune_points_once(src, seg, c, preds, np)?;
                }
            }
            prune_new_words(src, c, preds, np, zones, nz, ulo / 64, uhi.div_ceil(64))?;
            c.keep = c.ckeep;
            c.setcut = c.csetcut;
            return Ok(());
        }
        let setcut = pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, true)? as *mut u64;
        let keep = pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, true)? as *mut u64;
        sift_pg_base::zero::fill_bytes(keep, 0xFF, nw);
        if (nsb % 64) != 0 {
            opt_slice_mut(keep, nw)[(nsb / 64) as usize] = (1u64 << (nsb % 64)) - 1;
        }
        c.keep = keep;
        let pr = PruneRangeC {
            ulo,
            uhi,
            setcut,
            top: if (flags & SIFT_COLO_POINTS) != 0 {
                c as *mut ColCursorC
            } else {
                ptr::null_mut()
            },
        };
        let zr = PruneRangeC {
            ulo,
            uhi,
            setcut,
            top: ptr::null_mut(),
        };
        prune_preds(src, seg, preds, np, keep, &pr, false)?;
        for z in opt_slice(zones, nz) {
            prune_zone(src, seg, z, keep, &zr)?;
        }
        c.setcut = setcut;
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_scan_prune_segment(
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
    nzones: c_int,
    sb_lo: u32,
    sb_hi: u32,
    cached: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        scan_prune_segment_impl(
            src, &mut *c, preds, npreds, zones, nzones, sb_lo, sb_hi, cached,
        )
    }
}
pub unsafe fn sift_rs_col_zone_rows(
    src: *mut crate::abi::src::SiftColSourceC,
    tests: *const SiftColZoneTestC,
    ntests: c_int,
    col: c_int,
    desc: bool,
    want: u64,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sp = &*src;
        let schema = &*sp.schema;
        let scols = opt_slice(schema.cols, schema.ncols as usize);
        let segs = opt_slice(sp.seg as *const ColCursorC, sp.nseg as usize);
        let mems = opt_slice(sp.mem, sp.nmem as usize);
        let ranked = scols[col as usize].store == SIFT_COLS_INT;
        let nt = ntests.max(0) as usize;
        let tests_sl = opt_slice(tests, nt);
        let mut zu = Vec::<(i64, i64, u32)>::new();
        let mut rows = 0u64;
        for cur in segs {
            let seg = cur.seg;
            let sg = &*seg;
            for (uu, sb) in opt_slice(sg.sbdir, sg.nsb as usize).iter().enumerate() {
                let u = uu as u32;
                let mut kept = true;
                for tt in tests_sl {
                    if scols[tt.col as usize].store != SIFT_COLS_INT {
                        continue;
                    }
                    let z: SiftCZoneC =
                        sift_pg_base::guard::host_out(FromZeros::new_zeroed(), |output, eb| {
                            cseg_zone_try(seg, tt.col, u, output, eb)
                        })?;
                    let hit = tt.nvals == 0
                        || tt.vals[..tt.nvals.max(0) as usize]
                            .iter()
                            .any(|&v| v >= z.min && v <= z.max);
                    if !(hit && z.min <= tt.hi && z.max >= tt.lo) {
                        kept = false;
                        break;
                    }
                }
                if !kept {
                    continue;
                }
                let z: SiftCZoneC =
                    sift_pg_base::guard::host_out(FromZeros::new_zeroed(), |output, eb| {
                        cseg_zone_try(seg, col, u, output, eb)
                    })?;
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
        for m in mems {
            rows += u64::from((*m.b).nrows);
        }
        *out = rows;
        Ok(())
    }
}
