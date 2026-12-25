//! Rust implementation of `agg_exec_exists_plan.c`, implementing
//! `sift_ht::exists_driver::ExistsPlanHost` directly in Rust.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_ht::exists_driver::{
    EX_REFUSE_CHILD_UNAVAIL, EX_REFUSE_DIM_BUDGET, EX_REFUSE_DIM_RAISE, EX_REFUSE_FILTER_RAISE,
    EX_REFUSE_MAX_DIMS, EX_REFUSE_SUBQUERY_RAISE, EX_REFUSE_WHERE_SHAPE, ExClauseMeta,
    ExExtendMeta, ExMainDimsMeta, ExPtr, ExRelClauses, ExSubMeta, ExTestDimPost, ExistsPlanHost,
};
use sift_ht::exists_plan::{
    EX_J_INNER_EQUI, EX_J_LEFT_EQUI, EX_J_RANGE_SMALL, EX_J_RIGHT_EQUI, ExDateRangeIr, ExEcIr,
    ExMainDimIr, ExProbeVarIr, ExRelIr, ExSjIr, ExTestDimIr, ExTestKeyIr, ex_star_preserves_dim,
};

use crate::r3_apc_ffi::join_abi::{CSiftAggElemRte, CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::r3_core_ffi::host_cb::pg_op;

use super::keys_src::{CSiftAggKey, unique_index_on};
use super::lat_memo::exists_plain_rel_dim_impl;
use super::lat_plan::lateral_join_dim_impl;
use super::pg_leaf::{
    MutAction, TAG_CONST, TAG_PARAM, TAG_PLACEHOLDER_VAR, TAG_VAR, copy_object, ile_op,
    ile_op_bool, ile_op_ptr, ile_op_raw, list_append, list_copy, list_len, list_nth, node_tag,
    pg_alloc_in, ptr_u64, tree_mutate, u64_ptr,
};
use super::safety::{node_may_raise_impl, planned_query_may_raise_impl, rinfos_may_raise_impl};

const EXISTS_SUBLINK: u32 = 0;
const PARAM_EXTERN: u32 = 0;
const PARAM_EXEC: u32 = 1;
const RTE_RELATION: u64 = 0;
const RTE_SUBQUERY: u64 = 1;
const RTE_FUNCTION: u64 = 3;
const RTE_VALUES: u64 = 5;
const RTE_RESULT: u64 = 8;
const RELOPT_BASEREL: u64 = 0;
const JOIN_LEFT: u64 = 1;
const JOIN_ANTI: u64 = 5;
const BMS_SINGLETON: u64 = 1;
const DATERANGEOID: u32 = 3912;
const SAGG_J_INNER_EQUI: u64 = 1;
const SAGG_J_LEFT_EQUI: u64 = 2;

const TAG_SUBPLAN: i32 = 21;
const TAG_ALT_SUBPLAN: i32 = 22;

/// C-ABI mirror of `SiftAggExistsSplit` (`src/agg/exists_plan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggExistsSplit {
    pub sp: *const c_void,
    pub inner: *const c_void,
    pub cx: *const c_void,
}

pub(crate) fn exists_subplan_impl(clause: *const c_void) -> Result<*const c_void, SiftError> {
    if !clause.is_null()
        && node_tag(clause)? == TAG_SUBPLAN
        && ile_op_raw(37, &[ptr_u64(clause), 13])?[1] as u32 == EXISTS_SUBLINK
    {
        Ok(clause)
    } else {
        Ok(ptr::null())
    }
}

pub(crate) fn subst_subplan(
    node: *mut c_void,
    sp: *const c_void,
    map: &[u32],
    sub_arr_sz: usize,
    ok: &mut bool,
) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    let spw = ile_op_raw(37, &[ptr_u64(sp), 13])?;
    let par_param = u64_ptr::<c_void>(spw[5]);
    let sp_args = u64_ptr::<c_void>(spw[6]);
    tree_mutate(node, false, 0, |n| {
        if !map.is_empty() && node_tag(n)? == TAG_VAR {
            let v = copy_object(n)?;
            let vv = pg_op(10, ptr_u64(v), 0, 0)?;
            let vno = (vv & 0xffff) as usize;
            let lup = ((vv >> 32) & 0xffff) as u32;
            let mapped = if vno < map.len() { map[vno] } else { 0 };
            *ok &= lup == 0 && vno < sub_arr_sz && mapped != 0;
            if *ok {
                ile_op(45, &[0, ptr_u64(v), 1, u64::from(mapped), 0, 0, 0, 0])?;
            }
            return Ok(MutAction::Replace(v));
        }
        if node_tag(n)? == TAG_PARAM {
            let pv = pg_op(19, ptr_u64(n), 0, 0)?;
            let kind = (pv & 0xff) as u32;
            let pid = ((pv >> 8) & 0xffff) as i16 as i32;
            if kind == PARAM_EXTERN {
                return Ok(MutAction::Replace(copy_object(n)?));
            }
            if kind == PARAM_EXEC {
                for k in 0..list_len(par_param)? {
                    if ile_op(6, &[ptr_u64(par_param), k as u64])? as i64 as i32 == pid {
                        return Ok(MutAction::Replace(copy_object(list_nth(sp_args, k)?)?));
                    }
                }
            }
            if !map.is_empty() {
                *ok = false;
            }
            return Ok(MutAction::Replace(n));
        }
        if !map.is_empty()
            && matches!(
                node_tag(n)?,
                TAG_SUBPLAN | TAG_ALT_SUBPLAN | TAG_PLACEHOLDER_VAR
            )
        {
            *ok = false;
            return Ok(MutAction::Replace(n));
        }
        Ok(MutAction::Recurse)
    })
}

