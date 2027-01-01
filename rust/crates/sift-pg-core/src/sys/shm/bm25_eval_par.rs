#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CEstimate {
    pub postings: f64,
    pub terms: f64,
    pub range_terms: f64,
}
pub fn sift_rs_eval_leaf_prob(
    ndocs: f64,
    segments: impl IntoIterator<Item = impl IntoIterator<Item = u32>>,
    tail_none: f64,
    tail_postings: f64,
    tail_terms: f64,
    e: &mut CEstimate,
) -> f64 {
    let d = ndocs.max(1.0);
    let mut none = 1.0;
    for segment in segments {
        let mut count = 0usize;
        for ldf in segment {
            let df = f64::from(ldf);
            none *= 1.0 - (df / d).min(1.0);
            e.postings += df;
            e.terms += 1.0;
            count += 1;
        }
        e.range_terms += count.saturating_sub(1) as f64;
    }
    e.postings += tail_postings;
    e.terms += tail_terms;
    e.range_terms += tail_terms;
    1.0 - none * tail_none
}
pub fn sift_rs_eval_field_avgs<const N: usize>(
    seg_fdocs: u64,
    wbuf_fdocs: u64,
    seg: &[u64; N],
    wbuf: &[u64; N],
) -> (bool, [f32; N]) {
    let docs = seg_fdocs as f64 + wbuf_fdocs as f64;
    let avgs = core::array::from_fn(|i| {
        let avg = if docs > 0.0 { (seg[i] as f64 + wbuf[i] as f64) / docs } else { 0.0 };
        if avg > 0.0 { avg as f32 } else { 1.0 }
    });
    (docs > 0.0, avgs)
}
