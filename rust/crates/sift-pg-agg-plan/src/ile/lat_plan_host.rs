//! Rust implementation of `agg_exec_lat_plan.c` (`sift_agg_lateral_join_dim`,
//! `sift_agg_lateral_join_exists_dim`, `sift_agg_lateral_adopt`), implementing
//! `sift_ht::lateral_driver::LatPlanHost` directly in Rust.

use crate::abi::consts::{RTE_SUBQUERY, SAGG_J_LEFT_EQUI};
use crate::ile::pg_leaf::set_join_quals;
use crate::plan::host::pg_leaf::bms_free;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::{FIRST_NORMAL_OID, INT4OID};
use sift_host::SiftError;
use sift_ht::lateral_driver::{
    LatConjunctInfo, LatDimProbeMeta, LatLoadInputs, LatPlanHost, LatPtr, LatUnreadMeta,
    lat_run_join_dim,
};
use sift_ht::lateral_plan::{LatQualIr, LatShapeIn, LatSideIr};

use crate::guard::opt_slice;
use crate::hooks::pg_op;
use crate::plan::abi::join::{CSiftAggJoinShape, CSiftAggLateralDim};
use crate::plan::dim::lateral_memo::{CLatDimPlan, CLatKeyedPlan};

use super::bounds::sift_agg_keyed_dim_may_raise;
use super::keys_src::{CSiftAggKey, unique_index_on};
use super::lat_keys::{
    gated_probe_impl, key_rels_impl, key_ties_impl, keys_order_impl, keys_query_impl,
    keys_rows_impl, outer_cols_impl, outer_cols_match_impl,
};
use super::lat_memo::{
    CSiftAggLatLevels, lat_levels_of_impl, lat_levels_query, lat_lift_columns_impl,
    lateral_memo_find_dim_impl, lateral_memo_plan_keyed_impl, lateral_memo_put_dim_impl,
};
use super::pg_leaf::{TAG_BITMAP_HEAP_PATH, TAG_INDEX_PATH, TAG_RANGETBLREF};
use super::pg_leaf::{
    TAG_OPEXPR, TAG_VAR, copy_object, expr_type, ile_op, ile_op_bool, ile_op_f64, ile_op_ptr,
    ile_op_raw, index_opt_keys, list_append, list_append_int, list_concat, list_len, list_nth,
    node_tag, pg_globals, ptr_u64, u64_ptr,
};
use super::safety::{
    agg_planned_dim_may_raise, node_may_raise_impl, planned_query_may_raise_impl, rte_has_rls_impl,
};

use crate::plan::consts::FORWARD_SCAN;
const BACKWARD_SCAN: u64 = (-1i32) as i64 as u64;
const LAT_PLAN_HOST_TAG_DISTINCT_EXPR: i32 = 28;

use super::lat_plan::*;
use crate::abi::consts::{RELKIND_MATVIEW, RELKIND_RELATION, RTE_RELATION};
struct IleLatHost {
    root: *mut sift_abi::HostPlannerInfo,
    home: *mut c_void,
    map: *const u32,
    lateral: *mut c_void,
    relid: u32,
    sh: *mut CSiftAggJoinShape,
    at: usize,
    outer_resid_len: i32,
    ndims: i32,
    sp: *const c_void,
    lrte: *const c_void,
    source: *const c_void,
    t: Ties,
    krels: *mut c_void,
    attrs: *mut c_void,
    ld: *mut CSiftAggLateralDim,
    kld: *mut CSiftAggLateralDim,
    fl_low: i32,
}