pub(crate) struct IleExHost {
    pub(crate) root: *mut c_void,
    pub(crate) sub: *mut c_void,
    pub(crate) sh: *mut CSiftAggJoinShape,
    pub(crate) ri: *mut c_void,
    pub(crate) sp: *const c_void,
    pub(crate) mode: u32,
    pub(crate) td: *mut CSiftAggExistsTestDim,
    pub(crate) map: Vec<u32>,
    pub(crate) outer_resid_len: i32,
    pub(crate) ok: bool,
}

impl IleExHost {
    fn shape(&self) -> &CSiftAggJoinShape {
        // SAFETY: `self.sh` is valid.
        unsafe { &*self.sh }
    }

    fn nmain(&self) -> usize {
        let s = self.shape();
        let n = if s.semi || !s.test_dims.is_null() {
            s.nmain
        } else {
            s.nd
        };
        n.clamp(0, 16) as usize
    }

    fn closing_right_idx(&self) -> Option<usize> {
        let s = self.shape();
        let nm = self.nmain();
        for i in (0..nm).rev() {
            let d = &s.dim[i];
            if d.closing && ex_star_preserves_dim(d.mode as i32) {
                return (d.mode as i32 == EX_J_RIGHT_EQUI).then_some(i);
            }
        }
        None
    }

    fn element_rel(
        &mut self,
        sub_rte: *const c_void,
        sub_rel: *const c_void,
    ) -> Result<*mut c_void, SiftError> {
        let rw = ile_op_raw(37, &[ptr_u64(sub_rte), 16])?;
        let mut rte_kind = RTE_RESULT;
        let mut lat_relids: *mut c_void = ptr::null_mut();
        let mut rte = ptr::null_mut();
        if rw[0] == RTE_FUNCTION {
            let mut fx_ok = self.ok;
            let fns = subst_subplan(
                u64_ptr(rw[4]),
                self.sp,
                &self.map,
                self.map.len(),
                &mut fx_ok,
            )?;
            if fx_ok {
                rte = ile_op_ptr(45, &[8, 5, ptr_u64(sub_rte), 1, ptr_u64(fns)])?;
                rte_kind = RTE_FUNCTION;
                lat_relids = ile_op_ptr(26, &[ptr_u64(self.root), ptr_u64(fns)])?;
            }
        }
        if rte_kind != RTE_FUNCTION {
            rte = ile_op_ptr(45, &[8, 5, ptr_u64(sub_rte), 0, 1])?;
        }
        let rti = ile_op(45, &[8, 4, ptr_u64(self.root), ptr_u64(rte)])? as u32;
        let empty_pt = ile_op_ptr(227, &[5, 0])?;
        ile_op_ptr(
            45,
            &[
                8,
                6,
                0,
                u64::from(rti),
                rte_kind,
                ptr_u64(empty_pt),
                0,
                ptr_u64(lat_relids),
                ptr_u64(sub_rel),
            ],
        )
    }

    fn in_root(&mut self, ri: *const c_void) -> Result<*mut c_void, SiftError> {
        let riw = ile_op_raw(45, &[13, ptr_u64(ri)])?;
        let cl = subst_subplan(
            u64_ptr(riw[0]),
            self.sp,
            &self.map,
            self.map.len(),
            &mut self.ok,
        )?;
        if !self.ok || (riw[3] & 3) != 0 || node_may_raise_impl(cl)? {
            return Ok(ptr::null_mut());
        }
        let c = ile_op_ptr(40, &[ptr_u64(self.root), 8, ptr_u64(cl)])?;
        ile_op(45, &[8, 10, ptr_u64(c), (riw[3] >> 2) & 1, riw[2]])?;
        Ok(c)
    }
}

