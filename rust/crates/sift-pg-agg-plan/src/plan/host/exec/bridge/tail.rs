use crate::pg::{NodeOpt, planner_node, required_node};
use sift_pg_base::pg::RelFields;

use super::*;
use crate::plan::host::inlines::scalar_array;
use crate::plan::host::{inspect, invoke, pg, snapshot};
use crate::plan::node::datum;
use crate::plan::star::run::CSiftAggStarRun;
use sift_abi::PgNode;
use sift_pg_agg_abi::{agg::CSiftAggXDim, plan_star::CSiftStarDim};
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseArm;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as pg_type;
use sift_pg_sys::pg::get_array_type;
#[repr(C)]
pub(crate) struct CSiftAggMarker {
    ord: i32,
    member_col: i32,
    keys: *mut pg_type::Const,
    why: *const core::ffi::c_char,
    left: *const core::ffi::c_char,
    pub(crate) qual: *mut pg_type::Expr,
    router: *mut PgNode,
    members: i64,
    units_skipped: i64,
}
pub fn bind_marker(
    spec: NodeOpt<'_>,
    estate: Option<PgRef<'_, sift_abi::PgExecutorState>>,
    flags: i64,
) -> Result<(), SiftError> {
    // SAFETY: `spec`, `spec.marker`, `ix`, and `ops` are live PG execution handles for this scan.
    unsafe {
        let Some(spec) = spec.as_ptr().cast::<sift_pg_agg_abi::agg::CSiftAggSpec>().as_mut() else {
            return Ok(());
        };
        let Some(m) = spec.marker.cast::<CSiftAggMarker>().as_mut() else { return Ok(()) };
        if m.ord < 0 || flags & 1 != 0 {
            return Ok(());
        }
        let es = estate.as_ptr();
        let relid = u64::from(spec.relid);
        let ix = pg::index_open(relid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let rel = &*ix.cast::<sift_abi::HostRel>();
        let indrelid = invoke::need(rel.index(), "marker requires an index")?.table;
        let hp = pg::table_open(u64::from(indrelid), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let ord = m.ord;
        let mcol = m.member_col;
        let mks = m.keys.cast();
        let relation_attr = inspect::relation_attr(sift_pg_base::pg::planner::live(ix)?, mcol as i64);
        let (at_ty, at_tm, at_coll) = (relation_attr.ty, relation_attr.typmod, relation_attr.collation);
        let mks_const = planner_node::<pg_type::Const>(&mks);
        let kty = mks_const.map(|v| v.consttype()).unwrap_or_default() as u64;
        let kval = mks_const.map(|v| v.constvalue()).unwrap_or_default() as u64;
        let (ks, nk) = if kty != 1016 {
            let p = pg::alloc(8)?;
            ptr::write_unaligned(p.cast::<u64>(), kval);
            (p, 1i64)
        } else {
            let dc = sift_pg_base::pg::planner::array_values(kval as usize)?;
            (dc.values.cast(), i64::from(dc.count))
        };
        let ops = pg::store_ops(relid, false)?;
        let sc = (*ops.cast::<CSiftStoreOps>()).scope.cast_mut().cast();
        let estate = es.cast();
        let estate = required_node::<pg_type::EState>(&estate)?;
        let snap = estate.es_snapshot();
        let qcx = estate.es_query_cxt();
        let mut mm = SiftScopeMembers { n: 0, member: ptr::null_mut(), nkeys: ptr::null_mut() };
        crate::plan::host::pg::key_members(
            sc,
            hp,
            ix,
            ord as i32,
            snap.cast(),
            20,
            ks,
            nk as i32,
            at_ty as u32,
            core::ptr::null_mut(),
            0,
            qcx.cast(),
            false,
            (&raw mut mm).cast(),
            ptr::from_mut(&mut m.router).cast(),
        )?;
        let g0 = snapshot::planner_settings();
        let wm = g0.work_mem;
        let nd = (mm.n as usize) * 12;
        let chk = if mm.n > 0 && mm.member.is_null() { nd.max((wm as usize) * 1024 + 1) } else { nd };
        if chk > (wm as usize) * 1024 {
            crate::plan::host::inlines::sift_budget_check(
                chk as u64,
                wm,
                c"the members of the scope keys",
                c"work_mem",
            )?;
        }
        m.members = i64::from(mm.n);
        let tc = pg::type_cache(at_ty, 1)?;
        let eq = tc.eq;
        let oc = pg::operator_info(eq)?;
        let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
        let vr = pg::make_var(idx_var, mcol as i64, at_ty, at_tm as i64, at_coll, 0)?;
        let ti = pg::type_layout(at_ty as u32)?;
        let ca = pg::construct_array(
            mm.member.cast(),
            core::ptr::null_mut(),
            at_ty,
            (ti.byval & 1) | ((ti.align & 0xFF) << 8),
            i64::from(mm.n),
            ti.len,
        )?;
        let arr_ty = invoke::caught!(get_array_type, at_ty as u32)? as u64;
        let cn = pg::make_const(arr_ty, -1, 0, -1, (ca) as usize as u64, 0, 0)?;
        let sa = scalar_array(planner_node(&vr.cast()), planner_node(&cn.cast()), eq, oc.function, at_coll)?
            .as_ptr()
            .cast::<PgNode>();
        m.qual = sa.cast();
        spec.indexqual = pg::append(spec.indexqual.cast(), sa)?.cast();
        let rtr = m.router;
        if !rtr.is_null() {
            let (mut kp, mut tt) = (0i64, 0i64);
            crate::plan::host::pg::router_counts(sc, rtr, (&raw mut kp).cast(), (&raw mut tt).cast())?;
            m.units_skipped = tt - kp;
        }
        pg::table_close(hp, sift_pg_base::pg::LockMode::NO_LOCK)?;
        pg::index_close(ix, sift_pg_base::pg::LockMode::NO_LOCK)
    }
}
pub fn set_key_spans(arm: &mut CSiftAggFuseArm, spans: &[(i64, i64)]) {
    let set = &mut arm.key_set;
    set.n = spans.len().min(set.span.len()) as i32;
    for (slot, &(lo, hi)) in set.span.iter_mut().zip(spans) {
        slot.lo = lo;
        slot.hi = hi;
    }
}
pub fn star_keys<'pg>(
    state: &mut CSiftAggStarRun,
    rel: &sift_abi::HostRel,
    keys: &[pg_type::ScanKeyData],
    count: &mut i32,
    limit: u64,
) -> Result<Option<PgRef<'pg, pg_type::ScanKeyData>>, SiftError> {
    const CAP: usize = 128; // SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS
    let mut att = [0i32; CAP];
    let mut key = [0i32; CAP];
    let mut xd = [ptr::null::<CSiftAggXDim>(); CAP];
    let mut dm = [ptr::null::<CSiftStarDim>(); CAP];
    let mut ps = [SiftStarPush {
        kind: 0,
        keys: ptr::null(),
        rows: ptr::null(),
        nkeys: 0,
        lo: 0,
        hi: 0,
        nranges: 0,
        ranges: ptr::null_mut(),
        empty: false,
    }; CAP];
    let np = invoke::caught!(
        sift_agg_star_attr_pushes,
        ptr::from_mut(state).cast(),
        att.as_mut_ptr().cast(),
        xd.as_mut_ptr().cast(),
        dm.as_mut_ptr().cast(),
        key.as_mut_ptr().cast(),
        ps.as_mut_ptr().cast()
    )? as usize;
    let mut no = keys.len();
    let out =
        pg::alloc(((no + 3 * np).max(1) * size_of::<pg_type::ScanKeyData>()) as u64)?.cast::<pg_type::ScanKeyData>();
    // SAFETY: `out`, `rel`, `dm`, `xd`, and `ps` hold valid PG scan-key buffers and dimension arrays.
    unsafe {
        let outs = sift_pg_base::guard::opt_slice_mut(out, (no + 3 * np).max(1));
        outs[..no].copy_from_slice(keys);
        let mut fl = ptr::null_mut::<PgNode>();
        let indnatts = invoke::need(rel.index(), "star keys require an index")?.columns as i64;
        let index = &*ptr::from_ref(rel).cast::<pg_type::RelationData>();
        let opfs = index.rd_opfamily.cast();
        let colls = index.rd_indcollation.cast();
        for i in 0..np {
            let ki = key[i] as usize;
            let (dim, shape) = (&*dm[i], &*xd[i]);
            let at = i64::from(shape.fatt[ki]);
            let ty = u64::from(shape.ftype[ki]);
            let ii = dim.shape.kcls[ki] == 0;
            let fm = if at >= 1 && at <= indnatts { arr_rw(opfs, 4, (at - 1) as u64, false, 0) } else { 0 };
            let opf_mem = |st: i64| -> Result<u64, SiftError> {
                if fm == 0 {
                    return Ok(0);
                }
                pg::family_member(fm, ty, ty, st)
            };
            let (eq, ge, le) = (opf_mem(3)?, opf_mem(4)?, opf_mem(2)?);
            let bd = ii && ps[i].kind != 0 && ge != 0 && le != 0;
            let in_ok = ps[i].kind == 1 && (!ii || u64::from(ps[i].nkeys) <= limit) && eq != 0;
            if !bd && !in_ok {
                continue;
            }
            let coll = arr_rw(colls, 4, (at - 1) as u64, false, 0);
            let opcode = |opno: u64| -> Result<u64, SiftError> {
                let oa = pg::operator_info(opno)?;
                Ok(oa.function)
            };
            if bd {
                for (strategy, operator, value) in [(4, ge, ps[i].lo), (2, le, ps[i].hi)] {
                    let op_code = opcode(operator)? as u32;
                    invoke::caught!(
                        ScanKeyEntryInitialize,
                        ptr::from_mut(&mut outs[no]).cast(),
                        0,
                        at as i16,
                        strategy as u16,
                        ty as u32,
                        coll as u32,
                        op_code,
                        sift_abi::datum::from_int(ty as u32, value) as u64
                    )?;
                    no += 1;
                }
            }
            if in_ok {
                let nks = ps[i].nkeys as usize;
                let vl = pg::alloc((nks.max(1) * 8) as u64)?.cast::<u64>();
                let vls = sift_pg_base::guard::opt_slice_mut(vl, nks);
                let nat = if !ii { datum::type_native(ty as u32)? } else { false };
                for j in 0..nks {
                    vls[j] = if ii {
                        sift_abi::datum::from_int(ty as u32, sift_pg_base::guard::opt_slice(ps[i].keys, nks)[j]) as u64
                    } else {
                        let row = sift_pg_base::guard::opt_slice(ps[i].rows, nks)[j] as usize;
                        let off = sift_pg_base::guard::opt_slice(dim.col[ki], row + 1)[row] as usize;
                        let value = dim.arena.add(off);
                        if nat {
                            let len = sift_pg_base::guard::opt_slice(dim.len[ki], row + 1)[row] as i32;
                            invoke::caught!(cstring_to_text_with_len, value, len)? as u64
                        } else {
                            value as u64
                        }
                    };
                }
                let ti = pg::type_layout(ty as u32)?;
                let ca = pg::construct_array(
                    vl.cast(),
                    core::ptr::null_mut(),
                    ty,
                    (ti.byval & 1) | ((ti.align & 0xFF) << 8),
                    nks as i64,
                    ti.len,
                )?;
                let op_code = opcode(eq)? as u32;
                invoke::caught!(
                    ScanKeyEntryInitialize,
                    ptr::from_mut(&mut outs[no]).cast(),
                    0x0020,
                    at as i16,
                    3,
                    ty as u32,
                    coll as u32,
                    op_code,
                    ca as u64
                )?;
                no += 1;
            }
            fl = pg::bms_add_member(fl.cast(), i64::from(att[i]))?.cast();
        }
        *count = no as i32;
        state.key_filters = crate::plan::host::client::bitmap(fl.cast()).count() as u32;
        Ok(PgRef::from_raw(out.cast()))
    }
}
pub fn prune_fraction(store: NodeOpt<'_>, quals: NodeOpt<'_>, index_id: u64) -> Result<f64, SiftError> {
    let ops = store.as_ptr();
    pg::range_prune(ops, index_id as u32, quals.as_ptr())
}
pub fn preagg_flags(store: Option<&CSiftStoreOps>) -> u64 {
    let Some(ops) = store else { return 0 };
    if !invoke::live!(ops.preagg).is_some_and(|p| !p.answered.is_null()) {
        return 0;
    }
    let two = invoke::live!(ops.jsonb).is_some_and(|j| !j.unnest_two_level.is_null());
    1 | (u64::from(two) << 1)
}
pub fn answer_fraction(
    store: Option<&CSiftStoreOps>,
    spec: NodeOpt<'_>,
    clauses: PgListRef<'_, pg_type::Node>,
    index_id: u64,
) -> Result<f64, SiftError> {
    let pa = store.map_or(ptr::null_mut(), |s| s.preagg.cast_mut().cast());
    pg::preagg_answered(pa, index_id as u32, false, spec.as_ptr(), clauses.as_ptr().cast())
}
pub fn json_flags(store: Option<&CSiftStoreOps>) -> u64 {
    let Some(jb) = store.and_then(|s| invoke::live!(s.jsonb)) else { return 0 };
    u64::from(jb.path_casts) | (u64::from(jb.int_casts) << 1) | (u64::from(jb.exact_values) << 2)
}
