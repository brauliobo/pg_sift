/*
 * agg/scope/scope.h - the planner of the scope aggregate of Sift Aggregate (plan.c, keys.c, match.c): a join of the facts with the pairs of a scope of the relation that keeps a summary of it, answered
 * from the summary by the executor of the format that owns the relation (SiftScopeOps.exec). The planner reaches the format through SiftScopeOps only; the plan carries the statement as a spec.
 */
#ifndef SIFT_AGG_SCOPE_SCOPE_H
#define SIFT_AGG_SCOPE_SCOPE_H

#include "postgres.h"

#include "datatype/timestamp.h"
#include "nodes/execnodes.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"
#include "nodes/pg_list.h"

#include "agg/engine.h"
#include "agg/scope/lookup.h"
#include "col/scope/scope.h"
#include "core/cmp.h"
#include "core/store/ops.h"

/* Nonnegative columns name aggregates. Negative columns select the other scan outputs. */
#define SCOPE_COL_KEY		(-1)
#define SCOPE_COL_MONTH		(-2)
#define SCOPE_COL_KEYS		(-3)
#define SCOPE_COL_HEAP		(-4)
#define SCOPE_COL_MEMBER	(-5)

typedef enum ScopeColKind
{
	SCOPE_COL_DIM,
	SCOPE_COL_KEY_REL_GROUP,
	SCOPE_COL_TOPK_DIM,
	SCOPE_COL_MAP_KEY,
	SCOPE_COL_PERIOD,
	SCOPE_COL_LOOKUP,
	SCOPE_COL_BIN_BAND,
	SCOPE_COL_LC_STR,
	SCOPE_COL_KIND_COUNT
} ScopeColKind;

static inline int
scope_col_slot(ScopeColKind kind, int idx)
{
	Assert(idx >= 0 && idx <= (PG_INT32_MAX - 6 - kind) / SCOPE_COL_KIND_COUNT);
	return -6 - (int) kind - idx * SCOPE_COL_KIND_COUNT;
}

static inline int
scope_col_idx(int col, ScopeColKind kind)
{
	const int64	slot = -6 - (int64) col;

	return slot >= 0 && slot % SCOPE_COL_KIND_COUNT == kind ? (int) (slot / SCOPE_COL_KIND_COUNT) : -1;
}

#define SCOPE_TOPK_MAX	1000
#define SCOPE_MAX_BIN_BANDS 6
#define SCOPE_MAX_LC_FILTERS 16
#define SCOPE_MAX_LC_COLS 32

typedef enum ScopeLcFilterOp
{
	SLC_FLT_EQ = 0,
	SLC_FLT_NE = 1,
	SLC_FLT_IS_NULL = 2,
	SLC_FLT_IS_NOT_NULL = 3
} ScopeLcFilterOp;

typedef struct ScopeListCubeFilter
{
	uint8		str_idx;
	uint8		op;
	uint8		is_where;
	int16		val_idx;
} ScopeListCubeFilter;
#define SCOPE_FCLAUSE_DIST_DIM 0x0400
#define SCOPE_FCLAUSE_DIST_NOTNULL 0x0800
#define SCOPE_FCLAUSE_ARR_FLAG 0x1000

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

static inline bool
sift_agg_sorted_member(const int64 *v, uint32 n, int64 key)
{
	uint32		i;

	if ((uint64) v[n - 1] - (uint64) v[0] == n - 1)
		return (uint64) key - (uint64) v[0] < n;
	i = sift_i64_lower_bound(v, n, key);
	return i < n && v[i] == key;
}

#include "agg/acc.h"
extern void sift_agg_scope_fold(const SiftScopeWeights *w, const SiftVec *member, SiftAggGroup *group, const SiftBatchSel *bs,
							   SiftVec *const *keys, SiftVec *const *args);
extern void sift_agg_scope_emit(const SiftScopeWeights *w, const SiftVec *member, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args, SiftAggBatchFn emit,
								void *arg);
extern uint32 sift_agg_scope_weight_i64(const SiftScopeWeights *w, int64 key);
extern uint32 sift_agg_scope_weight_str(const SiftScopeWeights *w, const char *s, int len);
extern bool sift_agg_scope_scale_acc(const SiftAggCall *a, AggAcc *acc, uint32 mult);
extern bool sift_agg_scope_spec_scalable(const SiftAggSpec *spec);

