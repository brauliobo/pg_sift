/*
 * agg/plan/ir_rs.h - C-ABI declarations for safe Rust planner IR engines
 * in sift-plan-ir / sift-ffi/src/planner_ir_ffi/.
 */
#ifndef SIFT_AGG_PLAN_IR_RS_H
#define SIFT_AGG_PLAN_IR_RS_H

#include "core/sift_rs_ffi.h"

/* --- Shared PG AST host primitives (defined in cte_read_eval.c) --- */

typedef struct SiftPgQueryPtrs
{
	void	   *rtable;
	void	   *jointree;
	void	   *setops;
	void	   *tlist;
	void	   *ctes;
	void	   *gclause;
	void	   *wclause;
	void	   *having;
} SiftPgQueryPtrs;

typedef struct SiftPgRteInfo
{
	uint8_t		kind;
	uint8_t		jtype;
	uint8_t		_pad[2];
	uint32_t	flags;
	uint32_t	relid;
	uint32_t	ctelevelsup;
	void	   *subquery;
	void	   *aux;
	const char *ctename;
} SiftPgRteInfo;

typedef struct SiftPgJoinInfo
{
	uint8_t		kind;
	uint8_t		jtype;
	uint8_t		_pad[2];
	int32_t		rti;
	void	   *a;
	void	   *b;
	void	   *quals;
} SiftPgJoinInfo;

typedef struct SiftPgCteInfo
{
	uint8_t		mat;
	bool		recursive;
	uint8_t		_pad[2];
	int32_t		refcount;
	void	   *ctequery;
	const char *name;
} SiftPgCteInfo;

typedef struct SiftPgVarInfo
{
	uint32_t	varno;
	uint32_t	levelsup;
	uint32_t	vartype;
	uint32_t	varcollid;
	int16_t		varattno;
	int16_t		_pad;
} SiftPgVarInfo;

extern int32_t sift_pg_list_len(const void *list);
extern void *sift_pg_list_nth(const void *list, int32_t idx);
extern int32_t sift_pg_list_nth_int(const void *list, int32_t idx);
extern uint32_t sift_pg_list_nth_oid(const void *list, int32_t idx);
extern bool sift_pg_bms_member(const void *bms, int32_t x);
extern bool sift_pg_bms_empty(const void *bms);
extern uint8_t sift_pg_node_kind(const void *node);
extern uint32_t sift_pg_query_flags(const void *q);
extern void sift_pg_query_ptrs(const void *q, SiftPgQueryPtrs *out);
extern void sift_pg_join_fields(const void *node, SiftPgJoinInfo *out);
extern void sift_pg_rte_fields(const void *rte, SiftPgRteInfo *out);
extern void sift_pg_cte_fields(const void *cte, SiftPgCteInfo *out);
extern void sift_pg_var_fields(const void *var, SiftPgVarInfo *out);
extern uint32_t sift_pg_sgc_ref(const void *sgc);
extern void *sift_pg_wc_partition(const void *wc);
extern SiftStatus sift_pg_core_op(uint8_t op, void *a, void *b, int32_t i1, bool *out_b, void **out_p, SiftErrBuf *err);

/* --- gsets (src/agg/plan/gsets.c) --- */

extern SiftStatus sift_pg_gset_query_props(void *q, bool want_quals_pass, bool want_prune,
										   bool *quals_safe, bool *passthrough_safe, bool *prune_eligible,
										   SiftErrBuf *err);
extern SiftStatus sift_pg_gset_expr_step(const void *n, uint8_t *tag_out, uint32_t *a_out,
										 void **child_out, SiftErrBuf *err);
extern SiftStatus sift_pg_gset_target_info(void *q, const void *te, bool want_plain, bool want_group,
										   int16_t *resno_out, bool *resjunk_out, uint32_t *plain_rti_out,
										   int16_t *plain_att_out, uint32_t *group_ref_out, SiftErrBuf *err);
