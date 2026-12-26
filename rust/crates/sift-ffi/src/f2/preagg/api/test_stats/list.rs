//! List-lookup test report scanners split from `test_stats`.

use super::*;

#[allow(unused_imports)]
use crate::f2::consts::SEC_DERIVED_LIST;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_LEAF_BASE;
use crate::f2::preagg::common::SIFT_PAG_NBINS;
use crate::f2::preagg::common::SIFT_PDIM_MONTH;
const DLP_OFF_HDR: usize = 24;
const DLP_OFF_PREAGG: usize = 272;
const DLH_OFF_FK_LEAF: usize = 104;
const DLH_OFF_N_OUT: usize = 110;
const DLH_OFF_PREAGG_OFF: usize = 156;
const DLH_OFF_PREAGG_LEN: usize = 160;

/// Reports lookup list cells for a part (`sift_rs_test_derived_list_report_part`).
pub unsafe extern "C" fn sift_rs_test_derived_list_report_part(
    rel: *mut c_void,
    part: *const CPart,
    rsi: *mut c_void,
    snap: *mut c_void,
    paired: bool,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let dl = sift_derived_list_open(rel, part.cast());
        if dl.is_null() {
            return;
        }
        let ndims: usize = if paired { 2 } else { 1 };
        let hdr_base = dl.cast::<u8>().add(DLP_OFF_HDR);
        let n_out = usize::from(*hdr_base.add(DLH_OFF_N_OUT));
        if ndims > n_out {
            sift_derived_list_close(dl);
            return;
        }
        let pa = *dl
            .cast::<u8>()
            .add(DLP_OFF_PREAGG)
            .cast::<*const CPreaggPart>();
        let d0 = sift_derived_list_dict(dl.cast(), 0);
        let d1 = if paired {
            sift_derived_list_dict(dl.cast(), 1)
        } else {
            ptr::null()
        };
        let current = sift_derived_list_mvcc_ok(dl, snap);
        for k in 0..c_int::from((*pa).hdr.ncubes) {
            let cd = &(*pa).cube[k as usize];
            if usize::from(cd.ndims) != ndims
                || cd.dim_leaf[0] != SIFT_DERIVED_LEAF_BASE
                || (paired && cd.dim_leaf[1] != SIFT_DERIVED_LEAF_BASE + 1)
            {
                continue;
            }
            let csz = pag_cell_size(cd);
            let bins_sz = if cd.bin_meas != 0 {
                SIFT_PAG_NBINS * size_of::<u32>()
            } else {
                0
            };
            let fact_off = size_of::<SiftPreaggGroupHdr>()
                + usize::from(cd.nmeasures) * size_of::<SiftPreaggMeasure>()
                + bins_sz;
            let meas_base = fact_off + size_of::<u64>();
            let fact_bins_off =
                meas_base + usize::from(cd.nmeasures) * size_of::<SiftPreaggMeasure>();
            for g in 0..(*pa).hdr.ngranules {
                let mut gran = MaybeUninit::<CPreaggGran>::zeroed().assume_init();
                sift_preagg_gran_read(rel, pa, k, g, &mut gran);
                for i in 0..(gran.ncells as usize) {
                    let cell = gran.cells.cast::<u8>().add(i * csz);
                    let gh = &*cell.cast::<SiftPreaggGroupHdr>();
                    let n0 = (gh.dim_null_mask & 1) != 0;
                    let (p0, l0) = if !n0 {
                        let code = gh.keys[0] as usize;
                        let o0 = *(*d0).off.add(code);
                        let o1 = *(*d0).off.add(code + 1);
                        ((*d0).bytes.add(o0 as usize).cast_const(), o1 - o0)
                    } else {
                        (ptr::null(), 0)
                    };
                    let n1 = !paired || (gh.dim_null_mask & 2) != 0;
                    let (p1, l1) = if paired && !n1 {
                        let code = gh.keys[1] as usize;
                        let o0 = *(*d1).off.add(code);
                        let o1 = *(*d1).off.add(code + 1);
                        ((*d1).bytes.add(o0 as usize).cast_const(), o1 - o0)
                    } else {
                        (ptr::null(), 0)
                    };
                    let fact_cnt = *cell.add(fact_off).cast::<u64>() as i64;
                    let has_bm = cd.bin_meas != 0;
                    let fsum = if has_bm {
                        let pm = &*cell
                            .add(
                                meas_base
                                    + usize::from(cd.bin_meas - 1) * size_of::<SiftPreaggMeasure>(),
                            )
                            .cast::<SiftPreaggMeasure>();
                        f64::from_bits(pm.words[0]) + f64::from_bits(pm.words[1])
                    } else {
                        0.0
                    };
                    let bins_ptr = if has_bm {
                        cell.add(fact_bins_off).cast::<u32>()
                    } else {
                        ptr::null()
                    };
                    sift_host_test_list_emit_cell(
                        rsi,
                        p0,
                        l0,
                        n0,
                        p1,
                        l1,
                        n1,
                        fact_cnt,
                        has_bm,
                        fsum,
                        has_bm,
                        bins_ptr,
                        current,
                        (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0,
                    );
                }
                if !gran.cells.is_null() {
                    host_free(gran.cells);
                }
            }
        }
        sift_derived_list_close(dl);
    }
}

