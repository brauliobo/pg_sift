/*
 * agg/plan/cte_read_int.h - private query/reader inspection helpers shared between cte_read.c and cte_read_eval.c.
 */
#ifndef SIFT_AGG_PLAN_CTE_READ_INT_H
#define SIFT_AGG_PLAN_CTE_READ_INT_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"

#include "core/subxact.h"

#define RT_WHOLE			1
#define RT_UNCOND			2
#define RT_UNCOND_W			4
#define RT_LOCAL_UNCOND_W	8

static inline bool
sift_cte_kept(const TargetEntry *te, bool all, const Bitmapset *used)
{
	return all || te->ressortgroupref != 0 || bms_is_member(te->resno, used);
}

static inline Node *
sift_cte_placeholder_param(Oid type, int32 typmod, Oid collid)
{
	Param	   *p = makeNode(Param);

	p->paramkind = PARAM_EXTERN;
	p->paramid = 1;
	p->paramtype = type;
	p->paramtypmod = typmod;
	p->paramcollid = collid;
	p->location = -1;
	return (Node *) p;
}

static inline Node *
sift_cte_agg_result_param(const Aggref *a)
{
	return sift_cte_placeholder_param(a->aggtype, -1, a->aggcollid);
}

#define EC_ALLOW_EXPR_EQ		1
#define EC_LEVEL0_ONLY			2
#define EC_ALLOW_IS_NULL		4
#define EC_ALLOW_NON_HASH_OP	8

typedef enum SiftCteSpineProof
{
	CTE_SPINE_NONEMPTY,
	CTE_SPINE_DISTINCT,
	CTE_SPINE_NONCONSTANT
} SiftCteSpineProof;

typedef struct CteBodyRaises
{
	Bitmapset  *raising;
	Bitmapset  *folded;
	bool		rest;
	bool		where;
	bool		only_hoist_where;
	bool		exact_where;
} CteBodyRaises;

/* fn(arg) in a subtransaction, its error dropped: false when it raised, or when no subtransaction can run here (a parallel worker, no transaction) */
extern bool sift_cte_run_caught(SiftSubxactFn fn, void *arg);
extern bool sift_cte_check_body(Query *top, const Query *owner, const CommonTableExpr *cte, const List *ancestors,
							   const List *parents_top_first, const List *safe_queries, bool force_where_raises, CteBodyRaises *out);
extern bool sift_cte_fold_consts(Node *n, Node **out);
extern bool sift_cte_fold_spine_expr(Node *n, Node **out);
extern bool sift_cte_fold_spine_expr_at_depth(Node *n, Node **out, int depth);
extern bool sift_cte_fold_values_expr(Node *n, Node **out);
extern bool sift_cte_resolve_rte_values_rows(const Query *q, const RangeTblEntry *rte, const List *outer_queries, int depth, List **rows_out);
extern Query *sift_cte_folded_query(const Query *q);
extern struct HTAB *sift_cte_folded_cache(void);
extern Query *sift_cte_folded_query_cached(struct HTAB *folded_cache, const Query *q);
extern bool sift_cte_own_raises_lookup(struct HTAB *folded_cache, const Query *q, uint8 flags, bool *raises_out, bool *pre_scan_out);
extern void sift_cte_own_raises_store(struct HTAB *folded_cache, const Query *q, uint8 flags, bool raises, bool pre_scan);
typedef struct CteOwnRaisesCx { const Query *owner, *body; const char *name; List *stack; struct HTAB *folded_cache; bool rest_only, where_raises; } CteOwnRaisesCx;
extern bool sift_cte_query_own_raises(const Query *orig_q, const Query *f, Index direct, bool rest_covered,
									  bool skip_tlist, bool *pre_scan_raises, const CteOwnRaisesCx *rw);
extern Bitmapset *sift_cte_cols_read(Query *q, Index rti, bool all, const Bitmapset *used, bool *all_out);
extern Bitmapset *sift_cte_child_cols_read(Query *q, Index rti, bool all, const Bitmapset *used, bool *all_out,
										   struct HTAB *folded_cache, bool guaranteed);
