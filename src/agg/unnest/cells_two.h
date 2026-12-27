#ifndef SIFT_AGG_UNNEST_CELLS_TWO_H
#define SIFT_AGG_UNNEST_CELLS_TWO_H

#include "postgres.h"
#include "access/tupdesc.h"
#include "datatype/timestamp.h"
#include "agg/unnest/ffi.h"
#include "agg/accumulator.h"
#include "agg/expr/pg.h"
#include "agg/ffi.h"

struct TwoHash;

struct SiftAggGroup;
struct SiftAggPgExpr;
struct SiftAggScanSrc;
struct SiftAggStarRun;
struct TwoGranSet;

/* Per-(source generation, granule slot) coverage recorded by stored preagg for a complementary boundary stream. */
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

extern bool sift_agg_two_ext_plan_f2(const SiftAggSpec *outer, const List *outer_inputs,
									 const SiftAggSpec *inner, const List *sub_tlist,
									 const List *inner_tlist, int id_attno, int unused_left_dim,
									 bool allow_vqual, bool allow_month,
									 const List *spine_cell_keys, const List *spine_join_keys,
									 SiftTwoExtPlan *out);
extern void sift_agg_two_classify_mapping_dim(SiftTwoExtPlan *ext, uint32 key_lookup_dims);
extern int sift_two_unused_left_dim(const SiftAggExt *x, const List *states);

extern void sift_two_bind_dead_lookup_plan(const SiftAggXDim *dim, PlanState *ps, const struct SiftAggScanSrc *fact,
										  SiftTwoDeadLookup *lookup, MemoryContext cx);

#define SIFT_UN_ELEMS_MAX	16

typedef struct SiftUnPairs SiftUnPairs;

/* Pairs for pipe, whose fact slots are the ncols columns of the row and then the nel columns of the element (their types are those of the pipe); the columns of the element in the bits of eused are the ones the pairs gather */
extern SiftUnPairs *sift_un_pairs_new(MemoryContext cx, SiftAggPipe *pipe, int ncols, int nel, uint32 eused);

/* Where PostgreSQL runs a function of the row whose error its pair holds */
typedef enum SiftUnFnAt
{
	SIFT_UN_FN_JOIN,			/* of a lateral relation: when a key, condition or group first reads the element, else once the pair passed the conditions of the join (late_row) */
	SIFT_UN_FN_EXISTS,			/* of an EXISTS the join reads: after the keys and ON clauses of the join, before the conditions on the pairs, which are those of the EXISTS */
	SIFT_UN_FN_GROUPS,			/* of an EXISTS of FILTER clauses alone: when the pair reaches the groups, after the values of the row they read */
} SiftUnFnAt;

/* Arithmetic over pair slots (SVD_ARITH): the pair slots read, and whether each is a float8 */
typedef struct SiftUnArith
{
	int			nin;
	int			in[SIFT_AGG_MAX_CASE + 1];
	bool		f64[SIFT_AGG_MAX_CASE + 1];
} SiftUnArith;

typedef struct SiftAggLateProbe SiftAggLateProbe;

/* Shared emitter descriptor for Format 1 and Format 2 unnest scans */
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

struct SiftAggStarRun;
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

/* Cross-row pair accumulator up to SIFT_UN_BATCH pairs before flushing to sift_un_emit_pairs */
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

#endif	/* SIFT_AGG_UNNEST_CELLS_TWO_H */
