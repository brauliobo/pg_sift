#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::read;
use crate::plan::host::inlines::read_fields;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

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

        let [uc, sa, fj, ueb, urr, ma, sd, pd] = fd_batch(a.walk, CTE_WALK_FIELDS);
        let [ml, fn_, sk, hs] = fd_batch(a.walk, CTE_MATERIALIZATION_FIELDS);
        let fl = uc
            | (sa << 1)
            | (fj << 2)
            | (u64::from(ueb != 0 && urr == 0) << 3)
            | (ma << 4)
            | (u64::from(urr == 0) << 5)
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

        let h = u2p(invoke::call!(
            sift_cte_hit_deferred_fences,
            ptr_ptr_int,
            p2u(a.query),
            a.count as u64
        )?);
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
        invoke::call!(
            sift_cte_wrap_deferred_fences,
            void_ptr_ptr,
            p2u(a.query),
            p2u(a.walk)
        )?;
        if a.flags != 0 {
            invoke::call!(
                sift_cte_tag_deferred_fences,
                void_ptr_ptr,
                p2u(a.query),
                p2u(a.walk)
            )?;
            pq = pg_leaf::ast_copy(a.predicates)?;
            invoke::call!(sift_cte_restore_deferred_fences, void_ptr, p2u(a.query))?;
        }
        let _ = pg_leaf::bms_free(a.walk)?;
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

        let df = fd_get(w, FD_CTEWALK_DEFERRED_FENCE_RTES);
        let fn_ = u2p(invoke::call!(
            sift_cte_collect_deferred_fences,
            ptr_ptr_ptr,
            p2u(a.query),
            df
        )?);
        let _ = pg_leaf::free_list(u2p(df))?;
        fd_set(w, FD_CTEWALK_DEFERRED_FENCE_RTES, 0);
        let q = if !fn_.is_null() {
            invoke::call!(sift_cte_tag_deferred_fences, void_ptr_ptr, p2u(fn_), 0)?;
            let cp = pg_leaf::ast_copy(a.query)?;
            invoke::call!(sift_cte_restore_deferred_fences, void_ptr, p2u(fn_))?;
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
        let origins = fd_get(a.right, FD_CTEWALK_JOIN_ORIGINS);
        a.equal = invoke::bool_ptr_ptr_ptr(compare, p2u(a.root), p2u(a.left), origins)?;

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
        let origins = fd_get(a.right, FD_CTEWALK_JOIN_ORIGINS);
        a.equal = invoke::bool_ptr_ptr_ptr(compare, p2u(a.root), p2u(a.left), origins)?;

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

        a.safe = invoke::call!(
            sift_agg_union_scans_safe,
            bool_ptr_ptr_bool,
            p2u(a.query),
            fd_get(w, FD_CTEWALK_UNION_RAISING_RELS),
            u64::from(a.flags != 0)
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

        invoke::call!(
            sift_cte_tag_join_inputs,
            void_ptr_ptr,
            p2u(a.query),
            fd_get(w, FD_CTEWALK_JOIN_ORIGINS)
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
        a.parent = pg_leaf::create_context(a.parent.cast(), a.name)?.cast();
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

        let km = invoke::call!(sift_cte_prepare_filters, ptr_ptr_bool, p2u(a.query), 1)?;
        fd_set(w, FD_CTEWALK_KEEP_MATERIALIZED, km);
        let uc = invoke::call!(
            sift_agg_union_cte_collapse,
            bool_ptr_ptr_ptr,
            p2u(a.query),
            p2u(fd_addr(w, FD_CTEWALK_UNION_RAISING_RELS)),
            p2u(fd_addr(w, FD_CTEWALK_UNION_EXACT_BOUNDED))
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

        let mut vl = ptr::null_mut();
        a.resolved = invoke::call!(
            sift_cte_resolve_rte_values_rows,
            bool_ptr_ptr_ptr_int_ptr,
            p2u(a.root),
            p2u(a.relation),
            p2u(a.values),
            0,
            p2u((&mut vl as *mut *mut c_void).cast())
        )?;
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
        let vr = pg_leaf::make_or_copy(2, core::ptr::null_mut())?;
        read_fields!(
            rt,
            ct = FD_RANGETBLENTRY_COLTYPES,
            ctm = FD_RANGETBLENTRY_COLTYPMODS,
            cco = FD_RANGETBLENTRY_COLCOLLATIONS,
            al = FD_RANGETBLENTRY_ALIAS,
            er = FD_RANGETBLENTRY_EREF,
            ifc = FD_RANGETBLENTRY_INFROMCL
        );
        let cpy = |v: u64| -> Result<u64, SiftError> { Ok(p2u(pg_leaf::ast_copy(u2p(v))?)) };
        fd_set_batch(
            vr,
            [
                (FD_RANGETBLENTRY_RTEKIND, 5),
                (FD_RANGETBLENTRY_VALUES_LISTS, p2u(vl)),
                (FD_RANGETBLENTRY_COLTYPES, cpy(ct)?),
                (FD_RANGETBLENTRY_COLTYPMODS, cpy(ctm)?),
            ],
        );
        fd_set_batch(
            vr,
            [
                (FD_RANGETBLENTRY_COLCOLLATIONS, cpy(cco)?),
                (FD_RANGETBLENTRY_ALIAS, cpy(al)?),
                (FD_RANGETBLENTRY_EREF, cpy(er)?),
                (FD_RANGETBLENTRY_INFROMCL, ifc),
            ],
        );
        crate::plan::host::client::list_replace(
            u2p(read::query_rtable(cp as u64)).cast(),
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
    pub(crate) explain_state: u64,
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

        a.found = invoke::call!(
            sift_cte_fact_has_competing_index,
            bool_ptr_ptr,
            p2u(a.root),
            p2u(a.relation)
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

        let lw = pg_leaf::alloc_zero(struct_size(SZ_CTEWALK))?;
        let km = invoke::call!(sift_cte_prepare_filters, ptr_ptr_bool, p2u(a.query), 1)?;
        fd_set_batch(
            lw,
            [
                (FD_CTEWALK_MEMO, p2u(a.walk)),
                (FD_CTEWALK_JOIN_ORIGINS, p2u(a.filters)),
                (FD_CTEWALK_SHARE_LATERAL, 1),
                (FD_CTEWALK_KEEP_MATERIALIZED, km),
            ],
        );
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

        a.cost = f64::from_bits(invoke::call!(
            sift_cte_tuplestore_cost,
            f64_ptr_ptr,
            p2u(a.query),
            fd_get(w, FD_CTEWALK_SHARED_LATERAL_NAMES)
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
        a.allowed = invoke::call!(
            sift_agg_union_buckets_rewrite,
            bool_ptr_ptr,
            p2u(a.query),
            p2u((&raw mut ma).cast())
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
                u2p(fd_get(wk, FD_CTEWALK_KEEP_MATERIALIZED)).cast(),
                cte,
            ) != 0
        {
            a.valid = 0;
            return Ok(());
        }
        let oc = u2p(crate::plan::cte::scan::enter_proof_cx_rs(p2u(wk))?);
        read_fields!(
            wk,
            top = FD_CTEWALK_TOP,
            sq = FD_CTEWALK_SAFE_QUERIES,
            fc = FD_CTEWALK_FOLDED_CACHE
        );
        let kd = invoke::call!(
            sift_cte_quiet_dimension,
            u32_ptr_ptr_ptr_ptr_ptr,
            p2u(cte),
            top,
            p2u(ow),
            sq,
            fc
        )?;
        let _ = pg_leaf::switch(oc);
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

        read_fields!(
            w,
            pcx = FD_CTEWALK_PROOF_CX,
            mm = FD_CTEWALK_MEMO,
            km = FD_CTEWALK_KEEP_MATERIALIZED,
            hr = FD_CTEWALK_HOIST_READS,
            fr = FD_CTEWALK_FENCE_RTES
        );
        if pcx != 0 {
            let _ = pg_leaf::delete_context(u2p(pcx))?;
        }
        fd_set_batch(
            w,
            [
                (FD_CTEWALK_PROOF_CX, 0),
                (FD_CTEWALK_FOLDED_CACHE, 0),
                (FD_CTEWALK_KEEP_MATERIALIZED, 0),
            ],
        );
        let wq = fd_get(u2p(mm), FD_SCANMEMO_WITH_QUERIES);
        let _ = pg_leaf::free_list(u2p(wq))?;
        fd_set(u2p(mm), FD_SCANMEMO_WITH_QUERIES, 0);
        let _ = pg_leaf::free_list(u2p(km))?;
        if a.flags == 0 {
            let mut h: c_int = fd_get(w, FD_CTEWALK_HOISTED) as c_int;
            for i in 0..list_length(u2p(hr).cast()) as i64 {
                let rd = u2p(list_ptr(u2p(hr).cast(), i));
                read_fields!(
                    rd,
                    ow = FD_CTEREAD_KEY_OWNER,
                    cte = FD_CTEREAD_KEY_CTE,
                    deps = FD_CTEREAD_DEPS
                );
                invoke::call!(
                    sift_cte_hoist_in_body_and_deps,
                    void_ptr_ptr_ptr_ptr_ptr,
                    p2u(a.owner),
                    ow,
                    cte,
                    deps,
                    p2u((&raw mut h).cast())
                )?;
            }
            fd_set(w, FD_CTEWALK_HOISTED, h as i64 as u64);
            let _ = pg_leaf::free_list(u2p(hr))?;
            fd_set(w, FD_CTEWALK_HOIST_READS, 0);
            for i in 0..list_length(u2p(fr).cast()) as i64 {
                invoke::call!(
                    sift_cte_wrap_rte_offset_zero,
                    void_ptr,
                    list_ptr(u2p(fr).cast(), i)
                )?;
            }
            let _ = pg_leaf::free_list(u2p(fr))?;
            fd_set(w, FD_CTEWALK_FENCE_RTES, 0);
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

        let aw = pg_leaf::alloc_zero(struct_size(SZ_CTEWALK))?;
        fd_set(aw, FD_CTEWALK_MEMO, fd_get(a.walk, FD_CTEWALK_MEMO));
        a.walk = aw;

        Ok(())
    }
}

const CTE_WALK_FIELDS: [u16; 8] = [
    FD_CTEWALK_UNION_COLLAPSED,
    FD_CTEWALK_SERIAL_APPEND_NEEDED,
    FD_CTEWALK_FULL_JOIN_ORDER_NEEDED,
    FD_CTEWALK_UNION_EXACT_BOUNDED,
    FD_CTEWALK_UNION_RAISING_RELS,
    FD_CTEWALK_MATERIALIZED_AGG,
    FD_CTEWALK_SCOPE_DIMENSIONS,
    FD_CTEWALK_PLAIN_DIMENSION,
];
const CTE_MATERIALIZATION_FIELDS: [u16; 4] = [
    FD_CTEWALK_MATERIALIZED_LATERAL,
    FD_CTEWALK_FOUND,
    FD_CTEWALK_SCOPE_KEYS,
    FD_CTEWALK_HOISTED,
];

pub fn plan_readers(
    params: crate::plan::pb::cte::PlannerParams,
    query: *mut c_void,
    walk: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if fd_get(walk, FD_CTEWALK_FULL_JOIN_ORDER_NEEDED) != 0 {
        invoke::call!(
            sift_cte_tag_join_inputs,
            void_ptr_ptr,
            p2u(query),
            fd_get(walk, FD_CTEWALK_JOIN_ORIGINS)
        )?;
    }
    invoke::call!(sift_cte_move_readers, void_ptr, p2u(query))?;
    params.hybrid_plan(query)
}