impl IleLatHost {
    fn pack_side(
        &self,
        inner: *mut c_void,
        outer: *mut c_void,
        icoll: u32,
    ) -> Result<(LatSideIr, *const c_void, *mut c_void), SiftError> {
        let key = ile_op_ptr(16, &[ptr_u64(inner)])?;
        let r = lat_levels_of_impl(outer)?;
        let vol = pg_op(8, ptr_u64(outer), 0, 0)? != 0;
        let (mut lok, mut agr) = (false, false);
        let mut probe: *mut c_void = ptr::null_mut();
        let (kno, katt, kty) = if !key.is_null() {
            let vv = pg_op(10, ptr_u64(key), 0, 0)?;
            (
                (vv & 0xffff) as u32,
                ((vv >> 16) & 0xffff) as i16,
                pg_op(10, ptr_u64(key), 0, 1)? as u32,
            )
        } else {
            (0, 0, 0)
        };
        if !key.is_null()
            && kno == 1
            && katt > 0
            && (r.up1 || r.up2)
            && !r.local
            && !r.deeper
            && !(r.up2 && self.map.is_null())
            && !vol
        {
            let (p, ok) = lat_lift_columns_impl(outer, self.map)?;
            let pv = ile_op_ptr(16, &[ptr_u64(p)])?;
            probe = if !pv.is_null() { pv } else { p };
            lok = ok;
            agr = ok
                && ile_op_bool(
                    227,
                    &[
                        19,
                        u64::from(expr_type(probe)?),
                        u64::from(kty),
                        u64::from(icoll),
                    ],
                )?;
        }
        Ok((
            LatSideIr {
                inner_var: !key.is_null(),
                outer_local: r.local,
                outer_up1: r.up1,
                outer_up2: r.up2,
                outer_deeper: r.deeper,
                outer_vol: vol,
                lift_ok: lok,
                types_agree: agr,
                inner_varno: kno,
                inner_attno: katt,
            },
            key.cast_const(),
            probe,
        ))
    }

    fn used_dim(&self, probed: bool) -> &CSiftAggLateralDim {
        // SAFETY: `ld` and `kld` point to live stack structs.
        unsafe { &*(if probed { self.kld } else { self.ld }) }
    }
}