/// Reports lookup list cubes for a part (`sift_rs_test_derived_list_report_cubes`).
pub unsafe extern "C" fn sift_rs_test_derived_list_report_cubes(
    rel: *mut c_void,
    part: *const CPart,
    rsi: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let dl = sift_derived_list_open(rel, part.cast());
        let sec = sift_part_section(part.cast(), SEC_DERIVED_LIST);
        if dl.is_null() {
            return;
        }
        let hdr_base = dl.cast::<u8>().add(DLP_OFF_HDR);
        let fk_leaf = *hdr_base.add(DLH_OFF_FK_LEAF).cast::<u16>();
        let preagg_off = *hdr_base.add(DLH_OFF_PREAGG_OFF).cast::<u32>();
        let preagg_len = *hdr_base.add(DLH_OFF_PREAGG_LEN).cast::<u64>();
        let pa = *dl
            .cast::<u8>()
            .add(DLP_OFF_PREAGG)
            .cast::<*const CPreaggPart>();
        let ng = (*pa).hdr.ngranules;
        let bytes = ((ng as usize) + 1) * size_of::<u32>();
        for k in 0..usize::from((*pa).hdr.ncubes) {
            let cd = &(*pa).cube[k];
            let dir = host_alloc_bytes(bytes, false).cast::<u32>();
            sift_part_read_section_bytes(
                rel,
                part.cast(),
                sec,
                u64::from(preagg_off) + u64::from(cd.gran_dir_off),
                bytes as u64,
                dir.cast(),
            );
            let mut covered = 0i32;
            for g in 0..(ng as usize) {
                if *dir.add(g + 1) > *dir.add(g) {
                    covered += 1;
                }
            }
            let mut derived = 0i32;
            let mut fk = false;
            let mut month = false;
            for d in 0..usize::from(cd.ndims) {
                if cd.dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE {
                    derived += 1;
                }
                if cd.dim_leaf[d] == fk_leaf {
                    fk = true;
                }
                if cd.dim_kind[d] == SIFT_PDIM_MONTH {
                    month = true;
                }
            }
            let nd = i32::from(cd.ndims);
            let ok = nd == derived || (fk && month && nd == derived + 2);
            sift_host_test_list_emit_cube(
                rsi,
                (*part).hdr.part_gen as i64,
                ng as i32,
                covered,
                ok,
                preagg_len as i64,
            );
            host_free(dir.cast());
        }
        sift_derived_list_close(dl);
    }
}
