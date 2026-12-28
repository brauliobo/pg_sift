use super::*;
use crate::plan::cte::scan;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::read;
use crate::plan::host::{invoke, pg};
use core::ffi::c_void;
#[derive(Default)]
pub(crate) struct WalkFlags {
    pub(crate) fences: i64,
    pub(crate) skipped: i64,
    pub(crate) hits: i64,
    pub(crate) walk: *mut c_void,
    pub(crate) flags: u64,
}
impl WalkFlags {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let uc = fd_get(a.walk, FD_CTEWALK_UNION_COLLAPSED);
        let sa = fd_get(a.walk, FD_CTEWALK_SERIAL_APPEND_NEEDED);
        let fj = fd_get(a.walk, FD_CTEWALK_FULL_JOIN_ORDER_NEEDED);
        let ueb = fd_get(a.walk, FD_CTEWALK_UNION_EXACT_BOUNDED);
        let urr = fd_ptr(a.walk, FD_CTEWALK_UNION_RAISING_RELS);
        let ma = fd_get(a.walk, FD_CTEWALK_MATERIALIZED_AGG);
        let sd = fd_get(a.walk, FD_CTEWALK_SCOPE_DIMENSIONS);
        let pd = fd_get(a.walk, FD_CTEWALK_PLAIN_DIMENSION);
        let ml = fd_get(a.walk, FD_CTEWALK_MATERIALIZED_LATERAL);
        let fn_ = fd_get(a.walk, FD_CTEWALK_FOUND);
        let sk = fd_get(a.walk, FD_CTEWALK_SCOPE_KEYS);
        let hs = fd_get(a.walk, FD_CTEWALK_HOISTED);
        let fl = uc
            | (sa << 1)
            | (fj << 2)
            | (u64::from(ueb != 0 && urr.is_null()) << 3)
            | (ma << 4)
            | (u64::from(urr.is_null()) << 5)
            | (sd << 6)
            | (pd << 7)
            | (ml << 8);
        *a = Self {
            flags: fl,
            fences: fn_ as i64,
            skipped: sk as i64,
            hits: hs as i64,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct DeferredHit {
    pub(crate) count: i64,
    pub(crate) query: *mut c_void,
}
impl DeferredHit {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let h = invoke::ptr_ptr_int(
            sift_cte_hit_deferred_fences as *mut c_void,
            a.query,
            a.count as u64,
        )?;
        *a = Self {
            query: h,
            count: if h.is_null() {
                0
            } else {
                crate::plan::host::client::bitmap(h.cast()).count() as i64
            },
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct DeferredWrap {
    pub(crate) query: *mut c_void,
    pub(crate) walk: *mut c_void,
    pub(crate) predicates: *mut c_void,
    pub(crate) flags: u64,
}
impl DeferredWrap {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut pq = a.predicates;
        invoke::void_ptr_ptr(
            sift_cte_wrap_deferred_fences as *mut c_void,
            a.query,
            a.walk,
        )?;
        if a.flags != 0 {
            invoke::void_ptr_ptr(sift_cte_tag_deferred_fences as *mut c_void, a.query, a.walk)?;
            pq = pg::ast_copy(a.predicates)?;
            invoke::void_ptr(sift_cte_restore_deferred_fences as *mut c_void, a.query)?;
        }
        let _ = pg::bms_free(a.walk)?;
        a.query = pq;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct DeferredFences {
    pub(crate) query: *mut c_void,
    pub(crate) walk: *mut c_void,
}
impl DeferredFences {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let w = a.walk;
        let df = fd_ptr(w, FD_CTEWALK_DEFERRED_FENCE_RTES);
        let fn_ =
            invoke::ptr_ptr_ptr(sift_cte_collect_deferred_fences as *mut c_void, a.query, df)?;
        let _ = pg::free_list(df)?;
        fd_set_ptr(
            w,
            FD_CTEWALK_DEFERRED_FENCE_RTES,
            core::ptr::null_mut::<c_void>(),
        );
        let q = if !fn_.is_null() {
            invoke::void_ptr_ptr(
                sift_cte_tag_deferred_fences as *mut c_void,
                fn_,
                core::ptr::null_mut(),
            )?;
            let cp = pg::ast_copy(a.query)?;
            invoke::void_ptr(sift_cte_restore_deferred_fences as *mut c_void, fn_)?;
            cp
        } else {
            a.query
        };
        *a = Self {
            query: q,
            walk: fn_,
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct JoinOrder {
    pub(crate) root: *mut c_void,
    pub(crate) left: *mut c_void,
    pub(crate) right: *mut c_void,
    pub(crate) equal: u64,
}
impl JoinOrder {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let compare = sift_cte_same_join_order as *mut c_void;
        let origins = fd_ptr(a.right, FD_CTEWALK_JOIN_ORIGINS);
        a.equal = invoke::bool_ptr_ptr_ptr(compare, a.root, a.left, origins)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct JoinShape {
    pub(crate) root: *mut c_void,
    pub(crate) left: *mut c_void,
    pub(crate) right: *mut c_void,
    pub(crate) equal: u64,
}
impl JoinShape {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let compare = sift_cte_swapped_join_order as *mut c_void;
        let origins = fd_ptr(a.right, FD_CTEWALK_JOIN_ORIGINS);
        a.equal = invoke::bool_ptr_ptr_ptr(compare, a.root, a.left, origins)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct UnionSafe {
    pub(crate) query: *mut c_void,
    pub(crate) walk: *mut c_void,
    pub(crate) safe: u64,
    pub(crate) flags: u64,
}
impl UnionSafe {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let w = a.walk;
        a.safe = invoke::bool_ptr_ptr_bool(
            sift_agg_union_scans_safe as *mut c_void,
            a.query,
            fd_ptr(w, FD_CTEWALK_UNION_RAISING_RELS),
            u64::from(a.flags != 0),
        )?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct TagInputs {
    pub(crate) query: *mut c_void,
    pub(crate) walk: *mut c_void,
}
impl TagInputs {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let w = a.walk;
        invoke::void_ptr_ptr(
            sift_cte_tag_join_inputs as *mut c_void,
            a.query,
            fd_ptr(w, FD_CTEWALK_JOIN_ORIGINS),
        )?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ReaderContext {
    pub(crate) parent: *mut sift_abi::HostMemCtx,
    pub(crate) name: *mut c_void,
}
impl ReaderContext {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        a.parent = pg::create_context(a.parent.cast(), a.name)?.cast();
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct PrepareFilters {
    pub(crate) query: *mut c_void,
    pub(crate) walk: *mut c_void,
}
impl PrepareFilters {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let w = a.walk;
        let km = invoke::ptr_ptr_bool(sift_cte_prepare_filters as *mut c_void, a.query, 1)?;
        fd_set_ptr(w, FD_CTEWALK_KEEP_MATERIALIZED, km);
        let uc = invoke::bool_ptr_ptr_ptr(
            sift_agg_union_cte_collapse as *mut c_void,
            a.query,
            fd_addr(w, FD_CTEWALK_UNION_RAISING_RELS),
            fd_addr(w, FD_CTEWALK_UNION_EXACT_BOUNDED),
        )?;
        fd_set(w, FD_CTEWALK_UNION_COLLAPSED, uc);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ValuesRows {
    pub(crate) root: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) values: *mut c_void,
    pub(crate) resolved: u64,
}
impl ValuesRows {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let outer = crate::plan::host::client::ptr_list_slice(a.values.cast());
        let vl = crate::plan::cte::engines::run_resolve_rte_values_rows_rs(
            a.root, a.relation, outer, 0,
        )? as usize as *mut c_void;
        a.resolved = u64::from(!vl.is_null());
        a.root = vl;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ValuesRelation {
    pub(crate) index: i64,
    pub(crate) copy: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) values: *mut c_void,
}
impl ValuesRelation {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [cp, rt, vl] = [a.copy, a.relation, a.values];
        let vr = pg::make_or_copy(2, core::ptr::null_mut())?;
        let ct = fd_ptr(rt, FD_RANGETBLENTRY_COLTYPES);
        let ctm = fd_ptr(rt, FD_RANGETBLENTRY_COLTYPMODS);
        let cco = fd_ptr(rt, FD_RANGETBLENTRY_COLCOLLATIONS);
        let al = fd_ptr(rt, FD_RANGETBLENTRY_ALIAS);
        let er = fd_ptr(rt, FD_RANGETBLENTRY_EREF);
        let ifc = fd_get(rt, FD_RANGETBLENTRY_INFROMCL);
        let cpy = |v: *mut c_void| -> Result<*mut c_void, SiftError> { Ok(pg::ast_copy(v)?) };
        fd_set(vr, FD_RANGETBLENTRY_RTEKIND, 5);
        fd_set_ptr(vr, FD_RANGETBLENTRY_VALUES_LISTS, vl);
        fd_set_ptr(vr, FD_RANGETBLENTRY_COLTYPES, cpy(ct)?);
        fd_set_ptr(vr, FD_RANGETBLENTRY_COLTYPMODS, cpy(ctm)?);
        fd_set_ptr(vr, FD_RANGETBLENTRY_COLCOLLATIONS, cpy(cco)?);
        fd_set_ptr(vr, FD_RANGETBLENTRY_ALIAS, cpy(al)?);
        fd_set_ptr(vr, FD_RANGETBLENTRY_EREF, cpy(er)?);
        fd_set(vr, FD_RANGETBLENTRY_INFROMCL, ifc);
        crate::plan::host::client::list_replace(
            read::query_rtable(cp).cast::<c_void>().cast(),
            a.index,
            vr,
        );
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct CopyValues {
    pub(crate) cursor_options: i64,
    pub(crate) query: *mut c_void,
    pub(crate) query_string: *mut c_void,
    pub(crate) params: *mut c_void,
    pub(crate) context: *mut c_void,
    pub(crate) plan: *mut c_void,
    pub(crate) alternative: *mut c_void,
    pub(crate) stats: *mut c_void,
    pub(crate) extra: *mut c_void,
    pub(crate) explain_state: *mut c_void,
}
impl CopyValues {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ap = SiftApArgs::default();
        ap.p[..8].copy_from_slice(&[
            a.query,
            a.query_string,
            a.params,
            a.context,
            a.plan,
            a.alternative,
            a.stats,
            a.extra,
        ]);
        ap.i[0] = a.cursor_options;
        a.query = op_d(3, 3, ap)?.p[0];
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct CompetingIndex {
    pub(crate) root: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) found: u64,
}
impl CompetingIndex {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        a.found = invoke::bool_ptr_ptr(
            sift_cte_fact_has_competing_index as *mut c_void,
            a.root,
            a.relation,
        )?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct LocalWalk {
    pub(crate) query: *mut c_void,
    pub(crate) walk: *mut c_void,
    pub(crate) filters: *mut c_void,
}
impl LocalWalk {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let lw = pg::alloc_zero(struct_size(SZ_CTEWALK))?;
        let km = invoke::ptr_ptr_bool(sift_cte_prepare_filters as *mut c_void, a.query, 1)?;
        fd_set_ptr(lw, FD_CTEWALK_MEMO, a.walk);
        fd_set_ptr(lw, FD_CTEWALK_JOIN_ORIGINS, a.filters);
        fd_set(lw, FD_CTEWALK_SHARE_LATERAL, 1);
        fd_set_ptr(lw, FD_CTEWALK_KEEP_MATERIALIZED, km);
        a.query = lw;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct StoreCost {
    pub(crate) cost: f64,
    pub(crate) query: *mut c_void,
    pub(crate) plan: *mut c_void,
}
impl StoreCost {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let w = a.plan;
        a.cost = f64::from_bits(invoke::f64_ptr_ptr(
            sift_cte_tuplestore_cost as *mut c_void,
            a.query,
            fd_ptr(w, FD_CTEWALK_SHARED_LATERAL_NAMES),
        )?);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct UnionBudget {
    pub(crate) count: i64,
    pub(crate) query: *mut c_void,
    pub(crate) allowed: u64,
}
impl UnionBudget {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ma: c_int = 0;
        a.allowed = invoke::bool_ptr_ptr(
            sift_agg_union_buckets_rewrite as *mut c_void,
            a.query,
            (&raw mut ma).cast(),
        )?;
        a.count = i64::from(ma);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct RowMarks {
    pub(crate) query: *mut c_void,
    pub(crate) present: u64,
}
impl RowMarks {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        a.present = u64::from(fd_get(a.query, FD_QUERY_ROWMARKS) != 0);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct PrepareProof {
    pub(crate) owner: *mut c_void,
    pub(crate) cte: *mut c_void,
    pub(crate) walk: *mut c_void,
    pub(crate) valid: u64,
    pub(crate) flags: u64,
}
impl PrepareProof {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ap = SiftApArgs::default();
        let [ow, cte, wk] = [a.owner, a.cte, a.walk];
        ap.p[0] = ow;
        ap.p[1] = cte;
        ap.p[2] = wk;
        if op_d(3, 4, ap)?.u[0] == 0
            || crate::plan::host::client::contains_ptr(
                field_pointer(wk, FD_CTEWALK_KEEP_MATERIALIZED).cast(),
                cte,
            ) != 0
        {
            a.valid = 0;
            return Ok(());
        }
        let oc = scan::enter_proof_cx_rs(wk)?;
        let top = fd_ptr(wk, FD_CTEWALK_TOP);
        let sq = fd_ptr(wk, FD_CTEWALK_SAFE_QUERIES);
        let fc = fd_ptr(wk, FD_CTEWALK_FOLDED_CACHE);
        let kd = u64::from(sift_plan_ir::cte::scope_driver::run_cte_quiet_dimension(
            &mut crate::plan::bridge::pg_ast::PgCteHost,
            crate::plan::bridge::pg_ast::from_ptr(cte),
            crate::plan::bridge::pg_ast::from_ptr(top),
            crate::plan::bridge::pg_ast::from_ptr(ow),
            crate::plan::bridge::pg_ast::from_ptr(sq),
            crate::plan::bridge::pg_ast::from_ptr(fc),
        )?);
        let _ = pg::switch(oc);
        if kd == 0 {
            a.valid = 0;
            return Ok(());
        }
        fd_set(wk, FD_CTEWALK_SCOPE_DIMENSIONS, 1);
        if a.flags != 0 {
            if kd == 1 {
                fd_set(wk, FD_CTEWALK_PLAIN_DIMENSION, 1);
            }
            fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 2);
            fd_set(
                wk,
                FD_CTEWALK_FOUND,
                (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64,
            );
        }
        a.valid = 1;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct EndProof {
    pub(crate) owner: *mut c_void,
    pub(crate) walk: *mut c_void,
    pub(crate) flags: u64,
}
impl EndProof {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let w = a.walk;
        let mut ap = SiftApArgs::default();
        let pcx = fd_ptr(w, FD_CTEWALK_PROOF_CX);
        let mm = fd_ptr(w, FD_CTEWALK_MEMO);
        let km = fd_ptr(w, FD_CTEWALK_KEEP_MATERIALIZED);
        let hr = fd_ptr(w, FD_CTEWALK_HOIST_READS);
        let fr = fd_ptr(w, FD_CTEWALK_FENCE_RTES);
        if !pcx.is_null() {
            let _ = pg::delete_context(pcx)?;
        }
        fd_set_ptr(w, FD_CTEWALK_PROOF_CX, core::ptr::null_mut::<c_void>());
        fd_set_ptr(w, FD_CTEWALK_FOLDED_CACHE, core::ptr::null_mut::<c_void>());
        fd_set_ptr(
            w,
            FD_CTEWALK_KEEP_MATERIALIZED,
            core::ptr::null_mut::<c_void>(),
        );
        let wq = fd_ptr(mm, FD_SCANMEMO_WITH_QUERIES);
        let _ = pg::free_list(wq)?;
        fd_set_ptr(
            mm,
            FD_SCANMEMO_WITH_QUERIES,
            core::ptr::null_mut::<c_void>(),
        );
        let _ = pg::free_list(km)?;
        if a.flags == 0 {
            let mut h: c_int = fd_get(w, FD_CTEWALK_HOISTED) as i32;
            for i in 0..list_length(hr.cast()) as i64 {
                let rd = list_node(hr.cast(), i).cast();
                let ow = fd_ptr(rd, FD_CTEREAD_KEY_OWNER);
                let cte = fd_ptr(rd, FD_CTEREAD_KEY_CTE);
                let deps = fd_ptr(rd, FD_CTEREAD_DEPS);
                invoke::void_ptr_ptr_ptr_ptr_ptr(
                    sift_cte_hoist_in_body_and_deps as *mut c_void,
                    a.owner,
                    ow,
                    cte,
                    deps,
                    (&raw mut h).cast(),
                )?;
            }
            fd_set(w, FD_CTEWALK_HOISTED, h as i64 as u64);
            let _ = pg::free_list(hr)?;
            fd_set_ptr(w, FD_CTEWALK_HOIST_READS, core::ptr::null_mut::<c_void>());
            for i in 0..list_length(fr.cast()) as i64 {
                invoke::void_ptr(
                    sift_cte_wrap_rte_offset_zero as *mut c_void,
                    list_ptr(fr.cast(), i).cast(),
                )?;
            }
            let _ = pg::free_list(fr)?;
            fd_set_ptr(w, FD_CTEWALK_FENCE_RTES, core::ptr::null_mut::<c_void>());
        }
        ap.p[0] = w;
        let _ = op_d(3, 5, ap)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct NewWalk {
    pub(crate) walk: *mut c_void,
}
impl NewWalk {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let aw = pg::alloc_zero(struct_size(SZ_CTEWALK))?;
        fd_set_ptr(aw, FD_CTEWALK_MEMO, fd_ptr(a.walk, FD_CTEWALK_MEMO));
        a.walk = aw;
        Ok(())
    }
}
pub fn plan_readers(
    params: crate::plan::pb::cte::PlannerParams,
    query: *mut c_void,
    walk: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if fd_get(walk, FD_CTEWALK_FULL_JOIN_ORDER_NEEDED) != 0 {
        invoke::void_ptr_ptr(
            sift_cte_tag_join_inputs as *mut c_void,
            query,
            fd_ptr(walk, FD_CTEWALK_JOIN_ORIGINS),
        )?;
    }
    sift_plan_ir::cte::scan_driver::run_move_readers(
        &mut crate::plan::bridge::pg_ast::PgCteHost,
        crate::plan::bridge::pg_ast::from_ptr(query),
    )?;
    params.hybrid_plan(query)
}
