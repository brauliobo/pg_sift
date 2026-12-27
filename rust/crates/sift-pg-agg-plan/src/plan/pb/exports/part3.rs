use super::*;

pub unsafe extern "C" fn sift_agg_join_fact_probe_quals(
    r: *mut c_void,
    sh: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = sh;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1113, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_agg_join_dim_raises(
    r: *mut c_void,
    d: *mut c_void,
    pq: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = d;
    _args.p[2] = pq;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1114, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_join_memoize_params_may_raise(
    r: *mut c_void,
    sh: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = sh;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1115, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_tests_split(p: *mut c_void, e: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = e;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1116, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_agg_tests_contains_quals(
    p: *mut c_void,
    cl: *mut c_void,
    rs: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = cl;
    _args.p[2] = rs;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1117, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_star_lazy_resolve_ios_var(
    ps: *mut c_void,
    v: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ps;
    _args.p[1] = v;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1118, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_star_lazy_rewrite_ios_expr(
    n: *mut c_void,
    cx: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = n;
    _args.p[1] = cx;
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1119, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_star_lazy_match_index_keys_at(
    ix: *mut c_void,
    of: c_int,
    nk: c_int,
    ka: *mut c_void,
    kt: *mut c_void,
    kc: *mut c_void,
    ic: *mut c_void,
    ep: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    _args.p[1] = ka;
    _args.p[2] = kt;
    _args.p[3] = kc;
    _args.p[4] = ic;
    _args.p[5] = ep;
    _args.i[0] = i64::from(of);
    _args.i[1] = i64::from(nk);
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1120, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_star_lazy_match_const_col(
    ix: *mut c_void,
    c: c_int,
    ie: *mut c_void,
    sr: u32,
    sq: *mut c_void,
    sk: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    _args.p[1] = ie;
    _args.p[2] = sq;
    _args.p[3] = sk;
    _args.u[0] = u64::from(sr);
    _args.i[0] = i64::from(c);
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1121, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_star_lazy_set_index(
    lz: *mut c_void,
    ix: *mut c_void,
    ic: *mut c_void,
    ep: *mut c_void,
    nc: c_int,
    cs: *mut c_void,
    dr: c_int,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = lz;
    _args.p[1] = ix;
    _args.p[2] = ic;
    _args.p[3] = ep;
    _args.p[4] = cs;
    _args.i[0] = i64::from(nc);
    _args.i[1] = i64::from(dr);
    unsafe { planner_entry(|| crate::plan::pb::join_star::dispatch(1122, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_describe(
    ar: *mut c_void,
    rl: *mut c_void,
    tb: bool,
    s: *mut c_void,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = rl;
    _args.p[2] = s;
    _args.u[0] = u64::from(tb);
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1200, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_gates_fit(c: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = c;
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1201, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_prep_pass(
    c: *mut c_void,
    ar: *mut c_void,
    ps: *mut c_void,
    cx: *mut c_void,
    sr: *mut c_void,
    ip: bool,
    nk: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = c;
    _args.p[1] = ar;
    _args.p[2] = ps;
    _args.p[3] = cx;
    _args.p[4] = sr;
    _args.p[5] = nk;
    _args.u[0] = u64::from(ip);
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1202, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_resolve_tz(nm: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = nm;
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1203, &mut _args)) };
    _args.p[0]
}

pub unsafe fn sift_agg_utc_zone(e: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = e;
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1204, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_calendar_step(
    e: *mut c_void,
    ri: u32,
    c: *mut c_void,
    lc: *mut c_void,
) -> i64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = e;
    _args.p[1] = c;
    _args.p[2] = lc;
    _args.u[0] = u64::from(ri);
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1205, &mut _args)) };
    _args.i[0]
}

pub unsafe extern "C" fn sift_agg_step_open(
    cx: *mut c_void,
    e: *mut c_void,
    ri: u32,
    o: *mut c_void,
    c: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = cx;
    _args.p[1] = e;
    _args.p[2] = o;
    _args.p[3] = c;
    _args.u[0] = u64::from(ri);
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1206, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_step_runs(
    st: *mut c_void,
    v: *mut c_void,
    bs: *mut c_void,
    hd: *mut c_void,
    ho: *mut c_void,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = st;
    _args.p[1] = v;
    _args.p[2] = bs;
    _args.p[3] = hd;
    _args.p[4] = ho;
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1207, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_step_text(us: i64) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.i[0] = us;
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1208, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_exception_read(
    ty: u32,
    jc: bool,
    pl: *mut c_void,
    ln: u32,
    cx: *mut c_void,
    o: *mut c_void,
) -> u32 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = pl;
    _args.p[1] = cx;
    _args.p[2] = o;
    _args.u[0] = u64::from(ty);
    _args.u[1] = u64::from(jc);
    _args.u[2] = u64::from(ln);
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1209, &mut _args)) };
    _args.u[0] as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_exception_raise(
    ty: u32,
    jc: bool,
    pl: *mut c_void,
    ln: u32,
    cx: *mut c_void,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = pl;
    _args.p[1] = cx;
    _args.u[0] = u64::from(ty);
    _args.u[1] = u64::from(jc);
    _args.u[2] = u64::from(ln);
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1210, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_float_int(ty: u32, f: f64, o: *mut c_void) -> u32 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = o;
    _args.u[0] = u64::from(ty);
    _args.d[0] = f;
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1211, &mut _args)) };
    _args.u[0] as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_float_int_raise(ty: u32, f: f64) {
    let mut _args = SiftPbLeafArgs::default();
    _args.u[0] = u64::from(ty);
    _args.d[0] = f;
    unsafe { planner_entry(|| crate::plan::pb::qual_fuse::dispatch(1212, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_range_join_prune(
    r: *mut c_void,
    l: *mut c_void,
    ix: *mut c_void,
    s: *mut c_void,
    v: *mut c_void,
    gr: f64,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = ix;
    _args.p[3] = s;
    _args.p[4] = v;
    _args.d[0] = gr;
    unsafe { planner_entry(|| crate::plan::pb::range::dispatch(1300, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_range_join_list_vals(
    r: *mut c_void,
    t: *mut c_void,
    rs: c_int,
    an: bool,
    o: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = t;
    _args.p[2] = o;
    _args.u[0] = u64::from(an);
    _args.i[0] = i64::from(rs);
    unsafe { planner_entry(|| crate::plan::pb::range::dispatch(1301, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_range_join_periods(
    r: *mut c_void,
    l: *mut c_void,
    s: *mut c_void,
    ao: *mut c_void,
    cb: *mut c_void,
    cx: *mut c_void,
    wd: *mut c_void,
    cs: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = s;
    _args.p[3] = ao;
    _args.p[4] = cb;
    _args.p[5] = cx;
    _args.p[6] = wd;
    _args.p[7] = cs;
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1400, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_win_frame(
    wc: *mut c_void,
    rg: *mut c_void,
    hf: *mut c_void,
    fr: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = wc;
    _args.p[1] = rg;
    _args.p[2] = hf;
    _args.p[3] = fr;
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1401, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_win_rolling_frame(wc: *mut c_void, o: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = wc;
    _args.p[1] = o;
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1402, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_win_compatible_order(
    wcs: *mut c_void,
    te: *mut c_void,
    bo: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = wcs;
    _args.p[1] = te;
    _args.p[2] = bo;
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1403, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_window_alloc(sp: *mut c_void, np: c_int, no: c_int, nf: c_int) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = sp;
    _args.i[0] = i64::from(np);
    _args.i[1] = i64::from(no);
    _args.i[2] = i64::from(nf);
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1404, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_window_datum(s: *mut c_void, f: c_int, v: *mut c_void) -> u64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = s;
    _args.p[1] = v;
    _args.i[0] = i64::from(f);
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1405, &mut _args)) };
    _args.u[0]
}

pub unsafe extern "C" fn sift_agg_window_open(
    cx: *mut c_void,
    sp: *mut c_void,
    sr: *mut c_void,
    cy: *mut c_void,
    em: *mut c_void,
    ea: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = cx;
    _args.p[1] = sp;
    _args.p[2] = sr;
    _args.p[3] = cy;
    _args.p[4] = em;
    _args.p[5] = ea;
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1406, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_agg_window_step(r: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1407, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_scope_spec_pack(s: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = s;
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1408, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_spec_unpack(pk: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = pk;
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1409, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_scope_read_indexes(hp: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = hp;
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1410, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_datebin_raise(s: u32) {
    let mut _args = SiftPbLeafArgs::default();
    _args.u[0] = u64::from(s);
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1411, &mut _args)) };
}

pub unsafe extern "C" fn sift_numavg_datum(a: *mut c_void) -> u64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = a;
    unsafe { planner_entry(|| crate::plan::pb::range_win::dispatch(1412, &mut _args)) };
    _args.u[0]
}

pub unsafe extern "C" fn sift_agg_scope_compile_member_rollup(
    p: *mut c_void,
    tl: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = tl;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1500, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_scope_union_key_col(u: *mut c_void, lg: *mut c_void) -> i16 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = u;
    _args.p[1] = lg;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1501, &mut _args)) };
    _args.i[0] as i16
}

pub unsafe extern "C" fn sift_agg_scope_open(p: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1502, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_scope_index_usable(p: *mut c_void, ix: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = ix;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1503, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_scope_close(p: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1504, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_scope_count(p: *mut c_void) -> c_int {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1505, &mut _args)) };
    _args.i[0] as c_int
}

pub unsafe extern "C" fn sift_agg_scope_candidate(
    p: *mut c_void,
    l: *mut c_void,
    ix: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = l;
    _args.p[2] = ix;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1506, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_scope_out_float_sum_has_nan(
    r: *mut c_void,
    o: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = o;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1507, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_marker_take(p: *mut c_void, ri: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = ri;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1508, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_marker_joins(p: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1509, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_marker_pack(m: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = m;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1510, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_marker_unpack(l: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = l;
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1511, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_marker_begin(s: *mut c_void, e: *mut c_void, ef: c_int) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = s;
    _args.p[1] = e;
    _args.i[0] = i64::from(ef);
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1512, &mut _args)) };
}

pub unsafe fn sift_agg_marker_explain(m: *mut c_void, ix: u32, es: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = m;
    _args.p[1] = es;
    _args.u[0] = u64::from(ix);
    unsafe { planner_entry(|| crate::plan::pb::scope::dispatch(1513, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_stat_int_span(
    root: *mut c_void,
    v: *const c_void,
    ru: bool,
    lo: *mut i64,
    hi: *mut i64,
    ndv: *mut f64,
    isdef: *mut bool,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = root;
    _args.p[1] = v.cast_mut();
    _args.u[0] = u64::from(ru);
    unsafe {
        planner_entry(|| crate::plan::pb::cost_share::dispatch(607, &mut _args));
        *lo = _args.i[0];
        *hi = _args.i[1];
        if !ndv.is_null() {
            *ndv = _args.d[0];
        }
        if !isdef.is_null() {
            *isdef = _args.u[1] != 0;
        }
    }
    _args.u[0] != 0
}
