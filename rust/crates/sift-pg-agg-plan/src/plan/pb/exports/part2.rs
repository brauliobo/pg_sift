use super::*;

pub unsafe extern "C" fn sift_agg_lookups_guess(
    r: *mut c_void,
    l: *mut c_void,
    at: *mut c_void,
    lk: *mut c_void,
    n: c_int,
    ir: f64,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = at;
    _args.p[3] = lk;
    _args.i[0] = i64::from(n);
    _args.d[0] = ir;
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(602, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_cte_root(r: *mut c_void, t: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = t;
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(603, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_agg_base_lead_att(ri: u32, tb: bool, ix: *mut c_void) -> i16 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    _args.u[0] = u64::from(ri);
    _args.u[1] = u64::from(tb);
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(604, &mut _args)) };
    _args.i[0] as i16
}

pub unsafe extern "C" fn sift_agg_join_key_share(
    r: *mut c_void,
    f: *mut c_void,
    ld: i16,
    fv: *mut c_void,
    dm: *mut c_void,
    dv: *mut c_void,
    ks: *mut c_void,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = f;
    _args.p[2] = fv;
    _args.p[3] = dm;
    _args.p[4] = dv;
    _args.p[5] = ks;
    _args.i[0] = i64::from(ld);
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(605, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_off_key_sel(
    r: *mut c_void,
    l: *mut c_void,
    ld: i16,
    cp: f64,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.i[0] = i64::from(ld);
    _args.d[0] = cp;
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(606, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_card_leaf(ix: *mut c_void, c: c_int) -> c_int {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    _args.i[0] = i64::from(c);
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(608, &mut _args)) };
    _args.i[0] as c_int
}

pub unsafe extern "C" fn sift_agg_card_group_estimate(
    r: *mut c_void,
    l: *mut c_void,
    ix: *mut c_void,
    g: *mut c_void,
    rw: f64,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = ix;
    _args.p[3] = g;
    _args.d[0] = rw;
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(609, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_ncols_read(s: *mut c_void) -> c_int {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = s;
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(610, &mut _args)) };
    _args.i[0] as c_int
}

pub unsafe extern "C" fn sift_agg_quals_sel(r: *mut c_void, q: *mut c_void, vr: c_int) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = q;
    _args.i[0] = i64::from(vr);
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(611, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_aggs_row_cost(r: *mut c_void, s: *mut c_void) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = s;
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(612, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_distinct_sort_cost(r: *mut c_void, g: f64) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.d[0] = g;
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(613, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_open_cost(
    r: *mut c_void,
    l: *mut c_void,
    s: *mut c_void,
    ri: u32,
    tb: bool,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = s;
    _args.u[0] = u64::from(ri);
    _args.u[1] = u64::from(tb);
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(614, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_two_shared_savings(ap: *mut c_void) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ap;
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(615, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_two_dim_cost(ap: *mut c_void) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ap;
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(616, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_var_clustered(r: *mut c_void, v: *mut c_void, ld: i16) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = v;
    _args.i[0] = i64::from(ld);
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(700, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_key_skew(r: *mut c_void, l: *mut c_void, at: i16) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.i[0] = i64::from(at);
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(701, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_top_excess(
    r: *mut c_void,
    l: *mut c_void,
    at: i16,
    k: f64,
    sh: f64,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.i[0] = i64::from(at);
    _args.d[0] = k;
    _args.d[1] = sh;
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(702, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_sets_groups(
    p: *mut c_void,
    g: *mut c_void,
    rw: f64,
    uc: bool,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = g;
    _args.u[0] = u64::from(uc);
    _args.d[0] = rw;
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(703, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_reported_groups(p: *mut c_void, g: *mut c_void, gp: f64) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = g;
    _args.d[0] = gp;
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(704, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_clause_prune(r: *mut c_void, cl: *mut c_void, ld: i16) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = cl;
    _args.i[0] = i64::from(ld);
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(705, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_table_prune(
    r: *mut c_void,
    ri: u32,
    cl: *mut c_void,
    ld: i16,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = cl;
    _args.u[0] = u64::from(ri);
    _args.i[0] = i64::from(ld);
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(706, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lead_heap_att(ix: *mut c_void) -> i16 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(707, &mut _args)) };
    _args.i[0] as i16
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_index_prune(
    r: *mut c_void,
    l: *mut c_void,
    ix: *mut c_void,
    cl: *mut c_void,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = ix;
    _args.p[3] = cl;
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(708, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_parts_open_cost(
    b: f64,
    l: *mut c_void,
    ix: *mut c_void,
    pt: f64,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = l;
    _args.p[1] = ix;
    _args.d[0] = b;
    _args.d[1] = pt;
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(709, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_index_parts(ix: *mut c_void) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(710, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_in_lists_cost(ix: *mut c_void, cl: *mut c_void) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    _args.p[1] = cl;
    unsafe { planner_entry(|| crate::plan::pb::price::dispatch(711, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_agg_cost(
    r: *mut c_void,
    l: *mut c_void,
    ix: *mut c_void,
    s: *mut c_void,
    g: f64,
    st: *mut c_void,
    tt: *mut c_void,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = ix;
    _args.p[3] = s;
    _args.d[0] = g;
    unsafe {
        planner_entry(|| crate::plan::pb::price::dispatch(713, &mut _args));
        *st.cast::<f64>() = _args.d[0];
        *tt.cast::<f64>() = _args.d[1];
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scan_price(
    r: *mut c_void,
    l: *mut c_void,
    ix: *mut c_void,
    k: i16,
    vq: *mut c_void,
    op: *mut c_void,
    tt: *mut c_void,
) {
    // SAFETY: the caller supplies writable open and total cost slots.
    unsafe {
        planner_entry(|| {
            let (open, total) = crate::plan::pb::price_bytes::scan_price_rs(r, l, ix, k, vq)?;
            *op.cast::<f64>() = open;
            *tt.cast::<f64>() = total;
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_read_cost(l: *mut c_void) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = l;
    unsafe { planner_entry(|| crate::plan::pb::read_plan::dispatch(800, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_native_read_cost(r: *mut c_void, l: *mut c_void) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    unsafe { planner_entry(|| crate::plan::pb::read_plan::dispatch(801, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_probe_run_cost(i: *mut c_void) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = i;
    unsafe { planner_entry(|| crate::plan::pb::read_plan::dispatch(802, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_dim_cost(r: *mut c_void, c: *mut c_void, f: *mut c_void) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = c;
    _args.p[2] = f;
    unsafe { planner_entry(|| crate::plan::pb::read_plan::dispatch(803, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_read_cost(r: *mut c_void, c: *mut c_void, f: *mut c_void) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = c;
    _args.p[2] = f;
    unsafe { planner_entry(|| crate::plan::pb::read_plan::dispatch(804, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_scope_join_cost(c: *mut c_void, f: u32) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = c;
    _args.u[0] = u64::from(f);
    unsafe { planner_entry(|| crate::plan::pb::read_plan::dispatch(805, &mut _args)) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cte_runs_agg_scan(s: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = s;
    unsafe { planner_entry(|| crate::plan::pb::cte::dispatch(900, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cte_prepare_cte_variant(
    ps: *mut c_void,
    ca: *mut c_void,
    nm: *mut c_void,
    hc: bool,
    md: bool,
    w: *mut c_void,
    cxo: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ps;
    _args.p[1] = ca;
    _args.p[2] = nm;
    _args.p[3] = w;
    _args.p[4] = cxo;
    _args.u[0] = u64::from(hc) | (u64::from(md) << 1);
    unsafe { planner_entry(|| crate::plan::pb::cte::dispatch(903, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_cte_resolve_values_rtes(
    q: *mut c_void,
    oq: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = q;
    _args.p[1] = oq;
    unsafe { planner_entry(|| crate::plan::pb::cte::dispatch(908, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_gset_having_safe(q: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = q;
    unsafe { planner_entry(|| crate::plan::pb::gsets::dispatch(1000, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_gset_strip_bounded_arith(
    q: *mut c_void,
    n: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = q;
    _args.p[1] = n;
    unsafe { planner_entry(|| crate::plan::pb::gsets::dispatch(1001, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_index_advice(b: *mut c_void, s: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = b;
    _args.p[1] = s;
    unsafe { planner_entry(|| crate::plan::pb::gsets::dispatch(1002, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_agg_scope_index_advice(
    p: *mut c_void,
    d: *mut c_void,
    f: i16,
    m: i16,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = d;
    _args.i[0] = i64::from(f);
    _args.i[1] = i64::from(m);
    unsafe { planner_entry(|| crate::plan::pb::gsets::dispatch(1003, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_score_col(
    p: *mut c_void,
    e: *mut c_void,
    o: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = e;
    _args.p[2] = o;
    unsafe { planner_entry(|| crate::plan::pb::gsets::dispatch(1004, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_reads_other_score(r: *mut c_void, ri: u32) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.u[0] = u64::from(ri);
    unsafe { planner_entry(|| crate::plan::pb::gsets::dispatch(1005, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_source_group_path(
    r: *mut c_void,
    ir: *mut c_void,
    or_: *mut c_void,
    s: *mut c_void,
    ex: *mut c_void,
    ge: *mut c_void,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = ir;
    _args.p[2] = or_;
    _args.p[3] = s;
    _args.p[4] = ex;
    _args.p[5] = ge;
    unsafe { planner_entry(|| crate::plan::pb::gsets::dispatch(1006, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_compile_aggregate(
    r: *mut c_void,
    l: *mut c_void,
    o: *mut c_void,
    ix: *mut c_void,
    ir: *mut c_void,
    tb: *mut c_void,
    ex_: *mut c_void,
    sp: *mut c_void,
    stl: *mut c_void,
    ge: *mut c_void,
) -> bool {
    let mut ex: [*mut c_void; 9] = [r, l, o, ix, ir, tb, ex_, sp, ge];
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = stl;
    _args.p[7] = ex.as_mut_ptr().cast();
    unsafe { planner_entry(|| crate::plan::pb::gsets::dispatch(1007, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_text_qual(p: *mut c_void, ri: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = ri;
    unsafe { planner_entry(|| crate::plan::pb::gsets::dispatch(1008, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_compile_text(p: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    unsafe { planner_entry(|| crate::plan::pb::gsets::dispatch(1009, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_fit_push(
    x: *mut c_void,
    d: *mut c_void,
    k: c_int,
    o: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = x;
    _args.p[1] = d;
    _args.p[2] = o;
    _args.i[0] = i64::from(k);
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1101, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_scan_keys(
    r: *mut c_void,
    ix: *mut c_void,
    ks: *mut c_void,
    nk: c_int,
    im: u32,
    n: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = ix;
    _args.p[2] = ks;
    _args.p[3] = n;
    _args.u[0] = u64::from(im);
    _args.i[0] = i64::from(nk);
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1102, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_agg_series_rte(
    r: *mut c_void,
    f: *mut c_void,
    l: *mut c_void,
    fn_: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = f;
    _args.p[2] = l;
    _args.p[3] = fn_;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1103, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_series_seed(
    p: *mut c_void,
    l: *mut c_void,
    fn_: *mut c_void,
    lf: bool,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = l;
    _args.p[2] = fn_;
    _args.u[0] = u64::from(lf);
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1104, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_series_column(
    p: *mut c_void,
    v: *mut c_void,
    o: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = v;
    _args.p[2] = o;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1105, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_series_quals(sh: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = sh;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1106, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_semi_paths(
    r: *mut c_void,
    j: *mut c_void,
    o: *mut c_void,
    i: *mut c_void,
    jt: u32,
    ex: *mut c_void,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = j;
    _args.p[2] = o;
    _args.p[3] = i;
    _args.p[4] = ex;
    _args.u[0] = u64::from(jt);
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1107, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_join_rel_raises(
    r: *mut c_void,
    l: *mut c_void,
    rl: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = rl;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1108, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_join_eclasses_raise(r: *mut c_void, rl: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = rl;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1109, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_join_dim_quals_raise(r: *mut c_void, rl: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = rl;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1110, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_join_path_always_read_first(
    r: *mut c_void,
    p: *mut c_void,
    dr: *mut c_void,
    nb: bool,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = p;
    _args.p[2] = dr;
    _args.u[0] = u64::from(nb);
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1111, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_join_dim_always_read(
    r: *mut c_void,
    o: *mut c_void,
    dr: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = o;
    _args.p[2] = dr;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1112, &mut _args)) };
    _args.u[0] != 0
}
