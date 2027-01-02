use super::*;
use crate::f2::consts::{SEC_DERIVED_LIST, SIFT_DERIVED_LEAF_BASE};
use crate::f2::preagg::common::SIFT_PDIM_MONTH;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;
pub fn sift_rs_test_derived_list_report_part(
    rel: &sift_abi::HostRel,
    part: &CPart,
    rsi: &mut sift_pg_sys::pg::ReturnSetInfo,
    snap: &sift_abi::HostSnap,
    paired: bool,
) {
    unsafe {
        let dl = sift_derived_list_open(rel.as_ptr(), ptr::from_ref(part).cast());
        if dl.is_null() {
            return;
        }
        let ndims: usize = if paired { 2 } else { 1 };
        let n_out = usize::from((*dl).hdr.n_out);
        if ndims > n_out {
            sift_derived_list_close(&mut *dl);
            return;
        }
        let pa = (*dl).preagg.cast::<CPreaggPart>();
        let d0 = &*(sift_derived_list_dict(dl.cast(), 0));
        let d0_off = opt_slice(d0.off, d0.n as usize + 1);
        let d1 = paired.then(|| &*sift_derived_list_dict(dl.cast(), 1));
        let d1_off = d1.map_or(&[][..], |d| opt_slice(d.off, d.n as usize + 1));
        let current = sift_derived_list_mvcc_ok(&*dl, snap);
        for k in 0..c_int::from((*pa).hdr.ncubes) {
            let cd = &(*pa).cube[k as usize];
            if usize::from(cd.ndims) != ndims
                || cd.dim_leaf[0] != SIFT_DERIVED_LEAF_BASE
                || (paired && cd.dim_leaf[1] != SIFT_DERIVED_LEAF_BASE + 1)
            {
                continue;
            }
            let csz = cd.cell_size();
            let fact_off = cd.fact_offset();
            let meas_base = fact_off + size_of::<u64>();
            let fact_bins_off = meas_base + usize::from(cd.nmeasures) * size_of::<SiftPreaggMeasure>();
            for g in 0..(*pa).hdr.ngranules {
                let mut gran = CPreaggGran::default();
                sift_preagg_gran_read(rel.as_ptr(), pa, k, g, &mut gran);
                let cells_raw = opt_slice(gran.cells.cast::<u8>(), gran.ncells as usize * csz);
                for cell in cells_raw.chunks_exact(csz) {
                    let gh = &*cell.as_ptr().cast::<SiftPreaggGroupHdr>();
                    let n0 = (gh.dim_null_mask & 1) != 0;
                    let (p0, l0) = if !n0 {
                        let code = gh.keys[0] as usize;
                        let (o0, o1) = (d0_off[code], d0_off[code + 1]);
                        (d0.bytes.add(o0 as usize).cast_const(), o1 - o0)
                    } else {
                        (ptr::null(), 0)
                    };
                    let n1 = !paired || (gh.dim_null_mask & 2) != 0;
                    let (p1, l1) = if let Some(d1) = d1.filter(|_| !n1) {
                        let code = gh.keys[1] as usize;
                        let (o0, o1) = (d1_off[code], d1_off[code + 1]);
                        (d1.bytes.add(o0 as usize).cast_const(), o1 - o0)
                    } else {
                        (ptr::null(), 0)
                    };
                    let fact_cnt = i64::from_ne_bytes(cell[fact_off..fact_off + 8].try_into().unwrap_or([0; 8]));
                    let has_bm = cd.bin_meas != 0;
                    let fsum = if has_bm {
                        let moff = meas_base + usize::from(cd.bin_meas - 1) * size_of::<SiftPreaggMeasure>();
                        let pm = &*cell[moff..].as_ptr().cast::<SiftPreaggMeasure>();
                        f64::from_bits(pm.words[0]) + f64::from_bits(pm.words[1])
                    } else {
                        0.0
                    };
                    let bins_ptr = if has_bm { cell[fact_bins_off..].as_ptr().cast::<u32>() } else { ptr::null() };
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
        sift_derived_list_close(&mut *dl);
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub sift_rs_test_derived_list_report_cubes(rel: &sift_abi::HostRel, part: *const CPart, rsi: *mut sift_pg_sys::pg::ReturnSetInfo,) => { { let dl = sift_derived_list_open(rel.as_ptr(), part.cast()); let sec = sift_part_section(part.cast(), SEC_DERIVED_LIST); if dl.is_null() { return; } let fk_leaf = (*dl).hdr.fk_leaf as u16; let preagg_off = (*dl).hdr.preagg_off; let preagg_len = (*dl).hdr.preagg_len; let pa = &*(*dl).preagg.cast::<CPreaggPart>(); let ng = pa.hdr.ngranules; let bytes = ((ng as usize) + 1) * size_of::<u32>(); for k in 0..usize::from(pa.hdr.ncubes) { let cd = &pa.cube[k]; let dir = callback_result(alloc_typed::<u8>(bytes, false)).cast::<u32>(); sift_part_read_section_bytes( rel.as_ptr(), part.cast(), sec, u64::from(preagg_off) + u64::from(cd.gran_dir_off), bytes as u64, dir.cast(), ); let dir_s = opt_slice(dir, ng as usize + 1); let covered = dir_s.windows(2).filter(|w| w[1] > w[0]).count() as i32; let (mut derived, mut fk, mut month) = (0i32, false, false); for d in 0..usize::from(cd.ndims) { if cd.dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE { derived += 1; } if cd.dim_leaf[d] == fk_leaf { fk = true; } if cd.dim_kind[d] == SIFT_PDIM_MONTH { month = true; } } let nd = i32::from(cd.ndims); let ok = nd == derived || (fk && month && nd == derived + 2); sift_host_test_list_emit_cube( &mut *rsi, (*part).hdr().part_gen as i64, ng as i32, covered, ok, preagg_len as i64, ); host_free(dir); } sift_derived_list_close(&mut *dl); } };
}
