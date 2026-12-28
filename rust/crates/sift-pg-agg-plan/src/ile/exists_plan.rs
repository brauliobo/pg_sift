use super::keys_src::{CSiftAggKey, unique_index_on};
use super::lat_memo::exists_plain_rel_dim_impl;
use super::lat_plan::lateral_join_dim_impl;
use super::native;
use super::safety::{node_may_raise_impl, planned_query_may_raise_impl, rinfos_may_raise_impl};
use crate::abi::consts::DATERANGEOID;
use crate::abi::consts::{
    BMS_SINGLETON, JOIN_ANTI, JOIN_LEFT, PARAM_EXEC, PARAM_EXTERN, RELOPT_BASEREL,
};
use crate::abi::consts::{RTE_FUNCTION, RTE_VALUES};
use crate::abi::consts::{
    RTE_RELATION, RTE_RESULT, RTE_SUBQUERY, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI,
};
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_ALT_SUBPLAN, TAG_CONST, TAG_PARAM, TAG_PLACEHOLDER_VAR, TAG_SUBPLAN, TAG_VAR,
    copy_object, list_append, list_copy, list_len, list_nth, node_tag, pg_alloc_in, tree_mutate,
    u64_ptr,
};
use crate::ile::pg::{remap_var, reset_subquery};
use crate::plan::abi::join::{CSiftAggElemRte, CSiftAggExistsTestDim, CSiftAggJoinShape};
pub use crate::plan::abi::unnest::CSiftAggExistsSplit;
use crate::plan::consts::EXISTS_SUBLINK_ID as EXISTS_SUBLINK;
use crate::plan::host::client::bitmap;
use crate::plan::join::pg::u64_p;
use core::ffi::{c_char, c_void};
use core::mem;
use core::ptr;
use sift_abi::PgList;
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
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
pub fn exists_subplan_impl(
    clause: *const sift_abi::PgNode,
) -> Result<*const sift_abi::PgNode, SiftError> {
    if !clause.is_null()
        && node_tag(clause)? == TAG_SUBPLAN
        && fields::subplan((clause.cast_mut()).cast())[1] as u32 == EXISTS_SUBLINK
    {
        Ok(clause)
    } else {
        Ok(ptr::null())
    }
}
pub fn subst_subplan(
    node: *mut sift_abi::PgNode,
    sp: *const sift_abi::PgNode,
    map: &[u32],
    sub_arr_sz: usize,
    ok: &mut bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    let spw = fields::subplan((sp.cast_mut()).cast());
    let par_param = u64_ptr::<c_void>(spw[5]);
    let sp_args = u64_ptr::<c_void>(spw[6]);
    tree_mutate(node, false, 0, |n| {
        if !map.is_empty() && node_tag(n)? == TAG_VAR {
            let v = copy_object(n)?;
            let vv = pg_fields::var_info(v.cast());
            let vno = (vv & 0xffff) as usize;
            let lup = ((vv >> 32) & 0xffff) as u32;
            let mapped = if vno < map.len() { map[vno] } else { 0 };
            *ok &= lup == 0 && vno < sub_arr_sz && mapped != 0;
            if *ok {
                remap_var(v, Some(u64::from(mapped)), None, None);
            }
            return Ok(MutAction::Replace(v));
        }
        if node_tag(n)? == TAG_PARAM {
            let pv = native_ast::param(n.cast());
            let kind = (pv & 0xff) as u32;
            let pid = ((pv >> 8) & 0xffff) as i16 as i32;
            if kind == PARAM_EXTERN {
                return Ok(MutAction::Replace(copy_object(n)?));
            }
            if kind == PARAM_EXEC {
                for k in 0..list_len(par_param.cast_const().cast())? {
                    if crate::plan::host::client::list_int(par_param.cast(), k as i64) as i64 as i32
                        == pid
                    {
                        return Ok(MutAction::Replace(copy_object(list_nth(
                            sp_args.cast_const().cast(),
                            k,
                        )?)?));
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
#[derive(Debug)]
pub struct IleExHost {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub sub: *mut sift_abi::PgNode,
    pub sh: *mut CSiftAggJoinShape,
    pub ri: *mut sift_abi::PgNode,
    pub sp: *const sift_abi::PgNode,
    pub mode: u32,
    pub td: *mut CSiftAggExistsTestDim,
    pub map: Vec<u32>,
    pub outer_resid_len: i32,
    pub ok: bool,
}
impl IleExHost {
    fn shape(&self) -> &CSiftAggJoinShape {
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
        sub_rte: *const sift_abi::PgNode,
        sub_rel: *const sift_abi::PgNode,
    ) -> Result<*mut sift_abi::PgNode, SiftError> {
        let rw = fields::rte((sub_rte.cast_mut()).cast());
        let mut rte_kind = u64::from(RTE_RESULT);
        let mut lat_relids: *mut sift_abi::PgNode = ptr::null_mut();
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
                rte = native::make_ptr(
                    8,
                    5,
                    sub_rte.cast_mut(),
                    1,
                    fns,
                    0,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                )?;
                rte_kind = RTE_FUNCTION;
                lat_relids = native::varnos_ptr(self.root as *mut _, fns as *mut _)?;
            }
        }
        if rte_kind != RTE_FUNCTION {
            rte = native::make_ptr(
                8,
                5,
                sub_rte.cast_mut(),
                0,
                1,
                0,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            )?;
        }
        let rti = leaf::append_rte(self.root, rte)? as u32;
        let empty_pt = native::upper_ptr(5, 0, 0, 0, 0, 0, 0, 0)?;
        native::make_ptr(
            8,
            6,
            0,
            u64::from(rti),
            rte_kind,
            empty_pt,
            ptr::null_mut(),
            lat_relids,
            sub_rel.cast_mut(),
        )
    }
    fn in_root(&mut self, ri: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
        let riw = native::make_raw(
            13,
            ri.cast_mut(),
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
        )?;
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
        let c = native::change_ptr(self.root, 8, cl, 0)?;
        leaf::restriction_flags(c, (riw[3] >> 2) & 1, riw[2])?;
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
            let sw = fields::subplan((self.sp.cast_mut()).cast());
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
            let rw = native::restriction_raw(self.ri as *mut _)?;
            let r2 =
                native::make_raw(13, self.ri, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            let cm = if let Some(ci) = cd_idx {
                native::change_bool(rw[4], 3, s.dim[ci].rels, 0)?
                    && native::expression_bool(
                        r2[1] as usize as *mut sift_abi::PgNode,
                        7,
                        s.dim[ci].under,
                    )?
            } else {
                false
            };
            (
                (rw[6] & 4) != 0,
                (rw[6] & 8) != 0,
                native::expression_bool(rw[4] as usize as *mut sift_abi::PgNode, 8, 0)?,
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
        unsafe {
            let glob = fields::planner((self.root).cast())[2];
            let subroots = u64_ptr::<c_void>(
                fields::global((glob as usize as *const sift_abi::PgNode).cast())[0],
            );
            self.sub = list_nth(subroots.cast_const().cast(), plan_id - 1)?;
            let srw = fields::planner((self.sub).cast());
            let sr2 = native::make_raw(
                11,
                self.sub,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            )?;
            let q = srw[1] as usize as *mut sift_abi::PgNode;
            let qfl = native_ast::query_flags(q.cast_const());
            let query_ok = (qfl & (1 << 3)) == 0
                && (qfl & (1 << 2)) == 0
                && (qfl & (1 << 7)) == 0
                && (qfl & (1 << 4)) == 0
                && (qfl & (1 << 15)) == 0
                && pg_fields::groups(q.cast_const()).is_null()
                && (qfl & (1 << 14)) == 0
                && pg_fields::limit(q.cast_const()).is_null()
                && (qfl & (1 << 13)) == 0
                && (qfl & (1 << 9)) == 0
                && (qfl & (1 << 12)) == 0
                && (qfl & (1 << 5)) == 0
                && pg_fields::distinct(q.cast_const()).is_null()
                && sr2[1] == 0;
            let volatile = query_ok && native_ast::volatile(q.cast_const())? != 0;
            let arr = u64_ptr::<*mut sift_abi::PgNode>(srw[6]);
            let arr_sz = srw[7] as usize;
            let eq_l = u64_ptr::<c_void>(native::planner_raw(self.sub as *mut _)?[2]);
            let mut ecs = Vec::new();
            for i in 0..list_len(eq_l.cast_const().cast())? {
                let ecw = native::equivalence_raw(list_nth(eq_l.cast_const().cast(), i)?)?;
                let srcs = u64_ptr::<c_void>(ecw[2]);
                let mut all_p = true;
                for j in 0..list_len(srcs.cast_const().cast())? {
                    let cr = native::restriction_raw(list_nth(srcs.cast_const().cast(), j)?)?[1]
                        as usize as *mut sift_abi::PgBitmapset;
                    let mut hp = false;
                    let mut r = bitmap(cr).next(-1);
                    while r >= 0 {
                        if (r as usize) < arr_sz {
                            let rr = *arr.add(r as usize);
                            if !rr.is_null()
                                && fields::relation((rr).cast())[3] == u64::from(RTE_RELATION)
                            {
                                hp = true;
                            }
                        }
                        r = bitmap(cr).next(r);
                    }
                    all_p &= hp;
                }
                ecs.push(ExEcIr {
                    has_const: (ecw[5] & 1) != 0,
                    nmembers: list_len(u64_ptr(ecw[3]))?,
                    nsources: list_len(srcs.cast_const().cast())?,
                    all_sources_have_plain: all_p,
                });
            }
            let mut rels = Vec::new();
            for rti in 1..arr_sz {
                let rel = *arr.add(rti);
                let kind = if rel.is_null() {
                    0
                } else {
                    let rm = fields::relation((rel).cast());
                    let lrel = native::join_path_raw(0, rel, 0, 0, 0, 0, 0, 0, 0)?[5];
                    if rm[0] != RELOPT_BASEREL {
                        0
                    } else if rm[3] == RTE_FUNCTION {
                        1
                    } else if rm[3] == u64::from(RTE_SUBQUERY) && lrel != 0 {
                        2
                    } else if rm[3] == u64::from(RTE_RELATION) && lrel == 0 {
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
            for i in 0..list_len(jil.cast_const().cast())? {
                let sjw = native::make_raw(
                    9,
                    list_nth(jil.cast_const().cast(), i)?,
                    0,
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                )?;
                let rhs_sing = bitmap(u64_ptr(sjw[2])).membership() == BMS_SINGLETON;
                let rhs_rti = if rhs_sing {
                    leaf::singleton_member(sjw[2] as usize as *mut sift_abi::PgNode)? as u32
                } else {
                    0
                };
                let rhs_plain = if rhs_sing && (rhs_rti as usize) < arr_sz {
                    let rr = *arr.add(rhs_rti as usize);
                    !rr.is_null() && fields::relation((rr).cast())[3] == u64::from(RTE_RELATION)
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
    }
    fn init_elem_and_map(
        &mut self,
        is_td: bool,
        elem_id: u32,
        lat_ids: &[u32],
    ) -> Result<bool, SiftError> {
        unsafe {
            let srw = fields::planner((self.sub).cast());
            let arr = u64_ptr::<*mut sift_abi::PgNode>(srw[6]);
            let arr_sz = srw[7] as usize;
            let el = *arr.add(elem_id as usize);
            if native::join_path_raw(0, el, 0, 0, 0, 0, 0, 0, 0)?[5] != 0 {
                return Ok(false);
            }
            let sub_rte = native::rte_ptr(self.sub as *mut _, u64::from(elem_id))?;
            let mut rte = CSiftAggElemRte::default();
            if !native::upper_bool(
                25,
                sub_rte,
                self.sp.cast_mut(),
                (&raw mut rte).cast::<c_void>(),
                0,
                0,
                0,
                0,
            )? {
                return Ok(false);
            }
            let fact = self.shape().fact;
            if !native::upper_bool(26, self.root, fact, rte.array.cast_mut(), 0, 0, 0, 0)? {
                return Ok(false);
            }
            self.map = vec![0u32; arr_sz];
            let erel = self.element_rel(sub_rte, el)?;
            let erel_id = native::rel_info_raw(erel as *mut _)?[0] as u32;
            self.map[elem_id as usize] = erel_id;
            let s = &mut *self.sh;
            if is_td {
                let tdp = pg_alloc_in(
                    ptr::null_mut(),
                    mem::size_of::<CSiftAggExistsTestDim>(),
                    true,
                )?
                .cast::<CSiftAggExistsTestDim>();
                *tdp = CSiftAggExistsTestDim {
                    ri: self.ri.cast(),
                    sp: self.sp.cast(),
                    sub: self.sub.cast(),
                    elem_rel: erel.cast(),
                    rte,
                    mode: self.mode,
                    dim: s.nd,
                    ndims: lat_ids.len() as i32,
                    stage: -1,
                    outer_covered: false,
                    elem_quals: ptr::null_mut(),
                    resid: ptr::null_mut(),
                };
                self.td = tdp;
                if s.test_dims.is_null() {
                    s.nmain = s.nd;
                }
                s.test_dims = list_append(list_copy(s.test_dims)?, tdp.cast())?;
            } else {
                s.rte = rte;
                s.elem = erel.cast();
                s.semi = true;
                s.nmain = s.nd;
            }
            for &lid in lat_ids {
                let orig = native::rte_ptr(self.sub as *mut _, u64::from(lid))?;
                let cp =
                    native::make_ptr(8, 5, orig, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
                reset_subquery(cp);
                self.map[lid as usize] = leaf::append_rte(self.root, cp)? as u32;
            }
            self.outer_resid_len = list_len(s.resid.cast())?;
            Ok(true)
        }
    }
    fn elem_base_quals(&mut self, is_td: bool, elem_id: u32) -> Result<bool, SiftError> {
        unsafe {
            let arr = u64_ptr::<*mut sift_abi::PgNode>(fields::planner((self.sub).cast())[6]);
            let el = *arr.add(elem_id as usize);
            let eout = if is_td {
                (*self.td).elem_rel
            } else {
                self.shape().elem
            };
            let eout_relids = native::join_path_raw(0, eout, 0, 0, 0, 0, 0, 0, 0)?[7];
            let br = u64_ptr::<c_void>(native::rel_info_raw(el as *mut _)?[6]);
            for i in 0..list_len(br.cast_const().cast())? {
                let c = self.in_root(list_nth(br.cast_const().cast(), i)?)?;
                if c.is_null() {
                    return Ok(false);
                }
                let cl = native::restriction_raw(c as *mut _)?[0] as usize as *mut sift_abi::PgNode;
                let vnos = native::varnos_ptr(self.root as *mut _, cl)?;
                if native::expression_bool(vnos, 7, eout_relids)? {
                    leaf::append_restriction(eout.cast(), c)?;
                } else if is_td {
                    (*self.td).resid = list_append((*self.td).resid, c)?;
                } else {
                    (*self.sh).resid = list_append((*self.sh).resid, c)?;
                }
            }
            Ok(true)
        }
    }
    fn rel_join_quals(
        &mut self,
        rel_id: u32,
        plain_ids: &[u32],
        left_flags: &[bool],
    ) -> Result<Vec<ExClauseMeta>, SiftError> {
        let arr = u64_ptr::<*mut sift_abi::PgNode>(fields::planner((self.sub).cast())[6]);
        let rel = unsafe { *arr.add(rel_id as usize) };
        let ji = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[7]);
        let mut out = Vec::new();
        for i in 0..list_len(ji.cast_const().cast())? {
            let ri = list_nth(ji.cast_const().cast(), i)?;
            let riw = native::make_raw(13, ri, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            let (mut ov, mut ip) = (false, false);
            for &pid in plain_ids {
                if native::bitmap_bool(riw[1], 1, u64::from(pid))? {
                    ov = true;
                    if (pid as usize) < left_flags.len() && !left_flags[pid as usize] {
                        ip = true;
                    }
                }
            }
            out.push(ExClauseMeta {
                ri: ExPtr(u64_p(ri)),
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
            unsafe { (*self.td).resid = list_append((*self.td).resid, c)? };
        } else {
            unsafe { (*self.sh).resid = list_append((*self.sh).resid, c)? };
        }
        Ok(true)
    }
    fn rel_on_and_base_clauses(
        &mut self,
        rel_id: u32,
        is_left: bool,
    ) -> Result<ExRelClauses, SiftError> {
        let arr = u64_ptr::<*mut sift_abi::PgNode>(fields::planner((self.sub).cast())[6]);
        let rel = unsafe { *arr.add(rel_id as usize) };
        let rw = native::rel_info_raw(rel as *mut _)?;
        let ji = u64_ptr::<c_void>(rw[7]);
        let br = u64_ptr::<c_void>(rw[6]);
        let mut jv = Vec::new();
        for i in 0..list_len(ji.cast_const().cast())? {
            let ri = list_nth(ji.cast_const().cast(), i)?;
            let pushed =
                (native::make_raw(13, ri, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[3] & 4)
                    != 0;
            jv.push(ExClauseMeta {
                ri: ExPtr(u64_p(ri)),
                pushed_down: pushed,
                overlaps_plain: false,
                any_inner_plain: false,
                has_subplan_param: false,
                in_rel_clause_relids: false,
            });
        }
        let mut ev = Vec::new();
        if !is_left {
            let ecs = u64_ptr::<c_void>(native::planner_raw(self.sub as *mut _)?[2]);
            for i in 0..list_len(ecs.cast_const().cast())? {
                let ecw = native::equivalence_raw(list_nth(ecs.cast_const().cast(), i)?)?;
                if (ecw[5] & 1) == 0 && list_len(u64_ptr(ecw[3]))? > 1 {
                    let srcs = u64_ptr::<c_void>(ecw[2]);
                    for j in 0..list_len(srcs.cast_const().cast())? {
                        let ri = list_nth(srcs.cast_const().cast(), j)?;
                        let cr = native::restriction_raw(ri as *mut _)?[1];
                        let in_cr = native::bitmap_bool(cr, 1, u64::from(rel_id))?;
                        ev.push(ExClauseMeta {
                            ri: ExPtr(u64_p(ri)),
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
        for i in 0..list_len(br.cast_const().cast())? {
            let ri = list_nth(br.cast_const().cast(), i)?;
            let cl = native::restriction_raw(ri as *mut _)?[0];
            let hsp = native::upper_bool(27, cl, self.sp.cast_mut(), 0, 0, 0, 0, 0)?;
            bv.push(ExClauseMeta {
                ri: ExPtr(u64_p(ri)),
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
        unsafe {
            let arr = u64_ptr::<*mut sift_abi::PgNode>(fields::planner((self.sub).cast())[6]);
            let rel = *arr.add(rel_id as usize);
            let relid = self.map[rel_id as usize];
            let sing = native::change_ptr(u64::from(relid), 1, 0, 0)?;
            if !native::upper_bool(
                11,
                self.sh.cast::<c_void>(),
                sing,
                if is_left {
                    u64::from(SAGG_J_LEFT_EQUI)
                } else {
                    u64::from(SAGG_J_INNER_EQUI)
                },
                0,
                0,
                0,
                0,
            )? {
                return Ok(1);
            }
            let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
            if rinfos_may_raise_impl(br.cast())? {
                return Ok(2);
            }
            let at = self.shape().nd - 1;
            if is_plain {
                let mut on_c: *mut PgList = ptr::null_mut();
                for p in on_ris {
                    let c = self.in_root(u64_ptr(p.0))?;
                    if c.is_null() {
                        return Ok(255);
                    }
                    on_c = list_append(on_c, c)?;
                }
                let mut base_c: *mut PgList = ptr::null_mut();
                for p in base_ris {
                    base_c = list_append(base_c, u64_ptr(p.0))?;
                }
                let rout = if is_td {
                    &raw mut (*self.td).resid
                } else {
                    &raw mut (*self.sh).resid
                };
                if !exists_plain_rel_dim_impl(crate::ile::exists_rel::ExistsPlainRelDimImplArgs {
                    root: self.root,
                    sub_home: self.sub,
                    rel,
                    relid,
                    on_clauses: on_c,
                    base_clauses: base_c,
                    resid_out: rout,
                    sh: self.sh,
                    at,
                    is_left,
                    ndims,
                })? {
                    return Ok(255);
                }
                return Ok(0);
            }
            let subroot = u64_ptr::<c_void>(fields::relation((rel).cast())[2]);
            if !subroot.is_null() && planned_query_may_raise_impl(subroot.cast())? {
                return Ok(3);
            }
            if !lateral_join_dim_impl(crate::ile::lat_run::LateralJoinDimImplArgs {
                root: self.root,
                home: self.sub,
                map: self.map.as_ptr(),
                lateral: rel,
                relid,
                sh: self.sh,
                at,
                check_raise: true,
                sp: self.sp,
                outer_resid_len: self.outer_resid_len,
                ndims,
            })? {
                return Ok(4);
            }
            let jd = &(*self.sh).dim[at as usize];
            let jd_sr = u64_ptr::<c_void>(fields::relation((jd.rel).cast())[2]);
            if !jd.probed && !jd_sr.is_null() && planned_query_may_raise_impl(jd_sr.cast())? {
                return Ok(5);
            }
            if !native::upper_bool(20, self.root, jd.rel, ndims as u64, 0, 0, 0, 0)? {
                return Ok(6);
            }
            Ok(0)
        }
    }
    fn test_dim_post_data(&mut self) -> Result<ExTestDimPost, SiftError> {
        let s = *self.shape();
        let td = unsafe { &*self.td };
        let fact_id = native::rel_info_raw(s.fact as *mut _)?[0] as u32;
        let elem_id = native::rel_info_raw(td.elem_rel as *mut _)?[0] as u32;
        let td_dim = td.dim;
        let ndims = td.ndims.clamp(0, 16) as usize;
        let mut dims = Vec::with_capacity(ndims);
        let mut keys = Vec::new();
        let mut vars = Vec::new();
        for di in 0..ndims {
            let d_idx = (td_dim as usize) + di;
            let jd = &s.dim[d_idx];
            let mut on_ok = true;
            for j in 0..list_len(jd.on.cast())? {
                let cl = u64_ptr::<c_void>(native::restriction_raw(list_nth(jd.on.cast(), j)?)?[0]);
                on_ok &= !node_may_raise_impl(cl.cast())?
                    && native_ast::volatile(cl.cast())? == 0
                    && native::upper_bool(24, self.root, cl, 0, 0, 0, 0, 0)?;
            }
            let koff = keys.len() as u32;
            let nk = jd.nkeys.clamp(0, 8) as usize;
            for ki in 0..nk {
                let pr = jd.probe[ki];
                let ke = jd.kexpr[ki];
                let ke_ok = ke.is_null()
                    || (!node_may_raise_impl(ke.cast_mut().cast())?
                        && native_ast::volatile(ke.cast())? == 0
                        && native::upper_bool(24, self.root, ke.cast_mut(), 0, 0, 0, 0, 0)?);
                let pr_is_var = !pr.is_null() && node_tag(pr.cast())? == TAG_VAR;
                let pr_ok = !pr.is_null()
                    && (pr_is_var
                        || (!native::operand_bool(3, pr.cast_mut(), 0, 0, ptr::null_mut())?
                            && !native::operand_bool(4, pr.cast_mut(), 0, 0, ptr::null_mut())?
                            && native::upper_bool(24, self.root, pr.cast_mut(), 0, 0, 0, 0, 0)?));
                let vlist = if pr.is_null() {
                    ptr::null_mut()
                } else if pr_is_var {
                    list_append(ptr::null_mut(), pr.cast_mut().cast())?
                } else {
                    (native::vars_ptr(pr as *mut _)?).cast()
                };
                let voff = vars.len() as u32;
                let nv = list_len(vlist.cast())?;
                for vi in 0..nv {
                    let v = list_nth(vlist.cast(), vi)?;
                    let vv = pg_fields::var_info(v.cast());
                    let role = leaf::join_role(self.sh.cast(), v)? as i64 as i32;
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
        leaf::report(kind, cat, msg.cast_mut().cast())?;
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
            let sing = bitmap(jd.rels).membership() == BMS_SINGLETON;
            let rti = if sing {
                leaf::singleton_member((jd.rels).cast())? as u32
            } else {
                0
            };
            let rte = if sing {
                native::rte_ptr(self.root as *mut _, u64::from(rti))?
            } else {
                ptr::null_mut()
            };
            let rw = if sing {
                fields::rte((rte).cast())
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
                let kvv = pg_fields::var_info((jd.key[0]) as *const _);
                let katt = ((kvv >> 16) & 0xffff) as i16;
                let kty = pg_fields::var_type((jd.key[0]) as *const _) as u32;
                if katt >= 1 && kty == DATERANGEOID {
                    let vlists = u64_ptr::<c_void>(rw[5]);
                    let nr = list_len(vlists.cast_const().cast())?;
                    let col = i32::from(katt) - 1;
                    let mut all_ok = (1..=64).contains(&nr);
                    for i in 0..nr {
                        if !all_ok {
                            break;
                        }
                        let row = list_nth(vlists.cast_const().cast(), i)?;
                        if col >= list_len(row)? {
                            all_ok = false;
                            break;
                        }
                        let c = list_nth(row, col)?;
                        if node_tag(c)? != TAG_CONST {
                            all_ok = false;
                            break;
                        }
                        let kv = pg_fields::const_info(c.cast());
                        all_ok = (kv >> 32) == 0 && kv as u32 == DATERANGEOID;
                    }
                    if all_ok {
                        for i in 0..nr {
                            let c = list_nth(list_nth(vlists.cast_const().cast(), i)?, col)?;
                            let dw = native::literal_raw(c as *mut _, 6, 1082)?;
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
                ku = jd.key_relid != 0
                    && native::upper_bool(
                        13,
                        self.root,
                        ptr::from_ref(jd).cast_mut().cast::<c_void>(),
                        0,
                        0,
                        0,
                        0,
                        0,
                    )?;
                if !ku && sing && rw[0] == u64::from(RTE_RELATION) {
                    let nk = jd.nkeys.clamp(0, 8) as usize;
                    let mut ks = Vec::with_capacity(nk);
                    for k in 0..nk {
                        ks.push(CSiftAggKey {
                            expr: if !jd.kexpr[k].is_null() {
                                jd.kexpr[k].cast()
                            } else {
                                jd.key[k].cast()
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