extern SiftStatus sift_pg_gset_op(uint8_t op, void *a, void *b, int32_t i1, const uint32_t *u_arr, size_t n,
								  bool *out_b, uint32_t *out_u, int16_t *out_i16, void **out_p, SiftErrBuf *err);

extern SiftStatus sift_rs_agg_plain_grouping_sets(void *q, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_prune_grouping_sets(void *q, bool *out_changed, SiftErrBuf *err);

/* --- cte_hoist (src/agg/plan/cte_hoist.c) --- */

extern SiftStatus sift_pg_hoist_op(uint8_t op, void *a, void *b, void *c, void *d, int32_t i1,
								   void *const *ptrs, size_t n_ptrs, bool *out_b1, bool *out_b2,
								   int32_t *out_i, void **out_p1, void **out_p2, SiftErrBuf *err);
extern SiftStatus sift_pg_hoist_make_df(void *const *rtes, size_t n_rtes, void *const *fes, const int32_t *locs,
										size_t n_fes, void **out, SiftErrBuf *err);

extern SiftStatus sift_rs_hoist_cte_ref(const void *rte, const void *owner, const void *target, int32_t depth,
										bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_cte_deferred_hit_idx(int32_t loc, int32_t n_fences, bool is_jsonb_srf,
											   bool has_var_or_exec_param, int32_t *out_idx, SiftErrBuf *err);
extern SiftStatus sift_rs_cte_hoist_dispatch(uint8_t op, void *a, void *b, void *c, void *d, bool flag,
											 bool *out_b, void **out_p, SiftErrBuf *err);
extern SiftStatus sift_rs_cte_prepare_safe(const void *top, const void *owner, const void *body, const void *deps,
										   bool raises_below, const void *safe_queries, void **eval_safe,
										   bool *force_where_raises, bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_cte_hoist_all(void *top, void *owner, const void *target, const void *deps,
										int32_t *hoisted, SiftErrBuf *err);
extern SiftStatus sift_rs_cte_resolve_uncond(const void *uncond_reach_ctes, const void *mat_edge_ctes,
											 const void *mat_edge_deps, const void *need_uncond_groups,
											 void **barriers, bool *out_ok, SiftErrBuf *err);

/* --- union_collapse (src/agg/plan/union_collapse.c) --- */

typedef struct SiftPgUcKeyInfo
{
	void	   *key_var;
	uint32_t	key_varno;
	uint32_t	key_type;
	uint32_t	key_coll;
	uint32_t	btree_opf;
	uint32_t	eq_op;
	uint32_t	lt_op;
	uint32_t	le_op;
	uint32_t	gt_op;
	uint32_t	ge_op;
	uint32_t	range_type;
} SiftPgUcKeyInfo;

typedef struct SiftRsUnionBranchQual
{
	uint32_t	rhs_type;
	uint16_t	btree_strat;
	uint8_t		rhs_kind;
	bool		is_valid_op;
	bool		key_ok;
	bool		is_range_contained;
	bool		eq_op_match;
	uint8_t		_pad;
} SiftRsUnionBranchQual;

typedef struct SiftRsUnionParsedBranch
{
	bool		is_range_val;
	uint8_t		range_qual_idx;
	bool		is_eq;
	uint8_t		eq_qual_idx;
	bool		has_lo;
	bool		lo_inc;
	uint8_t		lo_qual_idx;
	bool		has_hi;
	bool		hi_inc;
	uint8_t		hi_qual_idx;
	bool		has_param;
	uint8_t		_pad;
} SiftRsUnionParsedBranch;

typedef struct SiftRsUnionCommonQual
{
	bool		may_raise;
	bool		at_join;
	bool		has_fact_rel;
	bool		raises_at_join_ok;
	bool		is_fact_plain_or_nulltest;
	bool		is_fact_membership_sublink;
} SiftRsUnionCommonQual;

typedef struct SiftRsUnionMergeArm
{
	bool		resjunk;
	bool		type_ok;
	bool		eq_to_arm0;
	bool		uniform_val_ok;
	bool		may_raise_strict;
	bool		is_date_shift;
	bool		shift_base_eq_first;
	bool		expr_eq_shift_base;
	bool		zero_shift_raises;
} SiftRsUnionMergeArm;

typedef struct SiftPgUcEmitArgs
{
	void	   *q;
	const void *setop;
	void *const *arms;
	size_t		n_arms;
	const uint32_t *arm_qual_offsets;
	void *const *arm_quals;
	void *const *arm_rhs0;
	void *const *arm_rhs1;
	const SiftRsUnionParsedBranch *branches;
	uint8_t		mode;
	bool		lo_inc;
	bool		hi_inc;
	bool		has_raising;
	bool		has_sublinks;
	uint8_t		_pad[3];
	SiftPgUcKeyInfo key;
	void *const *common_quals;
	const uint32_t *quiet_indices;
	size_t		n_quiet;
	const uint32_t *guard_indices;
	size_t		n_guard;
	uint32_t	raising_idx;
	size_t		n_cols;
	const uint8_t *col_strats;
	const uint32_t *col_wrap_arms;
} SiftPgUcEmitArgs;

extern SiftStatus sift_pg_uc_op(uint8_t op, void *a, void *b, uint32_t u1, uint32_t u2,
								bool *out_b, uint32_t *out_u, void **out_p, SiftErrBuf *err);
extern SiftStatus sift_pg_uc_branch_qual(const void *arm_q, void *qual, SiftPgUcKeyInfo *key,
										 SiftRsUnionBranchQual *out_q, void **out_rhs, SiftErrBuf *err);
extern SiftStatus sift_pg_uc_common_qual(void *const *parents, size_t n_parents, void *first_arm, void *qual,
										 uint32_t fact_rti, bool inner_sources_all, SiftRsUnionCommonQual *out_q,
										 SiftErrBuf *err);
extern SiftStatus sift_pg_uc_merge_col_info(void *const *arms, size_t n_arms, const void *setop, int32_t col,
											void *const *parents, size_t n_parents, bool is_date,
											SiftRsUnionMergeArm *out_arms, bool *out_arm0_raises, bool *out_day_shift,
											SiftErrBuf *err);
extern SiftStatus sift_pg_uc_emit_body(const SiftPgUcEmitArgs *args, void **body_out, SiftErrBuf *err);

extern SiftStatus sift_rs_union_const_range_empty(uint32_t key_type, bool has_lo, bool lo_inc, int64_t lo_val,
												  bool has_hi, bool hi_inc, int64_t hi_val, int32_t cmp_result,
												  bool *out_empty, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_union_cte_collapse(void *parse, void **raising_rels, bool *exact_safe,
												 bool *out_changed, SiftErrBuf *err);
extern SiftStatus sift_rs_union_scan_unsafe(bool is_scan_node, bool is_agg_scan_excl_join_filter,
											bool in_raising_relations, bool baseline, bool has_ext_param,
											const bool *qual_raises, size_t n_quals, bool *out_unsafe, SiftErrBuf *err);

/* --- flat_rewrite (src/agg/plan/flat_rewrite.c) --- */

typedef struct SiftPgKeyEqInfo
{
	void	   *lv;
	void	   *rv;
	uint32_t	opno;
	uint32_t	inputcollid;
	uint32_t	l_type;
	uint32_t	r_type;
	uint32_t	eq_opr;
	uint32_t	cross_eq_opr;
	bool		is_op_2args;
	bool		l_is_var;
	bool		r_is_var;
	bool		op_strict;
	bool		lt_opr_valid;
	uint8_t		_pad[3];
} SiftPgKeyEqInfo;

extern SiftStatus sift_pg_flat_key_eq_info(void *c, SiftPgKeyEqInfo *out, SiftErrBuf *err);
extern SiftStatus sift_pg_flat_op(uint8_t op, void *a, void *b, uint32_t u1, uint32_t u2,
								  bool *out_b1, bool *out_b2, int32_t *out_i, void **out_p, SiftErrBuf *err);
extern SiftStatus sift_pg_flat_emit_lateral(void *q, uint32_t lrti, void *join_expr, void *g, void *eqs,
											void *rest, SiftErrBuf *err);

extern SiftStatus sift_rs_flat_agg_empty_kind(const char *name, bool is_pg_catalog, uint32_t levelsup,
											  bool is_normal, bool has_lvl1_vars, uint8_t *out_kind, SiftErrBuf *err);
extern SiftStatus sift_rs_flat_lateral_wrap_kind(bool has_nonnull_default, bool is_count_agg,
												 uint8_t *out_kind, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_key_equality(void *c, void **in_out, void **out_out, bool *matched_out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_one_table(const void *s, bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_split_ties(const void *s, void **eqs_out, void **rest_out, bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_flat_decor_subselect(const void *sl, void **eqs_out, void **rest_out, bool *lookup_out,
											   bool *zero_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_flat_find_join(void *jt, uint32_t rti, void **out_join, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_flat_decorrelate(void *q, bool *out_changed, SiftErrBuf *err);

/* --- cte_read_eval (src/agg/plan/cte_read_eval.c) --- */

extern void sift_pg_eval_bms_members(const void *bms, uint32_t *out, size_t cap, size_t *n_out);
extern SiftStatus sift_pg_eval_op(uint8_t op, void *a, void *b, void *c, uint32_t u1, int32_t i1,
								  bool *out_b1, bool *out_b2, void **out_p, SiftErrBuf *err);
extern SiftStatus sift_pg_eval_prepare_chk(const void *f, const void *stack, const void *owner,
										   const void *body, const void *name, bool strip_float,
										   bool quiet_args, bool strip_having, void **chk_out,
										   void **raw_tlist_out, void **raw_having_out, bool *stripped_out,
										   SiftErrBuf *err);
extern SiftStatus sift_pg_eval_lat_fn_ok(const void *f, const void *rte, const void *uncond_reach,
										 const void *stack, const void *parents_tf, const void *owner,
										 const void *body, const void *name, const void *safe_queries,
										 bool where_raises_non_exact, bool *ok_out, bool *is_jsonb_out,
										 SiftErrBuf *err);
extern SiftStatus sift_pg_eval_tlist_entry(void *chk, void *te_expr, void *raw_expr, void *orig_expr,
										   bool skip_plain_agg, bool quiet_args, uint32_t *flags_out,
										   void **vnos_out, SiftErrBuf *err);

extern SiftStatus sift_rs_eval_oid_check(uint8_t op, uint32_t oid, uint32_t flags, bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_eval_query(uint8_t op, void *a, void *b, void *c, uint32_t u1, int32_t i1,
									 bool b_flag, bool *out_b, void **out_p, SiftErrBuf *err);
extern SiftStatus sift_rs_eval_record_lat_fence(const void *q, const void *uncond_reach_rtis, const void *body,
												bool is_jsonb, void **fence_rtes, void **deferred_fence_rtes,
												SiftErrBuf *err);
extern SiftStatus sift_rs_eval_note_exact_reader(const void *q, const void *stack, int32_t readers,
												 const void **union_owner, int32_t *union_arms,
												 bool *mixed_readers, SiftErrBuf *err);
extern SiftStatus sift_rs_eval_quiet_own_raises(const void *q, const void *f, bool uncond, bool where_raises,
												bool exact_where, const void *uncond_reach_rtis,
												const void *all_read_rtis, bool inline_dimension, const void *stack,
												const void *parents_tf, const void *owner, const void *body,
												const void *name, const void *safe_queries, void **fence_rtes,
												void **deferred_fence_rtes, bool *where_float_fold, bool *out_ok,
												SiftErrBuf *err);
extern SiftStatus sift_rs_eval_postagg_mat_dep(const void *f, const void *stack, const void *owner,
											   const void *body, const void *name, bool where_raises,
											   bool *out_ok, SiftErrBuf *err);

#endif							/* SIFT_AGG_PLAN_IR_RS_H */