impl ExistsPlanHost for IleExHost {
    fn extend_meta(&mut self, is_td: bool) -> Result<ExExtendMeta, SiftError> {
        let s = *self.shape();
        let nm = self.nmain();
        let cd_idx = self.closing_right_idx();
        let any_other_preserves = is_td
            && (0..nm).any(|d| ex_star_preserves_dim(s.dim[d].mode as i32) && Some(d) != cd_idx);
        let (sp_ht, sp_te, args_match, plan_id) = if !self.sp.is_null() {
            let sw = ile_op_raw(37, &[ptr_u64(self.sp), 13])?;
            (
                sw[3] != 0,
                sw[4] != 0,
                list_len(u64_ptr(sw[6]))? == list_len(u64_ptr(sw[5]))?,
                sw[0] as i32,
            )
        } else {
            (false, false, false, 0)
        };
        let (ri_pushed, ri_clone, ri_outer_empty, closing_match) = if !self.ri.is_null() {
            let rw = ile_op_raw(19, &[ptr_u64(self.ri)])?;
            let r2 = ile_op_raw(45, &[13, ptr_u64(self.ri)])?;
            let cm = if let Some(ci) = cd_idx {
                ile_op_bool(40, &[rw[4], 3, ptr_u64(s.dim[ci].rels)])?
                    && ile_op_bool(38, &[r2[1], 7, ptr_u64(s.dim[ci].under)])?
            } else {
                false
            };
            (
                (rw[6] & 4) != 0,
                (rw[6] & 8) != 0,
                ile_op_bool(38, &[rw[4], 8])?,
                cm,
            )
        } else {
            (false, false, false, false)
        };
        Ok(ExExtendMeta {
            has_sp: !self.sp.is_null(),
            sh_semi: s.semi,
            sh_has_elem: !s.elem.is_null(),
            sp_use_ht: sp_ht,
            sp_has_testexpr: sp_te,
            args_match,
            has_ri: !self.ri.is_null(),
            ri_pushed,
            ri_clone,
            ri_outer_empty,
            closing_match,
            any_other_preserves,
            plan_id,
            sh_nd: s.nd,
        })
    }

    fn sub_meta(&mut self, plan_id: i32) -> Result<ExSubMeta, SiftError> {
        let glob = ile_op_raw(37, &[ptr_u64(self.root), 18])?[2];
        let subroots = u64_ptr::<c_void>(ile_op(37, &[glob, 19])?);
        self.sub = list_nth(subroots, plan_id - 1)?;
        let srw = ile_op_raw(37, &[ptr_u64(self.sub), 18])?;
        let sr2 = ile_op_raw(45, &[11, ptr_u64(self.sub)])?;
        let q = srw[1];
        let qfl = pg_op(21, q, 0, 9)?;
        let query_ok = (qfl & (1 << 3)) == 0
            && (qfl & (1 << 2)) == 0
            && (qfl & (1 << 7)) == 0
            && (qfl & (1 << 4)) == 0
            && (qfl & (1 << 15)) == 0
            && pg_op(21, q, 0, 7)? == 0
            && (qfl & (1 << 14)) == 0
            && pg_op(21, q, 0, 8)? == 0
            && (qfl & (1 << 13)) == 0
            && (qfl & (1 << 9)) == 0
            && (qfl & (1 << 12)) == 0
            && (qfl & (1 << 5)) == 0
            && pg_op(21, q, 0, 5)? == 0
            && sr2[1] == 0;
        let volatile = query_ok && pg_op(8, q, 0, 0)? != 0;
        let arr = u64_ptr::<*mut c_void>(srw[6]);
        let arr_sz = srw[7] as usize;
        let eq_l = u64_ptr::<c_void>(ile_op_raw(206, &[ptr_u64(self.sub)])?[2]);
        let mut ecs = Vec::new();
        for i in 0..list_len(eq_l)? {
            let ecw = ile_op_raw(20, &[ptr_u64(list_nth(eq_l, i)?)])?;
            let srcs = u64_ptr::<c_void>(ecw[2]);
            let mut all_p = true;
            for j in 0..list_len(srcs)? {
                let cr = ile_op_raw(19, &[ptr_u64(list_nth(srcs, j)?)])?[1];
                let mut hp = false;
                let mut r = ile_op(23, &[cr, 4, (-1i64) as u64])? as i64 as i32;
                while r >= 0 {
                    if (r as usize) < arr_sz {
                        // SAFETY: `r < simple_rel_array_size`.
                        let rr = unsafe { *arr.add(r as usize) };
                        if !rr.is_null() && ile_op_raw(37, &[ptr_u64(rr), 22])?[3] == RTE_RELATION {
                            hp = true;
                        }
                    }
                    r = ile_op(23, &[cr, 4, i64::from(r) as u64])? as i64 as i32;
                }
                all_p &= hp;
            }
            ecs.push(ExEcIr {
                has_const: (ecw[5] & 1) != 0,
                nmembers: list_len(u64_ptr(ecw[3]))?,
                nsources: list_len(srcs)?,
                all_sources_have_plain: all_p,
            });
        }
        let mut rels = Vec::new();
        for rti in 1..arr_sz {
            // SAFETY: `rti < simple_rel_array_size`.
            let rel = unsafe { *arr.add(rti) };
            let kind = if rel.is_null() {
                0
            } else {
                let rm = ile_op_raw(37, &[ptr_u64(rel), 22])?;
                let lrel = ile_op_raw(225, &[0, ptr_u64(rel)])?[5];
                if rm[0] != RELOPT_BASEREL {
                    0
                } else if rm[3] == RTE_FUNCTION {
                    1
                } else if rm[3] == RTE_SUBQUERY && lrel != 0 {
                    2
                } else if rm[3] == RTE_RELATION && lrel == 0 {
                    3
                } else {
                    4
                }
            };
            rels.push(ExRelIr {
                relid: rti as u32,
                kind,
            });
        }
        let jil = u64_ptr::<c_void>(sr2[3]);
        let mut sjs = Vec::new();
        for i in 0..list_len(jil)? {
            let sjw = ile_op_raw(45, &[9, ptr_u64(list_nth(jil, i)?)])?;
            let rhs_sing = ile_op(23, &[sjw[2], 0])? == BMS_SINGLETON;
            let rhs_rti = if rhs_sing {
                ile_op(40, &[sjw[2], 4])? as u32
            } else {
                0
            };
            let rhs_plain = if rhs_sing && (rhs_rti as usize) < arr_sz {
                // SAFETY: `rhs_rti < simple_rel_array_size`.
                let rr = unsafe { *arr.add(rhs_rti as usize) };
                !rr.is_null() && ile_op_raw(37, &[ptr_u64(rr), 22])?[3] == RTE_RELATION
            } else {
                false
            };
            sjs.push(ExSjIr {
                is_left: sjw[0] == JOIN_LEFT || (sjw[0] == JOIN_ANTI && rhs_plain),
                rh_singleton: rhs_sing,
                commute_empty: sjw[5] != 0,
                rh_relid: rhs_rti,
            });
        }
        Ok(ExSubMeta {
            query_ok,
            volatile,
            max_relid: arr_sz.max(1),
            ecs,
            rels,
            sjs,
        })
    }

