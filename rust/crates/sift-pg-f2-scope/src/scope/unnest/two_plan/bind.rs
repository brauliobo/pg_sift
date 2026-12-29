use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::two_plan::{
    StreamArm, StreamPlan, same_expr_nodes, sift_star_lazy_same, sift_star_lazy_same_pay,
    t_pg_node_pred, t_pg_same_resid, two_stream_date_key,
};
use crate::host::{agg_col_same, sift_star_dense_next, sift_star_probe_key};
use crate::shared::{CSiftAggExt, CSiftAggPipe, CSiftAggSpec, CSiftStarDim};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::SiftStatus;
use sift_f2_agg::unnest::two_stream_exec::build_rollup_dag;
use sift_pg_base::abi::consts_shared::SSC_STR;
use sift_pg_base::zero::FromZeros;
struct SameColCtx<'a> {
    arm: &'a StreamArm,
    base: &'a CSiftAggSpec,
}
unsafe extern "C" fn same_col_cb(
    arg: *mut c_void,
    a: *const CSiftAggCol,
    b: *const CSiftAggCol,
) -> bool {
    unsafe {
        let ctx = &*arg.cast::<SameColCtx<'_>>();
        same_col(ctx.arm, ctx.base, &*a, &*b)
    }
}
unsafe fn same_resid(
    arm: &StreamArm,
    base: &CSiftAggSpec,
    l: *mut sift_abi::PgList,
    r: *mut sift_abi::PgList,
) -> bool {
    let mut ctx = SameColCtx { arm, base };
    unsafe {
        t_pg_same_resid(
            arm.state,
            base.ext,
            l,
            r,
            same_col_cb,
            (&raw mut ctx).cast(),
        )
    }
}
fn same_col(arm: &StreamArm, base: &CSiftAggSpec, a: &CSiftAggCol, b: &CSiftAggCol) -> bool {
    let spec = unsafe { &*(*arm.state).spec };
    if a.src != b.src || a.typid != b.typid || a.scale != b.scale {
        return false;
    }
    if a.src == UN_SRC_DIM {
        return if a.dim == UN_JOINED_DIM {
            b.dim == UN_JOINED_DIM
                && unsafe {
                    let jl = sift_r3_pg_list_nth((*spec.ext).jexpr.cast(), a.slot);
                    let jr = sift_r3_pg_list_nth((*base.ext).jexpr.cast(), b.slot);
                    same_resid(arm, base, jl.cast(), jr.cast())
                }
        } else {
            arm.dim[a.dim as usize] == b.dim && arm.pay[a.dim as usize][a.slot as usize] == b.slot
        };
    }
    if a.derive == 0 || b.derive == 0 {
        return agg_col_same(a, b);
    }
    let da = &spec.derive[(a.derive - 1) as usize];
    let db = &base.derive[(b.derive - 1) as usize];
    if da.kind != UN_SVD_PG_EXPR || db.kind != UN_SVD_PG_EXPR {
        return false;
    }
    let mut ix: Box<CSiftAggPgItem> = Box::new(FromZeros::new_zeroed());
    let mut iy: Box<CSiftAggPgItem> = Box::new(FromZeros::new_zeroed());
    unsafe {
        sift_agg_pgexpr_item(spec, da, &mut *ix);
        sift_agg_pgexpr_item(base, db, &mut *iy);
    }
    if ix.nin != iy.nin || !unsafe { same_expr_nodes(arm.state, ix.expr.cast(), iy.expr.cast()) } {
        return false;
    }
    for i in 0..(ix.nin.max(0) as usize) {
        if !same_col(arm, base, &ix.col[i], &iy.col[i]) {
            return false;
        }
    }
    true
}
#[inline]
fn star_pay_null(d: &CSiftStarDim, p: usize, i: usize) -> bool {
    unsafe {
        if d.dense {
            !d.dnull[p].is_null() && ((*d.dnull[p].add(i >> 6) >> (i & 63)) & 1) != 0
        } else {
            let nc = d.null[d.shape.nkeys as usize + p];
            !nc.is_null() && *nc.add(i) != 0
        }
    }
}
#[inline]
fn star_pay_bits(d: &CSiftStarDim, p: usize, i: usize) -> u64 {
    unsafe {
        if d.dense {
            d.dpay[p].cast::<u64>().add(i).read_unaligned()
        } else {
            *d.col[d.shape.nkeys as usize + p].add(i)
        }
    }
}
#[inline]
fn star_pay_len(d: &CSiftStarDim, p: usize, i: usize) -> u32 {
    unsafe {
        if d.dense {
            *d.dlen[p].add(i)
        } else {
            *d.len[d.shape.nkeys as usize + p].add(i)
        }
    }
}
#[inline]
fn star_row_null_key(d: &CSiftStarDim, i: usize) -> bool {
    if d.dense {
        return false;
    }
    for k in 0..(d.shape.nkeys as usize) {
        if !d.null[k].is_null() && unsafe { *d.null[k].add(i) } != 0 {
            return true;
        }
    }
    false
}
fn same_pay(a: &CSiftStarDim, ap: usize, b: &CSiftStarDim, bp: usize) -> bool {
    unsafe {
        if a.shape.pcls[ap] != b.shape.pcls[bp] {
            return false;
        }
        if a.arena == b.arena
            && a.col[a.shape.nkeys as usize + ap] == b.col[b.shape.nkeys as usize + bp]
            && a.dpay[ap] == b.dpay[bp]
            && a.dnull[ap] == b.dnull[bp]
            && a.null[a.shape.nkeys as usize + ap] == b.null[b.shape.nkeys as usize + bp]
        {
            return true;
        }
        let end = if a.dense { a.dcap } else { a.nrows } as u64;
        let mut i = if a.dense {
            sift_star_dense_next(a, 0)
        } else {
            0
        };
        while i < end {
            let iu = i as usize;
            let an = star_pay_null(a, ap, iu);
            let bn = star_pay_null(b, bp, iu);
            if an || bn {
                if an != bn {
                    return false;
                }
            } else {
                let av = star_pay_bits(a, ap, iu);
                let bv = star_pay_bits(b, bp, iu);
                if a.shape.pcls[ap] != SSC_STR {
                    if av != bv {
                        return false;
                    }
                } else {
                    let l = star_pay_len(a, ap, iu);
                    if l != star_pay_len(b, bp, iu) {
                        return false;
                    }
                    if l > 0 {
                        let sa = crate::guard::opt_slice(
                            a.arena.cast::<u8>().add(av as usize),
                            l as usize,
                        );
                        let sb = crate::guard::opt_slice(
                            b.arena.cast::<u8>().add(bv as usize),
                            l as usize,
                        );
                        if sa != sb {
                            return false;
                        }
                    }
                }
            }
            i = if a.dense {
                sift_star_dense_next(a, i + 1)
            } else {
                i + 1
            };
        }
        true
    }
}
fn same_dim_keys(a: &CSiftStarDim, b: &CSiftStarDim) -> bool {
    unsafe {
        let (x, y, n) = (&a.shape, &b.shape, a.nrows as usize);
        if x.mode != y.mode
            || x.nkeys != y.nkeys
            || x.null_safe != y.null_safe
            || x.on != y.on
            || x.date_to_ts_mask != y.date_to_ts_mask
            || x.dim_date_to_ts_mask != y.dim_date_to_ts_mask
            || a.nrows != b.nrows
            || a.dense != b.dense
        {
            return false;
        }
        if n == 0 {
            return true;
        }
        if a.dense {
            if a.dbase != b.dbase || a.dcap != b.dcap {
                return false;
            }
            let w = (a.dcap as usize).div_ceil(64);
            let sa = sift_pg_base::guard::opt_slice(a.dhas, w);
            let sb = sift_pg_base::guard::opt_slice(b.dhas, w);
            return sa == sb;
        }
        if star_period(x.mode) {
            if x.lo_inc != y.lo_inc || x.hi_inc != y.hi_inc {
                return false;
            }
            return sift_pg_base::guard::opt_slice(a.period_ok, n)
                == sift_pg_base::guard::opt_slice(b.period_ok, n)
                && sift_pg_base::guard::opt_slice(a.lo, n)
                    == sift_pg_base::guard::opt_slice(b.lo, n)
                && sift_pg_base::guard::opt_slice(a.hi, n)
                    == sift_pg_base::guard::opt_slice(b.hi, n);
        }
        for k in 0..(x.nkeys as usize) {
            if x.kcls[k] != y.kcls[k]
                || sift_pg_base::guard::opt_slice(a.null[k], n)
                    != sift_pg_base::guard::opt_slice(b.null[k], n)
            {
                return false;
            }
            if a.col[k] == b.col[k] {
                continue;
            }
            for i in 0..n {
                if *a.null[k].add(i) != 0 {
                    continue;
                }
                if x.kcls[k] == SSC_STR {
                    let l = *a.len[k].add(i);
                    if l != *b.len[k].add(i) {
                        return false;
                    }
                    if l > 0 {
                        let oa = (*a.col[k].add(i)) as usize;
                        let ob = (*b.col[k].add(i)) as usize;
                        let sa = crate::guard::opt_slice(a.arena.cast::<u8>().add(oa), l as usize);
                        let sb = crate::guard::opt_slice(b.arena.cast::<u8>().add(ob), l as usize);
                        if sa != sb {
                            return false;
                        }
                    }
                } else if *a.col[k].add(i) != *b.col[k].add(i) {
                    return false;
                }
            }
        }
        true
    }
}
unsafe fn bind_dim(
    arm: &mut StreamArm,
    is_base: bool,
    base_spec: &CSiftAggSpec,
    a_p: *const CSiftStarDim,
    d: usize,
    b_p: *const CSiftStarDim,
    j: usize,
) -> bool {
    unsafe {
        let (x, y) = (&*(*(*arm.state).spec).ext, &*base_spec.ext);
        let xd = &x.dim[d];
        let yd = &y.dim[j];
        let (a, b) = (&*a_p, &*b_p);
        if a_p != b_p {
            let ok = if !a.lazy.is_null() || !b.lazy.is_null() {
                sift_star_lazy_same(a.lazy.cast(), b.lazy.cast())
            } else {
                same_dim_keys(a, b)
            };
            if !ok {
                return false;
            }
        }
        for k in 0..(xd.nkeys.max(0) as usize) {
            let ak = xdim_key_col(xd, k);
            let bk = xdim_key_col(yd, k);
            if xd.kx[k] == 0 || yd.kx[k] == 0 {
                if xd.kx[k] != yd.kx[k] || !same_col(arm, base_spec, &ak, &bk) {
                    return false;
                }
            } else {
                let kl = sift_r3_pg_list_nth(x.kexpr.cast(), xd.kx[k] - 1);
                let kr = sift_r3_pg_list_nth(y.kexpr.cast(), yd.kx[k] - 1);
                if !same_resid(arm, base_spec, kl.cast(), kr.cast()) {
                    return false;
                }
            }
        }
        for p in 0..(xd.npay.max(0) as usize) {
            let mut q = 0usize;
            while q < yd.npay.max(0) as usize {
                let match_pay = xd.ptype[p] == yd.ptype[q]
                    && if !a.lazy.is_null() {
                        sift_star_lazy_same_pay(
                            a.lazy.cast(),
                            p as c_int,
                            b.lazy.cast(),
                            q as c_int,
                        )
                    } else {
                        same_pay(a, p, b, q)
                    };
                if match_pay {
                    break;
                }
                q += 1;
            }
            if q == yd.npay.max(0) as usize {
                return false;
            }
            arm.pay[d][p] = if is_base { p as c_int } else { q as c_int };
        }
        arm.dim[d] = j as c_int;
        if same_resid(arm, base_spec, x.on[d].cast(), y.on[j].cast()) {
            return true;
        }
        arm.dim[d] = -1;
        false
    }
}
fn flt_dim(x: &CSiftAggExt, d: &CSiftStarDim, i: usize) -> bool {
    let xd = &x.dim[i];
    x.on[i].is_null()
        && d.shape.null_safe == 0
        && xd.nkeys == 1
        && xd.kx[0] == 0
        && xd.fsrc[0] == UN_SRC_ATTR
        && (xd.mode == UN_J_SEMI_EQUI || (xd.mode == UN_J_INNER_EQUI && d.unique_keys))
}
unsafe fn in_isect(ds: &[*const CSiftStarDim], s: *const CSiftStarDim, r: u32) -> bool {
    for &di in ds {
        if di != s && unsafe { sift_star_probe_key(di, s, r) } == 0 {
            return false;
        }
    }
    true
}
unsafe fn bind_arm(
    plan: &mut StreamPlan,
    arm_idx: usize,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *ok_out = false;
        let is_base = arm_idx == plan.base_idx;
        let base_state = plan.arms[plan.base_idx].state;
        let bspec = &*(*base_state).spec;
        let y = &*bspec.ext;
        let arm_state = plan.arms[arm_idx].state;
        let spec = &*(*arm_state).spec;
        let x = &*spec.ext;
        let mut ap: CSiftAggPipe = FromZeros::new_zeroed();
        let mut bp: CSiftAggPipe = FromZeros::new_zeroed();
        let (a_star, b_star) = ((*arm_state).star, (*base_state).star);
        if !a_star.is_null() {
            crate::try_status!(crate::status_of(
                err,
                u_pg_star_attach(a_star, &mut ap, false)
            ));
        }
        if !b_star.is_null() {
            crate::try_status!(crate::status_of(
                err,
                u_pg_star_attach(b_star, &mut bp, false)
            ));
        }
        let ynd = y.ndims.max(0) as usize;
        let xnd = x.ndims.max(0) as usize;
        for j in 0..ynd {
            if bp.dim[j].is_null() || !bp.found[j].is_null() || !(*bp.dim[j]).finished {
                return SiftStatus::Ok;
            }
        }
        let arm = &mut plan.arms[arm_idx];
        for d in 0..xnd {
            arm.dim[d] = -1;
        }
        let (mut used, mut empty) = (0u32, 0u32);
        for d in 0..xnd {
            let a_p = ap.dim[d];
            if a_p.is_null() || !ap.found[d].is_null() || !(*a_p).finished {
                return SiftStatus::Ok;
            }
            let a = &*a_p;
            if !is_base
                && x.dim[d].mode == UN_J_LEFT_EQUI
                && x.dim[d].npay == 0
                && a.nrows == 0
                && a.lazy.is_null()
            {
                empty |= 1u32 << d;
                continue;
            }
            let mut j = if is_base { d } else { 0 };
            while j < ynd
                && (((used >> j) & 1) != 0 || !bind_dim(arm, is_base, bspec, a_p, d, bp.dim[j], j))
            {
                j += 1;
            }
            if j < ynd {
                used |= 1u32 << j;
            } else if xnd == ynd {
                return SiftStatus::Ok;
            }
        }
        if xnd < ynd {
            for d in 0..xnd {
                if ((empty >> d) & 1) != 0 {
                    continue;
                }
                let a_p = ap.dim[d];
                let (a, mut m) = (&*a_p, 0u32);
                let u2 = used
                    & !if arm.dim[d] < 0 {
                        0
                    } else {
                        1u32 << arm.dim[d]
                    };
                let mut ds: Vec<*const CSiftStarDim> = Vec::new();
                let mut sm_p: *const CSiftStarDim = ptr::null();
                if x.dim[d].npay == 0 && a.nrows <= 4096 && flt_dim(x, a, d) {
                    let ak = xdim_key_col(&x.dim[d], 0);
                    for j in 0..ynd {
                        let b_p = bp.dim[j];
                        let b = &*b_p;
                        if ((u2 >> j) & 1) != 0
                            || !flt_dim(y, b, j)
                            || a.shape.kcls[0] != b.shape.kcls[0]
                            || a.shape.null_safe != b.shape.null_safe
                            || a.shape.date_to_ts_mask != b.shape.date_to_ts_mask
                            || a.shape.dim_date_to_ts_mask != b.shape.dim_date_to_ts_mask
                        {
                            continue;
                        }
                        let bk = xdim_key_col(&y.dim[j], 0);
                        if !same_col(arm, bspec, &ak, &bk) {
                            continue;
                        }
                        m |= 1u32 << j;
                        ds.push(b_p);
                        if sm_p.is_null() || b.nrows < (*sm_p).nrows {
                            sm_p = b_p;
                        }
                    }
                    if !ds.is_empty() && (*sm_p).nrows <= 4096 {
                        let mut eq = true;
                        let end_a = if a.dense { a.dcap } else { a.nrows } as u64;
                        let mut i = if a.dense {
                            sift_star_dense_next(a, 0)
                        } else {
                            0
                        };
                        while eq && i < end_a {
                            if !star_row_null_key(a, i as usize) && !in_isect(&ds, a_p, i as u32) {
                                eq = false;
                            }
                            i = if a.dense {
                                sift_star_dense_next(a, i + 1)
                            } else {
                                i + 1
                            };
                        }
                        let sm = &*sm_p;
                        let end_s = if sm.dense { sm.dcap } else { sm.nrows } as u64;
                        let mut i = if sm.dense {
                            sift_star_dense_next(sm, 0)
                        } else {
                            0
                        };
                        while eq && i < end_s {
                            if !star_row_null_key(sm, i as usize)
                                && sift_star_probe_key(a_p, sm_p, i as u32) == 0
                                && in_isect(&ds, sm_p, i as u32)
                            {
                                eq = false;
                            }
                            i = if sm.dense {
                                sift_star_dense_next(sm, i + 1)
                            } else {
                                i + 1
                            };
                        }
                        if !eq {
                            m = 0;
                        }
                    } else {
                        m = 0;
                    }
                }
                if arm.dim[d] < 0 && m == 0 {
                    return SiftStatus::Ok;
                }
                used |= m;
            }
        }
        let mut live_lk = false;
        for j in 0..ynd {
            let b = &*bp.dim[j];
            let yd = &y.dim[j];
            let opt = yd.mode == UN_J_LEFT_EQUI && b.unique_keys;
            if ((used >> j) & 1) == 0 && !opt {
                return SiftStatus::Ok;
            }
            if opt && (b.nrows > 0 || !b.lazy.is_null()) {
                for k in 0..(yd.nkeys.max(0) as usize) {
                    live_lk |= yd.fsrc[k] == UN_SRC_ELEM;
                }
            }
        }
        if !live_lk && !plan.residual {
            return SiftStatus::Ok;
        }
        let nj = if x.jexpr.is_null() {
            0
        } else {
            sift_r3_pg_list_len(x.jexpr.cast())
        };
        for i in 0..nj {
            let q = sift_r3_pg_list_nth(x.jexpr.cast(), i);
            let pg_ok = t_pg_node_pred(q, ptr::null(), 5)
                && (!t_pg_node_pred(q, ptr::null(), 6) || same_expr_nodes(arm.state, q, q));
            if !pg_ok && !(t_pg_node_pred(q, ptr::null(), 4) && two_stream_date_key(x, q, &ap)) {
                return SiftStatus::Ok;
            }
        }
        for k in 0..(spec.nkeys.max(0) as usize) {
            let ab = spec_key_bin(spec, k as c_int);
            let sk = &*spec.key.add(k);
            let mut j = 0usize;
            while j < bspec.nkeys.max(0) as usize {
                let bb = spec_key_bin(bspec, j as c_int);
                let bin_eq = match (ab, bb) {
                    (None, None) => true,
                    (Some(a), Some(b)) => {
                        a.stride_us == b.stride_us && a.origin == b.origin && a.status == b.status
                    }
                    _ => false,
                };
                let bk = &*bspec.key.add(j);
                if bin_eq && sk.collid == bk.collid && same_col(arm, bspec, sk, bk) {
                    break;
                }
                j += 1;
            }
            if j == bspec.nkeys.max(0) as usize {
                return SiftStatus::Ok;
            }
            arm.key[k] = j as c_int;
            arm.key_mask |= 1u32 << j;
        }
        for (a, aa) in sift_pg_base::guard::opt_slice(spec.agg, spec.naggs as usize)
            .iter()
            .enumerate()
        {
            let ba = &*bspec.agg.add(a);
            if aa.kind != ba.kind
                || aa.restype != ba.restype
                || aa.fclause != ba.fclause
                || !same_col(arm, bspec, &aa.arg, &ba.arg)
            {
                return SiftStatus::Ok;
            }
        }
        for f in 0..(spec.nfcols.max(0) as usize) {
            if !same_col(arm, bspec, &spec.fcol[f], &bspec.fcol[f]) {
                return SiftStatus::Ok;
            }
        }
        if !t_pg_node_pred(spec.filter, bspec.filter, 0) {
            return SiftStatus::Ok;
        }
        let nr = if x.resid.is_null() {
            0
        } else {
            sift_r3_pg_list_len(x.resid.cast())
        };
        let mut common: *mut c_void = ptr::null_mut();
        let cur_cx = u_pg_mcxt_ctx(ptr::null_mut(), 1);
        for ri in 0..nr {
            let q = sift_r3_pg_list_nth(x.resid.cast(), ri);
            let (mut k, mut nt) = (-1i32, CUNodeInfo::default());
            u_pg_node_unpack(q, false, &mut nt);
            if nt.kind == UN_NODE_NULLTEST && !nt.b1 && nt.i1 == UN_NT_IS_NOT_NULL {
                let ex = nt.p1.cast_mut();
                let mut exi = CUNodeInfo::default();
                u_pg_node_unpack(ex, false, &mut exi);
                for kk in 0..(bspec.nkeys.max(0) as usize) {
                    let c = &*bspec.key.add(kk);
                    if c.src == UN_SRC_DIM && c.dim == UN_JOINED_DIM {
                        let je = sift_r3_pg_list_nth(y.jexpr.cast(), c.slot);
                        if same_resid(arm, bspec, ex.cast(), je.cast()) {
                            k = kk as i32;
                            break;
                        }
                    } else if spec_key_bin(bspec, kk as c_int).is_none() && exi.kind == UN_NODE_VAR
                    {
                        let idx = exi.i2 - 1;
                        if idx >= 0
                            && idx < x.nrcol
                            && same_col(arm, bspec, &x.rcol[idx as usize], c)
                        {
                            k = kk as i32;
                            break;
                        }
                    }
                }
            }
            if k >= 0 {
                arm.notnull |= 1u32 << k;
            } else {
                if t_pg_node_pred(q, ptr::null(), 2) {
                    return SiftStatus::Ok;
                }
                common = sift_r3_pg_list_append_in(cur_cx, common.cast(), q, err).cast();
                if err.status != 0 {
                    return status_from_err(err);
                }
            }
        }
        if is_base {
            plan.resid = common.cast();
        }
        let res_ptr = plan.resid;
        *ok_out = same_resid(&plan.arms[arm_idx], bspec, common.cast(), res_ptr);
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn two_stream_bind_inner(
    plan: &mut StreamPlan,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let (bi, mut b_ok) = (plan.base_idx, false);
        bind_arm(plan, bi, &mut b_ok)?;
        if !b_ok {
            return Ok(());
        }
        let mut narms = plan.arms.len();
        for a in 0..narms {
            if a == bi {
                continue;
            }
            let mut a_ok = false;
            bind_arm(plan, a, &mut a_ok)?;
            if !a_ok {
                narms = a;
                plan.arms.truncate(a);
                if a < 2 || bi >= a {
                    return Ok(());
                }
                break;
            }
        }
        let base = &*(*plan.arms[bi].state).spec;
        for a in 0..(base.naggs as usize) {
            let fc = (*base.agg.add(a)).fclause;
            if fc > 0 {
                let fl = sift_r3_pg_list_nth(base.filter.cast(), fc - 1);
                let mut cb_ok = false;
                u_pg_clause_bind(fl.cast(), base, &mut plan.filter[a], &mut cb_ok)?;
                if !cb_ok {
                    return Ok(());
                }
            }
        }
        let mut km = [0u32; 32];
        let mut nn = [0u32; 32];
        for a in 0..narms {
            km[a] = plan.arms[a].key_mask;
            nn[a] = plan.arms[a].notnull;
        }
        let dag = build_rollup_dag(&km[..narms], &nn[..narms]);
        plan.rollup_parent[..narms].copy_from_slice(&dag.rollup_parent[..narms]);
        plan.roots[..dag.nroots].copy_from_slice(&dag.roots[..dag.nroots]);
        plan.children[..dag.nchildren].copy_from_slice(&dag.children[..dag.nchildren]);
        plan.nroots = dag.nroots;
        plan.nchildren = dag.nchildren;
        *ok_out = true;
        Ok(())
    }
}
