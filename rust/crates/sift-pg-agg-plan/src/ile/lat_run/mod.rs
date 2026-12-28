mod side;
use super::bounds::sift_agg_keyed_dim_may_raise;
use super::keys_src::{CSiftAggKey, unique_index_on};
use super::lat_keys::{
    gated_probe_impl, key_rels_impl, key_ties_impl, keys_order_impl, keys_query_impl,
    keys_rows_impl, outer_cols_impl, outer_cols_match_impl,
};
use super::lat_memo::{
    CSiftAggLatLevels, LateralMemoFindDimImplArgs, LateralMemoPlanKeyedImplArgs,
    LateralMemoPutDimImplArgs, lat_levels_of_impl, lat_levels_query, lat_lift_columns_impl,
    lateral_memo_find_dim_impl, lateral_memo_plan_keyed_impl, lateral_memo_put_dim_impl,
};
use super::native;
use super::safety::{
    agg_planned_dim_may_raise, node_may_raise_impl, planned_query_may_raise_impl, rte_has_rls_impl,
};
use crate::abi::consts::{RTE_SUBQUERY, SAGG_J_LEFT_EQUI};
use crate::guard::opt_slice;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::set_join_quals;
use crate::ile::pg::{
    TAG_BITMAP_HEAP_PATH, TAG_INDEX_PATH, TAG_OPEXPR, TAG_RANGETBLREF, TAG_VAR, copy_object,
    expr_type, index_opt_keys, list_append, list_append_int, list_concat, list_len, list_nth,
    node_tag, pg_globals, u64_ptr,
};
use crate::plan::abi::join::{CSiftAggJoinShape, CSiftAggLateralDim};
use crate::plan::consts::FORWARD_SCAN;
use crate::plan::dim::lateral_memo::{CLatDimPlan, CLatKeyedPlan};
use crate::plan::host::client;
use crate::plan::host::pg::bms_free;
use crate::plan::join::pg::u64_p;
use core::ffi::{c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{FIRST_NORMAL_OID, INT4OID};
use sift_host::SiftError;
use sift_ht::lateral_driver::{
    LatConjunctInfo, LatDimProbeMeta, LatLoadInputs, LatPlanHost, LatPtr, LatUnreadMeta,
    lat_run_join_dim,
};
use sift_ht::lateral_plan::{LatQualIr, LatShapeIn, LatSideIr};
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
const BACKWARD_SCAN: u64 = (-1i32) as i64 as u64;
const LAT_PLAN_HOST_TAG_DISTINCT_EXPR: i32 = 28;
use super::lat_plan::*;
use crate::abi::consts::{RELKIND_MATVIEW, RELKIND_RELATION, RTE_RELATION};
struct IleLatHost {
    root: *mut sift_abi::HostPlannerInfo,
    home: *mut PgNode,
    map: *const u32,
    lateral: *mut PgNode,
    relid: u32,
    sh: *mut CSiftAggJoinShape,
    at: usize,
    outer_resid_len: i32,
    ndims: i32,
    sp: *const PgNode,
    lrte: *const PgNode,
    source: *const PgNode,
    t: Ties,
    krels: *mut PgNode,
    attrs: *mut PgNode,
    ld: *mut CSiftAggLateralDim,
    kld: *mut CSiftAggLateralDim,
    fl_low: i32,
}
fn build_dim_rel(
    h: &IleLatHost,
    sub: *mut PgNode,
    out: &mut CSiftAggLateralDim,
) -> Result<*mut sift_abi::HostRelOptInfo, SiftError> {
    Ok(dimension_rel(
        h.root,
        h.lateral,
        h.relid,
        sub,
        &h.t,
        h.attrs,
        DimensionRelArgs {
            map: h.map,
            out,
            fl_low: h.fl_low,
        },
    )?
    .cast())
}
impl LatPlanHost for IleLatHost {
    fn precheck_and_shape(&mut self) -> Result<Option<LatShapeIn>, SiftError> {
        let lw = fields::relation((self.lateral).cast());
        let l2 = native::join_path_raw(0, self.lateral, 0, 0, 0, 0, 0, 0, 0)?;
        if lw[3] != u64::from(RTE_SUBQUERY) || l2[5] == 0 {
            return Ok(None);
        }
        let q = pg_fields::subquery(self.lrte.cast());
        let qfl = native_ast::query_flags(q.cast());
        let rt = pg_fields::rtable(q.cast()).cast::<c_void>();
        let flist = u64_ptr::<c_void>(native_ast::fromlist(q.cast()));
        let jquals = native_ast::quals(q.cast());
        let rte = if list_len(rt.cast_const().cast())? == 1 {
            list_nth(rt.cast_const().cast(), 0)?
        } else {
            ptr::null_mut()
        };
        self.source = rte;
        const DISALLOWED: u64 = (1 << 2)
            | (1 << 3)
            | (1 << 4)
            | (1 << 5)
            | (1 << 7)
            | (1 << 8)
            | (1 << 9)
            | (1 << 10)
            | (1 << 11)
            | (1 << 12)
            | (1 << 14)
            | (1 << 15);
        let basic = (qfl & (DISALLOWED | 1)) == 1
            && pg_fields::groups(q.cast()).is_null()
            && pg_fields::distinct(q.cast()).is_null()
            && !rte.is_null()
            && list_len(flist.cast_const().cast())? == 1
            && jquals != 0
            && node_tag(list_nth(flist.cast_const().cast(), 0)?)? == TAG_RANGETBLREF;
        let lim_c = count_of(pg_fields::limit(q.cast()).cast())?;
        let loff = u64_ptr::<c_void>(fields::query((q).cast())[6]);
        let off_c = if loff.is_null() {
            0
        } else {
            count_of(loff.cast())?
        };
        let has_sort = !pg_fields::sort(q.cast()).is_null();
        let safe_src = if basic {
            let rfl = native_ast::rte_flags(rte.cast())?;
            let stored = (rfl & 0xff) as u32 == RTE_RELATION
                && matches!(
                    ((rfl >> 8) & 0xff) as u32,
                    RELKIND_RELATION | RELKIND_MATVIEW
                );
            let relid = pg_fields::relid(rte.cast());
            let tl = pg_fields::targets(q.cast()).cast::<PgNode>();
            let jt = fields::query((q).cast())[3] as usize as *mut PgNode;
            stored
                && ((rfl >> 18) & 1) == 0
                && !rte_has_rls_impl(q, rte, false)?
                && native::children_ptr(relid)?.is_null()
                && native_ast::volatile(tl.cast_const())? == 0
                && native_ast::volatile(jt.cast_const())? == 0
                && !node_may_raise_impl(tl.cast())?
                && !node_may_raise_impl(jt.cast())?
        } else {
            false
        };
        let flags = u32::from(basic)
            | (u32::from(!loff.is_null()) << 1)
            | (u32::from(has_sort) << 2)
            | (u32::from(safe_src) << 3);
        Ok(Some(LatShapeIn {
            flags,
            limit_count: lim_c,
            offset_count: off_c,
        }))
    }
    fn where_conjuncts(&mut self) -> Result<Vec<LatConjunctInfo>, SiftError> {
        let q = pg_fields::subquery(self.lrte.cast()).cast::<PgNode>();
        let conjs = u64_ptr::<c_void>(native_ast::implicit(
            (native_ast::quals(q.cast_const())) as *const _,
        )?);
        let n = list_len(conjs.cast_const().cast())?;
        let mut out = Vec::with_capacity(n.max(0) as usize);
        for i in 0..n {
            let qual = list_nth(conjs.cast_const().cast(), i)?;
            let ns = native::operand_bool(14, qual, 0, 0, ptr::null_mut())?
                && node_tag(native::operand_ptr(13, qual, 0, 0, ptr::null_mut())?)?
                    == LAT_PLAN_HOST_TAG_DISTINCT_EXPR;
            let oe = if ns {
                native::operand_ptr(13, qual, 0, 0, ptr::null_mut())?
            } else {
                qual
            };
            let is_op = node_tag(qual)? == TAG_OPEXPR || ns;
            let r = lat_levels_of_impl(qual)?;
            let (nargs, opno, icoll) = if is_op {
                let args = pg_fields::op_args(oe.cast()).cast::<c_void>();
                (
                    list_len(args.cast_const().cast())?,
                    pg_fields::operator(oe.cast()) as u32,
                    pg_fields::op_collation(oe.cast()) as u32,
                )
            } else {
                (0, 0, 0)
            };
            let mut hj = false;
            let (mut s0, mut s1) = (
                LatSideIr {
                    inner_var: false,
                    outer_local: false,
                    outer_up1: false,
                    outer_up2: false,
                    outer_deeper: false,
                    outer_vol: false,
                    lift_ok: false,
                    types_agree: false,
                    inner_varno: 0,
                    inner_attno: 0,
                },
                LatSideIr {
                    inner_var: false,
                    outer_local: false,
                    outer_up1: false,
                    outer_up2: false,
                    outer_deeper: false,
                    outer_vol: false,
                    lift_ok: false,
                    types_agree: false,
                    inner_varno: 0,
                    inner_attno: 0,
                },
            );
            let (mut k0, mut p0, mut k1, mut p1) =
                (ptr::null(), ptr::null_mut(), ptr::null(), ptr::null_mut());
            if is_op && nargs == 2 && opno < FIRST_NORMAL_OID && (r.up1 || r.up2) && !r.deeper {
                let args = pg_fields::op_args(oe.cast()).cast::<c_void>();
                let a0 = list_nth(args.cast_const().cast(), 0)?;
                let a1 = list_nth(args.cast_const().cast(), 1)?;
                hj = native::operand_bool(
                    22,
                    u64::from(opno),
                    u64::from(expr_type(a0)?),
                    0,
                    ptr::null_mut(),
                )?;
                if hj {
                    (s0, k0, p0) = self.pack_side(a0, a1, icoll)?;
                    (s1, k1, p1) = self.pack_side(a1, a0, icoll)?;
                }
            }
            let mut qv = false;
            let mut glok = false;
            let mut gl: *mut PgNode = ptr::null_mut();
            if !r.local && !r.deeper && (r.up1 || r.up2) && !(r.up2 && self.map.is_null()) {
                qv = native_ast::volatile(qual.cast())? != 0;
                if !qv {
                    (gl, glok) = lat_lift_columns_impl(qual, self.map)?;
                }
            }
            out.push(LatConjunctInfo {
                qual: LatPtr(u64_p(qual)),
                ir: LatQualIr {
                    local: r.local,
                    up1: r.up1,
                    up2: r.up2,
                    deeper: r.deeper,
                    has_map: !self.map.is_null(),
                    is_op_or_ns: is_op,
                    hashjoinable: hj,
                    qual_vol: qv,
                    gate_lift_ok: glok,
                    nargs,
                    opno,
                    s0,
                    s1,
                },
                opno,
                collid: icoll,
                null_safe: ns,
                key0: LatPtr(u64_p(k0.cast_mut())),
                probe0: LatPtr(u64_p(p0)),
                key1: LatPtr(u64_p(k1.cast_mut())),
                probe1: LatPtr(u64_p(p1)),
                gate_lifted: LatPtr(u64_p(gl)),
            });
        }
        Ok(out)
    }
    fn commit_ties(
        &mut self,
        keys: &[LatPtr],
        probes: &[LatPtr],
        colls: &[u32],
        ops: &[u32],
        null_safe: &[bool],
        rest: &[LatPtr],
        gates: &[LatPtr],
        gate_quals: &[LatPtr],
        need_gate_key: bool,
    ) -> Result<(), SiftError> {
        if need_gate_key {
            let one = native::constant_ptr(u64::from(INT4OID), -1i32 as i64 as u64, 0, 4, 1, 0, 1)?;
            self.t.keys = list_append(ptr::null_mut(), one)?;
            self.t.probes = list_append(ptr::null_mut(), copy_object(one)?)?;
            self.t.colls = native::append_oid_ptr(ptr::null_mut(), 0)?;
            self.t.ops = native::append_oid_ptr(ptr::null_mut(), 0)?;
            self.t.null_safe = list_append_int(ptr::null_mut(), 0)?.cast();
        } else {
            for k in 0..keys.len() {
                self.t.keys = list_append(self.t.keys, copy_object(u64_ptr(keys[k].0))?)?;
                self.t.probes = list_append(self.t.probes, u64_ptr(probes[k].0))?;
                self.t.colls = native::append_oid_ptr(self.t.colls as *mut _, u64::from(colls[k]))?;
                self.t.ops = native::append_oid_ptr(self.t.ops as *mut _, u64::from(ops[k]))?;
                self.t.null_safe =
                    list_append_int(self.t.null_safe.cast(), i32::from(null_safe[k]))?.cast();
            }
        }
        for r in rest {
            self.t.rest = list_append(self.t.rest, u64_ptr(r.0))?;
        }
        for i in 0..gates.len() {
            self.t.gates = list_append(self.t.gates, u64_ptr(gates[i].0))?;
            self.t.gate_quals = list_append(self.t.gate_quals, u64_ptr(gate_quals[i].0))?;
        }
        Ok(())
    }
    fn unread_meta(&mut self) -> Result<LatUnreadMeta, SiftError> {
        let mode = unsafe { (*self.sh).dim[self.at].mode } as i32;
        let lw = native::rel_info_raw(self.lateral as *mut _)?;
        let lexprs = native::rel_paths_raw(self.lateral as *mut _)?[1] as usize as *mut PgNode;
        self.attrs = native::attributes_ptr(lexprs, lw[0], self.attrs as *mut _)?;
        let lbr = u64_ptr::<c_void>(lw[6]);
        for i in 0..list_len(lbr.cast_const().cast())? {
            let cl = native::restriction_raw(list_nth(lbr.cast_const().cast(), i)?)?[0] as usize
                as *mut PgNode;
            self.attrs = native::attributes_ptr(cl, lw[0], self.attrs as *mut _)?;
        }
        let subq = pg_fields::subquery(self.lrte.cast());
        let stl = pg_fields::targets(subq.cast());
        let mut any_v = false;
        for i in 0..list_len(stl)? {
            let meta = pg_fields::target_info((list_nth(stl, i)?) as *const _);
            if (meta & 1) == 0
                && needed_column(self.attrs, ((meta >> 33) & 0xffff) as i16, self.fl_low)?
            {
                any_v = true;
            }
        }
        let lji = u64_ptr::<c_void>(lw[7]);
        let mut jb = false;
        for i in 0..list_len(lji.cast_const().cast())? {
            let cl = native::restriction_raw(list_nth(lji.cast_const().cast(), i)?)?[0] as usize
                as *mut PgNode;
            jb |= node_may_raise_impl(cl.cast())? || native_ast::volatile(cl.cast_const())? != 0;
        }
        let subroot = u64_ptr::<c_void>(fields::relation((self.lateral).cast())[2]);
        let sb = if !any_v && !jb && mode == (SAGG_J_LEFT_EQUI as i32) {
            native_ast::volatile(subq.cast())? != 0
                || agg_planned_dim_may_raise(self.home.cast(), subq)
                || (!subroot.is_null() && planned_query_may_raise_impl(subroot.cast())?)
        } else {
            false
        };
        let lr_kind = fields::rte((self.lrte.cast_mut()).cast())[0];
        let loff = fields::query((subq).cast())[6];
        Ok(LatUnreadMeta {
            mode,
            is_subquery: lr_kind == u64::from(RTE_SUBQUERY),
            has_offset: loff != 0,
            has_baserestrict: !lbr.is_null(),
            needs_whole_row: needed_column(self.attrs, 0, self.fl_low)?,
            any_visible_needed: any_v,
            joininfo_bad: jb,
            sub_bad: sb,
        })
    }
    fn dim_probe_meta(&mut self) -> Result<LatDimProbeMeta, SiftError> {
        let sc = native_scan(self.lateral)?;
        let sc_tag = node_tag(sc)?;
        let scw = native::path_info_raw(sc as *mut _)?;
        let ip = if sc_tag == TAG_INDEX_PATH {
            sc
        } else if sc_tag == TAG_BITMAP_HEAP_PATH && node_tag(u64_ptr(scw[1]))? == TAG_INDEX_PATH {
            u64_ptr(scw[1])
        } else {
            ptr::null()
        };
        let ix = if !ip.is_null() {
            u64_ptr::<c_void>(native::path_info_raw(ip as *mut _)?[2])
        } else {
            ptr::null_mut()
        };
        let nk_keys = list_len(self.t.keys.cast())?.clamp(0, 8) as usize;
        let mut ks = Vec::with_capacity(32);
        for k in 0..nk_keys {
            ks.push(CSiftAggKey {
                expr: list_nth(self.t.keys.cast(), k as i32)?.cast(),
                opno: client::list_oid(self.t.ops.cast(), k as i64) as u32,
                collid: client::list_oid(self.t.colls.cast(), k as i64) as u32,
                null_safe: client::list_int(self.t.null_safe.cast(), k as i64) != 0,
            });
        }
        let src_oid = pg_fields::relid(self.source.cast()) as u32;
        let uniq = unsafe {
            super::keys_src::sift_agg_unique_key_under(
                src_oid,
                1,
                ks.len() as c_int,
                ks.as_ptr(),
                self.t.rest,
            )
        };
        let subq = pg_fields::subquery(self.lrte.cast());
        let scl = pg_fields::sort(subq.cast()).cast::<c_void>();
        let stl = pg_fields::targets(subq.cast());
        let mut tord = false;
        if !uniq && !scl.is_null() && list_len(self.t.keys.cast())? <= 32 {
            let mut ok_o = true;
            let mut no = 0usize;
            for i in 0..list_len(scl.cast_const().cast())? {
                let sgc = list_nth(scl.cast_const().cast(), i)?;
                let v = u64_ptr::<c_void>(native_ast::sort_expr(sgc.cast(), stl.cast())?);
                if node_tag(v.cast_const().cast())? != TAG_VAR || ks.len() == 32 {
                    ok_o = false;
                    break;
                }
                let vv = pg_fields::var_info(v.cast());
                if (vv & 0xffff) != 1
                    || ((vv >> 32) & 0xffff) != 0
                    || ((vv >> 16) & 0xffff) as i16 <= 0
                {
                    ok_o = false;
                    break;
                }
                let eqop = fields::sort_group((sgc).cast())[1] as u32;
                let vc = pg_fields::var_collation(v.cast()) as u32;
                ks.push(CSiftAggKey {
                    expr: v.cast(),
                    opno: eqop,
                    collid: vc,
                    null_safe: false,
                });
                no += 1;
            }
            if ok_o {
                tord = unique_index_on(src_oid, 1, nk_keys, no, &ks, ptr::null(), 32)?;
            }
        }
        let mut rr = false;
        for i in 0..list_len(stl)? {
            let te = list_nth(stl, i)?;
            let meta = pg_fields::target_info(te.cast());
            if (meta & 1) == 0
                && needed_column(self.attrs, ((meta >> 33) & 0xffff) as i16, self.fl_low)?
            {
                rr |= native::operand_bool(
                    2,
                    pg_fields::target_expr(te.cast()),
                    0,
                    0,
                    ptr::null_mut(),
                )?;
            }
        }
        let mut tie_attnos = Vec::new();
        for i in 0..list_len(self.t.keys.cast())? {
            let k = list_nth(self.t.keys.cast(), i)?;
            if node_tag(k)? == TAG_VAR && tie_attnos.len() < 8 {
                tie_attnos.push(((pg_fields::var_info(k.cast()) >> 16) & 0xffff) as i16);
            }
        }
        let (idx_nk, idx_keys, rev_sort, nulls_first, has_sortop) = if !ix.is_null() {
            let ix5 = native::join_path_raw(1, ix, 0, 0, 0, 0, 0, 0, 0)?;
            let sfw = native::make_raw(12, ix, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            let n = ix5[1] as usize;
            unsafe {
                (
                    n as i32,
                    index_opt_keys(ix5[7], n).to_vec(),
                    opt_slice(u64_ptr::<bool>(sfw[1]), n).to_vec(),
                    opt_slice(u64_ptr::<bool>(sfw[2]), n).to_vec(),
                    sfw[0] != 0,
                )
            }
        } else {
            (0, Vec::new(), Vec::new(), Vec::new(), false)
        };
        let path_rows = if !ip.is_null() {
            f64::from_bits(native::join_path_raw(2, ip.cast_mut(), 0, 0, 0, 0, 0, 0, 0)?[5])
        } else {
            0.0
        };
        let tbm_max = native::upper_f64(30, 0, 0, 0, 0, 0, 0, 0)?;
        let scan_kind = if (scw[0] & 2) != 0 {
            1
        } else if sc_tag == TAG_INDEX_PATH {
            2
        } else if !ip.is_null() {
            3
        } else {
            0
        };
        Ok(LatDimProbeMeta {
            unique: uniq,
            has_sort: !scl.is_null(),
            native_backward: sc_tag == TAG_INDEX_PATH && scw[7] == BACKWARD_SCAN,
            total_order: tord,
            reads_row: rr,
            forward: sc_tag == TAG_INDEX_PATH && scw[7] == FORWARD_SCAN,
            idx_has_sortop: has_sortop,
            scan_kind,
            idx_nkeycols: idx_nk,
            path_rows,
            tbm_max_entries: tbm_max,
            idx_keys,
            rev_sort,
            nulls_first,
            tie_attnos,
            cand_ix: LatPtr(u64_p(ix)),
        })
    }
    fn build_unkeyed_dim(
        &mut self,
        strat: u8,
        unread: bool,
        from: i64,
        to: i64,
        ix: LatPtr,
    ) -> Result<bool, SiftError> {
        let subq = pg_fields::subquery(self.lrte.cast());
        let ix_p = u64_ptr::<c_void>(ix.0);
        let mut r = CSiftAggLatLevels::default();
        let dq = if strat == 1 {
            ranked_query(self.attrs, subq, &self.t, from, to, &mut r, self.fl_low)?
        } else {
            dimension_query(
                self.attrs,
                subq,
                &self.t,
                strat == 2,
                ix_p.cast_const().cast(),
                self.fl_low,
            )?
        };
        if strat != 1 && !dq.is_null() {
            if unread {
                let f = native::operand_ptr(17, 0, 0, 0, ptr::null_mut())?;
                set_join_quals(dq, f);
            }
            lat_levels_query(dq, &mut r)?;
        }
        let mut plan = CLatDimPlan::default();
        let mut ok = false;
        if !dq.is_null() && !r.up1 && !r.up2 && !r.deeper {
            let ix_oid = if ix_p.is_null() {
                0
            } else {
                native::index_info_raw(ix_p as *mut _)?[1] as u32
            };
            let mut sup = SupArg {
                sub: subq,
                map: ptr::null(),
                keys: ptr::null_mut(),
                t: &self.t,
                cols: ptr::null_mut(),
                ix: ix_p.cast_const().cast(),
                unique: strat == 2,
                fl_low: self.fl_low,
            };
            if !lateral_memo_find_dim_impl(LateralMemoFindDimImplArgs {
                root: self.root,
                dq,
                ix_oid,
                attrs: self.attrs,
                unread,
                ranked: strat == 1,
                build_sup: dim_sup_cb as *const () as *const PgNode,
                sup_arg: (&raw mut sup).cast(),
                out: &mut plan,
                ok_out: &mut ok,
            })? {
                let dqk = copy_object(dq)?;
                #[cfg(feature = "testing")]
                crate::plan::dim::lateral_memo::sift_agg_lateral_memo_note_dim_plan();
                let alias = leaf::alias_name(self.lrte)?;
                plan.sub = native::join_path_ptr(9, self.root, dq, alias, 0, 0, 0, 0, 0)?.cast();
                let fw = native::upper_raw(4, plan.sub, 1, 0, 0, 0, 0, 0)?;
                let fin = u64_ptr::<c_void>(fw[0]);
                let cheap = u64_ptr::<c_void>(fw[2]);
                if ix_p.is_null() {
                    plan.subpath = cheap;
                } else {
                    let brel = native::make_raw(
                        11,
                        plan.sub,
                        0,
                        0,
                        0,
                        0,
                        ptr::null_mut(),
                        0,
                        ptr::null_mut(),
                    )?[5];
                    let bplist =
                        u64_ptr::<c_void>(native::join_path_raw(0, brel, 0, 0, 0, 0, 0, 0, 0)?[2]);
                    let nk = list_len(self.t.keys.cast())?;
                    let cheap_rows = native::join_path_raw(2, cheap, 0, 0, 0, 0, 0, 0, 0)?[5];
                    let f_ut = native::make_raw(
                        11,
                        plan.sub,
                        0,
                        0,
                        0,
                        0,
                        ptr::null_mut(),
                        0,
                        ptr::null_mut(),
                    )?[4];
                    for i in 0..list_len(bplist.cast_const().cast())? {
                        let p = list_nth(bplist.cast_const().cast(), i)?;
                        let sp = scan_of(p)?;
                        if node_tag(sp)? != TAG_INDEX_PATH {
                            continue;
                        }
                        let spw = native::path_info_raw(sp as *mut _)?;
                        let sp_oid = native::index_info_raw((spw[2]) as *mut _)?[1] as u32;
                        let p_has_param =
                            (native::join_path_raw(2, p, 0, 0, 0, 0, 0, 0, 0)?[0] & 1) != 0;
                        let pks = u64_ptr::<c_void>(native::path_info_raw(p as *mut _)?[3]);
                        if sp_oid == ix_oid
                            && !p_has_param
                            && spw[7] == FORWARD_SCAN
                            && list_len(pks.cast_const().cast())? >= nk
                        {
                            let uq = native::upper_ptr(
                                29, plan.sub, fin, p, nk as u64, cheap_rows, 0, 0,
                            )?;
                            plan.subpath =
                                native::upper_ptr(28, plan.sub, fin, uq, f_ut, 0, 0, 0)?.cast();
                            break;
                        }
                    }
                }
                ok = !plan.subpath.is_null();
                lateral_memo_put_dim_impl(LateralMemoPutDimImplArgs {
                    root: self.root,
                    dq: dqk,
                    ix_oid,
                    attrs: self.attrs,
                    unread,
                    ranked: strat == 1,
                    ok,
                    plan: &plan,
                })?;
            }
        }
        if ok {
            let ld = unsafe { &mut *self.ld };
            ld.ranked = strat == 1;
            ld.gates = self.t.gates;
            ld.rel = build_dim_rel(self, plan.sub.cast(), ld)?;
            ok = !ld.rel.is_null();
            if ok {
                attach_dim_path(ld.rel.cast(), plan.subpath.cast())?;
            }
        }
        Ok(ok)
    }
    fn dim_rel_ok(&mut self, keyed: bool) -> Result<bool, SiftError> {
        let rel = self.used_dim(keyed).rel;
        native::upper_bool(20, self.root, rel, self.ndims as u64, 0, 0, 0, 0)
    }
    fn dim_load_inputs(&mut self, keyed: bool) -> Result<LatLoadInputs, SiftError> {
        let rel = self.used_dim(keyed).rel;
        let p = u64_ptr::<c_void>(native::join_path_raw(0, rel, 0, 0, 0, 0, 0, 0, 0)?[4]);
        let sub = u64_ptr::<c_void>(native::path_info_raw(p as *mut _)?[1]);
        let pw = native::join_path_raw(2, p, 0, 0, 0, 0, 0, 0, 0)?;
        let sw = native::join_path_raw(2, sub, 0, 0, 0, 0, 0, 0, 0)?;
        let fact = unsafe { (*self.sh).fact };
        let rc = if keyed {
            0.0
        } else {
            native::upper_f64(21, self.root, sub, fact, 0, 0, 0, 0)?
        };
        let g = pg_globals()?;
        Ok(LatLoadInputs {
            total_cost: f64::from_bits(pw[4]),
            read_cost: rc,
            sub_total_cost: f64::from_bits(sw[4]),
            rows: f64::from_bits(native::rel_info_raw(rel as *mut _)?[5]),
            cpu_op_cost: g.cpu_operator_cost,
        })
    }
    fn build_keyed_dim(
        &mut self,
        is_ranked: bool,
    ) -> Result<Option<(f64, f64, f64, f64, f64)>, SiftError> {
        if is_ranked || !native::scan_cost_bool(11, self.lateral, ptr::null_mut(), 0, 0, 0, 0)? {
            return Ok(None);
        }
        let sh = unsafe { &*self.sh };
        let f_id = native::rel_info_raw(sh.fact as *mut _)?[0];
        let frte = native::rte_ptr(self.root as *mut _, f_id)?;
        let ffl = native_ast::rte_flags(frte.cast())?;
        if (ffl & 0xff) as u32 != RTE_RELATION || ((ffl >> 20) & 1) != 0 {
            return Ok(None);
        }
        let subq = pg_fields::subquery(self.lrte.cast());
        let sub = ungated_sub(subq, &self.t, self.attrs, self.map, self.fl_low)?;
        if sub.is_null() {
            return Ok(None);
        }
        let cols = outer_cols_impl(sub)?;
        if !outer_cols_match_impl(cols.cast(), self.t.probes)? {
            return Ok(None);
        }
        let rels = key_rels_impl(self.root, self.sh.cast(), self.at as c_int, cols.cast())?;
        if rels.is_null() {
            return Ok(None);
        }
        let mut kquals = list_concat(key_ties_impl(self.root, rels)?.cast(), self.t.gates)?;
        for i in 0..list_len(sh.resid.cast())? {
            let riw = native::restriction_raw(list_nth(sh.resid.cast(), i)?)?;
            if (riw[6] & 1) == 0
                && !node_may_raise_impl(u64_ptr(riw[0]))?
                && native_ast::volatile((riw[0]) as *const _)? == 0
            {
                kquals = native::change_ptr(kquals, 7, riw[0], 0)?.cast();
            }
        }
        let keys = keys_query_impl(self.root, rels, kquals, cols.cast())?;
        if keys.is_null() {
            return Ok(None);
        }
        if !sh.elem.is_null() {
            keys_order_impl(
                keys,
                cols.cast(),
                self.t.keys,
                self.t.probes,
                native_scan(self.lateral)?,
            )?;
        }
        let kq = keyed_query(self.attrs, sub, keys, &self.t, cols.cast(), self.fl_low)?;
        let mut sup = SupArg {
            sub: subq,
            map: self.map,
            keys,
            t: &self.t,
            cols: cols.cast(),
            ix: ptr::null(),
            unique: false,
            fl_low: self.fl_low,
        };
        let mut kp = CLatKeyedPlan::default();
        let alias = native::rte_alias(u64_p(self.lrte.cast_mut()))?.cast();
        if !lateral_memo_plan_keyed_impl(LateralMemoPlanKeyedImplArgs {
            root: self.root,
            kq,
            keys,
            attrs: self.attrs,
            aliasname: alias,
            build_sup: keyed_sup_cb as *const () as *const PgNode,
            sup_arg: (&raw mut sup).cast(),
            out: &mut kp,
        })? {
            return Ok(None);
        }
        let kld = unsafe { &mut *self.kld };
        kld.rel = build_dim_rel(self, kp.planned.cast(), kld)?;
        if kld.rel.is_null() {
            return Ok(None);
        }
        attach_dim_path(kld.rel.cast(), kp.final_path.cast())?;
        self.krels = rels;
        let krows = keys_rows_impl(self.root, rels, cols.cast())?;
        let orows =
            f64::from_bits(native::join_path_raw(2, kp.outerjoinpath, 0, 0, 0, 0, 0, 0, 0)?[5]);
        let dcost = native::upper_f64(22, self.root, kp.outerjoinpath, sh.fact, 0, 0, 0, 0)?;
        let g = pg_globals()?;
        Ok(Some((krows, orows, dcost, kp.run_cost, g.cpu_tuple_cost)))
    }
    fn finish_keyed_cost(&mut self, rows: f64, total_cost: f64) -> Result<(), SiftError> {
        let rel = self.used_dim(true).rel;
        let p = u64_ptr::<c_void>(native::join_path_raw(0, rel, 0, 0, 0, 0, 0, 0, 0)?[4]);
        let pw = native::join_path_raw(2, p, 0, 0, 0, 0, 0, 0, 0)?;
        leaf::set_rows(rel.cast(), rows)?;
        native::cost(p as *mut _, rows.to_bits(), pw[1], total_cost.to_bits())?;
        Ok(())
    }
    fn keyed_raises(&mut self) -> Result<bool, SiftError> {
        let rel = self.used_dim(true).rel;
        let subroot = u64_ptr::<c_void>(fields::relation(rel.cast())[2]);
        Ok(sift_agg_keyed_dim_may_raise(
            self.root,
            self.sh.cast(),
            self.at as c_int,
            self.krels,
            subroot.cast(),
            self.sp,
            self.outer_resid_len,
        ))
    }
    fn unkeyed_raises(&mut self) -> Result<bool, SiftError> {
        let rel = self.used_dim(false).rel;
        let subroot = u64_ptr::<c_void>(fields::relation((rel).cast())[2]);
        Ok(!subroot.is_null() && planned_query_may_raise_impl(subroot.cast())?)
    }
    fn gate_roles(&mut self, probed: bool) -> Result<(bool, bool, Vec<bool>, Vec<i32>), SiftError> {
        let has_gates = unsafe { !(*self.ld).gates.is_null() };
        if !has_gates {
            return Ok((false, !self.map.is_null(), Vec::new(), Vec::new()));
        }
        let u = *self.used_dim(probed);
        let n = u.nkeys.clamp(0, 8) as usize;
        let mut roles = vec![-2i32; n];
        if !self.map.is_null() {
            for (k, r) in roles.iter_mut().enumerate() {
                *r = leaf::expression_role(self.sh.cast(), u.probe[k].cast())? as i64 as i32;
            }
        }
        Ok((true, !self.map.is_null(), u.null_safe[..n].to_vec(), roles))
    }
    fn apply_gate(&mut self, probed: bool, gk: i32) -> Result<(), SiftError> {
        let gates = unsafe { (*self.ld).gates };
        let u = unsafe { &mut *(if probed { self.kld } else { self.ld }) };
        u.probe[gk as usize] = gated_probe_impl(u.probe[gk as usize].cast(), gates)?.cast();
        Ok(())
    }
    fn dim_key_checks(
        &mut self,
        probed: bool,
    ) -> Result<(Vec<i32>, Vec<bool>, Vec<bool>), SiftError> {
        let u = *self.used_dim(probed);
        let n = u.nkeys.clamp(0, 8) as usize;
        let (mut roles, mut iv, mut po) = (
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
        );
        for k in 0..n {
            roles.push(leaf::expression_role(self.sh.cast(), u.probe[k].cast())? as i64 as i32);
            let is_v = node_tag(u.probe[k].cast())? == TAG_VAR;
            iv.push(is_v);
            po.push(is_v || native::upper_bool(24, 0, u.probe[k].cast_mut(), 0, 0, 0, 0, 0)?);
        }
        Ok((roles, iv, po))
    }
    fn attach_dim_keys(&mut self, probed: bool) -> Result<bool, SiftError> {
        let u = *self.used_dim(probed);
        let d = unsafe { &mut (*self.sh).dim[self.at] };
        d.probed = probed;
        d.ranked = u.ranked;
        d.rel = u.rel;
        d.lateral = true;
        let dp = ptr::from_mut(d);
        for k in 0..(u.nkeys.clamp(0, 8) as usize) {
            if !native::upper_bool(
                12,
                dp.cast::<c_void>(),
                u.probe[k].cast_mut(),
                u.key[k].cast_mut(),
                0,
                u64::from(u.op[k]),
                u64::from(u.coll[k]),
                u64::from(u.null_safe[k]),
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
#[derive(Debug)]
pub struct LateralJoinDimImplArgs {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub home: *mut PgNode,
    pub map: *const u32,
    pub lateral: *mut PgNode,
    pub relid: u32,
    pub sh: *mut CSiftAggJoinShape,
    pub at: c_int,
    pub check_raise: bool,
    pub sp: *const PgNode,
    pub outer_resid_len: c_int,
    pub ndims: c_int,
}
pub fn lateral_join_dim_impl(
    LateralJoinDimImplArgs {
        root,
        home,
        map,
        lateral,
        relid,
        sh,
        at,
        check_raise,
        sp,
        outer_resid_len,
        ndims,
    }: LateralJoinDimImplArgs,
) -> Result<bool, SiftError> {
    unsafe {
        let mut ld: CSiftAggLateralDim = mem::zeroed();
        let mut kld: CSiftAggLateralDim = mem::zeroed();
        let l_id = native::rel_info_raw(lateral as *mut _)?[0];
        let lrte = native::rte_ptr(home as *mut _, l_id)?;
        let fl_low = native::constants_raw()?[0] as i64 as i32;
        let mut host = IleLatHost {
            root,
            home,
            map,
            lateral,
            relid,
            sh,
            at: at.clamp(0, 15) as usize,
            outer_resid_len,
            ndims,
            sp,
            lrte,
            source: ptr::null(),
            t: Ties::default(),
            krels: ptr::null_mut(),
            attrs: ptr::null_mut(),
            ld: &mut ld,
            kld: &mut kld,
            fl_low,
        };
        let ok = lat_run_join_dim(&mut host, at, check_raise)?;
        if !host.attrs.is_null() {
            bms_free(host.attrs)?;
        }
        Ok(ok)
    }
}