    fn init_elem_and_map(
        &mut self,
        is_td: bool,
        elem_id: u32,
        lat_ids: &[u32],
    ) -> Result<bool, SiftError> {
        let srw = ile_op_raw(37, &[ptr_u64(self.sub), 18])?;
        let arr = u64_ptr::<*mut c_void>(srw[6]);
        let arr_sz = srw[7] as usize;
        // SAFETY: `elem_id < arr_sz`.
        let el = unsafe { *arr.add(elem_id as usize) };
        if ile_op_raw(225, &[0, ptr_u64(el)])?[5] != 0 {
            return Ok(false);
        }
        let sub_rte = ile_op_ptr(207, &[ptr_u64(self.sub), u64::from(elem_id)])?;
        // SAFETY: zeroed `CSiftAggElemRte`.
        let mut rte: CSiftAggElemRte = unsafe { core::mem::zeroed() };
        if !ile_op_bool(
            227,
            &[25, ptr_u64(sub_rte), ptr_u64(self.sp), ptr_u64(&mut rte)],
        )? {
            return Ok(false);
        }
        let fact = self.shape().fact;
        if !ile_op_bool(
            227,
            &[26, ptr_u64(self.root), ptr_u64(fact), ptr_u64(rte.array)],
        )? {
            return Ok(false);
        }
        self.map = vec![0u32; arr_sz];
        let erel = self.element_rel(sub_rte, el)?;
        let erel_id = ile_op_raw(204, &[ptr_u64(erel)])?[0] as u32;
        self.map[elem_id as usize] = erel_id;
        // SAFETY: `self.sh` is valid.
        let s = unsafe { &mut *self.sh };
        if is_td {
            let tdp = pg_alloc_in(
                ptr::null_mut(),
                core::mem::size_of::<CSiftAggExistsTestDim>(),
                true,
            )?
            .cast::<CSiftAggExistsTestDim>();
            // SAFETY: `tdp` was freshly allocated.
            unsafe {
                *tdp = CSiftAggExistsTestDim {
                    ri: self.ri,
                    sp: self.sp,
                    sub: self.sub,
                    elem_rel: erel,
                    rte,
                    mode: self.mode,
                    dim: s.nd,
                    ndims: lat_ids.len() as c_int,
                    stage: -1,
                    outer_covered: false,
                    elem_quals: ptr::null_mut(),
                    resid: ptr::null_mut(),
                };
            }
            self.td = tdp;
            if s.test_dims.is_null() {
                s.nmain = s.nd;
            }
            s.test_dims = list_append(list_copy(s.test_dims)?, tdp.cast())?;
        } else {
            s.rte = rte;
            s.elem = erel;
            s.semi = true;
            s.nmain = s.nd;
        }
        for &lid in lat_ids {
            let orig = ile_op_ptr(207, &[ptr_u64(self.sub), u64::from(lid)])?;
            let cp = ile_op_ptr(45, &[8, 5, ptr_u64(orig), 0, 0])?;
            ile_op(45, &[4, ptr_u64(cp), 5])?;
            self.map[lid as usize] = ile_op(45, &[8, 4, ptr_u64(self.root), ptr_u64(cp)])? as u32;
        }
        self.outer_resid_len = list_len(s.resid)?;
        Ok(true)
    }