extern bool sift_cte_col_evaluated(const Query *q, Index rti, AttrNumber col, bool all, const Bitmapset *used);
extern bool sift_cte_planner_replaces(Node *n, void *cx);
extern List *sift_cte_reader_conds(const Query *q);
extern bool sift_cte_projects_after_join(Query *top, const Query *owner, const CommonTableExpr *cte, AttrNumber column);
extern bool sift_cte_projection_source(const Query *q, const List *stack, Index rti, bool cross);
extern bool sift_cte_right_grouped_barrier(const Query *q, const List *stack, const Node *n);
extern bool sift_cte_conds_on_folded(List *conds, Index rti, const Bitmapset *folded);
extern bool sift_cte_drops_rows(Node *n, const Query *body);
extern bool sift_cte_target_series_nonempty(const Query *q, const List *outer_queries);
extern bool sift_cte_target_series_nonempty_ex(const Query *q, const List *outer_queries, SiftCteSpineProof proof, const Bitmapset *tracked);
extern bool sift_cte_values_query_quiet(const Query *q, const List *outer_queries);
extern bool sift_cte_float_agg_ok(const Aggref *a, Query *q, bool quiet_args);
extern bool sift_cte_from_has_full_join(const Node *n);
extern Bitmapset *sift_cte_full_join_leaves(const Query *q, const JoinExpr *j);
extern bool sift_cte_full_join_merged_nonnull_ok(Query *q, const Bitmapset *leaves);
extern bool sift_cte_left_column_nonconstant(const Query *q, const List *stack, const Var *v);
extern bool sift_cte_full_join_reads_both(Node *n, const Bitmapset *readers);
extern bool sift_cte_left_nonempty(const Query *q, const List *stack, const Node *n);
extern bool sift_cte_left_spine_ok(const Query *q, const List *stack, const JoinExpr *j);

/* The join demands a separate grouped input. Its plan determines which input runs first. */
static inline bool
sift_cte_independent_agg_branch(const Query *q, const List *stack, const RangeTblEntry *rte,
							   const CommonTableExpr *cte, Index rti, uint8 flags, const Bitmapset *full_join_leaves)
{
	const Query *sub = cte != NULL ? castNode(Query, cte->ctequery) : rte->subquery;
	const JoinExpr *j;
	List	   *sub_stack;
	bool		ok;

	if ((flags & (RT_WHOLE | RT_UNCOND)) != (RT_WHOLE | RT_UNCOND) || rte->lateral ||
		sub == NULL || sub->limitCount != NULL || sub->limitOffset != NULL || sub->hasTargetSRFs ||
		q->jointree == NULL || list_length(q->jointree->fromlist) != 1 ||
		!IsA(linitial(q->jointree->fromlist), JoinExpr))
		return false;
	j = linitial_node(JoinExpr, q->jointree->fromlist);
	if (j->jointype == JOIN_FULL)
	{
		if (!bms_is_member(rti, full_join_leaves))
			return false;
	}
	else if (q->jointree->quals != NULL || !IsA(j->larg, RangeTblRef) || !IsA(j->rarg, RangeTblRef) ||
			 !((j->jointype == JOIN_LEFT && castNode(RangeTblRef, j->larg)->rtindex == rti) ||
			   (j->jointype == JOIN_RIGHT && castNode(RangeTblRef, j->rarg)->rtindex == rti)))
		return false;
	if (sub->hasAggs || sub->groupClause != NIL)
		return true;
	if (sub->jointree == NULL || sub->jointree->quals != NULL || sub->havingQual != NULL ||
		list_length(sub->jointree->fromlist) != 1 || !IsA(linitial(sub->jointree->fromlist), JoinExpr))
		return false;
	j = linitial_node(JoinExpr, sub->jointree->fromlist);
	if (j->jointype != JOIN_LEFT)
		return false;

	sub_stack = lcons(unconstify(Query *, sub), list_copy_tail(stack, cte != NULL ? rte->ctelevelsup : 0));
	ok = sift_cte_left_spine_ok(sub, sub_stack, j);
	list_free(sub_stack);
	return ok;
}

