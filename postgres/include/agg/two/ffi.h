#ifndef SIFT_AGG_TWO_FFI_H
#define SIFT_AGG_TWO_FFI_H
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
#include <math.h>
#include "core/scan_types.h"
#include "postgres.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "agg/ext.h"
#include "agg/engine.h"
#include "executor/executor.h"
#include "agg/gen/gen.h"
#include "executor/tuptable.h"
#include "nodes/execnodes.h"
#include "agg/ffi.h"
#define SIFT_TOURN_MAX_KEYS		4
#define SIFT_TOURN_MAX_K		100000
#define SIFT_TOPN_FRONTIER		64
typedef enum SiftTournKind
{
	STOK_L0_SLAB,				/* rows not yet in a part: read first, they tighten theta before a part is opened */
	STOK_PARTITION,				/* expands into parts */
	STOK_PART,					/* expands into granules, or into the frontier granule of a part sorted by the leading key */
	STOK_GRANULE,				/* read */
	STOK_KEY_FRONTIER			/* a granule of a part sorted by the leading key: queues the next one, then is read */
} SiftTournKind;
typedef struct SiftTournKey
{
	bool		desc;
	bool		nulls_first;
} SiftTournKey;
typedef struct SiftTournBound
{
	bool		known;
	bool		has_null;
	bool		all_null;
	int64		min;
	int64		max;
} SiftTournBound;
typedef struct SiftTournSpec
{
	uint8		nkeys;
	SiftTournKey keys[SIFT_TOURN_MAX_KEYS];
	uint64		offset;
	uint64		limit;
	bool		with_ties;
} SiftTournSpec;
typedef struct SiftTopNSchedTok
{
	int64		best_val;
	int64		best_tie;
	uint32		part_slot;
	uint32		local_g;
	uint32		part_idx;
	uint8		kind;
	uint8		null_prio;
	uint8		tie_prio;		/* like null_prio for the second key; SIFT_TOURN_NO_TIE: no bound */
	uint8		pad;
} SiftTopNSchedTok;
StaticAssertDecl(sizeof(SiftTopNSchedTok) == 32, "SiftTopNSchedTok is 32 bytes");
typedef struct SiftTopNWinRow
{
	int64		key[SIFT_TOURN_MAX_KEYS];
	uint64		tid;
	uint32		part_slot;
	uint16		local_g;
	uint16		row_ord;
	uint8		nulls;			/* bit k: key k is NULL */
	uint8		pad[7];
} SiftTopNWinRow;
typedef struct SiftTournament SiftTournament;
typedef struct SiftTournOps
{
	void		(*expand) (void *src, SiftTournament *t, const SiftTopNSchedTok *tok);
	void		(*frontier_next) (void *src, SiftTournament *t, const SiftTopNSchedTok *tok);
	void		(*scan) (void *src, SiftTournament *t, const SiftTopNSchedTok *tok);
} SiftTournOps;
#define sift_tourn_create ((SiftTournament *(*)(MemoryContext cxt, const SiftTournSpec *spec, uint64 max_bytes, SiftMorselQueue *queue)) sift_vtbl_agg_exec_host_pg[191])
#define sift_tourn_free ((void (*)(SiftTournament *t)) sift_vtbl_agg_exec_host_pg[193])
extern void sift_tourn_page_frontier(SiftTournament *t, uint32 capacity);
#define sift_tourn_push ((bool (*)(SiftTournament *t, SiftTournKind kind, uint32 part_slot, uint32 local_g, uint32 part_idx, const SiftTournBound *k0, const SiftTournBound *k1)) sift_vtbl_agg_exec_host_pg[197])
#define sift_tourn_offer ((bool (*)(SiftTournament *t, const SiftTopNWinRow *row)) sift_vtbl_agg_exec_host_pg[195])
extern void sift_tourn_run(SiftTournament *t, const SiftTournOps *ops, void *src);
#define sift_tourn_finish ((void (*)(SiftTournament *t)) sift_vtbl_agg_exec_host_pg[192])
#define sift_tourn_next ((bool (*)(SiftTournament *t, SiftTopNWinRow *row)) sift_vtbl_agg_exec_host_pg[194])
typedef struct SiftAggTopNSpec
{
	Oid			indexoid;		/* the index, or the sift_table when is_table */
	bool		is_table;
	Index		rti;			/* of the table in the query the plan was made for: the Vars of its clauses */
	int			nkeys;
	SiftAggCol	key[SIFT_TOURN_MAX_KEYS];
	SiftTournKey order[SIFT_TOURN_MAX_KEYS];
	Oid			sortop[SIFT_TOURN_MAX_KEYS];
	Oid			collation[SIFT_TOURN_MAX_KEYS];
	Node	   *keyexpr[SIFT_TOURN_MAX_KEYS];	/* a key PostgreSQL computes from the row (a member of a jsonb document, or a cast of it), whose Vars are of rti; NULL: the column of key */
	Node	   *limit;			/* of the query: an int8 Const or external Param; a NULL value is LIMIT ALL */
	Node	   *offset;			/* NULL: none */
	uint64		rows;			/* offset + limit, when a run found them small enough for the tournament */
	uint64		skip;			/* the OFFSET rows of rows the run passes over (skips_offset): a source may pass over the first of them unread */
	bool		with_ties;
	bool		skips_offset;	/* the node passes over the OFFSET rows itself: the Limit above it has none */
	List	   *desc;			/* EXPLAIN: the sort keys */
	const char *serial_because;	/* EXPLAIN VERBOSE: the rule that keeps the scan in one process while the session allows workers (NULL: none) */
} SiftAggTopNSpec;
typedef struct SiftAggSkipStats
{
	uint64		partitions;
	uint64		parts;
	uint64		granules;
} SiftAggSkipStats;
typedef struct SiftAggTopNDevice
{
	const struct SiftGpuCand *cand;
	uint32		ncand;
	const uint64 *skip;
	int			nskip;
} SiftAggTopNDevice;
typedef struct SiftAggTopNSource
{
	SiftTournOps ops;
	void	   *src;
	void		(*device) (void *src, const SiftAggTopNDevice *dev);
	void		(*seed) (void *src, SiftTournament *t);
	bool		(*fetch) (void *src, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull);
	void		(*close) (void *src);
	uint64		(*fetches) (void *src);
	const SiftAggSkipStats *skips;
	uint64		skipped;		/* the first rows of the order the source passed over unread, of SiftAggTopNSpec.skip: the tournament has rows - skipped */
	bool		unsorted_f2;
	bool		global_order;	/* the winners are read off an order of the key the store keeps (the order arrays of Format 1), not off its parts */
} SiftAggTopNSource;
extern PGDLLIMPORT const CustomScanMethods sift_agg_topn_plan_methods;
#define sift_agg_topn_upper_paths ((void (*)(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)) sift_vtbl_agg_exec_host_pg[92])
#define sift_agg_topn_bound ((int64 (*)(const Node *limit, const Node *offset)) sift_vtbl_agg_exec_host_pg[91])
#define SIFT_AGG_ROWS_ALL		PG_UINT32_MAX
extern void sift_agg_rows_explain(ExplainState *es, const SiftAggSpec *spec);
extern uint32 sift_agg_rows_given_k(const List *count, ExprContext *ec);
extern int64 sift_agg_offset_value(ExprState *offset, ExprContext *ec);
extern SiftStatus sift_agg_offset_value_try(ExprState *offset, ExprContext *ec, int64 *out, SiftErrBuf *err);
extern SiftAggRows *sift_agg_rows_new(MemoryContext cx, const SiftAggSpec *spec);
extern void sift_agg_rows_update(SiftAggRows *r, const SiftBatchSel *bs, SiftVec *const *keyvec, const uint64 *tid);
extern void sift_agg_rows_put(SiftAggRows *r, const Datum *values, const bool *isnull, uint64 tid);
extern void sift_agg_rows_put_raw(SiftAggRows *r, const int64 *ival, const char *const *str, const uint32 *slen, const bool *isnull, uint64 tid);
extern void sift_agg_rows_finish(SiftAggRows *r);
extern bool sift_agg_rows_next(SiftAggRows *r, uint32 *source, uint64 *tid);
extern SiftAggGroup *sift_agg_rows_totals_new(MemoryContext cx, const SiftAggSpec *spec);
typedef struct SiftAggTopKRun SiftAggTopKRun;
extern SiftAggTopKRun *sift_agg_topk_run_new(MemoryContext cx, const SiftAggSpec *spec, TupleDesc desc);
extern void sift_agg_topk_run_groups(SiftAggTopKRun *r, SiftAggGroup *g, ExprState *qual, ExprContext *ec, TupleTableSlot *slot);
extern bool sift_agg_topk_run_next(SiftAggTopKRun *r, Datum *values, bool *isnull);
typedef struct SiftAggRowBatch SiftAggRowBatch;
extern SiftAggRowBatch *sift_agg_row_batch_new(MemoryContext parent, const SiftAggSpec *spec, const List *tlist, EState *estate);
extern void sift_agg_row_batch_end(SiftAggRowBatch *b);
extern bool sift_agg_row_batch_next(SiftAggRowBatch *b, SiftAggRows *rows, const SiftAggSpec *spec,
									SiftAggScanSrc *sources, const Datum *totals, const bool *totals_null,
									const List *tlist, Snapshot snap, SiftAggScanStats *stats, TupleTableSlot *slot);
