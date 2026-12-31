#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CEstimate {
    pub postings: f64,
    pub terms: f64,
    pub range_terms: f64,
}
#[derive(Debug)]
pub struct SiftRsEvalLeafProbArgs<'a0> {
    pub ndocs: f64,
    pub seg_nterms: &'a0 [i32],
    pub _nsegs: i32,
    pub ldfs: *const u32,
    pub tail_none: f64,
    pub tail_postings: f64,
    pub tail_terms: f64,
    pub est: *mut CEstimate,
}
pub unsafe fn sift_rs_eval_leaf_prob(
    SiftRsEvalLeafProbArgs {
        ndocs,
        seg_nterms,
        _nsegs,
        ldfs,
        tail_none,
        tail_postings,
        tail_terms,
        est,
    }: SiftRsEvalLeafProbArgs<'_>,
) -> f64 {
    let d = ndocs.max(1.0);
    let mut none = 1.0f64;
    unsafe {
        let e = &mut *est;
        let counts = seg_nterms;
        let mut off = 0usize;
        for &nt in counts {
            let ntu = nt.max(0) as usize;
            if ntu > 0 && !ldfs.is_null() {
                let s = sift_pg_base::guard::opt_slice(ldfs.add(off), ntu);
                for &ldf in s {
                    let df = f64::from(ldf);
                    none *= 1.0 - (df / d).min(1.0);
                    e.postings += df;
                    e.terms += 1.0;
                }
                off += ntu;
            }
            if nt > 1 {
                e.range_terms += f64::from(nt - 1);
            }
        }
        e.postings += tail_postings;
        e.terms += tail_terms;
        e.range_terms += tail_terms;
        1.0 - none * tail_none
    }
}
pub unsafe fn sift_rs_eval_field_avgs(
    seg_fdocs: u64,
    wbuf_fdocs: u64,
    nfields: i32,
    seg_fsum: *const u64,
    wbuf_fsum: *const u64,
    out_avg: *mut f32,
) -> bool {
    let docs = (seg_fdocs as f64) + (wbuf_fdocs as f64);
    let fscored = docs > 0.0;
    let nf = nfields.max(0) as usize;
    unsafe {
        for f in 0..nf {
            let avg = if fscored { ((*seg_fsum.add(f) as f64) + (*wbuf_fsum.add(f) as f64)) / docs } else { 0.0 };
            *out_avg.add(f) = if avg > 0.0 { avg as f32 } else { 1.0f32 };
        }
    }
    fscored
}