    fn elem_base_quals(&mut self, is_td: bool, elem_id: u32) -> Result<bool, SiftError> {
        let arr = u64_ptr::<*mut c_void>(ile_op_raw(37, &[ptr_u64(self.sub), 18])?[6]);
        // SAFETY: `elem_id` is valid.
        let el = unsafe { *arr.add(elem_id as usize) };
        let eout = if is_td {
            unsafe { (*self.td).elem_rel }
        } else {
            self.shape().elem
        };
        let eout_relids = ile_op_raw(225, &[0, ptr_u64(eout)])?[7];
        let br = u64_ptr::<c_void>(ile_op_raw(204, &[ptr_u64(el)])?[6]);
        for i in 0..list_len(br)? {
            let c = self.in_root(list_nth(br, i)?)?;
            if c.is_null() {
                return Ok(false);
            }
            let cl = ile_op_raw(19, &[ptr_u64(c)])?[0];
            let vnos = ile_op_ptr(26, &[ptr_u64(self.root), cl])?;
            if ile_op_bool(38, &[ptr_u64(vnos), 7, eout_relids])? {
                ile_op(45, &[8, 9, ptr_u64(eout), ptr_u64(c)])?;
            } else if is_td {
                // SAFETY: `self.td` is valid when `is_td`.
                unsafe { (*self.td).resid = list_append((*self.td).resid, c)? };
            } else {
                // SAFETY: `self.sh` is valid.
                unsafe { (*self.sh).resid = list_append((*self.sh).resid, c)? };
            }
        }
        Ok(true)
    }

    fn rel_join_quals(
        &mut self,
        rel_id: u32,
        plain_ids: &[u32],
        left_flags: &[bool],
    ) -> Result<Vec<ExClauseMeta>, SiftError> {
        let arr = u64_ptr::<*mut c_void>(ile_op_raw(37, &[ptr_u64(self.sub), 18])?[6]);
        // SAFETY: `rel_id` is valid.
        let rel = unsafe { *arr.add(rel_id as usize) };
        let ji = u64_ptr::<c_void>(ile_op_raw(204, &[ptr_u64(rel)])?[7]);
        let mut out = Vec::new();
        for i in 0..list_len(ji)? {
            let ri = list_nth(ji, i)?;
            let riw = ile_op_raw(45, &[13, ptr_u64(ri)])?;
            let (mut ov, mut ip) = (false, false);
            for &pid in plain_ids {
                if ile_op_bool(23, &[riw[1], 1, u64::from(pid)])? {
                    ov = true;
                    if (pid as usize) < left_flags.len() && !left_flags[pid as usize] {
                        ip = true;
                    }
                }
            }
            out.push(ExClauseMeta {
                ri: ExPtr(ptr_u64(ri)),
                pushed_down: (riw[3] & 4) != 0,
                overlaps_plain: ov,
                any_inner_plain: ip,
                has_subplan_param: false,
                in_rel_clause_relids: false,
            });
        }
        Ok(out)
    }

    fn push_root_resid(&mut self, is_td: bool, ri: ExPtr) -> Result<bool, SiftError> {
        let c = self.in_root(u64_ptr(ri.0))?;
        if c.is_null() {
            return Ok(false);
        }
        if is_td {
            // SAFETY: `self.td` is valid when `is_td`.
            unsafe { (*self.td).resid = list_append((*self.td).resid, c)? };
        } else {
            // SAFETY: `self.sh` is valid.
            unsafe { (*self.sh).resid = list_append((*self.sh).resid, c)? };
        }
        Ok(true)
    }

