use super::*;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn scan_keep_cached_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
) -> Result<bool, SiftError> {
    unsafe {
        let sp = src as *mut SiftColSourceC;
        let (cols, flags, sig_gen, sigzone, mut sigcx, mcxt) = (
            (*(*sp).schema).cols,
            (*sp).flags,
            (*sp).sig_gen,
            (*sp).sigzone,
            (*sp).sigcx,
            (*sp).mcxt,
        );
        let n = npreds.max(0) as usize;
        for pi in sift_pg_base::guard::opt_slice(preds, n) {
            if sift_colw_is_wide_pred(cols.add(pi.col as usize), &*pi) {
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
            (*sp).sigcx = sigcx;
        } else {
            sift_r3_mcxt_reset(sigcx);
        }
        let sig =
            pg_alloc(sigcx, n.max(1) * size_of::<SiftColPredC>(), 8, true)? as *mut SiftColPredC;
        let sigsrc = pg_alloc(sigcx, n.max(1) * size_of::<*const SiftColValueC>(), 8, true)?
            as *mut *const SiftColValueC;
        for (i, pi) in sift_pg_base::guard::opt_slice(preds, n).iter().enumerate() {
            let nv = pi.nvals.max(0) as usize;
            let v = pg_alloc(sigcx, nv.max(1) * size_of::<SiftColValueC>(), 8, true)?
                as *mut SiftColValueC;
            if nv > 0 {
                ptr::copy_nonoverlapping(pi.vals, v, nv);
            }
            let is_str = pred_bytes(src, pi.col);
            if is_str {
                for j in 0..nv {
                    let vj = &mut *v.add(j);
                    if vj.len > 0 {
                        let s = pg_alloc(sigcx, vj.len as usize, 1, false)? as *mut u8;
                        ptr::copy_nonoverlapping(vj.v as *const u8, s, vj.len as usize);
                        vj.v = s as usize;
                    }
                }
            }
            *sig.add(i) = SiftColPredC {
                col: pi.col,
                op: pi.op,
                nvals: pi.nvals,
                vals: v,
                collid: 0,
                exc_pass: false,
            };
            *sigsrc.add(i) = pi.vals;
        }
        let sigtest = pg_alloc(sigcx, n.max(1) * size_of::<*mut SiftCTestC>(), 8, true)?
            as *mut *mut SiftCTestC;
        (*sp).sig = sig;
        (*sp).sigsrc = sigsrc;
        (*sp).nsig = npreds;
        (*sp).sigtest = sigtest;
        (*sp).sigzone = zones;
        (*sp).sig_gen = sig_gen + 1;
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
        let old = sift_r3_mcxt_switch(sigcx);
        let res = (|| -> Result<(), SiftError> {
            let cols = (*(*(seg as *const SiftColSegmentC)).schema).cols;
            for i in 0..npreds {
                let pi = &*preds.add(i);
                let def = cols.add(pi.col as usize);
                if cseg_point_count(seg, pi.col) == 0 || sift_colw_is_wide_pred(def, &*pi) {
                    continue;
                }
                let mut t = SiftCTestC::default();
                if (*def).store == SIFT_COLS_STR {
                    seg_test_impl(src, seg, def, pi, &mut t)?;
                } else {
                    num_test(src, def, preds, i, true, &mut t)?;
                }
                if scan_prune_point_impl(src, seg, c, i as i32, pi.col, &t, c.ckeep)?
                    && (*def).parent < 0
                {
                    break;
                }
            }
            if c.prow.is_null() && !c.ptids {
                let mut lo = vec![0i64; npreds.max(1)];
                let mut hi = vec![0i64; npreds.max(1)];
                let mut range = vec![false; npreds.max(1)];
                let mut gdone = vec![false; npreds.max(1)];
                for i in 0..npreds {
                    let pi = &*preds.add(i);
                    let def = cols.add(pi.col as usize);
                    if (*def).store == SIFT_COLS_STR || sift_colw_is_wide_pred(def, &*pi) {
                        continue;
                    }
                    let mut t = SiftCTestC::default();
                    num_test(src, def, preds, i, true, &mut t)?;
                    range[i] = t.kind == COL_TEST_RANGE;
                    lo[i] = t.lo;
                    hi[i] = t.hi;
                }
                let c_ckeep = c.ckeep;
                prune_groups(crate::scan::prune::PruneGroupsArgs {
                    src,
                    seg,
                    c,
                    preds,
                    npreds,
                    lo: &lo,
                    hi: &hi,
                    range: &range,
                    keep: c_ckeep,
                    gdone: &mut gdone,
                })?;
            }
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        res
    }
}
struct PruneNewWordsArgs<'a0> {
    src: *mut crate::abi::src::SiftColSourceC,
    c: &'a0 mut ColCursorC,
    preds: *const SiftColPredC,
    npreds: usize,
    zones: *const SiftColPruneC,
    nzones: usize,
    w0: u32,
    w1: u32,
}
unsafe fn prune_new_words(
    PruneNewWordsArgs {
        src,
        c,
        preds,
        npreds,
        zones,
        nzones,
        w0,
        w1,
    }: PruneNewWordsArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let seg = c.seg;
        let nsb = (*(seg as *const SiftColSegmentC)).nsb;
        let mut w = w0;
        while w < w1 {
            if bit_test(c.cdone, w) {
                w += 1;
                continue;
            }
            let mut e = w;
            while e < w1 && !bit_test(c.cdone, e) {
                bit_set(c.cdone, e);
                e += 1;
            }
            let br = PruneRangeC {
                ulo: w * 64,
                uhi: (e * 64).min(nsb),
                setcut: c.csetcut,
                top: ptr::null_mut(),
            };
            prune_preds(src, seg, preds, npreds, c.ckeep, &br, true)?;
            for i in 0..nzones {
                prune_zone(src, seg, &*zones.add(i), c.ckeep, &br)?;
            }
            w = e;
        }
        Ok(())
    }
}
pub(crate) struct ScanPruneSegmentImplArgs<'a0> {
    pub(crate) src: *mut crate::abi::src::SiftColSourceC,
    pub(crate) c: &'a0 mut ColCursorC,
    pub(crate) preds: *const SiftColPredC,
    pub(crate) npreds: c_int,
    pub(crate) zones: *const SiftColPruneC,
    pub(crate) nzones: c_int,
    pub(crate) sb_lo: u32,
    pub(crate) sb_hi: u32,
    pub(crate) cached: bool,
}
pub(crate) unsafe fn scan_prune_segment_impl(
    ScanPruneSegmentImplArgs {
        src,
        c,
        preds,
        npreds,
        zones,
        nzones,
        sb_lo,
        sb_hi,
        cached,
    }: ScanPruneSegmentImplArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let seg = c.seg;
        let sp = src as *mut SiftColSourceC;
        let (nsb, seg_gen, flags, sig_gen, sigcx) = {
            let sg = &*(seg as *const SiftColSegmentC);
            (
                sg.nsb,
                sg.entry.seg_gen,
                (*sp).flags,
                (*sp).sig_gen,
                (*sp).sigcx,
            )
        };
        let nw = col_nwords(nsb as usize);
        let ulo = crate::seg::core::sift_cseg_unit_lower_bound(&*seg, sb_lo);
        let uhi = if sb_hi == u32::MAX {
            nsb
        } else {
            crate::seg::core::sift_cseg_unit_lower_bound(&*seg, sb_hi)
        };
        (*sp).hvalid = false;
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
                ptr::write_bytes(c.ckeep, 0xFF, nw);
                if (nsb % 64) != 0 {
                    *c.ckeep.add((nsb / 64) as usize) = (1u64 << (nsb % 64)) - 1;
                }
                c.csetcut = pg_alloc(sigcx, nw * size_of::<u64>(), 8, true)?.cast();
                c.cdone = pg_alloc(sigcx, nw * size_of::<u64>(), 8, true)?.cast();
                c.cgen = sig_gen;
                c.cseg = seg;
                c.cseg_gen = seg_gen;
                if (flags & SIFT_COLO_POINT_ROWS) != 0 {
                    let mut listed = false;
                    for i in 0..np {
                        let col = (*preds.add(i)).col;
                        listed |= cseg_point_count(seg, col) > 0;
                    }
                    if listed {
                        prune_new_words(PruneNewWordsArgs {
                            src,
                            c,
                            preds,
                            npreds: np,
                            zones,
                            nzones: nz,
                            w0: 0,
                            w1: nsb.div_ceil(64),
                        })?;
                    }
                    prune_points_once(src, seg, c, preds, np)?;
                }
            }
            prune_new_words(PruneNewWordsArgs {
                src,
                c,
                preds,
                npreds: np,
                zones,
                nzones: nz,
                w0: ulo / 64,
                w1: uhi.div_ceil(64),
            })?;
            c.keep = c.ckeep;
            c.setcut = c.csetcut;
            return Ok(());
        }
        let setcut = pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, true)? as *mut u64;
        let keep = pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, true)? as *mut u64;
        ptr::write_bytes(keep, 0xFF, nw);
        if (nsb % 64) != 0 {
            *keep.add((nsb / 64) as usize) = (1u64 << (nsb % 64)) - 1;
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
        for i in 0..nz {
            prune_zone(src, seg, &*zones.add(i), keep, &zr)?;
        }
        c.setcut = setcut;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsScanPruneSegmentArgs<'a0> {
    pub src: *mut crate::abi::src::SiftColSourceC,
    pub c: &'a0 mut ColCursorC,
    pub preds: *const SiftColPredC,
    pub npreds: c_int,
    pub zones: *const SiftColPruneC,
    pub nzones: c_int,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub cached: bool,
}
pub unsafe fn sift_rs_scan_prune_segment(
    SiftRsScanPruneSegmentArgs {
        src,
        c,
        preds,
        npreds,
        zones,
        nzones,
        sb_lo,
        sb_hi,
        cached,
    }: SiftRsScanPruneSegmentArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        scan_prune_segment_impl(ScanPruneSegmentImplArgs {
            src,
            c: &mut *c,
            preds,
            npreds,
            zones,
            nzones,
            sb_lo,
            sb_hi,
            cached,
        })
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
        let (cols, nseg, seg_arr, nmem, mem_arr) = {
            let sp = &*(src as *const SiftColSourceC);
            (
                (*sp.schema).cols,
                sp.nseg as usize,
                sp.seg as *const ColCursorC,
                sp.nmem as usize,
                sp.mem,
            )
        };
        let ranked = (*cols.add(col as usize)).store == SIFT_COLS_INT;
        let nt = ntests.max(0) as usize;
        let mut zu = Vec::<(i64, i64, u32)>::new();
        let mut rows = 0u64;
        for i in 0..nseg {
            let seg = (*seg_arr.add(i)).seg;
            let (nsb, sbdir) = {
                let sg = &*(seg as *const SiftColSegmentC);
                (sg.nsb, sg.sbdir)
            };
            for u in 0..nsb {
                let mut kept = true;
                for tt in sift_pg_base::guard::opt_slice(tests, nt) {
                    if (*cols.add(tt.col as usize)).store != SIFT_COLS_INT {
                        continue;
                    }
                    let z: SiftCZoneC =
                        sift_pg_base::guard::host_out(FromZeros::new_zeroed(), |output, eb| {
                            cseg_zone_try(seg, tt.col, u, output, eb)
                        })?;
                    let mut hit = tt.nvals == 0;
                    for vi in 0..(tt.nvals.max(0) as usize) {
                        if tt.vals[vi] >= z.min && tt.vals[vi] <= z.max {
                            hit = true;
                            break;
                        }
                    }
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
                let urows = (*sbdir.add(u as usize)).nrows;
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
        for i in 0..nmem {
            rows += u64::from((*(*mem_arr.add(i)).b).nrows);
        }
        *out = rows;
        Ok(())
    }
}