/* The statement of the scope planner: the relations it joins, the scope that answers them and the spec the plan carries */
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

/* The statement binds the keys of the summary: by an expression, or by the relations it joins to the key (intersected with the keys it names) */
static inline bool
sift_agg_scope_keys_bound(const ScopeSpec *s)
{
	return s->key_given || s->key_rel;
}

/* ... and they may be several, read as a list */
static inline bool
sift_agg_scope_keys_listed(const ScopeSpec *s)
{
	return s->key_array || (s->key_rel && !s->key_given);
}

static inline bool
sift_agg_scope_has_member_lookup(const ScopeSpec *s)
{
	for (int k = 0; k < s->nlookups; k++)
		for (int j = 0; j < s->lookups[k].nkeys; j++)
			if (s->lookups[k].keys[j].kind == SCOPE_LKEY_MEMBER)
				return true;
	return false;
}

/* key_rels.c: `facts JOIN pairs ON member JOIN keys ON keys.id = pairs.key [JOIN ...]` read from the summary of the keys the relations joined to the key give */
extern bool sift_agg_scope_try_key_rels(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra);

/* keys.c: the key the statement binds the pairs to, and the attribute of the pairs relation a Var of the pairs side is */
extern AttrNumber sift_agg_scope_pairs_attno(const ScopePlan *p, const Var *v);
/* the attribute of the pairs relation column att of the pairs side is: its own, or the one the sub-select or CTE takes its output att from */
extern AttrNumber sift_agg_scope_pairs_col(const ScopePlan *p, AttrNumber att);
/* the equality of ec compares a member of type type as the scope keys it */
extern bool sift_agg_scope_member_equality(const EquivalenceClass *ec, Oid type);
extern bool sift_agg_scope_key_var(const ScopePlan *p, const Node *n);
extern bool sift_agg_scope_key_filter(ScopePlan *p);
extern bool sift_agg_scope_key_bound(ScopePlan *p);
extern bool sift_agg_scope_key_count(const ScopePlan *p, const Aggref *a);
extern bool sift_agg_scope_distinct_count(ScopePlan *p, const Aggref *a, SiftAggCall *g);
extern bool sift_agg_scope_key_count_ok(const ScopePlan *p, int nparts);
extern bool sift_agg_scope_scan_by_key_ok(const ScopePlan *p, const RelOptInfo *out, const GroupPathExtraData *extra, bool *by_key, Var **key_var);
extern bool sift_agg_scope_runtime_stable_expr(Node *r);
extern bool sift_agg_scope_bin_filter(ScopePlan *p, const Node *n, int *meas, int *mask);
/* The predicate of count(CASE WHEN pred THEN c END) of a constant c or sum(CASE WHEN pred THEN 1 ELSE 0 END) of integers, which count the rows count(*) FILTER (WHERE pred) does; NULL: none */
extern const Node *sift_agg_scope_case_count(const Aggref *a, SiftAggKind kind);

/* window.c: time window predicates and date_trunc('month', ...) group expressions */
extern bool sift_agg_scope_compile_window_qual(ScopePlan *p, OpExpr *op);
extern bool sift_agg_scope_month_group(ScopePlan *p, Node *g);

/* match.c: the pairs side and the scope of the relation that summarizes it */
extern bool sift_agg_plain_table(const RangeTblEntry *rte);
extern bool sift_agg_scope_plain_relation(PlannerInfo *root, RelOptInfo *rel);
extern bool sift_agg_scope_pairs_ok(ScopePlan *p);
extern bool sift_agg_scope_pairs_joined(ScopePlan *p);
extern bool sift_agg_scope_outer_join(const PlannerInfo *root);
extern Index sift_agg_scope_folded_semi(PlannerInfo *root, Relids rels);
extern bool sift_agg_scope_rel_is_semi(PlannerInfo *root, Index rti);
extern bool sift_agg_scope_reads_rel(Node *n, Oid *rel);
typedef struct SiftScopeSemi
{
	Relids		base;			/* input_rel->relids intersected with root->all_baserels */
	Relids		rels;			/* fresh copy of base without folded (when folded != 0) */
	Index		folded;			/* folded semi-join RTE index, or 0 */
	AttrNumber	folded_att;		/* > 0 when folded requires runtime subset proof M(K) subset D(folded) */
} SiftScopeSemi;