extern bool sift_cte_quals_ec_safe(Node *quals, uint8 flags);
extern bool sift_cte_quals_ec_safe_seen(Node *quals, uint8 flags, List **seen_lhs_io);
extern bool sift_cte_no_sql_func(const Node *n);
extern bool sift_cte_window_subquery_props(const Query *q, const Query *f, const List *stack, bool whole, uint8 *rt_flags, int nrtable,
										 struct HTAB *folded_cache, bool *post_join_filter);
typedef struct SeriesVarCtx
{
	Index		varno;
	Index		keep_varno;
	Index		fn_varno;
	const FuncExpr *fn;
	const Const *fn_val;
	const List *row;
	bool		ok;
} SeriesVarCtx;

extern Node *sift_cte_series_subst_mutator(Node *n, SeriesVarCtx *c);
extern bool sift_cte_series_column_ref(const Query *q, Index r1, Index r2, const List *values_lists,
									  const Bitmapset *tracked);
extern bool sift_cte_series_eval_fn(Node *fn_expr, Index rti, const List *row, Index fn_varno,
									const FuncExpr *fn, const Const *fn_val,
									bool *multi_out, Const **c0_out, Const **c1_out, bool *clean_empty_out,
									Node **expr_out);
extern bool sift_cte_series_multi_ok(const Query *rq, const List *values_lists, Index rti, Index fn_varno,
									 const FuncExpr *fn, const RangeTblFunction *rtf, const Bitmapset *tracked);
extern bool sift_cte_series_nonempty(const Query *q, const List *outer_queries);
extern bool sift_cte_series_nonempty_ex(const Query *q, const List *outer_queries, SiftCteSpineProof proof, const Bitmapset *tracked);
extern bool sift_cte_func_series_nonempty(const RangeTblFunction *rtf);
extern bool sift_cte_col_reaches_rel_ex(const Query *q, const List *stack, Index varno, AttrNumber attno,
										const List *parents_top_first, const Query *owner,
										const Query *body, const char *name, const List *safe_queries,
										Index reader_varno, const RangeTblEntry *fn_rte, int depth,
										bool where_raises, bool require_body, int hop);
extern bool sift_cte_series_query_safe(const Query *q, const List *outer_queries);
extern bool sift_cte_trunc_unit_year_or_finer(const Node *n);
extern bool sift_cte_calendar_endpoint(Node *n, int64 *lo, int64 *hi);
extern bool sift_cte_ts_pl_interval_safe(Oid ts_type, Datum ts, Datum iv, Datum *out);
extern bool sift_cte_rel_unnullable_in_from(const Node *n, Index rti);
extern bool sift_cte_exists_same_srf(const List *parents_top_first, const Query *body, Node *c,
									 Index reader_varno, const RangeTblEntry *fn_rte, int depth,
									 const Bitmapset *tvars, const List *safe_queries);
extern void sift_cte_mat_barrier_props(const Query *q, const Query *f, const List *stack,
									   const Query *owner, const char *name,
									   bool whole, uint8 *rt_flags, int nrtable,
									   List **barriers_out);
extern CommonTableExpr *sift_cte_query_mat_barrier(const Query *q, const Query *f, const List *stack,
												   const Query *owner, const char *name);
extern bool sift_cte_lateral_subq_after_body_ok(const Query *q, Index lat_rti, const Bitmapset *uncond_reach_rtis,
												struct HTAB *folded_cache, const List *stack,
												const List *parents_top_first, const Query *owner,
												const Query *body, const char *name, const List *safe_queries,
												bool where_raises, bool *is_jsonb_srf_out);