#include "utils/snapshot.h"
#include "agg/accumulator.h"
#include "utils/tuplesort.h"
#include "agg/planning.h"
typedef struct TwoHash TwoHash;
typedef void (*SiftTwoPairFn) (void *arg, TupleTableSlot *cell, TupleTableSlot *spine);
extern void sift_two_hash_join_spilled(TwoHash *h, TupleDesc cell_desc, SiftTwoPairFn emit, void *arg);
#define sift_two_hash_probe ((void (*)(TwoHash *h, TupleTableSlot *cell)) sift_vtbl_agg_exec_host_pg[209])
extern TupleTableSlot *sift_two_hash_next(TwoHash *h);
typedef enum TwoDimKind
{
	TWO_DIM_INNER = 0,
	TWO_DIM_SPINE_LEFT = 1,
	TWO_DIM_LEFT = 2,
	TWO_DIM_SEMI = 3,
	TWO_DIM_ANTI = 4
} TwoDimKind;
#define sift_agg_two_upper_paths ((void (*)(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)) sift_vtbl_agg_exec_host_pg[94])
extern PGDLLIMPORT const CustomScanMethods sift_agg_two_plan_methods;
extern List *sift_agg_two_input_states(const CustomScanState *node);
struct SiftTwoExtPlan;
struct TwoHash;
typedef struct TwoFold TwoFold;
typedef struct TwoDirectInput TwoDirectInput;
extern TwoDirectInput *sift_two_fold_direct_inputs(List *inputs, int natts);
struct SiftTwoCoverage;
extern bool sift_two_stream_can_add(List *arms, List *id_attnos, PlanState *cand, int cand_id, MemoryContext cx);
extern TwoFold *sift_two_stream(const SiftAggSpec *spec, List *inputs, List *arms, List *id_attnos, List *dim, PlanState *spine,
                               ExprContext *fold_cx, ExprContext *hash_cx, MemoryContext cx, TupleDesc desc, struct TwoHash *shared_hash, int *streamed);