    fn rel_on_and_base_clauses(
        &mut self,
        rel_id: u32,
        is_left: bool,
    ) -> Result<ExRelClauses, SiftError> {
        let arr = u64_ptr::<*mut c_void>(ile_op_raw(37, &[ptr_u64(self.sub), 18])?[6]);
        // SAFETY: `rel_id` is valid.
        let rel = unsafe { *arr.add(rel_id as usize) };
        let rw = ile_op_raw(204, &[ptr_u64(rel)])?;
        let ji = u64_ptr::<c_void>(rw[7]);
        let br = u64_ptr::<c_void>(rw[6]);
        let mut jv = Vec::new();
        for i in 0..list_len(ji)? {
            let ri = list_nth(ji, i)?;
            let pushed = (ile_op_raw(45, &[13, ptr_u64(ri)])?[3] & 4) != 0;
            jv.push(ExClauseMeta {
                ri: ExPtr(ptr_u64(ri)),
                pushed_down: pushed,
                overlaps_plain: false,
                any_inner_plain: false,
                has_subplan_param: false,
                in_rel_clause_relids: false,
            });
        }
        let mut ev = Vec::new();
        if !is_left {
            let ecs = u64_ptr::<c_void>(ile_op_raw(206, &[ptr_u64(self.sub)])?[2]);
            for i in 0..list_len(ecs)? {
                let ecw = ile_op_raw(20, &[ptr_u64(list_nth(ecs, i)?)])?;
                if (ecw[5] & 1) == 0 && list_len(u64_ptr(ecw[3]))? > 1 {
                    let srcs = u64_ptr::<c_void>(ecw[2]);
                    for j in 0..list_len(srcs)? {
                        let ri = list_nth(srcs, j)?;
                        let cr = ile_op_raw(19, &[ptr_u64(ri)])?[1];
                        let in_cr = ile_op_bool(23, &[cr, 1, u64::from(rel_id)])?;
                        ev.push(ExClauseMeta {
                            ri: ExPtr(ptr_u64(ri)),
                            pushed_down: false,
                            overlaps_plain: false,
                            any_inner_plain: false,
                            has_subplan_param: false,
                            in_rel_clause_relids: in_cr,
                        });
                    }
                }
            }
        }
        let mut bv = Vec::new();
        for i in 0..list_len(br)? {
            let ri = list_nth(br, i)?;
            let cl = ile_op_raw(19, &[ptr_u64(ri)])?[0];
            let hsp = ile_op_bool(227, &[27, cl, ptr_u64(self.sp)])?;
            bv.push(ExClauseMeta {
                ri: ExPtr(ptr_u64(ri)),
                pushed_down: false,
                overlaps_plain: false,
                any_inner_plain: false,
                has_subplan_param: hsp,
                in_rel_clause_relids: false,
            });
        }
        Ok((jv, ev, bv))
    }

    fn add_one_dim(
        &mut self,
        is_td: bool,
        rel_id: u32,
        is_left: bool,
        is_plain: bool,
        ndims: i32,
        on_ris: &[ExPtr],
        base_ris: &[ExPtr],
    ) -> Result<u8, SiftError> {
        let arr = u64_ptr::<*mut c_void>(ile_op_raw(37, &[ptr_u64(self.sub), 18])?[6]);
        // SAFETY: `rel_id` is valid.
        let rel = unsafe { *arr.add(rel_id as usize) };
        let relid = self.map[rel_id as usize];
        let sing = ile_op_ptr(40, &[u64::from(relid), 1])?;
        if !ile_op_bool(
            227,
            &[
                11,
                ptr_u64(self.sh),
                ptr_u64(sing),
                if is_left {
                    SAGG_J_LEFT_EQUI
                } else {
                    SAGG_J_INNER_EQUI
                },
            ],
        )? {
            return Ok(1);
        }
        let br = u64_ptr::<c_void>(ile_op_raw(204, &[ptr_u64(rel)])?[6]);
        if rinfos_may_raise_impl(br)? {
            return Ok(2);
        }
        let at = self.shape().nd - 1;
        if is_plain {
            let mut on_c: *mut c_void = ptr::null_mut();
            for p in on_ris {
                let c = self.in_root(u64_ptr(p.0))?;
                if c.is_null() {
                    return Ok(255);
                }
                on_c = list_append(on_c, c)?;
            }
            let mut base_c: *mut c_void = ptr::null_mut();
            for p in base_ris {
                base_c = list_append(base_c, u64_ptr(p.0))?;
            }
            let rout = if is_td {
                // SAFETY: `self.td` is valid.
                unsafe { &raw mut (*self.td).resid }
            } else {
                // SAFETY: `self.sh` is valid.
                unsafe { &raw mut (*self.sh).resid }
            };
            if !exists_plain_rel_dim_impl(
                self.root, self.sub, rel, relid, on_c, base_c, rout, self.sh, at, is_left, ndims,
            )? {
                return Ok(255);
            }
            return Ok(0);
        }
        let subroot = u64_ptr::<c_void>(ile_op_raw(37, &[ptr_u64(rel), 22])?[2]);
        if !subroot.is_null() && planned_query_may_raise_impl(subroot)? {
            return Ok(3);
        }
        if !lateral_join_dim_impl(
            self.root,
            self.sub,
            self.map.as_ptr(),
            rel,
            relid,
            self.sh,
            at,
            true,
            self.sp,
            self.outer_resid_len,
            ndims,
        )? {
            return Ok(4);
        }
        // SAFETY: `self.sh` is valid and `at < 16`.
        let jd = unsafe { &(*self.sh).dim[at as usize] };
        let jd_sr = u64_ptr::<c_void>(ile_op_raw(37, &[ptr_u64(jd.rel), 22])?[2]);
        if !jd.probed && !jd_sr.is_null() && planned_query_may_raise_impl(jd_sr)? {
            return Ok(5);
        }
        if !ile_op_bool(
            227,
            &[20, ptr_u64(self.root), ptr_u64(jd.rel), ndims as u64],
        )? {
            return Ok(6);
        }
        Ok(0)
    }