extern void sift_agg_scope_resolve_semi(const SiftScopeOps *scope, PlannerInfo *root, const RelOptInfo *input_rel, SiftScopeSemi *out);
extern bool sift_agg_scope_attach_cover_semi(ScopePlan *p);
extern bool sift_agg_scope_semi_ok(ScopePlan *p);
extern bool sift_agg_scope_table_usable(ScopePlan *p);
extern bool sift_agg_scope_index_usable(ScopePlan *p, const IndexOptInfo *ix);
extern bool sift_agg_scope_candidate(ScopePlan *p, RelOptInfo *rel, IndexOptInfo *ix);
extern void sift_agg_scope_open(ScopePlan *p);
extern void sift_agg_scope_close(ScopePlan *p);
extern int sift_agg_scope_count(const ScopePlan *p);
extern bool sift_agg_scope_matches(ScopePlan *p, int ord);
/* A sub-select or CTE with some form that sets the pairs of scope key K: the first path with its predicate, on its own; NULL and why it is not (*why NULL: no reason of its form). once: the
 * statement counts a member once (IN, EXISTS), so a UNION ALL of the paths is their pairs too */

struct ArrayType;
struct SiftAggScanSrc;
extern void sift_agg_scope_member_key(ScanKey key, AttrNumber col, struct ArrayType *members);
extern bool sift_agg_par_shareable(const SiftAggSpec *spec);
/* members NULL: the scan keys hold no member array, the scope weights of the spec pick the rows; *why: the reason it launched no worker (NULL: none to tell) */
extern int sift_agg_par_run(const struct SiftAggScanSrc *src, SiftAggGroup *group, struct ArrayType *members, AttrNumber member_col, Snapshot snap, SiftAggScanStats *stats, const char **why);

/* path.c; sift_agg_scope_parts_kept: the partitions of a scope node the steps that prune them keep as it begins, by their place (every one without steps; NULL: none) */
extern void sift_agg_scope_add_path(List *parts, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra);
extern Bitmapset *sift_agg_scope_parts_kept(const CustomScan *cs, PlanState *ps, int eflags);

/* plan.c */
extern int	sift_agg_scope_index_col(const ScopePlan *p, const Var *v);
extern int	sift_agg_scope_measure_of(ScopePlan *p, const Expr *arg);
extern Oid	sift_agg_scope_opfamily(const ScopePlan *p, int col);
extern AttrNumber sift_agg_scope_fact_attno(const ScopePlan *p, int col);
extern bool sift_agg_scope_fact_ok(PlannerInfo *root, RelOptInfo *rel);
extern bool sift_agg_scope_compile_summary_rel(ScopePlan *p, GroupPathExtraData *extra, RelOptInfo *out);
extern List *sift_agg_scope_spec_pack(const ScopeSpec *s);
extern ScopeSpec *sift_agg_scope_spec_unpack(const List *ints);

/* periods.c: the windows of a VALUES join or of an OR of the time leaf, a read each, and the labels that tell their tuples apart */
extern List *sift_agg_scope_period_rel_rows(PlannerInfo *root, const RelOptInfo *rel);
extern bool sift_agg_scope_try_periods(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra, const SiftScopeSemi *semi);
extern void sift_agg_scope_periods_begin(ScopePlan *p);
extern int	sift_agg_scope_period_col(ScopePlan *p, const Node *n);
extern bool sift_agg_scope_compile_periods(ScopePlan *p);