extern TwoFold *sift_two_stream_cov(const SiftAggSpec *spec, List *inputs, List *arms, List *id_attnos, List *dim, PlanState *spine,
                                   ExprContext *fold_cx, ExprContext *hash_cx, MemoryContext cx, TupleDesc desc, struct TwoHash *shared_hash,
                                   TwoFold *existing_fold, const struct SiftTwoCoverage *cov, int *streamed);
extern bool sift_two_fold_arm_projection_raises(PlanState *arm);
#define sift_two_fold_outer_spec ((SiftAggSpec * (*)(const SiftAggSpec *spec, const struct SiftTwoExtPlan *plan, bool left_spine, MemoryContext cx)) sift_vtbl_agg_exec_host_pg[207])
#define sift_two_fold_new ((TwoFold * (*)(const SiftAggSpec *spec, List *inputs, ExprContext *econtext, MemoryContext cx, TupleDesc desc)) sift_vtbl_agg_exec_host_pg[206])
extern SiftAggGroup *sift_two_fold_group(TwoFold *f);
extern void sift_two_fold_add_dist_pieces(TwoFold *f, uint64 rewrite_ids);
typedef struct TwoState
{
	CustomScanState css;
	SiftAggSpec *spec;
	List	   *inputs;
	List	   *labels;
	List	   *sort;
	List	   *dims;			/* packed dims list (dims_list, post_quals), NIL for none */
	int			ndims;
	int		   *dim_kind;
	int		   *dim_off;
	int		   *dim_ncols;
	TupleTableSlot *dim_slot;	/* combined virtual slot for all dims when ndims >= 2 || dim_kind[0] == TWO_DIM_LEFT */
	ExprState  *post;			/* the WHERE above a LEFT JOIN to the dims, tested on each joined row (NULL: none) */
	ExprContext *post_cx;
	ExprContext *fold_cx;		/* the inputs of the fold, and the keys of the dim hashes: made once, every run of a rescan uses them */
	ExprContext *hash_cx;
	List	   *arms;			/* the PlanState of each arm, which are not the node's custom_ps: EXPLAIN shows no node of them; the dims' are */
	MemoryContext gcx;
	SiftAggGroup *group;
	SiftAggGroup **arm_groups;
	int			n_arm_groups;
	int			arm_group_at;
	struct SiftAggPgExpr ***jexpr_cache;
	Tuplesortstate *sorted;		/* the groups in the order of the GROUP BY, when the plan asks for it */
	TupleTableSlot *sorted_slot;
	int			id_attno;
	Bitmapset  *disjoint_arms;
	Bitmapset  *stored_arms;
	int			disjoint_folds;
	List	   *arm_id_attnos;
	uint64		cells;
	uint64		preagg_grans;
	int			stored_preagg_arms;
	int			streamed;
	uint64		stream_parallel_batches;
	uint64		inner_peak_bytes;
	uint64		inner_budget_bytes;
	uint64		inner_spill_count;
	uint64		inner_spill_bytes;
	uint64		inner_spill_parts;
	bool		scope_served;
	bool		scope_dirty;
	bool		ran;
	const char *fallback_reason;
} TwoState;
#define sift_two_bind_plan_hash ((void (*)(const TwoState *st, int a, TwoHash *hash, struct SiftTwoExtPlan *plan)) sift_vtbl_agg_exec_host_pg[201])
struct SiftAggState;
#define sift_two_arm_star_open ((bool (*)(struct SiftAggState *ist, const struct SiftTwoExtPlan *plan)) sift_vtbl_agg_exec_host_pg[200])
extern TwoFold *sift_two_open_fold(TwoState *st);
typedef struct TwoArm
{
	RelOptInfo *rel;			/* the sub-select of the arm in the outer statement */
	PlannerInfo *sub;
	List	   *cols;			/* of each column of the outer FROM item, the expression of the arm's target list it is */
	List	   *id;				/* the group expression of the arm that is the unique row id */
	Path	   *path;			/* the subquery scan of the arm over its Sift Aggregate path, whose tuple is a cell */
} TwoArm;
typedef struct TwoDim
{
	RelOptInfo *rel;			/* base rel or JoinRel of this outer dimension */
	Relids		rels;			/* base relids contained in this dimension */
	Path	   *path;
	TwoDimKind	kind;
	List	   *cell_keys;		/* the expressions of the arms / earlier dims of the equalities */
	List	   *spine_keys;		/* ... and those of this dimension */
	List	   *ops;			/* the equality operator of each, its left operand the cell's */
	List	   *colls;
	List	   *null_safe;		/* IS NOT DISTINCT FROM: a NULL equals a NULL */
	List	   *match_quals;	/* the other conditions of this join: a cell and a dim row match when they hold */
} TwoDim;
typedef struct TwoPlan
{
	PlannerInfo *root;
	RelOptInfo *input;			/* the input of the outer aggregate: the FROM item, or its join to the outer dims */
	RelOptInfo *rel;			/* the FROM item of the arms */
	Index		srti;
	int			ndims;
	TwoDim	   *dim;
	List	   *post_quals;		/* the WHERE above LEFT JOINs: tested on each joined row */
	int			ncols;
	int			narms;
	int			arm_capacity;
	TwoArm	   *arm;
	SiftAggSpec *spec;			/* the outer aggregate: its columns are the inputs */
	List	   *inputs;			/* the expression of each input over the columns of the FROM item */
	List	   *dist_bases;		/* non-volatile base expressions of fusable COUNT(DISTINCT) calls */
	List	   *scan_tlist;		/* the keys, then the aggregates */
	List	   *group_exprs;
	bool		sorted;			/* the groups can leave in the order of the GROUP BY / ORDER BY */
	List	   *sort;			/* of each sort key: its column of the group tuple, sort operator, collation and nulls_first */
	List	   *sort_clauses;	/* SortGroupClause list matching sort (for pathkeys) */
	AggRefusal	why_code;		/* refusal code paired with why */
	char	   *why;			/* the first reason the statement is no two-level aggregate */
	bool		candidate;		/* an arm is a Sift Aggregate scan: a refusal of the arms is worth reporting (a statement whose arms the scan does not answer names none) */
} TwoPlan;
#include "access/tupdesc.h"
#include "datatype/timestamp.h"
#include "agg/expr/pg.h"
struct SiftAggGroup;
struct SiftAggPgExpr;
struct SiftAggScanSrc;
struct SiftAggStarRun;
struct TwoGranSet;
typedef struct SiftTwoGranCov
{
	uint64		part_gen;
	uint32		granule;		/* UINT32_MAX for whole-part coverage */
	uint32		arm_mask;		/* bitmask of covered arms in cohort (remapped to stream_arms before streaming) */
	bool		whole_granule;	/* true: covered arms skip entire granule in boundary stream */
	uint32		nmonths;		/* covered complete months when !whole_granule */
	int32	   *day_lo;			/* [nmonths] inclusive first DateADT of each covered month */
	int32	   *day_hi;			/* [nmonths] inclusive last DateADT of each covered month */
} SiftTwoGranCov;
typedef struct SiftTwoCoverage
{
	MemoryContext cx;
	int			date_leaf;		/* logical leaf of the date column in base schema, -1 if none */
	bool		any_covered;	/* at least one granule/month was folded from stored preagg */
	bool		any_uncovered;	/* at least one granule/month still needs raw streaming */
	uint32		all_arms_mask;	/* bitmask of all arms in stream_arms */
	bool		partial_arms;	/* true if any entry covers only a strict subset of stream_arms */
	SiftTwoGranCov *entries;
	int			nentries;
	int			cap;
	uint32	   *ht;
	uint32		hmask;
} SiftTwoCoverage;
typedef enum SiftTwoKeyKind
{
	STWO_KEY_NONE = 0,
	STWO_KEY_ELEM,				/* element column slot (idx = elem col) */
	STWO_KEY_RDIM_PAY,			/* range dim payload (idx = pay slot) */
	STWO_KEY_MONTH,				/* bare date_trunc('month', date_col)::date */
	STWO_KEY_SHIFTED_MONTH,		/* shifted month derive (date_col + iv) */
	STWO_KEY_ATTR,				/* inner SAGG_SRC_ATTR key (idx = inner key index) */
	STWO_KEY_DIM,				/* inner SAGG_SRC_DIM lookup key (dim, pay) */
	STWO_KEY_JEXPR,				/* inner x->jexpr[idx] */
	STWO_KEY_DERIVE,			/* inner SVD_PG_EXPR inner->derive[idx] */
	STWO_KEY_CONST,				/* resolved Const (NULL or constant value) */
	STWO_KEY_SPINE				/* outer key reading OUTER_VAR spine tuple */
} SiftTwoKeyKind;
typedef struct SiftTwoKeyPlan
{
	uint8		kind;
	int			idx;
	int			dim;
	int			pay;
	AttrNumber	attno;			/* 1-based arm output column (spine_keys) */
} SiftTwoKeyPlan;
typedef struct SiftTwoDeadLookupPlan
{
	Oid			lookup_relid;
	AttrNumber	out_attnum[SIFT_STAR_MAX_PAY];
	AttrNumber	key_attnum[SIFT_STAR_MAX_KEYS];
	AttrNumber	out_slot[SIFT_STAR_MAX_PAY];	/* dimension plan result columns */
	AttrNumber	key_slot[SIFT_STAR_MAX_KEYS];
	List	   *static_quals;
	List	   *unique_keys;
	bool		has_limit_one;
	bool		parameterized;
} SiftTwoDeadLookupPlan;
typedef struct SiftTwoDeadLookup
{
	SiftAggCol	key[SIFT_STAR_MAX_KEYS];
	uint32		key_mask;
	uint64		raw_elem_cols;
	int8		resid_dead_pay[SIFT_AGG_XELEM_COLS];
	int8	   *jexpr_dead_pay;
	const List *dim_states;
	SiftTwoDeadLookupPlan plan;
} SiftTwoDeadLookup;
typedef struct SiftTwoExtPlan
{
	SiftTwoCellsPlan base;
	uint32		magic;
	SiftTwoKeyPlan keys[SIFT_AGG_MAX_KEYS];
	int			n_spine_keys;
	SiftTwoKeyPlan spine_keys[SIFT_STAR_MAX_KEYS];
	bool		has_month;
	bool		month_shifted;
	SiftMonthUnit month_unit;
	SiftAggCol	month_date_col;
	int			month_date_rcol; /* >= 0: x->rcol slot for shifted jexpr; -1: pgexpr derive */
	int			month_iv_pay;	/* >= 0: rdim payload col; -1: month_const_iv */
	Interval	month_const_iv;
	List	   *mapped_elem_quals;
	uint64		mapped_elem_where_cols;
	uint64		mapped_elem_multi_in_cols;	/* elem cols filtered by IN (...) with > 1 value */
	uint64		elem_where_cols;	/* elem_where columns required as cube dims */
	uint64		elem_where_multi_cols;	/* elem_where columns not fixed to a single value */
	uint64		elem_notnull_cols;	/* <= 1 measure col tested solely by IS NOT NULL */
	int			filter_ecol;	/* companion filter element column (-1: none) */
	int			agg_fclause[SIFT_TWO_CELLS_MAX_AGGS]; /* >0: inner filter idx */
	int			mapping_entity_dim;
	uint32		lookup_dims;
	uint32		lookup_group_pay[SIFT_STAR_MAX_DIMS];
	uint32		lookup_common_pay[SIFT_STAR_MAX_DIMS];
	bool		bail_no_cube;
	bool	   *data_bailed;
	Bitmapset  *jexpr_keys;
	uint32		derive_mask;
	struct TwoHash *spine_hash;
	TupleDesc	arm_desc;
	const List *outer_inputs;
	const List *spine_cell_keys;
	int			nconsts;
	const struct Const *consts[SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS];
	int			dead_left_dim;	/* skipped left lookup (-1: none); mapped_raw_leaf >= 0 makes skipping conditional */
	SiftTwoDeadLookup dead_lookup;
	int			mapped_raw_leaf;	/* raw schema leaf for jsonb_exists(doc, 'mapped') (-1: none) */
	uint64		mapped_notnull_elem_mask;	/* elem cols tested IS NOT NULL in x->resid via mapped guard */
	uint64		mapped_null_elem_mask;	/* elem cols tested IS NULL in x->resid via mapped guard */
	int			njexpr;
	int8	   *jexpr_elem_slot;	/* >=0: x->jexpr[s] simplifies to SAGG_SRC_ELEM slot */
	int			pair_disjoint_ecol;	/* >=0: elem col required non-null in every cell of granule */
	bool		pair_rollup_ok;		/* Arm 1 is exact rollup of Arm 0 over pair_disjoint_ecol */
	struct TwoGranSet *pair_ok_grans;	/* granules accepted by Arm 0 */
	struct TwoGranSet *pair_check_grans;	/* granules Arm 1 must also restrict to */
	struct SiftAggPgExpr **jexpr_cache;	/* persistent per-arm cache across rescans */
} SiftTwoExtPlan;
typedef struct SiftTwoSharedArm
{
	const struct SiftAggSpec *outer_spec;
	struct SiftAggGroup *outer_group;
	const struct SiftTwoCellsPlan *plan;
	const struct SiftAggSpec *inner_spec;
	struct SiftAggGroup *inner_group;
	struct SiftAggScanStats *stats;
	struct SiftAggStarRun *star;
	SiftTwoCoverage *cov;
	bool		allow_bail;
	bool		allow_partial;
	bool		bailed;
	bool		used_fallback;
	bool		has_l0_overlay;
	bool		needs_stream;
	bool		handled;
} SiftTwoSharedArm;
#define sift_agg_two_ext_plan_f2 ((bool (*)(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner, const List *sub_tlist, const List *inner_tlist, int id_attno, int unused_left_dim, bool allow_vqual, bool allow_month, const List *spine_cell_keys, const List *spine_join_keys, SiftTwoExtPlan *out)) sift_vtbl_agg_plan_host_pg[298])
extern void sift_agg_two_classify_mapping_dim(SiftTwoExtPlan *ext, uint32 key_lookup_dims);
#define sift_two_unused_left_dim ((int (*)(const SiftAggExt *x, const List *states)) sift_vtbl_agg_plan_host_pg[430])
#define sift_two_bind_dead_lookup_plan ((void (*)(const SiftAggXDim *dim, PlanState *ps, const struct SiftAggScanSrc *fact, SiftTwoDeadLookup *lookup, MemoryContext cx)) sift_vtbl_agg_plan_host_pg[429])
#define SIFT_UN_ELEMS_MAX	16
typedef struct SiftUnPairs SiftUnPairs;
#define sift_un_pairs_new ((SiftUnPairs *(*)(MemoryContext cx, SiftAggPipe *pipe, int ncols, int nel, uint32 eused)) sift_vtbl_agg_plan_host_pg[443])
typedef enum SiftUnFnAt
{
	SIFT_UN_FN_JOIN,			/* of a lateral relation: when a key, condition or group first reads the element, else once the pair passed the conditions of the join (late_row) */
	SIFT_UN_FN_EXISTS,			/* of an EXISTS the join reads: after the keys and ON clauses of the join, before the conditions on the pairs, which are those of the EXISTS */
	SIFT_UN_FN_GROUPS,			/* of an EXISTS of FILTER clauses alone: when the pair reaches the groups, after the values of the row they read */
} SiftUnFnAt;
typedef struct SiftUnArith
{
	int			nin;
	int			in[SIFT_AGG_MAX_CASE + 1];
	bool		f64[SIFT_AGG_MAX_CASE + 1];
} SiftUnArith;
typedef struct SiftAggLateProbe SiftAggLateProbe;
typedef struct SiftUnEmit
{
	const SiftAggSpec *spec;
	const SiftAggExt *x;
	SiftAggPipe *pipe;
	struct SiftAggRows *rows;
	SiftBatchSel *obs;
	int			ncols;
	int			nel;
	int			row_slot;
	int			tid_slot;
	int			ntests;
	const SiftVec *tidv;
	bool	   *eused;
	bool	   *flag_used;
	const SiftVec *flagv;
	bool	   *nan_refused;
	SiftUnArith *arith;
	SiftAggPgExpr **pg;
	int		  **pgslot;
	struct SiftUnMonths *months;
	SiftVxOut  *pgout;
	SiftVec   **out;
	uint64	  **out_valid;
	uint64	  **out_nan;
	void	  **out_data;
	SiftVec	   *outv;
	uint32	   *pidx;
	uint32	   *eidx;
	SiftAggLateProbe *probe;
	ExprContext *econtext;
} SiftUnEmit;
typedef struct SiftUnColumn
{
	SiftVecType type;
	bool		month;
	bool		nan_refused;
} SiftUnColumn;
typedef struct SiftUnLayout
{
	const SiftUnColumn *cols;
	const SiftVecType *etype;
	int			ndims;
	int			(*index) (void *arg, const SiftAggCol *col, bool month);
	void	   *arg;
} SiftUnLayout;
extern void sift_un_setup(SiftUnEmit *em, const SiftUnLayout *layout, SiftAggGroup *group, const struct SiftAggStarRun *star);
extern SiftVec sift_un_month_column(SiftUnEmit *em, int i, const SiftVec *src, int n, const uint64 *mask, MemoryContext cx);
extern void sift_un_emit_arith_pairs(const SiftUnEmit *em, int k, uint32 m);
extern void sift_un_emit_pg_pairs(const SiftUnEmit *em, int k);
extern void sift_un_emit_derive_pairs(const SiftUnEmit *em, uint32 m);
extern void sift_un_emit_pairs(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *elems, uint32 m);
extern void sift_un_emit_cells(const SiftUnEmit *em, const SiftVec *ev, const uint64 *keep, const AggAcc *acc, uint32 m);
extern void sift_un_emit_late_row(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, uint32 row, ErrorData *const *read, ErrorData *err, SiftUnFnAt at);
extern void sift_un_emit_late_row_stage(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, uint32 row, ErrorData *const *read, ErrorData *err, SiftUnFnAt at, int stage);
extern uint32 sift_un_emit_chunk(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, const uint64 *keep, uint32 nel, uint32 row, ErrorData *const *late);
struct SiftRsOwned;
typedef struct SiftUnPairBuf
{
	void	   *rs;
	struct SiftRsOwned *own;
	MemoryContext str_cx;
	int16		typlen[SIFT_AGG_XELEM_COLS];
} SiftUnPairBuf;
extern void sift_un_pair_buf_flush(SiftUnPairBuf *buf, const SiftUnEmit *em, const SiftVec *fact);
extern void sift_un_pair_buf_push(SiftUnPairBuf *buf, const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, uint32 row, uint32 k);
extern uint32 sift_un_emit_chunk_batched(SiftUnPairBuf *buf, const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, const uint64 *keep, uint32 nel, uint32 row, ErrorData *const *late);
#endif /* SIFT_AGG_TWO_FFI_H */
