use super::plan_compile::{pack_sort_spec, rel_descr};
pub(super) use crate::consts::SAGG_P_MAX;
pub(crate) use crate::leaf::ops::{
    SiftPgPsOrderKeyArgs, SiftPgPsPlanOpArgs, sift_pg_ps_key_init, sift_pg_ps_order_key,
    sift_pg_ps_pack_ints, sift_pg_ps_plan_op, sift_pg_ps_shape,
};
use crate::preagg::core::abi::{
    AGG_REFUSE_DERIVED_SHAPE, AGG_REFUSE_DETACHED, AGG_REFUSE_PREDICATE, CSiftDerivedBase,
    CSiftRefusalCandidate, NO_LOCK,
};
use crate::preagg::core::host::{
    SiftPgPpCallCArgs, SiftPgPpPlanOpArgs, has_err, pg_alloc_cur, pg_env, pg_ix_info, pg_list_len,
    pg_list_nth, pg_plan_rel_info, pg_rel_info, run_pg_ret, sift_derived_proj_orderable,
    sift_host_current_mcxt, sift_pg_pp_call_c, sift_pg_pp_plan_op, sift_pg_pp_rel_op,
};
use crate::proj::ctx_key::{
    SiftR3RsProjPredsOfKeysArgs, sift_agg_proj_query_pred, sift_r3_rs_proj_preds_of_keys,
};
use crate::proj::sort_ios::{
    CSortIosCols, sift_r3_rs_sort_bound_fixed, sift_r3_rs_sort_plan_limit,
};
use crate::source::store_ops_prefetch::sift_agg_proj_sort_offered;
use crate::source::store_schema::{
    SiftR3RsProjAmPickArgs, sift_r3_rs_proj_am_base_index, sift_r3_rs_proj_am_indexes,
    sift_r3_rs_proj_am_pick, sift_r3_rs_proj_index_advice,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::handles::RangeTblEntry;
use sift_abi::pg::{BYTEAOID, NUMERICOID};
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_agg::scan::plan::{SortPlanPathCostsArgs, sort_plan_path_costs, sort_plan_store_att};
use sift_pg_agg_exec::f2_proj::{
    CSiftAggProjQuery, CSiftProjColumns, CSiftProjKey, CSiftProjPred, CSiftProjSpec, SIFT_CELL_INT,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_scope::preagg::proj_build::sift_proj_columns_of_store;
use sift_pg_f2_storage::storage::derived::core::sift_proj_spec_uses;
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
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct CPgSortShape {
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
    err: &mut SiftErrBuf,
) {
    unsafe {
        sift_pg_pp_plan_op(
            4,
            ptr::null_mut(),
            core::ptr::without_provenance_mut(1usize),
            ptr::from_ref(cand).cast_mut().cast(),
            core::ptr::with_exposed_provenance_mut(why as usize),
            relname.cast_mut().cast(),
            SiftPgPpPlanOpArgs {
                d0: if is_shape { 1.0 } else { 0.0 },
                d1: 0.0,
                err: err,
            },
        );
    }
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
    err: *mut SiftErrBuf,
) {
    unsafe {
        let n = pg_list_len(keys.cast());
        s.key = pg_alloc_cur((n.max(1) as usize) * SCAN_KEY_SIZE, false).cast();
        s.nkeys = 0;
        s.null_arg = false;
        for i in 0..n {
            let k = pg_list_nth(keys.cast(), i);
            sift_pg_ps_key_init(
                k,
                econtext,
                (s.key.byte_add((s.nkeys as usize) * SCAN_KEY_SIZE)).cast(),
                &mut s.null_arg,
                &mut *err,
            );
            return_on_error!(err);
            s.nkeys += 1;
        }
    }
}
pub(super) unsafe fn build_sort_query(
    s: &CSortSpec,
    store: *const sift_pg_table::types::CSiftF2Store,
    preds: *const CSiftProjPred,
) -> CSiftAggProjQuery {
    unsafe {
        let (_, att_first, _, _) = store_fields(store);
        let mut q: CSiftAggProjQuery = core::mem::zeroed();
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
    err: *mut SiftErrBuf,
) -> bool {
    if !sh.has_limit || !sh.limit_opt_count {
        return false;
    }
    unsafe {
        let (mut f1, mut f2) = (false, false);
        sift_r3_rs_sort_bound_fixed(sh.limit_count, &mut f1, &mut *err);
        if has_err(err) || !f1 {
            return false;
        }
        sift_r3_rs_sort_bound_fixed(sh.limit_offset, &mut f2, &mut *err);
        if has_err(err) || !f2 {
            return false;
        }
        let mut lim: c_int = 0;
        let ri = pg_plan_rel_info(root.cast(), ptr::null_mut(), &mut *err);
        return_on_error!(err, false);
        sift_r3_rs_sort_plan_limit(
            root.cast(),
            ri.parse,
            i64::from(SORT_LIMIT_GUESS),
            &mut lim,
            err,
        );
        !has_err(err) && lim > 0
    }
}
unsafe fn shape_ok_inner(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
    rte: *mut sift_abi::PgNode,
    sh: &mut CPgSortShape,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        sift_pg_ps_shape(root, rel.cast(), rte, sh);
        if !sh.base_ok {
            return false;
        }
        if !sh.has_pkeys && !sh.has_limit && !sh.has_offset {
            return true;
        }
        let lim_ok = limit_ok(root, sh, err);
        return_on_error!(err, false);
        let ordered = sh.has_pkeys && sh.pkeys_eq_sort && (lim_ok || !sh.has_limit);
        let ulim = !sh.has_pkeys && lim_ok;
        ordered || ulim
    }
}
pub unsafe extern "C" fn sift_rs_projsort_shape_ok(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rte: *mut RangeTblEntry,
) -> bool {
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |err| {
            let mut sh: CPgSortShape = core::mem::zeroed();
            shape_ok_inner(root.cast(), rel.cast(), rte.cast(), &mut sh, err)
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
    unsafe fn add_order(&mut self, pk: *const c_void, err: *mut SiftErrBuf) -> bool {
        unsafe {
            let mut ha: i16 = 0;
            let mut ty: u32 = 0;
            let mut coll: u32 = 0;
            let mut sop: u32 = 0;
            let mut desc = false;
            let mut nf = false;
            let mut nn = false;
            let mut opf_ok = false;
            if !sift_pg_ps_order_key(SiftPgPsOrderKeyArgs {
                root: self.root.cast(),
                rel: self.rel.cast(),
                heap: self.heap,
                pk,
                att_out: &mut ha,
                type_out: &mut ty,
                coll_out: &mut coll,
                sortop_out: &mut sop,
                desc_out: &mut desc,
                nf_out: &mut nf,
                nn_out: &mut nn,
                opf_ok_out: &mut opf_ok,
                err: &mut *err,
            }) || has_err(err)
            {
                return false;
            }
            let att = self.store_att(ha);
            let (_, att_first, headerless, _) = store_fields(self.store);
            let leaf = if att > 0 {
                *att_first.add(att as usize)
            } else {
                -1
            };
            let ord_ok = sift_derived_proj_orderable(ty, coll);
            if leaf < 0 || self.spec.norder as usize == SAGG_P_MAX {
                return false;
            }
            let col = &*self.cols.col.add(leaf as usize);
            if !col.usable
                || !ord_ok
                || (ty == NUMERICOID && col.kind != SIFT_CELL_INT)
                || (ty == BYTEAOID && !headerless)
                || !opf_ok
            {
                return false;
            }
            let idx = self.spec.norder as usize;
            self.spec.order_att[idx] = att;
            self.spec.heap_att[idx] = ha;
            self.spec.sortop[idx] = sop;
            self.spec.collid[idx] = coll;
            self.spec.desc[idx] = desc;
            self.spec.notnull[idx] = nn;
            self.spec.nulls_first[idx] = nf;
            self.spec.norder += 1;
            sop != 0
        }
    }
    unsafe fn compile_on(&mut self, err: *mut SiftErrBuf) -> bool {
        unsafe {
            let lookup = !self.sh.has_pkeys && !self.sh.has_limit && !self.sh.has_offset;
            let ulim = !lookup && !self.sh.has_pkeys;
            let unbounded = !self.sh.has_limit;
            if lookup && self.sh.rows > SORT_LOOKUP_MAX_ROWS {
                return false;
            }
            sift_pg_pp_call_c(
                15,
                self.owner,
                ptr::addr_of_mut!(self.store).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                SiftPgPpCallCArgs { u1: 0, err },
            );
            if has_err(err) || self.store.is_null() {
                return false;
            }
            let cols_raw = sift_proj_columns_of_store(self.owner.cast(), self.store.cast());
            self.cols = CSiftProjColumns {
                n: cols_raw.n,
                col: cols_raw.col.cast(),
            };
            let mut lim = -1;
            if !unbounded {
                let ri = pg_plan_rel_info(self.root, ptr::null_mut(), &mut *err);
                return_on_error!(err, false);
                sift_r3_rs_sort_plan_limit(
                    self.root,
                    ri.parse,
                    i64::from(SORT_LIMIT_GUESS),
                    &mut lim,
                    err,
                );
                return_on_error!(err, false);
            }
            let off_expr = if !unbounded && !self.sh.limit_offset.is_null() {
                self.sh.limit_offset
            } else {
                let mut zc: *mut c_void = ptr::null_mut();
                sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
                    op: 3,
                    a0: ptr::null_mut(),
                    b0: ptr::null_mut(),
                    c0: ptr::addr_of_mut!(zc).cast(),
                    d0: ptr::null_mut(),
                    f0: ptr::null_mut(),
                    f1: ptr::null_mut(),
                    err: &mut *err,
                });
                return_on_error!(err, false);
                zc
            };
            self.spec = core::mem::zeroed();
            self.spec.table = self.ix.is_null();
            self.spec.indexoid = if !self.ix.is_null() { self.ix_oid } else { 0 };
            self.spec.limit = lim;
            self.spec.limit_expr = self.sh.limit_count.cast();
            self.spec.offset_expr = off_expr.cast();
            self.keys = ptr::null_mut();
            self.kept.clear();
            let mut picked = false;
            sift_r3_rs_proj_am_pick(SiftR3RsProjAmPickArgs {
                index: self.derived.cast(),
                base: ptr::addr_of!(self.binding).cast(),
                cols: ptr::addr_of!(self.cols).cast(),
                spec: ptr::addr_of_mut!(self.derived_spec).cast(),
                all: self.sh.tuples,
                rest: &mut self.base_rows,
                out: &mut picked,
                err: &mut *err,
            });
            if has_err(err) || !picked {
                return false;
            }
            self.kept.resize(self.cols.n.max(0) as usize, false);
            sift_proj_spec_uses(
                ptr::addr_of!(self.derived_spec).cast(),
                ptr::addr_of!(self.cols).cast(),
                self.kept.as_mut_ptr(),
            );
            let dri = pg_rel_info(self.derived.cast(), false, err);
            return_on_error!(err, false);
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
                if !self.add_order(pg_list_nth(self.sh.query_pathkeys.cast(), i), err)
                    || has_err(err)
                {
                    return false;
                }
            }
            if !self.compile_quals(err) || has_err(err) || (ulim && self.keys.is_null()) {
                return false;
            }
            build_sort_keys(&mut self.spec, self.keys.cast(), ptr::null_mut(), err);
            return_on_error!(err, false);
            let owner_td = rel_descr(self.owner.cast(), &mut *err);
            return_on_error!(err, false);
            let mut preds = ptr::null_mut();
            let mut pok = false;
            sift_r3_rs_proj_preds_of_keys(SiftR3RsProjPredsOfKeysArgs {
                store: self.store,
                td: owner_td.cast_mut().cast(),
                keys: self.spec.key.cast(),
                nkeys: self.spec.nkeys,
                sk_stride: SCAN_KEY_SIZE,
                out: &mut preds,
                cx: sift_host_current_mcxt(),
                ret_out: &mut pok,
                err: &mut *err,
            });
            if has_err(err) || !pok {
                return false;
            }
            self.spec.ios = self.compile_ios(err);
            return_on_error!(err, false);
            if self.spec.ios && self.pick_projection(preds) {
                return true;
            }
            self.spec.ios = false;
            self.spec.iosc.n = 0;
            self.pick_projection(preds)
        }
    }
    unsafe fn add_sort_path(&mut self, err: *mut SiftErrBuf) {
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
                fetched = read;
                sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
                    op: 4,
                    a0: self.root.cast(),
                    b0: self.rel.cast(),
                    c0: self.ix,
                    d0: ptr::null_mut(),
                    f0: &mut fetched,
                    f1: &mut spc_random,
                    err: &mut *err,
                });
                return_on_error!(err);
            }
            let (startup, total) = sort_plan_path_costs(SortPlanPathCostsArgs {
                is_table: self.ix.is_null(),
                is_ios: self.spec.ios,
                base_rows: self.base_rows,
                read_rows: read,
                cpu_operator_cost: self.sh.cpu_op_cost,
                cpu_tuple_cost: self.sh.cpu_tup_cost,
                table_fetch_cost_per_row: TABLE_FETCH_COST_PER_ROW,
                index_fetched_pages: fetched,
                allvisfrac: self.sh.allvisfrac,
                spc_random,
            });
            let priv_list = pack_sort_spec(&self.spec, self.keys, &mut *err);
            return_on_error!(err);
            if !self.derived.is_null() && pg_env().arms_noted {
                let dri = pg_rel_info(self.derived.cast(), false, err);
                if !has_err(err) {
                    let cand = new_refusal_cand(dri.oid, dri.am);
                    sift_pg_pp_plan_op(
                        3,
                        ptr::null_mut(),
                        self.rel,
                        ptr::from_ref(&cand).cast_mut().cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        SiftPgPpPlanOpArgs {
                            d0: total,
                            d1: 0.0,
                            err,
                        },
                    );
                }
            }
            return_on_error!(err);
            let mut costs = [rows, startup, total];
            sift_pg_ps_plan_op(SiftPgPsPlanOpArgs {
                op: 5,
                a0: self.root.cast(),
                b0: self.rel.cast(),
                c0: priv_list,
                d0: costs.as_mut_ptr().cast(),
                f0: ptr::null_mut(),
                f1: ptr::null_mut(),
                err: &mut *err,
            });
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
        run_pg_ret(ptr::null_mut(), (), |err| {
            let mut indexes = ptr::null_mut();
            if has_proj {
                sift_r3_rs_proj_am_indexes(rel.cast(), &mut indexes, err);
                return_on_error!(err);
            }
            let mut sh: CPgSortShape = core::mem::zeroed();
            let s_ok = shape_ok_inner(root.cast(), rel.cast(), rte.cast(), &mut sh, err);
            return_on_error!(err);
            let u_bnd = s_ok
                && sift_pg_pp_call_c(
                    52,
                    root.cast(),
                    rel.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    SiftPgPpCallCArgs { u1: 0, err },
                );
            return_on_error!(err);
            if !s_ok || u_bnd {
                if pg_env().arms_noted {
                    for i in 0..pg_list_len(indexes.cast()) {
                        let (oid, am, _, _, _) = pg_ix_info(pg_list_nth(indexes.cast(), i));
                        let cand = new_refusal_cand(oid, am);
                        let nm = sift_pg_pp_rel_op(
                            6,
                            oid,
                            ptr::null_mut(),
                            0,
                            ptr::null(),
                            ptr::null(),
                            err,
                        );
                        if !has_err(err) {
                            refuse_proj_cand(&cand, AGG_REFUSE_DERIVED_SHAPE, nm.cast(), true, err);
                        }
                    }
                }
                return;
            }
            if !indexes.is_null() {
                let heap = sift_pg_pp_rel_op(
                    0,
                    sh.rte_relid,
                    ptr::null_mut(),
                    NO_LOCK,
                    ptr::null(),
                    ptr::null(),
                    err,
                );
                if has_err(err) || heap.is_null() {
                    return;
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
                    derived_spec: core::mem::zeroed(),
                    kept: Vec::new(),
                    owner: ptr::null_mut(),
                    store: ptr::null_mut(),
                    cols: CSiftProjColumns {
                        n: 0,
                        col: ptr::null(),
                    },
                    spec: core::mem::zeroed(),
                    keys: ptr::null_mut(),
                    read_rows: 0.0,
                    base_rows: 0.0,
                };
                for i in 0..pg_list_len(indexes.cast()) {
                    if has_err(err) {
                        break;
                    }
                    let (oid, am, _, _, _) = pg_ix_info(pg_list_nth(indexes.cast(), i));
                    let cand = new_refusal_cand(oid, am);
                    ctx.derived = sift_pg_pp_rel_op(
                        1,
                        oid,
                        ptr::null_mut(),
                        NO_LOCK,
                        ptr::null(),
                        ptr::null(),
                        err,
                    );
                    if has_err(err) || ctx.derived.is_null() {
                        break;
                    }
                    sift_pg_pp_call_c(
                        53,
                        heap,
                        ctx.derived,
                        ptr::addr_of_mut!(ctx.binding).cast(),
                        ptr::null_mut(),
                        0,
                        SiftPgPpCallCArgs { u1: 0, err },
                    );
                    ctx.owner = ctx.binding.rel.cast();
                    ctx.ix = ptr::null_mut();
                    ctx.ix_oid = 0;
                    ctx.ix_keys = ptr::null();
                    ctx.ix_ncols = 0;
                    if !has_err(err) {
                        sift_r3_rs_proj_am_base_index(
                            rel.cast(),
                            heap.cast(),
                            ctx.owner,
                            &mut ctx.ix,
                            err,
                        );
                    }
                    if !has_err(err) && !ctx.ix.is_null() {
                        let mut u = [0u32; 3];
                        let mut extra = [0usize; 2];
                        sift_pg_pp_plan_op(
                            1,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ctx.ix.cast(),
                            u.as_mut_ptr().cast(),
                            extra.as_mut_ptr().cast(),
                            SiftPgPpPlanOpArgs {
                                d0: 0.0,
                                d1: 0.0,
                                err: ptr::null_mut(),
                            },
                        );
                        ctx.ix_oid = u[0];
                        ctx.ix_keys = extra[0] as *const c_int;
                        ctx.ix_ncols = extra[1] as c_int;
                    }
                    let dri = pg_rel_info(ctx.derived.cast(), false, err);
                    if !has_err(err) {
                        if ctx.owner.is_null() {
                            refuse_proj_cand(&cand, AGG_REFUSE_DETACHED, dri.relname, false, err);
                        } else if ctx.owner != heap && ctx.ix.is_null() {
                            refuse_proj_cand(&cand, AGG_REFUSE_PREDICATE, dri.relname, false, err);
                        } else if ctx.compile_on(err) && !has_err(err) {
                            ctx.add_sort_path(err);
                        } else if !has_err(err) {
                            refuse_proj_cand(
                                &cand,
                                AGG_REFUSE_DERIVED_SHAPE,
                                dri.relname,
                                true,
                                err,
                            );
                        }
                    }
                    let mut ce = SiftErrBuf::default();
                    sift_pg_pp_call_c(
                        54,
                        ptr::addr_of_mut!(ctx.binding).cast(),
                        heap,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        SiftPgPpCallCArgs {
                            u1: 0,
                            err: &mut ce,
                        },
                    );
                    sift_pg_pp_rel_op(
                        3,
                        0,
                        ctx.derived.cast(),
                        100 + NO_LOCK,
                        ptr::null(),
                        ptr::null(),
                        &mut ce,
                    );
                }
                let mut ce = SiftErrBuf::default();
                sift_pg_pp_rel_op(
                    3,
                    0,
                    heap.cast(),
                    NO_LOCK,
                    ptr::null(),
                    ptr::null(),
                    &mut ce,
                );
            }
            if !has_err(err) && !sift_agg_proj_sort_offered(rel.cast()) {
                sift_r3_rs_proj_index_advice(root.cast(), rel.cast(), sh.rte_relid, err);
            }
        });
    }
}