/* dim_compose.c: non-BOOL scope dims, rollups, and small-dim join composition */
extern bool sift_agg_scope_try_dim_compose(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra);
extern bool sift_agg_scope_compile_dim_joins(ScopePlan *p);
extern List *sift_agg_scope_dim_join_paths(ScopePlan *p);
extern bool sift_agg_scope_compile_dim_group(ScopePlan *p, Node *g);
extern bool sift_agg_scope_compile_dim_qual(ScopePlan *p, Expr *clause);
extern bool sift_agg_scope_compile_arr_filter(ScopePlan *p, const Node *filter, int *fclause_out);
extern bool sift_agg_scope_is_dim_col(const ScopePlan *p, int col);
extern bool sift_agg_scope_finalize_dims(ScopePlan *p);
extern List *sift_agg_scope_dim_pack(const ScopeSpec *s);
extern int sift_agg_scope_add_dim_group(ScopePlan *p);
extern void sift_agg_scope_dim_unpack(const List *packed, ScopeSpec *s);

/* Checked custom_plans/custom_ps and custom_exprs spans derived purely from ScopeSpec. */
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

/* The paths of the scope aggregate over the relations of the format whose scopes are scope, for SiftScopeOps.upper_paths, .topk_paths and .route_key */
extern List *sift_agg_scope_exprs(const ScopePlan *p);
extern void sift_agg_scope_input_layout(const ScopeSpec *sp, int n_ps, int n_exprs, SiftScopeInputLayout *out);
extern void sift_agg_scope_read_price(const ScopePlan *p, Path *path);
extern double sift_agg_scope_candidate_cost(const ScopePlan *p);
extern void sift_agg_scope_out_price(const ScopePlan *p, double rows, Path *path);
/* The cheapest sorted plan of the ordered relation out that is no scope read, for the first limit rows (-1: all), out of its list: the child the read runs when the summary cannot answer */
extern Path *sift_agg_scope_take_child(RelOptInfo *out, double limit);
extern bool sift_agg_scope_alike(const ScopePlan *a, const ScopePlan *b);
/* the fact scan of a members scan: none when a condition of the fact table may raise, as the members narrow its rows ahead of it (agg_rinfos_may_raise) */
extern bool sift_agg_scope_compile_scan_fact(ScopePlan *p, GroupPathExtraData *extra, RelOptInfo *out);

