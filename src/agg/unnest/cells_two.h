/*
 * agg/unnest/cells_two.h - extended two-level post-cube re-aggregation plan shared by agg/unnest/cells_two.c, agg/two/exec.c, and col/f2/agg/two_preagg*.
 */
#ifndef SIFT_AGG_UNNEST_CELLS_TWO_H
#define SIFT_AGG_UNNEST_CELLS_TWO_H

#include "postgres.h"

#include "access/tupdesc.h"
#include "datatype/timestamp.h"

#include "agg/unnest/cells.h"

struct TwoHash;

#define SIFT_TWO_EXT_MAGIC UINT32_C(0x54574F32)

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

static inline uint32
sift_two_cov_hash(uint64 part_gen, uint32 granule)
{
	uint64		x = part_gen ^ ((uint64) granule * UINT64CONST(0x9e3779b97f4a7c15));

	x ^= x >> 30;
	x *= UINT64CONST(0xbf58476d1ce4e5b9);
	x ^= x >> 27;
	x *= UINT64CONST(0x94d049bb133111eb);
	x ^= x >> 31;
	return (uint32) x;
}

static inline const SiftTwoGranCov *
sift_two_cov_find_exact(const SiftTwoCoverage *cov, uint64 part_gen, uint32 granule)
{
	uint32		pos;

	if (cov == NULL || cov->nentries == 0 || cov->ht == NULL)
		return NULL;
	pos = sift_two_cov_hash(part_gen, granule) & cov->hmask;
	while (cov->ht[pos] != 0)
	{
		const SiftTwoGranCov *e = &cov->entries[cov->ht[pos] - 1];

		if (e->part_gen == part_gen && e->granule == granule)
			return e;
		pos = (pos + 1) & cov->hmask;
	}
	return NULL;
}

static inline const SiftTwoGranCov *
sift_two_cov_find(const SiftTwoCoverage *cov, uint64 part_gen, uint32 granule)
{
	const SiftTwoGranCov *e = sift_two_cov_find_exact(cov, part_gen, granule);

	return e != NULL ? e : sift_two_cov_find_exact(cov, part_gen, UINT32_MAX);
}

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
extern bool sift_agg_two_fact_probe(const SiftAggXDim *xd, bool repeated);
extern void sift_agg_two_classify_mapping_dim(SiftTwoExtPlan *ext, uint32 key_lookup_dims);
extern int sift_two_unused_left_dim(const SiftAggExt *x, const List *states);
extern int sift_agg_two_dead_left_dim(const SiftAggExt *x);
extern int sift_agg_two_dim_deferred(const SiftAggSpec *spec, int nsources);
extern bool sift_agg_two_filter_dims_ok(const SiftAggSpec *inner, int unused_left_dim, SiftTwoExtPlan *ext,
										uint32 *lookup_dims_out, int *dead_left_out, int *mapped_rcol_out);

static inline bool
sift_two_multi_in_collapses_dim(const SiftTwoExtPlan *ext, uint64 outer_elem_dims)
{
	return ext != NULL && (ext->mapped_elem_multi_in_cols & ~outer_elem_dims) != 0;
}
extern bool sift_agg_two_dead_jexpr_elem(const SiftAggExt *x, int mapped_rcol, const Node *expr, int *elem_slot_out);
extern int sift_agg_two_elem_single_eq_slot(const Node *s);
extern void sift_two_bind_dead_lookup_plan(const SiftAggXDim *dim, PlanState *ps, const struct SiftAggScanSrc *fact,
										  SiftTwoDeadLookup *lookup, MemoryContext cx);
extern bool sift_two_jexpr_injective_dim_pay(const SiftAggExt *x, int jslot, uint32 lookup_dims,
											 int *dim_out, int *pay_out);

extern bool sift_two_find_per_gran_pair(const SiftAggSpec *spec, List *inputs, List *dims, int ndims,
										const int *dim_kind, const Bitmapset *non_disjoint,
										const Bitmapset *eligible, const SiftTwoExtPlan *plans,
										int *a0_out, int *a1_out, int *sub_ecol_out);

#endif							/* SIFT_AGG_UNNEST_CELLS_TWO_H */
