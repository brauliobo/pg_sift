#ifndef SIFT_AGG_STAR_FFI_H
#define SIFT_AGG_STAR_FFI_H
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
#include "postgres.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"
#include "datatype/timestamp.h"
#include "nodes/execnodes.h"
#include "nodes/extensible.h"
#include "nodes/plannodes.h"
#include "agg/engine.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/store/ops.h"
#include "optimizer/optimizer.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#define SCOPE_LOOKUP_MAX_KEYS		8
typedef struct ScopeLookupKey
{
	uint8		kind;
	int			dim;
	Oid			type;
	Oid			coll;
	AttrNumber	pk_att;
	AttrNumber	fk_att;
	Oid			opno;
	const EquivalenceClass *ec;
} ScopeLookupKey;
typedef struct ScopeLookupJoin
{
	bool		left;
	int			nkeys;
	ScopeLookupKey keys[SCOPE_LOOKUP_MAX_KEYS];
	int			nout;
	List	   *out_exprs;
} ScopeLookupJoin;
typedef struct ScopeLookupGroup
{
	Expr	   *expr;
	Oid			type;
	Oid			coll;
	int			lookup;
	int			attr;
	bool		is_key;
	bool		has_map_key;
} ScopeLookupGroup;
typedef struct ScopeLookupRel
{
	RelOptInfo *rel;
	bool		left;
	int			nkeys;
	ScopeLookupKey keys[SCOPE_LOOKUP_MAX_KEYS];
} ScopeLookupRel;
struct SiftScopeOps;
struct ScopePlan;
#define SCOPE_MAX_BIN_BANDS 6
#define SCOPE_MAX_LC_FILTERS 16
#define SCOPE_MAX_LC_COLS 32
typedef struct ScopeListCubeFilter
{
	uint8		str_idx;
	uint8		op;
	uint8		is_where;
	int16		val_idx;
} ScopeListCubeFilter;
typedef enum ScopeDimFilterOp
{
	SDFLT_EQ_INT = 0,
	SDFLT_EQ_STR = 1,
	SDFLT_KEY_EXISTS = 2,
	SDFLT_ARR_FLAG_HAS = 3,
	SDFLT_JOIN_KEYS = 4,
	SDFLT_IS_NULL = 5,
	SDFLT_IS_NOT_NULL = 6,
	SDFLT_IN_SET = 7			/* dim = ANY(set), neg: dim <> ALL(set); ival: the set's position among dim_set_exprs */
} ScopeDimFilterOp;
typedef struct ScopeDimFilter
{
	int			dim;
	uint8		op;
	uint8		neg;
	int64		ival;
	int			str_idx;
	Oid			funcid;
	Oid			collid;
} ScopeDimFilter;
typedef struct ScopeDimGroup
{
	Expr	   *expr;
	int			dim;
	Oid			type;
	Oid			coll;
	int			join;
	int			attr;
} ScopeDimGroup;
typedef struct ScopeDimJoin
{
	int			dim;
	int			nout;
	int			nfilters;
	bool		left;
	bool		check_dup;
	List	   *out_exprs;
	List	   *filter_exprs;
} ScopeDimJoin;
typedef struct ScopeKeyGroup
{
	Oid			type;
	Oid			coll;
} ScopeKeyGroup;
typedef struct ScopeTopkDim
{
	bool		left;
	Oid			pk_index;
	int			fk_col;
	AttrNumber	fk_att;
	Oid			fk_type;
	List	   *quals;
} ScopeTopkDim;
typedef struct ScopeSpec
{
	Oid			relid;
	Oid			summary_oid;
	uint64		summary_gen;
	bool		is_table;
	int			ord;
	bool		by_key;			/* GROUP BY the key: a tuple for every key of the summary */
	Oid			key_type;
	bool		key_given;		/* key = constant, or key = ANY(array): the keys the statement names */
	bool		key_array;		/* key_given by an array: the sorted distinct keys it holds; the cubes of the keys, added when the statement does not group by the key */
	bool		key_rel;		/* the keys are also those the relations joined to the key give, read from the child after the dimensions (agg/scope/key_rels.c) */
	bool		grouped_const;	/* GROUP BY of columns that are constants: no tuple when there is no row */
	bool		once;			/* a semi join (IN, EXISTS): a fact counts once, not once for each pair of its member with the keys */
	bool		by_member;		/* GROUP BY member_col */
	bool		member_rollup;	/* GROUPING SETS ((member_col), ()) or period-scoped equivalent */
	bool		by_month;		/* GROUP BY date_trunc('month', time leaf) */
	bool		month_utc;
	bool		month_zoned;	/* true when date_trunc('month', ...) depends on session_timezone */
	bool		month_shifted;
	int32		shift_months;
	int32		shift_days;
	int64		shift_time;
	bool		has_period_shift;
	Interval   *period_shift;
	Oid			month_type;		/* date, timestamptz or timestamp */
	bool		ranged;			/* a window [lo, hi) of the time leaf is the only other condition on the facts */
	int			nlo;
	int			nhi;
	int		   *bound_strat;	/* nlo lower strategies followed by nhi upper strategies */
	Oid			time_type;
	int			excl_col;		/* column of the relation of `col IS NULL`: the rows where it is not NULL leave the cubes (0: none) */
	bool		scan;			/* the facts are scanned, with the members of the key in the quals, for what no cube tells (a qual on other leaves): the spec of the scan follows in the plan */
	int			member_col;		/* scan: the index column of the member of the facts */
	bool		topk;			/* ORDER BY ring_col DESC LIMIT limit of the facts of the key: the newest rows of its ring of the summary; the columns of the rows are the keys of the spec of the scan that follows in the plan */
	int			ring_col;
	bool		nulls_first;
	bool		leaf_not_null;	/* the ring leaf cannot be NULL: the ring (NULLS LAST) serves an order that puts NULLs first */
	int			limit;
	int			offset;			/* topk: constant OFFSET (>= 0), or -1 for a runtime parameter */
	int			tie_col;		/* topk: the second ORDER BY leaf (never NULL, an integer or a time), 0: none */
	bool		tie_desc;
	int			ncols;
	int		   *col;
	List	   *map_meas;
	int			naggs;
	SiftAggCall  *agg;
	int			group_dim;		/* -1: none, else 0..SIFT_SCOPE_LAYOUT_DIMS-1 */
	Oid			group_dim_type;
	int			ngroup_dims;
	int			ngroup_key_dims;
	ScopeDimGroup *dim_groups;
	int			use_rollup;		/* -1: single dim, else 0..SIFT_SCOPE_LAYOUT_ROLLUPS-1 */
	int			ndim_filters;
	ScopeDimFilter *dim_filters;
	int			ndim_joins;
	ScopeDimJoin *dim_joins;
	List	   *join_filter_refs;
	uint32		dim_mask;
	bool		has_dim_usage;
	List	   *dim_strs;		/* List of String* for SDFLT_EQ_STR */
	int			nkey_rel_groups;
	int			nkey_rel_key_groups;
	ScopeKeyGroup *key_rel_groups;
	int			ntopk_dims;
	ScopeTopkDim *topk_dims;
	List	   *topk_dim_exprs;
	int			nperiods;		/* the windows are nperiods slices of nlo + nhi bounds, one read each (0: one window) */
	int			nlabels;
	List	   *period_labels;	/* the Consts of the labels of each period, a List each */
	Oid			fetch_index;	/* topk: the unique index of the facts its rows are fetched by for the columns no leaf holds */
	int			fetch_col;		/* topk: the index column of its key */
	bool		map_each;		/* CROSS JOIN LATERAL jsonb_each(map): expand stored complete map slots */
	bool		map_distinct_id;	/* runtime proof: active map slots map injectively per dim cell for count(DISTINCT id) */
	int			nmap_groups;	/* number of SCOPE_COL_MAP_KEY columns */
	int			nmap_active;	/* number of surviving stored map slots */
	uint8		map_slots[SIFT_SCOPE_LAYOUT_MEAS];
	uint32		map_agg_mask;	/* bit j: agg[j] reads active map slot rather than fixed attno */
	List	   *map_slot_vals;	/* nmap_active lists of nmap_groups pre-evaluated Consts */
	bool		has_member_cover;	/* runtime proof: fact.member = ANY(array) covers all live members */
	bool		has_member_rel;		/* runtime proof: materialized CTE child equals all live members */
	bool		has_member_subset;	/* with has_member_rel/has_cover_probe: prove M(K) subset D (covering semi-join) */
	bool		has_cover_probe;	/* runtime proof: 2-leg UNION covering semi-join proved via direct btree probes */
	Oid			cover_scope_ix;		/* sift_scope index OID matched to the covering 2-leg UNION */
	int32		cover_scope_ord;	/* scope ordinal within cover_scope_ix */
	int64		cover_key;			/* bound constant key of the covering 2-leg UNION */
	bool		fallback_final;		/* fallback child already outputs out->reltarget (HAVING + projection applied) */
	int			nlookups;			/* deferred unique lookup joins over retained scope keys */
	ScopeLookupJoin *lookups;
	int			nlookup_groups;
	int			nlookup_key_groups;
	ScopeLookupGroup *lookup_groups;
	int			nbin_bands;			/* GROUP BY CASE band histogram over bin_n[5] (0: none, 1..6) */
	int			bin_band_meas;		/* measure slot for bin bands (-1 when map_each uses active slot) */
	uint8		bin_band_masks[SCOPE_MAX_BIN_BANDS]; /* 6-bit mask per band: bits 0..4 = bin_n[0..4], bit 5 = nnull */
	List	   *bin_band_vals;		/* nbin_bands Consts: output label per band */
	bool		list_cube;			/* CROSS JOIN LATERAL jsonb_to_recordset over SEC_SCOPE_LIST_CUBE */
	uint8		lc_group_idx;
	uint8		lc_ngroup_strs;
	uint8		lc_group_str[SIFT_SCOPE_LAYOUT_LC_STR];
	uint8		lc_nfilters;
	ScopeListCubeFilter lc_filters[SCOPE_MAX_LC_FILTERS];
	List	   *lc_filter_vals;		/* List of String* constants for SLC_FLT_EQ/NE */
} ScopeSpec;
typedef struct SiftScopeMemberWeight
{
	Datum		member;
	uint32		count;
} SiftScopeMemberWeight;
typedef struct SiftScopeWeights
{
	SiftAggCol	col;
	FmgrInfo   *cmp;
	FmgrInfo   *hash;
	SiftScopeMemberWeight *entries;
	uint32		mask;
	int16		typlen;
	bool		byval;
	const int64 *sorted;
	uint32		nsorted;
} SiftScopeWeights;
#include "agg/accumulator.h"
#define sift_agg_scope_fold ((void (*)(const SiftScopeWeights *w, const SiftVec *member, SiftAggGroup *group, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args)) sift_vtbl_agg_plan_host_pg[251])
#define sift_agg_scope_emit ((void (*)(const SiftScopeWeights *w, const SiftVec *member, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args, SiftAggBatchFn emit, void *arg)) sift_vtbl_agg_plan_host_pg[249])
typedef struct ScopeDimRel
{
	RelOptInfo *rel;
	AttrNumber	pk_att;
	AttrNumber	fk_att;
	Oid			pk_type;
	Oid			pk_index;
	bool		left;
	bool		check_dup;
} ScopeDimRel;
typedef struct ScopePlan
{
	const SiftScopeOps *scope;	/* the scopes of the format the planner asks for */
	const SiftStoreOps *ops;	/* the format of the relation that keeps the scope, once a relation of it is found */
	PlannerInfo *root;
	RelOptInfo *fact;
	RelOptInfo *leaf;
	IndexOptInfo *leaf_index;
	RelOptInfo *pairs;
	IndexOptInfo *index;		/* the sift_col index of the facts; NULL when the facts are a sift_table */
	Relation	irel;
	Relation	summary;
	const IndexOptInfo *summary_index;
	const Oid  *table_opfamily; /* the operator families of the columns of a sift_table (by attribute) */
	SiftScopeLayout layout;
	SiftScopeLeg leg;
	Query	   *pairs_query;	/* the single-table sub-select or CTE the pairs are, NULL for the relation itself */
	Query	   *pairs_raw;		/* a sub-select or CTE of another form: it is the pairs of a scope of two paths when sift_agg_scope_matches says so (pairs_query then stands for it) */
	Expr	   *key_expr;
	Var		   *scan_key_var;	/* scan with by_key: the pairs scope-key Var emitted per scope key */
	List	   *lo_exprs;
	List	   *hi_exprs;
	List	   *lo_strats;
	List	   *hi_strats;
	Expr	   *month_expr;
	List	   *scan_tlist;
	ScopeSpec	spec;
	SiftAggSpec	scan_spec;				/* a scan of the facts: its spec and the columns of its tuple */
	SiftAggSpec	scan_top;		/* scan_spec by the attributes of the partitioned table, which the partitions that read alike share */
	List	   *fact_tlist;
	int			cap_aggs;
	int			cap_groups;
	int			cap_filters;
	int			cap_cols;
	Bitmapset  *f8_aggs;		/* the aggregates (by position) whose measure leaf holds floats: partitions that differ do not merge their cubes */
	bool		semi;			/* the pairs are the right side of a semi join: IN or EXISTS over them */
	bool		outer;			/* the pairs are joined by an outer or an anti join */
	const char *why;			/* why the pairs side the statement names is not the scope: the first reason a check found (sift.explain_why, arm scope) */
	bool		written_once;	/* the statement wrote IN or EXISTS over the pairs (a semi join, or the inner join PostgreSQL made of it) */
	bool		once;			/* a fact counts once: written_once, or the scope ord matched pairs of distinct members */
	bool		route;			/* the pairs only route the facts a dimension of the join keeps by them: the join runs as written, so no proof of it is asked */
	Index		folded;			/* the right side of a semi join the pairs make redundant (sift_agg_scope_folded_semi), 0: none */
	AttrNumber	folded_member_att;	/* > 0 when folded needs runtime subset proof M(K) subset D(folded) */
	Expr	   *dim_group_expr;
	List	   *dim_null_exprs;
	List	   *dim_flt_null_exprs;
	int			ndim_rels;
	ScopeDimRel *dim_rels;
	List	   *dim_set_exprs;	/* the arrays of SDFLT_IN_SET, in the plan's exprs after the window bounds */
	List	   *key_rel_group_exprs;
	Path	   *key_path;		/* the keys of the relations joined to the scope key, one column (NULL: none) */
	RelOptInfo *period_rel;		/* the VALUES the facts are joined to by their time leaf: a period each row (periods.c) */
	Expr	   *period_or;		/* the OR of windows of the time leaf: a period each arm */
	List	   *period_exprs;	/* the labels of the periods the statement groups by */
	const Var  *period_shift_var;	/* per-period INTERVALOID Var from period_rel on date_trunc(...) + p.iv */
	bool		period_shift_neg;
	RelOptInfo *map_rel;		/* LATERAL jsonb_each(map) RTE_FUNCTION rel (map_each.c) */
	List	   *map_out_exprs;	/* pure m.k expressions in GROUP BY / target */
	int			map_col;
	bool		map_is_text;
	bool		map_has_cuts;
	double		map_cuts[2];
	bool		has_map_distinct_id;
	bool		has_map_distinct_ent;
	Expr	   *member_cover_expr;	/* fact.member = ANY(array_expr) verified against live members */
	Path	   *member_cover_path;	/* materialized CTE scan emitting member column for live proof */
	AttrNumber	pairs_member_att;	/* resno of member column in materialized CTE targetList */
	int			nlookup_rels;
	ScopeLookupRel *lookup_rels;
	List	   *lookup_null_exprs;
	int			cap_lookup_groups;
	bool		has_distinct_agg;
	Expr	   *bin_band_expr;		/* GROUP BY CASE expression compiled into bin_band_* */
	int			bin_qual_meas;		/* fact-level bin filter measure (-1: none) */
	int			bin_qual_mask;		/* fact-level 6-bit bin filter mask */
	RelOptInfo *lc_rel;				/* LATERAL jsonb_to_recordset RTE_FUNCTION rel (list_cube.c) */
	int			lc_ncols;
	int8		lc_col_str[SCOPE_MAX_LC_COLS];
	int8		lc_col_val[SCOPE_MAX_LC_COLS];
} ScopePlan;
#define sift_agg_scope_runtime_stable_expr ((bool (*)(Node *r)) sift_vtbl_agg_plan_host_pg[263])
struct ArrayType;
struct SiftAggScanSrc;
extern Bitmapset *sift_agg_scope_parts_kept(const CustomScan *cs, PlanState *ps, int eflags);
extern ScopeSpec *sift_agg_scope_spec_unpack(const List *ints);
typedef struct SiftScopeSlice
{
	int			at;
	int			n;
} SiftScopeSlice;
typedef struct SiftScopeInputLayout
{
	SiftScopeSlice ps_dim_joins;
	int			ps_key_rel;			/* -1 when !sp->key_rel */
	int			ps_member_rel;		/* -1 when !sp->has_member_rel */
	SiftScopeSlice ps_lookups;
	int			expr_key;			/* -1 when !sp->key_given */
	SiftScopeSlice expr_lo;			/* Max(sp->nperiods, 1) * sp->nlo */
	SiftScopeSlice expr_hi;			/* Max(sp->nperiods, 1) * sp->nhi */
	SiftScopeSlice expr_dim_sets;
	SiftScopeSlice expr_dim_nulls;
	SiftScopeSlice expr_dim_flt_nulls;
	SiftScopeSlice expr_lookup_nulls;
	int			expr_limit;			/* -1 when !(sp->topk && sp->limit == 0) */
	int			expr_offset;		/* -1 when !(sp->topk && sp->offset < 0) */
	int			expr_member_cover;	/* -1 when !sp->has_member_cover */
	SiftScopeSlice expr_scan_params;	/* trailing scan params when sp->scan */
	int			n_exprs;
} SiftScopeInputLayout;
#define sift_agg_scope_input_layout ((void (*)(const ScopeSpec *sp, int n_ps, int n_exprs, SiftScopeInputLayout *out)) sift_vtbl_agg_plan_host_pg[252])
extern void sift_agg_scope_upper_paths(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);
typedef struct ScopeShow
{
	Relation	rel;
	const ScopeSpec *spec;
	const Expr *key;
	int64		nkeys;
	const char *fallback;
} ScopeShow;
struct ExplainState;
extern const char *sift_agg_scope_repair_reason(bool distinct, bool minmax, bool updated);
extern void sift_agg_scope_show(const ScopeShow *s, PlanState *ps, List *ancestors, struct ExplainState *es);
extern const char *const sift_agg_scope_why_subselect;
extern PGDLLIMPORT const CustomScanMethods sift_agg_scope_scan_methods;
typedef struct SiftScopeUnionProbe
{
	Oid			scope_ix;
	int32		scope_ord;
	int64		target_key;
	SiftScopeLeg legs[2];
	Relation	leg0_rel;
	Relation	leg0_idx;
	Relation	leg1_rel;
	Relation	leg1_idx;
	Relation	via_rel;
	Relation	via_idx;
	ExprState  *via_pred_state;
	Oid			l0_mtype;
	Oid			l0_ktype;
	Oid			l1_vtype;
	Oid			l1_ktype;
	Oid			via_mtype;
	Oid			via_vtype;
	bool		leg0_ok;
	bool		leg1_ok;
} SiftScopeUnionProbe;
extern PGDLLIMPORT const CustomScanMethods sift_agg_scope_union_semi_probe_methods;
#define sift_agg_union_semi_probe_paths ((void (*)(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra)) sift_vtbl_agg_plan_host_pg[299])
typedef struct SiftRsRtiSpan
{
	uint32		off;
	uint32		len;
} SiftRsRtiSpan;
typedef struct SiftRsSpecialJoin
{
	int			jointype;
	uint32		ojrelid;
	SiftRsRtiSpan min_lh;
	SiftRsRtiSpan syn_lh;
	SiftRsRtiSpan min_rh;
	SiftRsRtiSpan syn_rh;
} SiftRsSpecialJoin;
typedef struct SiftScopeRtiPool
{
	uint32	   *data;
	int			len;
	int			cap;
} SiftScopeRtiPool;
static inline Relids
sift_scope_base_expr_varnos(PlannerInfo *root, Node *n)
{
	Relids		vnos = pull_varnos(root, n);
	Relids		base = root != NULL ? bms_intersect(vnos, root->all_baserels) : bms_copy(vnos);
	bms_free(vnos);
	return base;
}
typedef enum ScopeTimeGrain
{
	SCOPE_GRAIN_MONTH = 0,
	SCOPE_GRAIN_YEAR = 1,
	SCOPE_GRAIN_DAY = 2,
	SCOPE_GRAIN_QUARTER = 3,
	SCOPE_GRAIN_WEEK = 4
} ScopeTimeGrain;
#define sift_agg_scope_expr_grain ((ScopeTimeGrain (*)(const Node *e)) sift_vtbl_agg_plan_host_pg[250])
#define sift_agg_scope_scalar_dim ((int (*)(const ScopePlan *p, const Node *n, SiftScopeLayoutDimKind *kind_out)) sift_vtbl_agg_plan_host_pg[264])
#define sift_agg_scope_add_dim_filter ((bool (*)(ScopePlan *p, ScopeDimFilter flt)) sift_vtbl_agg_plan_host_pg[247])
#define sift_agg_scope_const_lists_equal ((bool (*)(const List *a, const List *b)) sift_vtbl_agg_plan_host_pg[248])
typedef struct SiftAggMarker
{
	int			ord;			/* the scope the marker reads (-1: none) */
	int			member_col;		/* the index column of the member */
	Const	   *keys;			/* int8 or int8[] */
	const char *why;			/* why a marker of the scan stays a filter while none is read (NULL: none stays) */
	const char *left;			/* why a marker stays a filter beside the one that is read */
	Expr	   *qual;			/* the run's: the members as a qual of indexqual */
	const struct SiftScopeRouter *router;
	int64		members;
	int64		units_skipped;
} SiftAggMarker;
extern List *sift_agg_marker_pack(const SiftAggMarker *m);
extern SiftAggMarker *sift_agg_marker_unpack(const List *l);
extern void sift_agg_marker_begin(SiftAggSpec *spec, EState *estate, int eflags);
struct AggPlan;
struct SiftAggScanSrc;
struct SiftAggStarRun;
struct SiftScopeRouter;
typedef struct SiftAggScopeRoute
{
	Oid			summary_oid;
	int			ord;			/* the scope of the index whose summary routes the scan */
	Expr	   *keys;			/* the key the statement binds the pairs to, or an array of keys: integers */
	int			dim;
	bool		joined;
	bool		once;			/* a semi join: a fact counts once, whatever the pairs of its member */
	int			member_col;		/* the planner's: 1-based index column of the member (not packed) */
	double		share;			/* the planner's: kept granule share; < 0 before computed */
	const char *why;			/* the planner's: why the route keeps every granule (not packed) */
	const struct SiftScopeRouter *router;	/* the run's: NULL when the summary cannot route */
	Oid			active_summary_oid;	/* the run's: sibling summary that built router (InvalidOid: summary_oid) */
	int			active_ord;
	int64		kept;
	int64		total;
	struct SiftAggScopeRoute *next; /* additional scope routes to intersect with this route */
} SiftAggScopeRoute;
extern double sift_agg_scope_plan_route_share(const struct AggPlan *p, double join_share);
extern List *sift_agg_scope_route_pack(const SiftAggScopeRoute *r);
extern SiftAggScopeRoute *sift_agg_scope_route_unpack(const List *l);
#define sift_agg_scope_route_same ((bool (*)(const SiftAggScopeRoute *a, const SiftAggScopeRoute *b)) sift_vtbl_agg_plan_host_pg[260])
extern int sift_agg_route_keys(Oid type, Datum value, int64 *stack, int capacity, int64 **out);
extern bool sift_agg_defer_route_init;
extern void sift_agg_scope_route_begin(SiftAggSpec *spec, PlanState *ps, int eflags);
extern void sift_agg_scope_route_bind_star(SiftAggSpec *spec, struct SiftAggScanSrc *sources, int nsources, struct SiftAggStarRun *star, Snapshot snap, MemoryContext cx);
extern void sift_agg_scope_route_clear_star(SiftAggSpec *spec, struct SiftAggScanSrc *sources, int nsources);
extern const struct SiftScopeRouter *sift_agg_scope_router(const SiftAggSpec *spec);
static inline SiftRsRtiSpan
sift_scope_rti_pool_add(SiftScopeRtiPool *pool, const Bitmapset *bms)
{
	SiftRsRtiSpan sp = {(uint32) pool->len, 0};
	int			r = -1;
	while ((r = bms_next_member(bms, r)) >= 0)
	{
		if (pool->len == pool->cap)
		{
			pool->cap = pool->cap == 0 ? 32 : pool->cap * 2;
			pool->data = pool->data ? repalloc_array(pool->data, uint32, pool->cap) : palloc_array(uint32, pool->cap);
		}
		pool->data[pool->len++] = (uint32) r;
		sp.len++;
	}
	return sp;
}
static inline bool
sift_scope_rel_has_placeholder(const PlannerInfo *root, Index relid)
{
	foreach_node(PlaceHolderInfo, ph, root->placeholder_list)
		if (bms_is_member(relid, ph->ph_eval_at) || bms_is_member(relid, ph->ph_var->phrels))
			return true;
	return false;
}
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/planner.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rls.h"
#include "core/ffi.h"
#include "core/sift.h"
#include "agg/ffi.h"
#include "agg/ext.h"
#include "agg/planning.h"
#include "agg/expr/pg.h"
#include "col/ffi.h"
#include "core/compat.h"
#include "core/cachebudget.h"
#include "core/scan_types.h"
extern planner_hook_type cte_prev_planner_hook;
#define cte_runs_agg_scan ((bool (*)(const PlannedStmt *stmt)) sift_vtbl_agg_plan_host_pg[13])
extern PlannedStmt *cte_plan_query(SIFT_PLANNER_PARAMS);
extern PlannedStmt *cte_plan_plain_in(SIFT_PLANNER_PARAMS, MemoryContext caller, MemoryContext *plain_cx, CteWalk *w, Query *postgres, bool scope_inline, bool isolate);
extern Query *cte_prepare_cte_variant(const Query *parse, MemoryContext caller, const char *cx_name, bool has_cte, bool mark_dimensions, CteWalk *w, MemoryContext *cx_out);
extern PlannedStmt *cte_plan_cte_alternative(SIFT_PLANNER_PARAMS, Query *alt_orig, CteWalk *w, MemoryContext caller, MemoryContext cx, PlannedStmt **plain_out, MemoryContext *plain_cx, MemoryContext *best_cx, Query *postgres);
extern PlannedStmt *cte_plan_dimension_alternative(SIFT_PLANNER_PARAMS, const Query *orig_parse, CteWalk *w, bool mark_dimensions, MemoryContext cx, PlannedStmt *plain, PlannedStmt **plain_out, MemoryContext *plain_cx);
extern PlannedStmt *cte_plan_lateral_share_alternative(SIFT_PLANNER_PARAMS, Query *lat, MemoryContext lcx,
													   ScanMemo *memo, const SiftJoinOrigins *join_origins,
													   MemoryContext caller, PlannedStmt *best,
													   MemoryContext best_cx, const PlannedStmt *plain);
