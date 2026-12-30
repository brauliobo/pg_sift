use super::plan_compile::{pack_sort_spec, rel_descr};
use crate::common::call_eb;
pub(super) use crate::consts::SAGG_P_MAX;
pub(crate) use crate::leaf::ops::{
    ps_collect_varattnos, ps_expr_type_check, ps_make_scan_key, ps_op_strategy, ps_pred_implied_by,
    sift_pg_ps_key_init, sift_pg_ps_order_key, sift_pg_ps_pack_ints, sift_pg_ps_shape,
};
use crate::preagg::core::abi::{
    AGG_REFUSE_DERIVED_SHAPE, AGG_REFUSE_DETACHED, AGG_REFUSE_PREDICATE, CSiftDerivedBase,
    CSiftRefusalCandidate, NO_LOCK,
};
use crate::preagg::core::host::{
    pg_alloc_cur, pg_env, pg_ix_info, pg_list_len, pg_list_nth, pg_plan_rel_info, pg_rel_info,
    pp_derived_base_close, pp_derived_bind, pp_f2_store_open_owner, pp_get_rel_name,
    pp_index_close, pp_index_open, pp_rel_unique_bound, pp_table_close, pp_table_open,
    sift_derived_proj_orderable, sift_host_current_mcxt,
};
use crate::proj::ctx_key::{sift_agg_proj_query_pred, sift_r3_rs_proj_preds_of_keys};
use crate::proj::sort_ios::{
    CSortIosCols, sift_r3_rs_sort_bound_fixed, sift_r3_rs_sort_plan_limit,
};
use crate::source::store_ops_prefetch::sift_agg_proj_sort_offered;
use crate::source::store_schema::{
    sift_r3_rs_proj_am_base_index, sift_r3_rs_proj_am_indexes, sift_r3_rs_proj_am_pick,
    sift_r3_rs_proj_index_advice,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::handles::RangeTblEntry;
use sift_abi::pg::{BYTEAOID, INT8OID, NUMERICOID};
use sift_abi::{HostRel, SiftStatus};
use sift_f2_agg::scan::plan::{sort_plan_path_costs, sort_plan_store_att};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{
    CSiftAggProjQuery, CSiftProjColumns, CSiftProjKey, CSiftProjPred, CSiftProjSpec, SIFT_CELL_INT,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_scope::preagg::proj_build::sift_proj_columns_of_store;
use sift_pg_f2_storage::storage::derived::core::sift_proj_spec_uses;
use sift_pg_f2_storage::storage::leaf;
pub(super) const SIFT_PROJ_NAME_LEN: usize = 64;
const SORT_LIMIT_GUESS: c_int = 100;
pub(super) const SORT_RESIDUAL_SEL_MIN: f64 = 1e-6;
const SORT_LOOKUP_MAX_ROWS: f64 = 10000.0;
pub(super) const SORT_RESIDUAL_MAX_ROWS: f64 = 100000.0;
const TABLE_FETCH_COST_PER_ROW: f64 = 0.08;
pub(super) const SCAN_KEY_SIZE: usize = 72;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSortSpec {
    pub table: bool,
    pub _pad0: [u8; 3],
    pub derivedoid: u32,
    pub indexoid: u32,
    pub residual: bool,
    pub ios: bool,
    pub null_arg: bool,
    pub _pad1: u8,
    pub limit: c_int,
    pub _pad2: u32,
    pub limit_expr: *mut sift_abi::PgNode,
    pub offset_expr: *mut sift_abi::PgNode,
    pub norder: c_int,
    pub order_att: [c_int; SAGG_P_MAX],
    pub heap_att: [i16; SAGG_P_MAX],
    pub sortop: [u32; SAGG_P_MAX],
    pub collid: [u32; SAGG_P_MAX],
    pub desc: [bool; SAGG_P_MAX],
    pub nulls_first: [bool; SAGG_P_MAX],
    pub notnull: [bool; SAGG_P_MAX],
    pub nkeys: c_int,
    pub key: *mut u8,
    pub key_list: *mut sift_abi::PgList,
    pub iosc: CSortIosCols,
    pub proj: [c_char; SIFT_PROJ_NAME_LEN],
    pub _pad3: [u8; 4],
}
sift_pg_base::from_zeros!(CSortSpec);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CPgSortShape {
    pub base_ok: bool,
    pub has_pkeys: bool,
    pub pkeys_eq_sort: bool,
    pub has_limit: bool,
    pub has_offset: bool,
    pub limit_opt_count: bool,
    pub _pad0: [u8; 2],
    pub limit_count: *mut c_void,
    pub limit_offset: *mut c_void,
    pub query_pathkeys: *mut c_void,
    pub baserestrictinfo: *mut c_void,
    pub rte_relid: u32,
    pub _pad1: u32,
    pub rows: f64,
    pub tuples: f64,
    pub allvisfrac: f64,
    pub cpu_op_cost: f64,
    pub cpu_tup_cost: f64,
    pub pages: u32,
    pub proj_max_cols: u32,
    pub tablespace: u32,
    pub relid: c_int,
}
const _: () = {
    assert!(size_of::<CSortSpec>() == 712);
    assert!(offset_of!(CSortSpec, limit_expr) == 24);
    assert!(offset_of!(CSortSpec, norder) == 40);
    assert!(offset_of!(CSortSpec, key) == 592);
    assert!(offset_of!(CSortSpec, iosc) == 608);
    assert!(offset_of!(CSortSpec, proj) == 644);
};
#[inline]
pub(super) unsafe fn store_fields(
    store: *const sift_pg_table::types::CSiftF2Store,
) -> (
    c_int,
    *const c_int,
    bool,
    *const sift_pg_table::col::api::SiftColSchema,
) {
    unsafe {
        let p = store.cast::<u8>();
        let schema = *p
            .add(136)
            .cast::<*const sift_pg_table::col::api::SiftColSchema>();
        let natts = *p.add(184).cast::<c_int>();
        let att_first = *p.add(192).cast::<*const c_int>();
        let headerless = *p.add(275).cast::<bool>();
        (natts, att_first, headerless, schema)
    }
}
#[inline]
unsafe fn refuse_proj_cand(
    cand: &CSiftRefusalCandidate,
    why: u32,
    relname: *const c_char,
    is_shape: bool,
) {
    let _ = pg_try(|eb| unsafe {
        leaf::preaggregate::agg_arm_candidate_refused(
            core::ptr::without_provenance_mut(1usize),
            ptr::from_ref(cand).cast_mut().cast(),
            core::ptr::with_exposed_provenance_mut(why as usize),
            relname.cast_mut().cast(),
            if is_shape { 1.0 } else { 0.0 },
            eb,
        )
    });
}
#[inline]
const fn new_refusal_cand(indexoid: u32, amoid: u32) -> CSiftRefusalCandidate {
    CSiftRefusalCandidate {
        indexoid,
        amoid,
        cube_ordinal: -1,
        _pad0: 0,
        coverage: -1.0,
        linked_ratio: -1.0,
    }
}
pub(super) unsafe fn build_sort_keys(
    s: &mut CSortSpec,
    keys: *const sift_abi::PgList,
    econtext: *mut sift_abi::PgExprContext,
) -> Result<(), SiftError> {
    unsafe {
        let n = pg_list_len(keys.cast());
        s.key = pg_alloc_cur((n.max(1) as usize) * SCAN_KEY_SIZE, false).cast();
        s.nkeys = 0;
        s.null_arg = false;
        for i in 0..n {
            let k = pg_list_nth(keys.cast(), i);
            call_eb(|eb| {
                sift_pg_ps_key_init(
                    k,
                    econtext,
                    (s.key.byte_add((s.nkeys as usize) * SCAN_KEY_SIZE)).cast(),
                    &mut s.null_arg,
                    &mut *eb,
                );
            })?;
            s.nkeys += 1;
        }
        Ok(())
    }
}
pub(super) unsafe fn build_sort_query(
    s: &CSortSpec,
    store: *const sift_pg_table::types::CSiftF2Store,
    preds: *const CSiftProjPred,
) -> CSiftAggProjQuery {
    unsafe {
        let (_, att_first, _, _) = store_fields(store);
        let mut q: CSiftAggProjQuery = sift_pg_base::zero::FromZeros::new_zeroed();
        q.norder = s.norder;
        q.limit = i64::from(s.limit);
        for i in 0..(s.norder.max(0) as usize) {
            let leaf = *att_first.add(s.order_att[i] as usize) as i16;
            q.order[i] = CSiftProjKey {
                leaf,
                desc: s.desc[i],
                nulls_first: s.nulls_first[i],
                notnull: s.notnull[i],
            };
            q.read[q.nread as usize] = leaf;
            q.nread += 1;
        }
        for k in 0..(s.nkeys.max(0) as usize) {
            let pr = preds.add(k);
            q.pred[q.npred as usize] = sift_agg_proj_query_pred(&*pr);
            q.npred += 1;
            q.read[q.nread as usize] = (*pr).leaf;
            q.nread += 1;
        }
        if s.ios {
            for i in 0..(s.iosc.n.max(0) as usize) {
                q.read[q.nread as usize] = s.iosc.leaf[i];
                q.nread += 1;
            }
        }
        q
    }
}
unsafe fn limit_ok(
    root: *mut sift_abi::HostPlannerInfo,
    sh: &CPgSortShape,
) -> Result<bool, SiftError> {
    if !sh.has_limit || !sh.limit_opt_count {
        return Ok(false);
    }
    unsafe {
        if !call_eb(|eb| sift_r3_rs_sort_bound_fixed(sh.limit_count, &mut *eb))? {
            return Ok(false);
        }
        if !call_eb(|eb| sift_r3_rs_sort_bound_fixed(sh.limit_offset, &mut *eb))? {
            return Ok(false);
        }
        let mut lim: c_int = 0;
        let ri = call_eb(|eb| pg_plan_rel_info(root.cast(), ptr::null_mut(), &mut *eb))?;
        call_eb(|eb| {
            sift_r3_rs_sort_plan_limit(
                root.cast(),
                ri.parse,
                i64::from(SORT_LIMIT_GUESS),
                &mut lim,
                eb,
            );
        })?;
        Ok(lim > 0)
    }
}
unsafe fn shape_ok_inner(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
    rte: *mut sift_abi::PgNode,
    sh: &mut CPgSortShape,
) -> Result<bool, SiftError> {
    unsafe {
        *sh = sift_pg_ps_shape(root, rel.cast(), rte);
        if !sh.base_ok {
            return Ok(false);
        }
        if !sh.has_pkeys && !sh.has_limit && !sh.has_offset {
            return Ok(true);
        }
        let lim_ok = limit_ok(root, sh)?;
        let ordered = sh.has_pkeys && sh.pkeys_eq_sort && (lim_ok || !sh.has_limit);
        let ulim = !sh.has_pkeys && lim_ok;
        Ok(ordered || ulim)
    }
}
pub unsafe extern "C" fn sift_rs_projsort_shape_ok(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rte: *mut RangeTblEntry,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            let mut sh = CPgSortShape::default();
            *out = shape_ok_inner(root.cast(), rel.cast(), rte.cast(), &mut sh)?;
            Ok(())
        })
    }
}
pub(super) struct SortPlanCtx {
    pub(super) root: *mut sift_abi::HostPlannerInfo,
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) sh: CPgSortShape,
    pub(super) ix: *mut c_void,
    pub(super) ix_oid: u32,
    pub(super) ix_keys: *const c_int,
    pub(super) ix_ncols: c_int,
    pub(super) derived: *mut c_void,
    pub(super) heap: *mut HostRel,
    pub(super) binding: CSiftDerivedBase,
    pub(super) derived_spec: CSiftProjSpec,
    pub(super) kept: Vec<bool>,
    pub(super) owner: *mut c_void,
    pub(super) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(super) cols: CSiftProjColumns,
    pub(super) spec: CSortSpec,
    pub(super) keys: *mut c_void,
    pub(super) read_rows: f64,
    pub(super) base_rows: f64,
}
impl SortPlanCtx {
    pub(super) unsafe fn store_att(&self, attno: i16) -> c_int {
        let (natts, _, _, _) = unsafe { store_fields(self.store) };
        let keys = if self.ix.is_null() {
            &[][..]
        } else {
            unsafe { opt_slice(self.ix_keys, self.ix_ncols.max(0) as usize) }
        };
        sort_plan_store_att(self.ix.is_null(), natts, keys, attno)
    }
    unsafe fn add_order(&mut self, pk: *const c_void) -> Result<bool, SiftError> {
        unsafe {
            let Some(ok) = call_eb(|eb| {
                sift_pg_ps_order_key(self.root.cast(), self.rel.cast(), self.heap, pk, &mut *eb)
            })?
            else {
                return Ok(false);
            };
            let att = self.store_att(ok.att);
            let (_, att_first, headerless, _) = store_fields(self.store);
            let leaf = if att > 0 {
                *att_first.add(att as usize)
            } else {
                -1
            };
            let ord_ok = sift_derived_proj_orderable(ok.ty, ok.coll);
            if leaf < 0 || self.spec.norder as usize == SAGG_P_MAX {
                return Ok(false);
            }
            let col = &*self.cols.col.add(leaf as usize);
            if !col.usable
                || !ord_ok
                || (ok.ty == NUMERICOID && col.kind != SIFT_CELL_INT)
                || (ok.ty == BYTEAOID && !headerless)
                || !ok.opf_ok
            {
                return Ok(false);
            }
            let idx = self.spec.norder as usize;
            self.spec.order_att[idx] = att;
            self.spec.heap_att[idx] = ok.att;
            self.spec.sortop[idx] = ok.sortop;
            self.spec.collid[idx] = ok.coll;
            self.spec.desc[idx] = ok.desc;
            self.spec.notnull[idx] = ok.notnull;
            self.spec.nulls_first[idx] = ok.nulls_first;
            self.spec.norder += 1;
            Ok(ok.sortop != 0)
        }
    }
    unsafe fn compile_on(&mut self) -> Result<bool, SiftError> {
        unsafe {
            let lookup = !self.sh.has_pkeys && !self.sh.has_limit && !self.sh.has_offset;
            let ulim = !lookup && !self.sh.has_pkeys;
            let unbounded = !self.sh.has_limit;
            if lookup && self.sh.rows > SORT_LOOKUP_MAX_ROWS {
                return Ok(false);
            }
            if let Some(p) = call_eb(|eb| pp_f2_store_open_owner(self.owner.cast(), eb))? {
                self.store = p.cast();
            }
            if self.store.is_null() {
                return Ok(false);
            }
            let cols_raw = sift_proj_columns_of_store(self.owner.cast(), self.store.cast());
            self.cols = CSiftProjColumns {
                n: cols_raw.n,
                col: cols_raw.col.cast(),
            };
            let mut lim = -1;
            if !unbounded {
                let ri = call_eb(|eb| pg_plan_rel_info(self.root, ptr::null_mut(), &mut *eb))?;
                call_eb(|eb| {
                    sift_r3_rs_sort_plan_limit(
                        self.root,
                        ri.parse,
                        i64::from(SORT_LIMIT_GUESS),
                        &mut lim,
                        eb,
                    );
                })?;
            }
            let off_expr = if !unbounded && !self.sh.limit_offset.is_null() {
                self.sh.limit_offset
            } else {
                let mut a = sift_pg_base::req!(
                    leaf::primitives::MakeConst;
                    oid1: INT8OID, index0: -1, index1: 8, flag1: true
                );
                pg_try(|eb| a.call(eb))?;
                a.arg0.cast()
            };
            self.spec = sift_pg_base::zero::FromZeros::new_zeroed();
            self.spec.table = self.ix.is_null();
            self.spec.indexoid = if !self.ix.is_null() { self.ix_oid } else { 0 };
            self.spec.limit = lim;
            self.spec.limit_expr = self.sh.limit_count.cast();
            self.spec.offset_expr = off_expr.cast();
            self.keys = ptr::null_mut();
            self.kept.clear();
            let mut picked = false;
            call_eb(|eb| {
                sift_r3_rs_proj_am_pick(
                    self.derived.cast(),
                    ptr::addr_of!(self.binding).cast(),
                    ptr::addr_of!(self.cols).cast(),
                    ptr::addr_of_mut!(self.derived_spec).cast(),
                    self.sh.tuples,
                    &mut self.base_rows,
                    &mut picked,
                    &mut *eb,
                );
            })?;
            if !picked {
                return Ok(false);
            }
            self.kept.resize(self.cols.n.max(0) as usize, false);
            sift_proj_spec_uses(
                ptr::addr_of!(self.derived_spec).cast(),
                ptr::addr_of!(self.cols).cast(),
                self.kept.as_mut_ptr(),
            );
            let dri = call_eb(|eb| pg_rel_info(self.derived.cast(), false, eb))?;
            self.spec.derivedoid = dri.oid;
            if !dri.relname.is_null() {
                let b = CStr::from_ptr(dri.relname).to_bytes();
                let n = b.len().min(SIFT_PROJ_NAME_LEN - 1);
                for i in 0..n {
                    self.spec.proj[i] = b[i] as c_char;
                }
                self.spec.proj[n] = 0;
            }
            let npk = pg_list_len(self.sh.query_pathkeys.cast());
            for i in 0..npk {
                if !self.add_order(pg_list_nth(self.sh.query_pathkeys.cast(), i))? {
                    return Ok(false);
                }
            }
            if !self.compile_quals()? || (ulim && self.keys.is_null()) {
                return Ok(false);
            }
            build_sort_keys(&mut self.spec, self.keys.cast(), ptr::null_mut())?;
            let owner_td = rel_descr(self.owner.cast())?;
            let mut preds = ptr::null_mut();
            let mut pok = false;
            call_eb(|eb| {
                sift_r3_rs_proj_preds_of_keys(
                    self.store,
                    owner_td.cast_mut().cast(),
                    self.spec.key.cast(),
                    self.spec.nkeys,
                    SCAN_KEY_SIZE,
                    &mut preds,
                    sift_host_current_mcxt(),
                    &mut pok,
                    &mut *eb,
                );
            })?;
            if !pok {
                return Ok(false);
            }
            self.spec.ios = self.compile_ios()?;
            if self.spec.ios && self.pick_projection(preds) {
                return Ok(true);
            }
            self.spec.ios = false;
            self.spec.iosc.n = 0;
            Ok(self.pick_projection(preds))
        }
    }
    unsafe fn add_sort_path(&mut self) -> Result<(), SiftError> {
        unsafe {
            let clamp_row = |x: f64| -> f64 { if x <= 1.0 { 1.0 } else { x.round() } };
            let rows = if self.spec.limit < 0 {
                self.sh.rows
            } else {
                clamp_row(f64::from(self.spec.limit).min(self.sh.rows))
            };
            let read = clamp_row(self.read_rows.min(self.sh.tuples));
            let mut fetched = 0.0f64;
            let mut spc_random = 0.0f64;
            if !self.ix.is_null() && read > 0.0 && (!self.spec.ios || self.sh.allvisfrac < 1.0) {
                let mut a = leaf::custom_scan::Min::new(
                    self.root.cast(),
                    self.rel.cast(),
                    self.ix.cast(),
                    read,
                );
                pg_try(|eb| a.call(eb))?;
                fetched = a.cost0;
                spc_random = a.cost1;
            }
            let (startup, total) = sort_plan_path_costs(
                self.ix.is_null(),
                self.spec.ios,
                self.base_rows,
                read,
                self.sh.cpu_op_cost,
                self.sh.cpu_tup_cost,
                TABLE_FETCH_COST_PER_ROW,
                fetched,
                self.sh.allvisfrac,
                spc_random,
            );
            let priv_list = pack_sort_spec(&self.spec, self.keys)?;
            if !self.derived.is_null() && pg_env().arms_noted {
                let dri = call_eb(|eb| pg_rel_info(self.derived.cast(), false, eb))?;
                let cand = new_refusal_cand(dri.oid, dri.am);
                pg_try(|eb| {
                    leaf::preaggregate::agg_arm_candidate_priced(
                        self.rel.cast(),
                        ptr::from_ref(&cand).cast_mut().cast(),
                        total,
                        0.0,
                        eb,
                    )
                })?;
            }
            let mut a = leaf::custom_scan::MakeNode::new(
                self.root.cast(),
                self.rel.cast(),
                priv_list.cast(),
            );
            a.cost0 = rows;
            a.cost1 = startup;
            a.cost2 = total;
            pg_try(|eb| a.call(eb))
        }
    }
}
pub unsafe extern "C" fn sift_rs_projsort_pathlist(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rte: *mut RangeTblEntry,
    has_proj: bool,
) {
    unsafe {
        pg_global::result(|| {
            let mut indexes = ptr::null_mut();
            if has_proj {
                call_eb(|eb| sift_r3_rs_proj_am_indexes(rel.cast(), &mut indexes, &mut *eb))?;
            }
            let mut sh = CPgSortShape::default();
            let s_ok = shape_ok_inner(root.cast(), rel.cast(), rte.cast(), &mut sh)?;
            let u_bnd = s_ok && call_eb(|eb| pp_rel_unique_bound(root.cast(), rel.cast(), eb))?;
            if !s_ok || u_bnd {
                if pg_env().arms_noted {
                    for i in 0..pg_list_len(indexes.cast()) {
                        let (oid, am, _, _, _) = pg_ix_info(pg_list_nth(indexes.cast(), i));
                        let cand = new_refusal_cand(oid, am);
                        let nm = call_eb(|eb| pp_get_rel_name(oid, eb))?;
                        refuse_proj_cand(&cand, AGG_REFUSE_DERIVED_SHAPE, nm.cast(), true);
                    }
                }
                return Ok(());
            }
            if !indexes.is_null() {
                let heap = call_eb(|eb| pp_table_open(sh.rte_relid, NO_LOCK, eb))?;
                if heap.is_null() {
                    return Ok(());
                }
                let mut ctx = SortPlanCtx {
                    root,
                    rel: rel.cast(),
                    sh,
                    ix: ptr::null_mut(),
                    ix_oid: 0,
                    ix_keys: ptr::null(),
                    ix_ncols: 0,
                    derived: ptr::null_mut(),
                    heap: heap.cast(),
                    binding: CSiftDerivedBase::default(),
                    derived_spec: sift_pg_base::zero::FromZeros::new_zeroed(),
                    kept: Vec::new(),
                    owner: ptr::null_mut(),
                    store: ptr::null_mut(),
                    cols: CSiftProjColumns {
                        n: 0,
                        col: ptr::null(),
                    },
                    spec: sift_pg_base::zero::FromZeros::new_zeroed(),
                    keys: ptr::null_mut(),
                    read_rows: 0.0,
                    base_rows: 0.0,
                };
                let mut loop_res: Result<(), SiftError> = Ok(());
                for i in 0..pg_list_len(indexes.cast()) {
                    let (oid, am, _, _, _) = pg_ix_info(pg_list_nth(indexes.cast(), i));
                    let cand = new_refusal_cand(oid, am);
                    match call_eb(|eb| pp_index_open(oid, NO_LOCK, eb)) {
                        Ok(d) => ctx.derived = d.cast(),
                        Err(e) => {
                            loop_res = Err(e);
                            break;
                        }
                    }
                    if ctx.derived.is_null() {
                        break;
                    }
                    let iter_res = (|| -> Result<(), SiftError> {
                        call_eb(|eb| {
                            pp_derived_bind(
                                heap.cast(),
                                ctx.derived.cast(),
                                ptr::addr_of_mut!(ctx.binding).cast(),
                                &mut *eb,
                            );
                        })?;
                        ctx.owner = ctx.binding.rel.cast();
                        ctx.ix = ptr::null_mut();
                        ctx.ix_oid = 0;
                        ctx.ix_keys = ptr::null();
                        ctx.ix_ncols = 0;
                        call_eb(|eb| {
                            sift_r3_rs_proj_am_base_index(
                                rel.cast(),
                                heap.cast(),
                                ctx.owner,
                                &mut ctx.ix,
                                &mut *eb,
                            );
                        })?;
                        if !ctx.ix.is_null() {
                            let (mut keys, mut index) = (ptr::null_mut(), ctx.ix);
                            let (mut first, mut second, mut third, mut count) =
                                (1u32, 0u32, 0u32, 1i32);
                            if leaf::preaggregate::indexkeys(
                                &mut keys,
                                &mut index,
                                &mut first,
                                &mut second,
                                &mut third,
                                &mut count,
                                ptr::null_mut(),
                            ) == SiftStatus::Ok
                            {
                                ctx.ix_oid = first;
                                ctx.ix_keys = keys.cast();
                                ctx.ix_ncols = count;
                            }
                        }
                        let dri = call_eb(|eb| pg_rel_info(ctx.derived.cast(), false, eb))?;
                        if ctx.owner.is_null() {
                            refuse_proj_cand(&cand, AGG_REFUSE_DETACHED, dri.relname, false);
                        } else if ctx.owner != heap.cast() && ctx.ix.is_null() {
                            refuse_proj_cand(&cand, AGG_REFUSE_PREDICATE, dri.relname, false);
                        } else if ctx.compile_on()? {
                            ctx.add_sort_path()?;
                        } else {
                            refuse_proj_cand(&cand, AGG_REFUSE_DERIVED_SHAPE, dri.relname, true);
                        }
                        Ok(())
                    })();
                    let _ = call_eb(|eb| {
                        pp_derived_base_close(
                            ptr::addr_of_mut!(ctx.binding).cast(),
                            heap.cast(),
                            eb,
                        );
                    });
                    let _ = call_eb(|eb| pp_index_close(ctx.derived.cast(), NO_LOCK, eb));
                    if let Err(e) = iter_res {
                        loop_res = Err(e);
                        break;
                    }
                }
                let _ = call_eb(|eb| pp_table_close(heap.cast(), NO_LOCK, eb));
                loop_res?;
            }
            if !sift_agg_proj_sort_offered(rel.cast()) {
                call_eb(|eb| {
                    sift_r3_rs_proj_index_advice(root.cast(), rel.cast(), sh.rte_relid, &mut *eb)
                })?;
            }
            Ok(())
        });
    }
}