extern void sift_agg_scope_upper_paths(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);
extern void sift_agg_scope_topk_paths(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
/* The scope of the index ix of the facts that summarizes the pairs relation the statement joins by member (fact column fact_att = pairs column pairs_att) and binds to integer keys: its ordinal
 * and the expression of the keys (one key, or an array of them) */
extern bool sift_agg_scope_route_key(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *fact, RelOptInfo *pairs, IndexOptInfo *ix, AttrNumber fact_att, AttrNumber pairs_att, int *ord,
									 Expr **keys, Oid *summary);
extern bool sift_agg_scope_route_member(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *fact, RelOptInfo *dim, IndexOptInfo *ix, AttrNumber fact_att, int *ord, Oid *summary);
extern int	sift_agg_scope_route_members(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *fact, RelOptInfo *dim, IndexOptInfo *ix, AttrNumber fact_att, int *ords, Oid *summaries, int cap);

/* rewrite.c: the statement with ARRAY(SELECT ..) over a scope relation as IN and a table of keys as an array of them, rewritten in place; false when it has neither */
extern bool sift_agg_scope_rewrite(Query *q);
extern List *sift_scope_read_indexes(Relation heap);

/* show.c: the EXPLAIN lines of a node of the scope aggregate: its relation and spec, the expression of its keys (NULL: none named), the keys of its run (-1: not run), why it ran the join (NULL: it did not) */
typedef struct ScopeShow
{
	Relation	rel;
	const ScopeSpec *spec;
	const Expr *key;
	int64		nkeys;
	const char *fallback;
} ScopeShow;

struct ExplainState;
/* The keys a constant names: one, or the distinct elements of an array that are not NULL */
extern int	sift_agg_scope_const_keys(const Const *c);
extern const char *sift_agg_scope_repair_reason(bool distinct, bool minmax, bool updated);
extern void sift_agg_scope_show(const ScopeShow *s, PlanState *ps, List *ancestors, struct ExplainState *es);
/* The lines of a member scan that ran: its workers, the rows it checked against the heap, and with EXPLAIN (SIFT) its granules and why it ran in one process */
extern void sift_agg_scope_show_scan(const SiftAggScanStats *stats, int workers, const char *serial_because, bool unnest, struct ExplainState *es);

/* unread.c: why the statement, which holds a relation of a scope of an index of a table it scans, reads no scope summary (NULL: it reads one, or holds none) */
extern const char *sift_agg_scope_unread(const PlannedStmt *ps);
/* unread.c: why the statement reads no scope when the plan reads its scope relation where the planner of the scope does not see it (a sub-plan, a lateral sub-select, partitions); NULL: none */
extern const char *sift_agg_scope_placed(const PlannedStmt *ps);
/* unread.c: does the plan read a scope summary (a node of the scope aggregate, or a scan its scope route prunes) */
extern bool sift_agg_scope_planned(const PlannedStmt *ps);
extern bool sift_agg_scope_scan_planned(const PlannedStmt *ps);

/* shape.c: why a join of more than two relations that holds a scope relation reads no scope (NULL: no reason about the scope); the reason a sub-select of the scope relation gives */
extern const char *sift_agg_scope_shape_why(PlannerInfo *root, Relids rels);
extern const char *const sift_agg_scope_why_subselect;

/* scan.c: the executor of the plans that scan the facts of the members of a key (ScopeSpec.scan), for every format */
extern PGDLLIMPORT const CustomScanMethods sift_agg_scope_scan_methods;

/* union_semi_probe.c: narrow-driven semi-probe for IN (2-leg UNION) matching a sift_scope */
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
extern void sift_agg_union_semi_probe_paths(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra);
extern bool sift_agg_scope_match_union_probe(const Query *subq, Oid *scope_ix_out, int32 *scope_ord_out, int64 *key_out, Oid *key_type_out, Oid *via_rel_out);
extern bool sift_agg_scope_union_probe_open(SiftScopeUnionProbe *pr, Oid scope_ix, int32 scope_ord, int64 target_key);
extern bool sift_agg_scope_union_probe_has_member(const SiftScopeUnionProbe *pr, int64 member, ExprContext *econtext, Snapshot snap);
extern bool sift_agg_scope_union_probe_has_via_key(const SiftScopeUnionProbe *pr, int64 via_key, Snapshot snap);
extern void sift_agg_scope_union_probe_close(SiftScopeUnionProbe *pr);

/* match.c / cover.c: two-path union matching, nested-IN indirect arm, equivalent member coverage, and Top-N window reach */
extern bool sift_agg_scope_key_clause(const Node *c, int varno, AttrNumber attno, Expr **k);
extern Query *sift_agg_scope_cte_query(PlannerInfo *root, const RangeTblEntry *rte);
extern Query *sift_agg_scope_match_two_paths(const Query *q, const SiftScopeLeg legs[2], bool once, const char **why);
extern AttrNumber sift_agg_scope_union_key_col(const Query *u, const SiftScopeLeg *leg);
extern bool sift_agg_scope_nested_arm(const Query *b, const SiftScopeLeg *leg, Expr **key, const char **why);
extern bool sift_agg_scope_match_mat_cte(ScopePlan *p, const SiftScopeLeg *legs, int nlegs, Query **matched_out);
typedef bool (*ScopeJoinFlatten) (const JoinExpr *j, List **rtis, List **quals, void *arg);
extern List *sift_agg_scope_quals(const Node *quals);
extern bool sift_agg_scope_flatten(Node *n, List **rtis, List **quals, ScopeJoinFlatten join, void *arg);
typedef bool (*ScopeRouteMatch) (ScopePlan *p, void *arg);
extern bool sift_agg_scope_route_find(ScopePlan *p, IndexOptInfo *ix, AttrNumber fact_att, Oid *summary, ScopeRouteMatch match, void *arg);
extern bool sift_agg_scope_route_match_query(ScopePlan *p, int ord, AttrNumber fact_att, AttrNumber pairs_att, Expr **keys_out);
extern bool sift_agg_scope_compile_member_cover(ScopePlan *p, Expr *clause);
extern bool sift_agg_scope_topk_in_reach(const ScopePlan *p);
extern bool sift_agg_scope_key_state(const ScopePlan *p, bool *published, int *dirty_members, double *dirty_lookup_pages);
extern bool sift_agg_scope_out_float_sum_has_nan(const PlannerInfo *root, const RelOptInfo *out);

#endif							/* SIFT_AGG_SCOPE_SCOPE_H */