extern PlannedStmt *cte_plan_union_buckets_alternative(SIFT_PLANNER_PARAMS, MemoryContext caller);
#include "core/host.h"
#include "access/skey.h"
#include "utils/relcache.h"
#include "executor/tuptable.h"
#include "utils/typcache.h"
#include "executor/executor.h"
#include "access/genam.h"
#include "utils/sortsupport.h"
typedef struct SiftStarRadix
{
	MemoryContext cx;
	SiftSpillSet *parts;		/* radix-partitioned non-NULL-key rows (nparts partitions) */
	SiftSpillSet *nulls;		/* 1-partition spill set for NULL-key rows of preserved dims */
	uint32		nparts;
	uint32		nnull;
	uint64		nrows;
	uint64		bytes;
	uint8	   *scan_buf;
	uint32		scan_cap;
	SiftBytes	rec;
	bool		has_pending;
	SiftStarRow pend_row;
	MemoryContext pend_cx;
} SiftStarRadix;
typedef void (*SiftStarUnmatchedFn) (void *ctx, int d, const SiftStarDim *batch);
extern bool sift_agg_star_fit_raw_push(const SiftAggXDim *xd, const SiftStarDim *d, int k, SiftStarPush push, SiftStarPush *out);
extern bool sift_agg_star_fit_push(const SiftAggXDim *xd, const SiftStarDim *d, int k, SiftStarPush *out);
struct SiftStarDim;
struct SiftStarProbe;
typedef struct SiftStarLazy SiftStarLazy;
#define sift_star_lazy_probe ((uint32 (*)(struct SiftStarDim *d, const struct SiftStarProbe *p, uint32 *match)) sift_vtbl_agg_plan_host_pg[425])
extern void sift_star_lazy_close(SiftStarLazy *lz);
typedef struct StarCell
{
	SiftStarCls cls;
	Oid			typid;
	bool		native;
	int16		typlen;
} StarCell;
typedef struct StarRead
{
	SiftStarShape shape;
	StarCell	key[SIFT_STAR_MAX_KEYS];
	StarCell	pay[SIFT_STAR_MAX_PAY];
	TypeCacheEntry *range_tc;
} StarRead;
typedef struct SiftAggStarRun SiftAggStarRun;
struct CustomScanState;
struct SiftAggFirstRow;
struct SiftAggScanSrc;
typedef enum SiftStarOpen
{
	SSO_DONE,					/* no pass is left */
	SSO_EMPTY,					/* the pass joins no fact row: an inner join of a dimension with no row of it */
	SSO_SCAN					/* the dimensions of the pass are read: scan the fact table */
} SiftStarOpen;
extern SiftAggStarRun *sift_agg_star_begin(const SiftAggExt *x, PlanState *const *children, struct CustomScanState *css, struct SiftAggFirstRow *first, MemoryContext cx);
extern void sift_agg_star_fact(SiftAggStarRun *r, const SiftAggSpec *spec, const SiftAggFoundFact *fact, const struct SiftAggScanSrc *src);
extern bool sift_agg_star_found_col(const SiftAggStarRun *r, int d, SiftAggCol *col);
extern SiftStarOpen sift_agg_star_open(SiftAggStarRun *r, uint32 pass, uint32 scans);
extern void sift_agg_star_open_raw(SiftAggStarRun *r);
extern bool sift_agg_star_next_raw(SiftAggStarRun *r);
extern PlanState *sift_agg_star_dim_ps(const SiftAggStarRun *r, int d);
extern const List *sift_agg_star_dim_states(const SiftAggStarRun *r);
extern bool sift_agg_star_joins_none(const SiftAggStarRun *r);
extern void sift_agg_star_scan_end(SiftAggStarRun *r, SiftAggPipe *p);
extern ScanKey sift_agg_star_scan_keys(SiftAggStarRun *r, Relation index, ScanKey keys, int nkeys, uint32 in_max, int *n);
extern int	sift_agg_star_attr_pushes(const SiftAggStarRun *r, int *att, const SiftAggXDim **xdim, const SiftStarDim **dim, int *key, SiftStarPush *push);
extern int	sift_agg_star_elem_pushes(const SiftAggStarRun *r, int *elem, const SiftStarDim **dim, int *key, SiftStarPush *push);
extern void sift_agg_star_attach(const SiftAggStarRun *r, SiftAggPipe *p);
extern bool sift_agg_star_one_pass(const SiftAggStarRun *r);
extern const SiftStarDim *sift_agg_star_dim_try(const SiftAggStarRun *r, int d);
#define STAR_MAX_PARTS	(1 << 16)
typedef struct SiftAggFirstRow
{
	PlanState  *ps;
	Relation	heap;
	ExprState  *qual;
} SiftAggFirstRow;
typedef struct StarPassDim
{
	uint32		part;
	uint32		nparts;
	uint32		chunk;
	bool		chunk_more;		/* streaming chunks of part: more rows remain in the open cursor or pend_row */
	bool		keyed;			/* a chunked outer, semi or anti dim also runs a distinct-keys pass */
	bool		in_keys;		/* currently on the distinct-keys pass of the chunked part */
	bool		dirty;			/* the part or chunk of the pass is not the one the table holds */
	bool		any_row;		/* at least one tuple read from the plan (even with NULL join key) */
} StarPassDim;
struct SiftAggStarRun
{
	const SiftAggExt *x;
	CustomScanState *css;		/* parent scan state for lazy-initializing worker dim plans */
	SiftAggFirstRow *first;		/* the fact rows PostgreSQL reads when a dimension has no row (agg/star/ffi.h) */
	PlanState  *ps[SIFT_STAR_MAX_DIMS];
	struct SiftAggDimLeaves *leaves[SIFT_STAR_MAX_DIMS];	/* the rows of the plan from the leaves of an index of its table; NULL: from the plan */
	SiftStarDim dim[SIFT_STAR_MAX_DIMS];
	bool		have[SIFT_STAR_MAX_DIMS];
	StarPassDim pass[SIFT_STAR_MAX_DIMS];
	bool		read[SIFT_STAR_MAX_DIMS];	/* the plan has run: it is rescanned before it runs again */
	SiftAggFoundFact fact;		/* the fact scan whose found flags may answer a dimension (ops NULL: none) */
	const struct SiftAggScanSrc *fact_src;	/* fact scan source for lazy unnest safety checks (NULL when partitioned) */
	SiftAggFound *found[SIFT_STAR_MAX_DIMS];
	SiftAggFoundStats fstats;
	SiftKeyedDim *keyed_read;
	SiftDimTry *dc[SIFT_STAR_MAX_DIMS];	/* what the pass may keep of the dimension (agg/ffi.h) */
	bool		kept[SIFT_STAR_MAX_DIMS];	/* the table is an entry of the cache: pinned until the tables are freed, not freed with them */
	uint32		hits;			/* the dimensions read from the cache, and those read from the plan to be kept */
	uint32		built;
	bool		shared[SIFT_STAR_MAX_DIMS];	/* the table is the statement's, shared with the other nodes that join the same relation (agg/join/ffi.h): not this node's to free */
	uint32		nshared;		/* the tables another node had read */
	SiftStarRadix *radix[SIFT_STAR_MAX_DIMS];
	int			deferred;
	bool		pair_empty;
	uint32		passes;
	uint32		nulls[SIFT_STAR_MAX_DIMS];
	uint32		key_filters;	/* the columns of the fact table the keys of a dimension filtered in its last scan (sift_agg_star_scan_keys) */
	uint32		scans_left;		/* the scans of the fact table the pass still has to read */
	uint64		budget;			/* total hash_mem/2 budget shared dynamically across dimensions */
	uint64		bytes, tracked_dim;
	SiftAggBudget *exec_budget;
	double		unfiltered_fact_rows;
	MemoryContext qcx;			/* the query: the plans of the dimensions allocate their scans in it */
	MemoryContext cx;			/* the tables */
	MemoryContext rowcx;		/* one row of a plan */
	SiftMemTracker mt;			/* agg_lookup: the tables of the pass, held to half of hash_mem */
};
typedef struct LazyMemoKey
{
	int64		ival[SIFT_STAR_MAX_KEYS];
	uint32		soff[SIFT_STAR_MAX_KEYS];
	uint32		slen[SIFT_STAR_MAX_KEYS];
} LazyMemoKey;
typedef struct LazyMemoEntry
{
	uint64		hash;
	uint32		row;			/* 0 = cached miss, >= 1 = 1-based row in SiftStarDim */
	bool		used;
	LazyMemoKey key;
} LazyMemoEntry;
typedef struct LazySharedEnt
{
	uint64		hash;
	bool		used;
	bool		found;
	ItemPointerData tid;
	uint32		pay_valid;
	LazyMemoKey key;
	bool		pay_null[SIFT_STAR_MAX_PAY];
	int64		pay_i[SIFT_STAR_MAX_PAY];
	uint32		pay_off[SIFT_STAR_MAX_PAY];
	uint32		pay_len[SIFT_STAR_MAX_PAY];
} LazySharedEnt;
typedef struct LazySpec
{
	Oid			heap_relid, index_relid;
	ScanDirection dir;
	int			nkeys, ntb, nconst;
	AttrNumber	key_attnum[SIFT_STAR_MAX_KEYS];
	Oid			key_typid[SIFT_STAR_MAX_KEYS], key_coll[SIFT_STAR_MAX_KEYS];
	uint8		key_cls[SIFT_STAR_MAX_KEYS];
	AttrNumber	tb_attnum[SIFT_STAR_MAX_KEYS];
	Oid			tb_op[SIFT_STAR_MAX_KEYS], tb_coll[SIFT_STAR_MAX_KEYS];
	bool		tb_nulls_first[SIFT_STAR_MAX_KEYS];
	List	   *qual_nodes;
} LazySpec;
typedef struct LazyShared
{
	struct LazyShared *next;
	MemoryContext cx;
	Snapshot	snapshot;
	LazySpec	spec;
	int			npay;
	AttrNumber	pay_attnum[SIFT_STAR_MAX_PAY];
	uint8		pay_cls[SIFT_STAR_MAX_PAY];
	LazySharedEnt *ht;
	uint32		cap, used;
	char	   *arena;
	uint64		arena_used, arena_cap, budget;
} LazyShared;
struct SiftStarLazy
{
	MemoryContext cx, dim_cx, probe_cx;
	Relation	heap, index;
	bool		close_index;
	PlanState  *limit_ps, *iss_ps;
	Snapshot	snapshot;
	LazySpec	spec;
	IndexScanDesc iscan;
	IndexScanDesc range_iscan;
	bool		can_range;
	RegProcedure range_ge_proc, range_le_proc;
	TupleTableSlot *slot, *best_slot;
	ExprContext *econtext;
	ExprState  *qual;
	StarRead	rd;
	int			npay;
	ScanKeyData const_skey[SIFT_STAR_MAX_KEYS];
	AttrNumber	idx_col[SIFT_STAR_MAX_KEYS];
	uint8		col_to_key[SIFT_STAR_MAX_KEYS];
	RegProcedure key_eq_proc[SIFT_STAR_MAX_KEYS];
	AttrNumber	pay_attnum[SIFT_STAR_MAX_PAY];
	SortSupportData tb_ssup[SIFT_STAR_MAX_KEYS];
	LazyMemoEntry *memo;
	uint32		memo_cap;
	uint32		memo_used;
	char	   *memo_arena;
	uint64		memo_arena_used, memo_arena_cap, orig_budget;
	LazyShared *shared;
	bool		shared_hit;
	int8		shared_pay_map[SIFT_STAR_MAX_PAY];
	uint32		shared_pay_mask;
};
#endif /* SIFT_AGG_STAR_FFI_H */