extern bool sift_cte_lateral_fn_after_body_ok(const Query *q, const RangeTblEntry *rte,
											  const Bitmapset *uncond_reach_rtis, const List *stack,
											  const List *parents_top_first, const Query *owner,
											  const Query *body, const char *name, const List *safe_queries,
											  bool where_raises, bool *is_jsonb_srf_out);
extern bool sift_cte_is_jsonb_srf_oid(Oid funcid);
extern bool sift_cte_body_filters(const Query *body);
extern bool sift_cte_rte_subquery(const Query *q, const List *stack, int rti, bool inline_only,
								  const Query **sub_out, List **stack_out);
extern void sift_cte_note_exact_reader(const Query *q, const List *stack, int readers,
									   const Query **union_owner, int *union_arms, bool *mixed_readers);
extern bool sift_cte_quiet_own_raises_ok(const Query *q, const Query *f, bool uncond, bool where_raises,
										 bool exact_where, const Bitmapset *uncond_reach_rtis, const Bitmapset *all_read_rtis,
										 bool inline_dimension, const List *stack, const List *parents_top_first, const Query *owner,
										 const Query *body, const char *name, const List *safe_queries,
										 List **fence_rtes, List **deferred_fence_rtes, bool *where_float_fold);
extern bool sift_cte_remap_reader_expr(Node *expr, const Query *body, Index rti, int depth, bool plain_cols, Node **out);
extern bool sift_cte_groups_raise(const Query *q, Query *chk, Query *no_quals, const Query *body, Index direct, bool can_prove_quiet);
extern Bitmapset *sift_cte_reader_covers_cols(const Query *q, Index rti, bool all, const Bitmapset *used,
											 bool whole, const Bitmapset *raising, const Bitmapset *folded);
extern Bitmapset *sift_cte_reader_takes_cols(const Query *q, Index rti, bool all, const Bitmapset *used,
											const Bitmapset *raising);
extern bool sift_cte_postagg_raises(Query *chk, bool skip_tlist, bool rest_only, bool float_fold);
extern bool sift_cte_grouped_bounds_ok(const Query *q);
extern bool sift_cte_postagg_mat_dep_ok(const Query *f, const List *stack, const Query *owner,
										const Query *body, const char *name, bool where_raises);
extern void sift_cte_record_lat_fence(const Query *q, const Bitmapset *uncond_reach_rtis,
									  const Query *body, bool only_hoist_where, bool is_jsonb,
									  List **fence_rtes, List **deferred_fence_rtes);
typedef struct SiftDeferredFence
{
	List	   *fence_rtes;
	List	   *func_exprs;
	List	   *orig_locs;
} SiftDeferredFence;

extern void sift_cte_wrap_rte_offset_zero(RangeTblEntry *rte);
extern List *sift_cte_collect_deferred_fences(Query *root, const List *deferred_fence_rtes);
extern void sift_cte_tag_deferred_fences(const List *fences, const Bitmapset *skip);
extern void sift_cte_restore_deferred_fences(const List *fences);
extern Bitmapset *sift_cte_hit_deferred_fences(const PlannedStmt *stmt, int n_fences);
extern void sift_cte_wrap_deferred_fences(const List *fences, const Bitmapset *which);
extern RangeTblEntry *sift_cte_dummy_cte_rte(List *securityQuals);
extern void sift_cte_strip_sublinks(Node *n, bool strip_sublinks);
extern bool sift_cte_ref_in_reading(const Query *q, const char *name, const Bitmapset *read_rtis, const List *read_ctes);
extern Relids sift_cte_lhs_rels(const Node *n);
extern bool sift_cte_sub_quals_ok(const Node *quals);
extern bool sift_cte_from_covers_uncond(const Node *n, const Bitmapset *uncond_rtis);
extern void sift_cte_setop_props(const Node *n, uint8 flags, uint8 *rt_flags, int nrtable);

#endif							/* SIFT_AGG_PLAN_CTE_READ_INT_H */