impl LatPlanHost for IleLatHost {
    fn precheck_and_shape(&mut self) -> Result<Option<LatShapeIn>, SiftError> {
        let lw = ile_op_raw(37, &[ptr_u64(self.lateral), 22])?;
        let l2 = ile_op_raw(225, &[0, ptr_u64(self.lateral)])?;
        if lw[3] != u64::from(RTE_SUBQUERY) || l2[5] == 0 {
            return Ok(None);
        }
        let q = u64_ptr::<c_void>(pg_op(22, ptr_u64(self.lrte), 0, 3)?);
        let qfl = pg_op(21, ptr_u64(q), 0, 9)?;
        let rt = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 0)?);
        let flist = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 2)?);
        let jquals = pg_op(21, ptr_u64(q), 0, 3)?;
        let rte = if list_len(rt)? == 1 {
            list_nth(rt, 0)?
        } else {
            ptr::null_mut()
        };
        self.source = rte;
        let basic = (qfl & 1) != 0
            && (qfl & (1 << 9)) == 0
            && (qfl & (1 << 3)) == 0
            && (qfl & (1 << 2)) == 0
            && (qfl & (1 << 7)) == 0
            && (qfl & (1 << 4)) == 0
            && (qfl & (1 << 15)) == 0
            && (qfl & (1 << 11)) == 0
            && pg_op(21, ptr_u64(q), 0, 7)? == 0
            && (qfl & (1 << 10)) == 0
            && (qfl & (1 << 14)) == 0
            && pg_op(21, ptr_u64(q), 0, 5)? == 0
            && (qfl & (1 << 12)) == 0
            && (qfl & (1 << 5)) == 0
            && (qfl & (1 << 8)) == 0
            && !rte.is_null()
            && list_len(flist)? == 1
            && jquals != 0
            && node_tag(list_nth(flist, 0)?)? == TAG_RANGETBLREF;
        let lim_c = count_of(u64_ptr(pg_op(21, ptr_u64(q), 0, 8)?))?;
        let loff = u64_ptr::<c_void>(ile_op_raw(37, &[ptr_u64(q), 17])?[6]);
        let off_c = if loff.is_null() { 0 } else { count_of(loff)? };
        let has_sort = pg_op(21, ptr_u64(q), 0, 6)? != 0;
        let safe_src = if basic {
            let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
            let stored = (rfl & 0xff) as u32 == RTE_RELATION
                && matches!(
                    ((rfl >> 8) & 0xff) as u32,
                    RELKIND_RELATION | RELKIND_MATVIEW
                );
            let relid = pg_op(22, ptr_u64(rte), 0, 2)?;
            let tl = pg_op(21, ptr_u64(q), 0, 1)?;
            let jt = ile_op_raw(37, &[ptr_u64(q), 17])?[3];
            stored
                && ((rfl >> 18) & 1) == 0
                && !rte_has_rls_impl(q, rte, false)?
                && ile_op_ptr(116, &[0, relid])?.is_null()
                && pg_op(8, tl, 0, 0)? == 0
                && pg_op(8, jt, 0, 0)? == 0
                && !node_may_raise_impl(u64_ptr(tl))?
                && !node_may_raise_impl(u64_ptr(jt))?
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
        let q = pg_op(22, ptr_u64(self.lrte), 0, 3)?;
        let conjs = u64_ptr::<c_void>(pg_op(7, pg_op(21, q, 0, 3)?, 0, 0)?);
        let n = list_len(conjs)?;
        let mut out = Vec::with_capacity(n.max(0) as usize);
        for i in 0..n {
            let qual = list_nth(conjs, i)?;
            let ns = ile_op_bool(44, &[14, ptr_u64(qual)])?
                && node_tag(ile_op_ptr(44, &[13, ptr_u64(qual)])?)?
                    == LAT_PLAN_HOST_TAG_DISTINCT_EXPR;
            let oe = if ns {
                ile_op_ptr(44, &[13, ptr_u64(qual)])?
            } else {
                qual
            };
            let is_op = node_tag(qual)? == TAG_OPEXPR || ns;
            let r = lat_levels_of_impl(qual)?;
            let (nargs, opno, icoll) = if is_op {
                let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(oe), 0, 1)?);
                (
                    list_len(args)?,
                    pg_op(12, ptr_u64(oe), 0, 0)? as u32,
                    pg_op(12, ptr_u64(oe), 0, 2)? as u32,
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
                let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(oe), 0, 1)?);
                let a0 = list_nth(args, 0)?;
                let a1 = list_nth(args, 1)?;
                hj = ile_op_bool(44, &[22, u64::from(opno), u64::from(expr_type(a0)?)])?;
                if hj {
                    (s0, k0, p0) = self.pack_side(a0, a1, icoll)?;
                    (s1, k1, p1) = self.pack_side(a1, a0, icoll)?;
                }
            }
            let mut qv = false;
            let mut glok = false;
            let mut gl: *mut c_void = ptr::null_mut();
            if !r.local && !r.deeper && (r.up1 || r.up2) && !(r.up2 && self.map.is_null()) {
                qv = pg_op(8, ptr_u64(qual), 0, 0)? != 0;
                if !qv {
                    (gl, glok) = lat_lift_columns_impl(qual, self.map)?;
                }
            }
            out.push(LatConjunctInfo {
                qual: LatPtr(ptr_u64(qual)),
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
                key0: LatPtr(ptr_u64(k0)),
                probe0: LatPtr(ptr_u64(p0)),
                key1: LatPtr(ptr_u64(k1)),
                probe1: LatPtr(ptr_u64(p1)),
                gate_lifted: LatPtr(ptr_u64(gl)),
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
            let one = ile_op_ptr(
                12,
                &[u64::from(INT4OID), -1i32 as i64 as u64, 0, 4, 1, 0, 1],
            )?;
            self.t.keys = list_append(ptr::null_mut(), one)?;
            self.t.probes = list_append(ptr::null_mut(), copy_object(one)?)?;
            self.t.colls = ile_op_ptr(3, &[0, 0])?;
            self.t.ops = ile_op_ptr(3, &[0, 0])?;
            self.t.null_safe = list_append_int(ptr::null_mut(), 0)?;
        } else {
            for k in 0..keys.len() {
                self.t.keys = list_append(self.t.keys, copy_object(u64_ptr(keys[k].0))?)?;
                self.t.probes = list_append(self.t.probes, u64_ptr(probes[k].0))?;
                self.t.colls = ile_op_ptr(3, &[ptr_u64(self.t.colls), u64::from(colls[k])])?;
                self.t.ops = ile_op_ptr(3, &[ptr_u64(self.t.ops), u64::from(ops[k])])?;
                self.t.null_safe = list_append_int(self.t.null_safe, i32::from(null_safe[k]))?;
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
        // SAFETY: `self.sh` is valid and `self.at < 16`.
        let mode = unsafe { (*self.sh).dim[self.at].mode } as i32;
        let lw = ile_op_raw(204, &[ptr_u64(self.lateral)])?;
        let lexprs = ile_op_raw(205, &[ptr_u64(self.lateral)])?[1];
        self.attrs = ile_op_ptr(24, &[lexprs, lw[0], ptr_u64(self.attrs)])?;
        let lbr = u64_ptr::<c_void>(lw[6]);
        for i in 0..list_len(lbr)? {
            let cl = ile_op_raw(19, &[ptr_u64(list_nth(lbr, i)?)])?[0];
            self.attrs = ile_op_ptr(24, &[cl, lw[0], ptr_u64(self.attrs)])?;
        }
        let subq = u64_ptr::<c_void>(pg_op(22, ptr_u64(self.lrte), 0, 3)?);
        let stl = u64_ptr::<c_void>(pg_op(21, ptr_u64(subq), 0, 1)?);
        let mut any_v = false;
        for i in 0..list_len(stl)? {
            let meta = pg_op(18, ptr_u64(list_nth(stl, i)?), 0, 1)?;
            if (meta & 1) == 0
                && needed_column(self.attrs, ((meta >> 33) & 0xffff) as i16, self.fl_low)?
            {
                any_v = true;
            }
        }
        let lji = u64_ptr::<c_void>(lw[7]);
        let mut jb = false;
        for i in 0..list_len(lji)? {
            let cl = ile_op_raw(19, &[ptr_u64(list_nth(lji, i)?)])?[0];
            jb |= node_may_raise_impl(u64_ptr(cl))? || pg_op(8, cl, 0, 0)? != 0;
        }
        let subroot = u64_ptr::<c_void>(ile_op_raw(37, &[ptr_u64(self.lateral), 22])?[2]);
        let sb = if !any_v && !jb && mode == (SAGG_J_LEFT_EQUI as i32) {
            pg_op(8, ptr_u64(subq), 0, 0)? != 0
                // SAFETY: calls our own `agg_planned_dim_may_raise`.
                || unsafe { agg_planned_dim_may_raise(self.home.cast(), subq) }
                || (!subroot.is_null() && planned_query_may_raise_impl(subroot.cast())?)
        } else {
            false
        };
        let lr_kind = ile_op_raw(37, &[ptr_u64(self.lrte), 16])?[0];
        let loff = ile_op_raw(37, &[ptr_u64(subq), 17])?[6];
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
        let scw = ile_op_raw(45, &[2, ptr_u64(sc)])?;
        let ip = if sc_tag == TAG_INDEX_PATH {
            sc
        } else if sc_tag == TAG_BITMAP_HEAP_PATH && node_tag(u64_ptr(scw[1]))? == TAG_INDEX_PATH {
            u64_ptr(scw[1])
        } else {
            ptr::null()
        };
        let ix = if !ip.is_null() {
            u64_ptr::<c_void>(ile_op_raw(45, &[2, ptr_u64(ip)])?[2])
        } else {
            ptr::null_mut()
        };
        let nk_keys = list_len(self.t.keys)?.clamp(0, 8) as usize;
        let mut ks = Vec::with_capacity(32);
        for k in 0..nk_keys {
            ks.push(CSiftAggKey {
                expr: list_nth(self.t.keys, k as i32)?,
                opno: ile_op(38, &[ptr_u64(self.t.ops), 10, k as u64])? as u32,
                collid: ile_op(38, &[ptr_u64(self.t.colls), 10, k as u64])? as u32,
                null_safe: ile_op(6, &[ptr_u64(self.t.null_safe), k as u64])? != 0,
            });
        }
        let src_oid = pg_op(22, ptr_u64(self.source), 0, 2)? as u32;
        // SAFETY: calls our own `sift_agg_unique_key_under`.
        let uniq = unsafe {
            super::keys_src::sift_agg_unique_key_under(
                src_oid,
                1,
                ks.len() as c_int,
                ks.as_ptr(),
                self.t.rest,
            )
        };
        let subq = u64_ptr::<c_void>(pg_op(22, ptr_u64(self.lrte), 0, 3)?);
        let scl = u64_ptr::<c_void>(pg_op(21, ptr_u64(subq), 0, 6)?);
        let stl = u64_ptr::<c_void>(pg_op(21, ptr_u64(subq), 0, 1)?);
        let mut tord = false;
        if !uniq && !scl.is_null() && list_len(self.t.keys)? <= 32 {
            let mut ok_o = true;
            let mut no = 0usize;
            for i in 0..list_len(scl)? {
                let sgc = list_nth(scl, i)?;
                let v = u64_ptr::<c_void>(pg_op(24, ptr_u64(sgc), ptr_u64(stl), 3)?);
                if node_tag(v)? != TAG_VAR || ks.len() == 32 {
                    ok_o = false;
                    break;
                }
                let vv = pg_op(10, ptr_u64(v), 0, 0)?;
                if (vv & 0xffff) != 1
                    || ((vv >> 32) & 0xffff) != 0
                    || ((vv >> 16) & 0xffff) as i16 <= 0
                {
                    ok_o = false;
                    break;
                }
                let eqop = ile_op_raw(37, &[ptr_u64(sgc), 8])?[1] as u32;
                let vc = pg_op(10, ptr_u64(v), 0, 2)? as u32;
                ks.push(CSiftAggKey {
                    expr: v,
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
            let meta = pg_op(18, ptr_u64(te), 0, 1)?;
            if (meta & 1) == 0
                && needed_column(self.attrs, ((meta >> 33) & 0xffff) as i16, self.fl_low)?
            {
                rr |= ile_op_bool(44, &[2, pg_op(18, ptr_u64(te), 0, 0)?])?;
            }
        }
        let mut tie_attnos = Vec::new();
        for i in 0..list_len(self.t.keys)? {
            let k = list_nth(self.t.keys, i)?;
            if node_tag(k)? == TAG_VAR && tie_attnos.len() < 8 {
                tie_attnos.push(((pg_op(10, ptr_u64(k), 0, 0)? >> 16) & 0xffff) as i16);
            }
        }
        let (idx_nk, idx_keys, rev_sort, nulls_first, has_sortop) = if !ix.is_null() {
            let ix5 = ile_op_raw(225, &[1, ptr_u64(ix)])?;
            let sfw = ile_op_raw(45, &[12, ptr_u64(ix)])?;
            let n = ix5[1] as usize;
            // SAFETY: index arrays hold `n` elements when non-null.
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
            f64::from_bits(ile_op_raw(225, &[2, ptr_u64(ip)])?[5])
        } else {
            0.0
        };
        let tbm_max = ile_op_f64(227, &[30])?;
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
            cand_ix: LatPtr(ptr_u64(ix)),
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
        let subq = u64_ptr::<c_void>(pg_op(22, ptr_u64(self.lrte), 0, 3)?);
        let ix_p = u64_ptr::<c_void>(ix.0);
        let mut r = CSiftAggLatLevels::default();
        let dq = if strat == 1 {
            ranked_query(self.attrs, subq, &self.t, from, to, &mut r, self.fl_low)?
        } else {
            dimension_query(self.attrs, subq, &self.t, strat == 2, ix_p, self.fl_low)?
        };
        if strat != 1 && !dq.is_null() {
            if unread {
                let f = ile_op_ptr(44, &[17, 0, 0])?;
                set_join_quals(dq, ptr_u64(f));
            }
            lat_levels_query(dq, &mut r)?;
        }
        let mut plan = CLatDimPlan::default();
        let mut ok = false;
        if !dq.is_null() && !r.up1 && !r.up2 && !r.deeper {
            let ix_oid = if ix_p.is_null() {
                0
            } else {
                ile_op_raw(203, &[ptr_u64(ix_p)])?[1] as u32
            };
            let mut sup = SupArg {
                sub: subq,
                map: ptr::null(),
                keys: ptr::null_mut(),
                t: &self.t,
                cols: ptr::null_mut(),
                ix: ix_p,
                unique: strat == 2,
                fl_low: self.fl_low,
            };
            if !lateral_memo_find_dim_impl(
                self.root,
                dq,
                ix_oid,
                self.attrs,
                unread,
                strat == 1,
                dim_sup_cb as *const () as *const c_void,
                (&raw mut sup).cast(),
                &mut plan,
                &mut ok,
            )? {
                let dqk = copy_object(dq)?;
                #[cfg(feature = "testing")]
                crate::plan::dim::lateral_memo::sift_agg_lateral_memo_note_dim_plan();
                let alias = ile_op(39, &[ptr_u64(self.lrte), 6])?;
                plan.sub = ile_op_ptr(225, &[9, ptr_u64(self.root), ptr_u64(dq), alias])?;
                let fw = ile_op_raw(227, &[4, ptr_u64(plan.sub), 1])?;
                let fin = u64_ptr::<c_void>(fw[0]);
                let cheap = u64_ptr::<c_void>(fw[2]);
                if ix_p.is_null() {
                    plan.subpath = cheap;
                } else {
                    let brel = ile_op_raw(45, &[11, ptr_u64(plan.sub)])?[5];
                    let bplist = u64_ptr::<c_void>(ile_op_raw(225, &[0, brel])?[2]);
                    let nk = list_len(self.t.keys)?;
                    let cheap_rows = ile_op_raw(225, &[2, ptr_u64(cheap)])?[5];
                    let f_ut = ile_op_raw(45, &[11, ptr_u64(plan.sub)])?[4];
                    for i in 0..list_len(bplist)? {
                        let p = list_nth(bplist, i)?;
                        let sp = scan_of(p)?;
                        if node_tag(sp)? != TAG_INDEX_PATH {
                            continue;
                        }
                        let spw = ile_op_raw(45, &[2, ptr_u64(sp)])?;
                        let sp_oid = ile_op_raw(203, &[spw[2]])?[1] as u32;
                        let p_has_param = (ile_op_raw(225, &[2, ptr_u64(p)])?[0] & 1) != 0;
                        let pks = u64_ptr::<c_void>(ile_op_raw(45, &[2, ptr_u64(p)])?[3]);
                        if sp_oid == ix_oid
                            && !p_has_param
                            && spw[7] == FORWARD_SCAN
                            && list_len(pks)? >= nk
                        {
                            let uq = ile_op_ptr(
                                227,
                                &[
                                    29,
                                    ptr_u64(plan.sub),
                                    ptr_u64(fin),
                                    ptr_u64(p),
                                    nk as u64,
                                    cheap_rows,
                                ],
                            )?;
                            plan.subpath = ile_op_ptr(
                                227,
                                &[28, ptr_u64(plan.sub), ptr_u64(fin), ptr_u64(uq), f_ut],
                            )?;
                            break;
                        }
                    }
                }
                ok = !plan.subpath.is_null();
                lateral_memo_put_dim_impl(
                    self.root,
                    dqk,
                    ix_oid,
                    self.attrs,
                    unread,
                    strat == 1,
                    ok,
                    &plan,
                )?;
            }
        }
        if ok {
            // SAFETY: `self.ld` is valid.
            let ld = unsafe { &mut *self.ld };
            ld.ranked = strat == 1;
            ld.gates = self.t.gates;
            ld.rel = dimension_rel(
                self.root,
                self.lateral,
                self.relid,
                plan.sub,
                &self.t,
                self.attrs,
                self.map,
                ld,
                self.fl_low,
            )?;
            ok = !ld.rel.is_null();
            if ok {
                attach_dim_path(ld.rel, plan.subpath)?;
            }
        }
        Ok(ok)
    }

    fn dim_rel_ok(&mut self, keyed: bool) -> Result<bool, SiftError> {
        let rel = self.used_dim(keyed).rel;
        ile_op_bool(
            227,
            &[20, ptr_u64(self.root), ptr_u64(rel), self.ndims as u64],
        )
    }

    fn dim_load_inputs(&mut self, keyed: bool) -> Result<LatLoadInputs, SiftError> {
        let rel = self.used_dim(keyed).rel;
        let p = u64_ptr::<c_void>(ile_op_raw(225, &[0, ptr_u64(rel)])?[4]);
        let sub = u64_ptr::<c_void>(ile_op_raw(45, &[2, ptr_u64(p)])?[1]);
        let pw = ile_op_raw(225, &[2, ptr_u64(p)])?;
        let sw = ile_op_raw(225, &[2, ptr_u64(sub)])?;
        // SAFETY: `self.sh` is valid.
        let fact = unsafe { (*self.sh).fact };
        let rc = if keyed {
            0.0
        } else {
            ile_op_f64(227, &[21, ptr_u64(self.root), ptr_u64(sub), ptr_u64(fact)])?
        };
        let g = pg_globals()?;
        Ok(LatLoadInputs {
            total_cost: f64::from_bits(pw[4]),
            read_cost: rc,
            sub_total_cost: f64::from_bits(sw[4]),
            rows: f64::from_bits(ile_op_raw(204, &[ptr_u64(rel)])?[5]),
            cpu_op_cost: g.cpu_operator_cost,
        })
    }

    fn build_keyed_dim(
        &mut self,
        is_ranked: bool,
    ) -> Result<Option<(f64, f64, f64, f64, f64)>, SiftError> {
        if is_ranked || !ile_op_bool(224, &[11, ptr_u64(self.lateral)])? {
            return Ok(None);
        }
        // SAFETY: `self.sh` is valid.
        let sh = unsafe { &*self.sh };
        let f_id = ile_op_raw(204, &[ptr_u64(sh.fact)])?[0];
        let frte = ile_op_ptr(207, &[ptr_u64(self.root), f_id])?;
        let ffl = pg_op(22, ptr_u64(frte), 0, 1)?;
        if (ffl & 0xff) as u32 != RTE_RELATION || ((ffl >> 20) & 1) != 0 {
            return Ok(None);
        }
        let subq = u64_ptr::<c_void>(pg_op(22, ptr_u64(self.lrte), 0, 3)?);
        let sub = ungated_sub(subq, &self.t, self.attrs, self.map, self.fl_low)?;
        if sub.is_null() {
            return Ok(None);
        }
        let cols = outer_cols_impl(sub)?;
        if !outer_cols_match_impl(cols, self.t.probes)? {
            return Ok(None);
        }
        let rels = key_rels_impl(self.root, self.sh.cast(), self.at as c_int, cols)?;
        if rels.is_null() {
            return Ok(None);
        }
        let mut kquals = list_concat(key_ties_impl(self.root, rels)?, self.t.gates)?;
        for i in 0..list_len(sh.resid)? {
            let riw = ile_op_raw(19, &[ptr_u64(list_nth(sh.resid, i)?)])?;
            if (riw[6] & 1) == 0
                && !node_may_raise_impl(u64_ptr(riw[0]))?
                && pg_op(8, riw[0], 0, 0)? == 0
            {
                kquals = ile_op_ptr(40, &[ptr_u64(kquals), 7, riw[0]])?;
            }
        }
        let keys = keys_query_impl(self.root, rels, kquals, cols)?;
        if keys.is_null() {
            return Ok(None);
        }
        if !sh.elem.is_null() {
            keys_order_impl(
                keys,
                cols,
                self.t.keys,
                self.t.probes,
                native_scan(self.lateral)?,
            )?;
        }
        let kq = keyed_query(self.attrs, sub, keys, &self.t, cols, self.fl_low)?;
        let mut sup = SupArg {
            sub: subq,
            map: self.map,
            keys,
            t: &self.t,
            cols,
            ix: ptr::null(),
            unique: false,
            fl_low: self.fl_low,
        };
        let mut kp = CLatKeyedPlan::default();
        let alias = ile_op_ptr(39, &[ptr_u64(self.lrte), 6])?.cast();
        if !lateral_memo_plan_keyed_impl(
            self.root,
            kq,
            keys,
            self.attrs,
            alias,
            keyed_sup_cb as *const () as *const c_void,
            (&raw mut sup).cast(),
            &mut kp,
        )? {
            return Ok(None);
        }
        // SAFETY: `self.kld` is valid.
        let kld = unsafe { &mut *self.kld };
        kld.rel = dimension_rel(
            self.root,
            self.lateral,
            self.relid,
            kp.planned,
            &self.t,
            self.attrs,
            self.map,
            kld,
            self.fl_low,
        )?;
        if kld.rel.is_null() {
            return Ok(None);
        }
        attach_dim_path(kld.rel, kp.final_path)?;
        self.krels = rels;
        let krows = keys_rows_impl(self.root, rels, cols)?;
        let orows = f64::from_bits(ile_op_raw(225, &[2, ptr_u64(kp.outerjoinpath)])?[5]);
        let dcost = ile_op_f64(
            227,
            &[
                22,
                ptr_u64(self.root),
                ptr_u64(kp.outerjoinpath),
                ptr_u64(sh.fact),
            ],
        )?;
        let g = pg_globals()?;
        Ok(Some((krows, orows, dcost, kp.run_cost, g.cpu_tuple_cost)))
    }

    fn finish_keyed_cost(&mut self, rows: f64, total_cost: f64) -> Result<(), SiftError> {
        let rel = self.used_dim(true).rel;
        let p = u64_ptr::<c_void>(ile_op_raw(225, &[0, ptr_u64(rel)])?[4]);
        let pw = ile_op_raw(225, &[2, ptr_u64(p)])?;
        ile_op(225, &[12, ptr_u64(rel), rows.to_bits()])?;
        ile_op(
            48,
            &[ptr_u64(p), rows.to_bits(), pw[1], total_cost.to_bits()],
        )?;
        Ok(())
    }

    fn keyed_raises(&mut self) -> Result<bool, SiftError> {
        let rel = self.used_dim(true).rel;
        let subroot = u64_ptr::<c_void>(ile_op_raw(37, &[ptr_u64(rel), 22])?[2]);
        // SAFETY: calls our own `sift_agg_keyed_dim_may_raise`.
        Ok(unsafe {
            sift_agg_keyed_dim_may_raise(
                self.root,
                self.sh.cast(),
                self.at as c_int,
                self.krels,
                subroot,
                self.sp,
                self.outer_resid_len,
            )
        })
    }

    fn unkeyed_raises(&mut self) -> Result<bool, SiftError> {
        let rel = self.used_dim(false).rel;
        let subroot = u64_ptr::<c_void>(ile_op_raw(37, &[ptr_u64(rel), 22])?[2]);
        Ok(!subroot.is_null() && planned_query_may_raise_impl(subroot.cast())?)
    }

    fn gate_roles(&mut self, probed: bool) -> Result<(bool, bool, Vec<bool>, Vec<i32>), SiftError> {
        // SAFETY: `self.ld` is valid.
        let has_gates = unsafe { !(*self.ld).gates.is_null() };
        if !has_gates {
            return Ok((false, !self.map.is_null(), Vec::new(), Vec::new()));
        }
        let u = *self.used_dim(probed);
        let n = u.nkeys.clamp(0, 8) as usize;
        let mut roles = vec![-2i32; n];
        if !self.map.is_null() {
            for (k, r) in roles.iter_mut().enumerate() {
                *r = ile_op(227, &[9, ptr_u64(self.sh), ptr_u64(u.probe[k])])? as i64 as i32;
            }
        }
        Ok((true, !self.map.is_null(), u.null_safe[..n].to_vec(), roles))
    }

    fn apply_gate(&mut self, probed: bool, gk: i32) -> Result<(), SiftError> {
        // SAFETY: `self.ld` and `self.kld` are valid.
        let gates = unsafe { (*self.ld).gates };
        let u = unsafe { &mut *(if probed { self.kld } else { self.ld }) };
        u.probe[gk as usize] = gated_probe_impl(u.probe[gk as usize], gates)?;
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
            roles.push(ile_op(227, &[9, ptr_u64(self.sh), ptr_u64(u.probe[k])])? as i64 as i32);
            let is_v = node_tag(u.probe[k])? == TAG_VAR;
            iv.push(is_v);
            po.push(is_v || ile_op_bool(227, &[24, 0, ptr_u64(u.probe[k])])?);
        }
        Ok((roles, iv, po))
    }

    fn attach_dim_keys(&mut self, probed: bool) -> Result<bool, SiftError> {
        let u = *self.used_dim(probed);
        // SAFETY: `self.sh` is valid and `self.at < 16`.
        let d = unsafe { &mut (*self.sh).dim[self.at] };
        d.probed = probed;
        d.ranked = u.ranked;
        d.rel = u.rel;
        d.lateral = true;
        let dp = ptr::from_mut(d);
        for k in 0..(u.nkeys.clamp(0, 8) as usize) {
            if !ile_op_bool(
                227,
                &[
                    12,
                    ptr_u64(dp),
                    ptr_u64(u.probe[k]),
                    ptr_u64(u.key[k]),
                    0,
                    u64::from(u.op[k]),
                    u64::from(u.coll[k]),
                    u64::from(u.null_safe[k]),
                ],
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub fn lateral_join_dim_impl(
    root: *mut sift_abi::HostPlannerInfo,
    home: *mut c_void,
    map: *const u32,
    lateral: *mut c_void,
    relid: u32,
    sh: *mut CSiftAggJoinShape,
    at: c_int,
    check_raise: bool,
    sp: *const c_void,
    outer_resid_len: c_int,
    ndims: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: zeroed `CSiftAggLateralDim`.
    let mut ld: CSiftAggLateralDim = unsafe { core::mem::zeroed() };
    let mut kld: CSiftAggLateralDim = unsafe { core::mem::zeroed() };
    let l_id = ile_op_raw(204, &[ptr_u64(lateral)])?[0];
    let lrte = ile_op_ptr(207, &[ptr_u64(home), l_id])?;
    let fl_low = ile_op_raw(28, &[])?[0] as i64 as i32;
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