    fn test_dim_post_data(&mut self) -> Result<ExTestDimPost, SiftError> {
        let s = *self.shape();
        // SAFETY: `self.td` was initialized by `init_elem_and_map(true, ...)`.
        let td = unsafe { &*self.td };
        let fact_id = ile_op_raw(204, &[ptr_u64(s.fact)])?[0] as u32;
        let elem_id = ile_op_raw(204, &[ptr_u64(td.elem_rel)])?[0] as u32;
        let td_dim = td.dim;
        let ndims = td.ndims.clamp(0, 16) as usize;
        let mut dims = Vec::with_capacity(ndims);
        let mut keys = Vec::new();
        let mut vars = Vec::new();
        for di in 0..ndims {
            let d_idx = (td_dim as usize) + di;
            let jd = &s.dim[d_idx];
            let mut on_ok = true;
            for j in 0..list_len(jd.on)? {
                let cl = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(list_nth(jd.on, j)?)])?[0]);
                on_ok &= !node_may_raise_impl(cl)?
                    && pg_op(8, ptr_u64(cl), 0, 0)? == 0
                    && ile_op_bool(227, &[24, ptr_u64(self.root), ptr_u64(cl)])?;
            }
            let koff = keys.len() as u32;
            let nk = jd.nkeys.clamp(0, 8) as usize;
            for ki in 0..nk {
                let pr = jd.probe[ki];
                let ke = jd.kexpr[ki];
                let ke_ok = ke.is_null()
                    || (!node_may_raise_impl(ke.cast_mut())?
                        && pg_op(8, ptr_u64(ke), 0, 0)? == 0
                        && ile_op_bool(227, &[24, ptr_u64(self.root), ptr_u64(ke)])?);
                let pr_is_var = !pr.is_null() && node_tag(pr)? == TAG_VAR;
                let pr_ok = !pr.is_null()
                    && (pr_is_var
                        || (!ile_op_bool(44, &[3, ptr_u64(pr)])?
                            && !ile_op_bool(44, &[4, ptr_u64(pr)])?
                            && ile_op_bool(227, &[24, ptr_u64(self.root), ptr_u64(pr)])?));
                let vlist = if pr.is_null() {
                    ptr::null_mut()
                } else if pr_is_var {
                    list_append(ptr::null_mut(), pr.cast_mut())?
                } else {
                    ile_op_ptr(25, &[ptr_u64(pr)])?
                };
                let voff = vars.len() as u32;
                let nv = list_len(vlist)?;
                for vi in 0..nv {
                    let v = list_nth(vlist, vi)?;
                    let vv = pg_op(10, ptr_u64(v), 0, 0)?;
                    let role = ile_op(227, &[8, ptr_u64(self.sh), ptr_u64(v)])? as i64 as i32;
                    vars.push(ExProbeVarIr {
                        varno: (vv & 0xffff) as u32,
                        varattno: ((vv >> 16) & 0xffff) as i16,
                        varlevelsup: ((vv >> 32) & 0xffff) as u32,
                        role,
                    });
                }
                keys.push(ExTestKeyIr {
                    has_probe: !pr.is_null(),
                    kexpr_ok: ke_ok,
                    probe_expr_ok: pr_ok,
                    var_off: voff,
                    var_len: nv as u32,
                });
            }
            dims.push(ExTestDimIr {
                dim_idx: d_idx as i32,
                mode: jd.mode as i32,
                ranked: jd.ranked,
                on_ok,
                key_off: koff,
                key_len: nk as u32,
            });
        }
        Ok(ExTestDimPost {
            fact_id,
            elem_relid: elem_id,
            nmain: s.nmain,
            td_dim,
            has_resid: !td.resid.is_null(),
            dims,
            keys,
            vars,
        })
    }

    fn refuse(&mut self, code: u8) -> Result<(), SiftError> {
        let (kind, cat, msg): (u64, u64, *const c_char) = match code {
            EX_REFUSE_MAX_DIMS => (
                0,
                0,
                c"EXISTS lookup dimensions exceed max dimensions".as_ptr(),
            ),
            EX_REFUSE_FILTER_RAISE => (1, 1, c"EXISTS lookup filter may raise".as_ptr()),
            EX_REFUSE_SUBQUERY_RAISE => (1, 1, c"EXISTS lookup subquery may raise".as_ptr()),
            EX_REFUSE_CHILD_UNAVAIL => {
                (0, 2, c"EXISTS lateral lookup child is unavailable".as_ptr())
            }
            EX_REFUSE_DIM_RAISE => (1, 1, c"EXISTS lookup dimension may raise".as_ptr()),
            EX_REFUSE_DIM_BUDGET => (
                0,
                0,
                c"EXISTS lookup dimension exceeds memory budget".as_ptr(),
            ),
            EX_REFUSE_WHERE_SHAPE => (
                2,
                3,
                c"EXISTS subquery over JSONB expansion could not be pushed into the aggregate scan"
                    .as_ptr(),
            ),
            _ => return Ok(()),
        };
        ile_op(227, &[6, kind, cat, ptr_u64(msg)])?;
        Ok(())
    }

    fn main_dims_meta(&mut self) -> Result<ExMainDimsMeta, SiftError> {
        let s = *self.shape();
        if !s.semi {
            return Ok((false, Vec::new()));
        }
        let nd = s.nmain.clamp(0, 16) as usize;
        let mut out = Vec::with_capacity(nd);
        for d in 0..nd {
            let jd = &s.dim[d];
            let mode = jd.mode as i32;
            let sing = ile_op(23, &[ptr_u64(jd.rels), 0])? == BMS_SINGLETON;
            let rti = if sing {
                ile_op(40, &[ptr_u64(jd.rels), 4])? as u32
            } else {
                0
            };
            let rte = if sing {
                ile_op_ptr(207, &[ptr_u64(self.root), u64::from(rti)])?
            } else {
                ptr::null_mut()
            };
            let rw = if sing {
                ile_op_raw(37, &[ptr_u64(rte), 16])?
            } else {
                [0; 8]
            };
            let mut ranges = Vec::new();
            if mode == EX_J_RANGE_SMALL
                && jd.nkeys == 1
                && sing
                && rw[0] == RTE_VALUES
                && !jd.key[0].is_null()
            {
                let kvv = pg_op(10, ptr_u64(jd.key[0]), 0, 0)?;
                let katt = ((kvv >> 16) & 0xffff) as i16;
                let kty = pg_op(10, ptr_u64(jd.key[0]), 0, 1)? as u32;
                if katt >= 1 && kty == DATERANGEOID {
                    let vlists = u64_ptr::<c_void>(rw[5]);
                    let nr = list_len(vlists)?;
                    let col = i32::from(katt) - 1;
                    let mut all_ok = (1..=64).contains(&nr);
                    for i in 0..nr {
                        if !all_ok {
                            break;
                        }
                        let row = list_nth(vlists, i)?;
                        if col >= list_len(row)? {
                            all_ok = false;
                            break;
                        }
                        let c = list_nth(row, col)?;
                        if node_tag(c)? != TAG_CONST {
                            all_ok = false;
                            break;
                        }
                        let kv = pg_op(11, ptr_u64(c), 0, 0)?;
                        all_ok = (kv >> 32) == 0 && kv as u32 == DATERANGEOID;
                    }
                    if all_ok {
                        for i in 0..nr {
                            let c = list_nth(list_nth(vlists, i)?, col)?;
                            let dw = ile_op_raw(322, &[ptr_u64(c), 6, 1082])?;
                            let fl = dw[1];
                            let empty = (fl & 1) != 0;
                            let lo_inf = (fl & 2) != 0;
                            let hi_inf = (fl & 8) != 0;
                            ranges.push(ExDateRangeIr {
                                empty,
                                lo_inf,
                                lo_inc: (fl & 4) != 0,
                                hi_inf,
                                hi_inc: (fl & 16) != 0,
                                lo: if empty || lo_inf { 0 } else { dw[2] as i32 },
                                hi: if empty || hi_inf { 0 } else { dw[3] as i32 },
                            });
                        }
                    }
                }
            }
            let (mut ku, mut ru) = (false, false);
            if mode == EX_J_INNER_EQUI || mode == EX_J_LEFT_EQUI {
                ku = jd.key_relid != 0 && ile_op_bool(227, &[13, ptr_u64(self.root), ptr_u64(jd)])?;
                if !ku && sing && rw[0] == RTE_RELATION {
                    let nk = jd.nkeys.clamp(0, 8) as usize;
                    let mut ks = Vec::with_capacity(nk);
                    for k in 0..nk {
                        ks.push(CSiftAggKey {
                            expr: if !jd.kexpr[k].is_null() {
                                jd.kexpr[k]
                            } else {
                                jd.key[k]
                            },
                            opno: jd.kopno[k],
                            collid: jd.kcoll[k],
                            null_safe: jd.null_safe[k],
                        });
                    }
                    ru = unique_index_on(rw[1] as u32, rti, nk, 0, &ks, ptr::null(), 32)?;
                }
            }
            out.push((
                ExMainDimIr {
                    mode,
                    nkeys: jd.nkeys,
                    lateral: jd.lateral,
                    ranked: jd.ranked,
                    singleton: sing,
                    range_disjoint: false,
                    key_relid_unique: ku,
                    rel_unique: ru,
                },
                ranges,
            ));
        }
        Ok((true, out))
    }

    fn split_precheck_and_run(&mut self) -> Result<bool, SiftError> {
        Ok(false)
    }
}
