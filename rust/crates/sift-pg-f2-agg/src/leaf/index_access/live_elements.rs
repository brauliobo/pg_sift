use super::*;
use crate::leaf::pg_req::scan;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use core::mem::size_of;
use sift_f2_preagg::wire::measure::PreaggMeasure;
pub unsafe fn sift_r3_pg_live_elem_is_group_replace(p: *const c_void) -> bool {
    let flags: u8 = unsafe { (*p.cast::<CSiftColDeltaPatch>()).flags }; // SiftColDeltaPatch.flags
    (flags & 0x20) != 0 // SIFT_CDCOL_GROUP_REPLACE == (1 << 5)
}
pub unsafe fn sift_r3_pg_live_elem_part_ncols(o: *const CSiftF2GranOffer) -> c_int {
    let part = unsafe { (*o).part };
    unsafe { (*part).hdr.ncols as c_int }
}
pub unsafe fn sift_r3_pg_live_elem_pag_cell_size(cd: *const CSiftPreaggCubeDesc) -> u32 {
    unsafe { (*cd).cell_size() as u32 }
}
pub unsafe fn sift_r3_pg_live_elem_walk_group(
    p: *const c_void,
    cb: unsafe extern "C" fn(
        u16,
        u32,
        bool,
        u32,
        u32,
        *const sift_pg_agg_exec::f2_proj::CSiftCell,
        *mut c_void,
    ),
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_cdi_walk_group(
            p.cast_mut().cast(),
            (cb as *const ()).cast_mut().cast(),
            ctx.cast(),
            err,
        )
    };
}
pub unsafe fn sift_r3_pg_live_elem_walk_row_patches(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    row: u16,
    cb: unsafe extern "C" fn(
        u16,
        u32,
        bool,
        u32,
        u32,
        *const sift_pg_agg_exec::f2_proj::CSiftCell,
        *mut c_void,
    ),
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_col_delta_patches_all(
            (*o).patch.cast_mut().cast(),
            o.cast_mut().cast(),
            cd.cast_mut().cast(),
            (cb as *const ()).cast_mut().cast(),
            ctx.cast(),
            u32::from(row),
            err,
        )
    };
}
pub unsafe fn sift_r3_pg_live_elem_point_str(
    v: *const c_void,
    leaf: c_int,
    row: u16,
    out: *mut CSiftStrCell,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_granule_point_strs(
            v.cast_mut().cast(),
            out.cast(),
            u32::from(row),
            leaf,
            err,
        )
    };
}
pub unsafe fn sift_r3_pg_live_elem_point_int(
    v: *const c_void,
    leaf: c_int,
    row: u16,
    val_out: *mut i64,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_granule_point_ints(
            v.cast_mut().cast(),
            val_out.cast(),
            isnull_out.cast(),
            u32::from(row),
            leaf,
            err,
        )
    };
}
pub unsafe fn sift_r3_pg_live_elem_enum_add(
    cd: *const CSiftPreaggCubeDesc,
    grp: *mut CSiftPreaggGroupHdr,
    bytes: *const c_char,
    len: u32,
    eslot_out: &mut c_int,
) -> bool {
    let bytes = unsafe { sift_pg_base::guard::opt_slice(bytes.cast::<u8>(), len as usize) };
    let h = pag_enum_hash(bytes);
    let ee = unsafe { &mut *pag_fact_enum(&*cd, grp).cast_mut() };
    for (s, (hash, count)) in ee.hash.iter_mut().zip(&mut ee.cnt).enumerate() {
        if *hash == h || *hash == 0 {
            *hash = h;
            *count += 1;
            *eslot_out = s as c_int;
            return true;
        }
    }
    false
}
unsafe fn live_note_bin(
    cd: *const CSiftPreaggCubeDesc,
    grp: *mut CSiftPreaggGroupHdr,
    m: c_int,
    bin_idx: usize,
    eslot: c_int,
) {
    let cdr = unsafe { &*cd };
    if i32::from(cdr.bin_meas) != m + 1 {
        return;
    }
    unsafe { (*pag_bins(cdr, grp).cast_mut())[bin_idx] += 1 };
    if eslot >= 0 && (cdr.flags & sift_abi::format::SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
        unsafe { (*pag_fact_enum_nn(cdr, grp).cast_mut())[eslot as usize] += 1 };
    }
}
fn pag_fact_add_f8_rs(sum: &mut f64, comp: &mut f64, flags: &mut u32, n: u32, v: f64, is_f4: bool) {
    if v.is_nan() {
        *sum = if (*flags & SIFT_PM_HAS_NAN) != 0 {
            nan_fold(nan_next_table(), true, is_f4, *sum, v)
        } else {
            v
        };
        *flags |= SIFT_PM_HAS_NAN;
    } else if (*flags & SIFT_PM_HAS_NAN) != 0 {
        return;
    } else if v.is_infinite() {
        *flags |= if v > 0.0 {
            SIFT_PM_HAS_PINF
        } else {
            SIFT_PM_HAS_NINF
        };
    } else if (*flags & SIFT_PM_SUM_OVERFLOW) != 0 {
        *sum += v / f64::from(n) - *sum / f64::from(n);
    } else {
        let t = *sum + v;
        if t.is_finite() {
            *comp += if sum.abs() >= v.abs() {
                (*sum - t) + v
            } else {
                (v - t) + *sum
            };
            *sum = t;
        } else {
            let n1 = f64::from(n - 1);
            let mean = *sum / n1 + *comp / n1;
            *sum = mean + (v / f64::from(n) - mean / f64::from(n));
            *comp = 0.0;
            *flags |= SIFT_PM_SUM_OVERFLOW;
        }
    }
}
const _: () = {
    use core::mem::offset_of;
    assert!(size_of::<PreaggMeasure>() == PreaggMeasure::WIRE_SIZE);
    assert!(offset_of!(PreaggMeasure, count_nonnull) == 0);
    assert!(offset_of!(PreaggMeasure, flags) == 8);
    assert!(offset_of!(PreaggMeasure, scale_or_special) == 12);
    assert!(offset_of!(PreaggMeasure, words) == 16);
};
#[derive(Debug, Default)]
pub struct LiveFacts {
    count: [u32; 16],
    flags: [u32; 16],
    sum: [f64; 16],
    comp: [f64; 16],
    integer: [i128; 16],
}
pub unsafe fn sift_r3_pg_live_elem_meas_add_f8(
    cd: *const CSiftPreaggCubeDesc,
    grp: *mut CSiftPreaggGroupHdr,
    m: c_int,
    fv: f64,
    is_f4: bool,
    eslot: c_int,
    facts: Option<&mut LiveFacts>,
) {
    unsafe {
        let pm = &mut *pag_measure(grp, m).cast_mut().cast::<PreaggMeasure>();
        measure_add_f8_exact(pm, fv, is_f4, nan_next_table());
        let b = pag_bin_f8((*cd).bin_cut, fv);
        live_note_bin(cd, grp, m, b, eslot);
        if let Some(facts) = facts {
            let i = m as usize;
            facts.count[i] += 1;
            pag_fact_add_f8_rs(
                &mut facts.sum[i],
                &mut facts.comp[i],
                &mut facts.flags[i],
                facts.count[i],
                fv,
                is_f4,
            );
        }
    }
}
#[derive(Debug)]
pub struct SiftR3PgLiveElemMeasAddI64Args<'a0> {
    pub cd: *const CSiftPreaggCubeDesc,
    pub grp: *mut CSiftPreaggGroupHdr,
    pub m: c_int,
    pub iv: i64,
    pub is_num64: bool,
    pub scale: i16,
    pub eslot: c_int,
    pub facts: Option<&'a0 mut LiveFacts>,
}
pub unsafe fn sift_r3_pg_live_elem_meas_add_i64(
    SiftR3PgLiveElemMeasAddI64Args {
        cd,
        grp,
        m,
        iv,
        is_num64,
        scale,
        eslot,
        facts,
    }: SiftR3PgLiveElemMeasAddI64Args<'_>,
) {
    unsafe {
        let pm = &mut *pag_measure(grp, m).cast_mut().cast::<PreaggMeasure>();
        pm.add_i64(iv);
        if is_num64 {
            pm.flags |= 32u32; // SIFT_PM_IS_NUM64 == (1 << 5)
            pm.scale_or_special = scale as u32;
        }
        let b = pag_bin_i64((*cd).bin_cut, iv);
        live_note_bin(cd, grp, m, b, eslot);
        if let Some(facts) = facts {
            let i = m as usize;
            facts.integer[i] = facts.integer[i].wrapping_add(i128::from(iv));
            facts.count[i] += 1;
        }
    }
}
pub unsafe fn sift_r3_pg_live_elem_finish_facts(
    cd: *const CSiftPreaggCubeDesc,
    grp: *mut CSiftPreaggGroupHdr,
    facts: &LiveFacts,
) {
    unsafe {
        let cdr = &*cd;
        let fc_ptr = grp.byte_add(cdr.fact_offset()).cast::<u64>();
        *fc_ptr += 1;
        let nm = usize::from(cdr.nmeasures);
        for m in 0..nm {
            let cnt: u32 = facts.count[m];
            if cnt == 0 {
                continue;
            }
            let mk = cdr.meas_kind[m];
            let favg = if mk >= 3 {
                let fl: u32 = facts.flags[m];
                let sum: f64 = facts.sum[m];
                let comp: f64 = facts.comp[m];
                if (fl & SIFT_PM_HAS_NAN) != 0 {
                    f64::from_bits(sum.to_bits() | (1u64 << 51))
                } else if (fl & SIFT_PM_HAS_PINF) != 0 && (fl & SIFT_PM_HAS_NINF) != 0 {
                    f64::INFINITY - f64::INFINITY
                } else if (fl & (SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF)) != 0 {
                    if (fl & SIFT_PM_HAS_PINF) != 0 {
                        f64::INFINITY
                    } else {
                        f64::NEG_INFINITY
                    }
                } else if (fl & SIFT_PM_SUM_OVERFLOW) != 0 {
                    sum
                } else {
                    sum / f64::from(cnt) + comp / f64::from(cnt)
                }
            } else {
                facts.integer[m] as f64 / f64::from(cnt)
            };
            let fpm = &mut *pag_fact_meas(cdr, grp, m as c_int)
                .cast_mut()
                .cast::<PreaggMeasure>();
            measure_add_f8_exact(fpm, favg, mk == 3, nan_next_table());
            if usize::from(cdr.bin_meas) == m + 1 {
                let b = pag_bin_f8(cdr.bin_cut, favg);
                (*pag_fact_bins(cdr, grp).cast_mut())[b] += 1;
            }
        }
    }
}
