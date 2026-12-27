#ifndef SIFT_AGG_COST_FFI_H
#define SIFT_AGG_COST_FFI_H

#include "postgres.h"
#include "core/host.h"
#include "core/granule_rows.h"
#include "nodes/nodes.h"
#include "agg/engine.h"
#include "nodes/pathnodes.h"

#define SIFT_CARD_MCV_MAX			16
#define SIFT_CARD_HIST_BUCKETS		16
#define SIFT_CARD_MAX_PREDS			32

#define SIFT_CSTAT_HAS_RANGE		(UINT16_C(1) << 0)
#define SIFT_CSTAT_HAS_NDV			(UINT16_C(1) << 1)
#define SIFT_CSTAT_HAS_HIST			(UINT16_C(1) << 3)

/* A common value: the value of an integer leaf, the hash of a string one */
typedef struct SiftCardMcv
{
	uint64		val_or_hash;
	float4		freq;			/* of the rows of the leaf */
	uint32		flags;
} SiftCardMcv;

StaticAssertDecl(sizeof(SiftCardMcv) == 16, "SiftCardMcv is 16 bytes");

typedef struct SiftColCardStats
{
	uint16		col;
	uint16		flags;
	uint8		n_hist;			/* the fences are n_hist + 1 */
	uint8		n_mcv;
	uint8		pad[2];
	uint64		total_rows;
	uint64		null_rows;
	uint64		key_present_rows;	/* the documents that hold the key of the leaf */
	uint64		unheld_rows;	/* the rows with a value of the leaf it cannot store (another JSON type, kept apart): a scan reads them again from the heap; 0: none, or the format does not tell */
	double		ndv_est;
	double		avg_comp_bytes_row;
	double		avg_dec_bytes_row;
	double		zone_overlap_ratio;	/* 0: the zones follow one another, 1: every zone spans the range */
	double		zone_monotonicity;	/* -1 .. 1: the order of the zones along the parts */
	int64		min_i64;
	int64		max_i64;
	double		skip_cover;		/* HAS_SKIP: the share of the granules that keep a summary of the distinct keys of the leaf (a list or a bloom filter) */
	double		skip_keys;		/* ... and the distinct keys such a granule holds on average */
	double		mean;			/* HAS_MEAN: the mean of the values that are not NULL, of a leaf whose range is not kept (the elements of a row of a lengths leaf) */
	int64		hist_bounds[SIFT_CARD_HIST_BUCKETS + 1];
	SiftCardMcv mcvs[SIFT_CARD_MCV_MAX];
} SiftColCardStats;

typedef struct SiftCardZone
{
	int64		min;
	int64		max;
	uint32		nnull;
	uint32		flags;
} SiftCardZone;

StaticAssertDecl(sizeof(SiftCardZone) == 24, "SiftCardZone is 24 bytes");

typedef struct SiftSampleGranule
{
	uint32		part_idx;
	uint16		nrows;
	uint16		pad;
	float4		weight;
	uint32		pad2;
	uint64		tid_min;		/* the envelope of the TIDs of its rows (block << 16 | offset); tid_max 0: the format keeps none */
	uint64		tid_max;
} SiftSampleGranule;

typedef struct SiftCardPartition
{
	uint64		rows;			/* live rows */
	int64		lo;				/* bounds of the leading key or time column of the partition, both inclusive */
	int64		hi;
} SiftCardPartition;

#define SIFT_CARD_JOINT_MAX			8

typedef struct SiftCardJoint
{
	uint16		col_a;
	uint16		col_b;
	uint32		pad;
	double		ndv_est;
} SiftCardJoint;

typedef struct SiftCardScopeRoot
{
	int64		key;
	uint64		nrows;
} SiftCardScopeRoot;

/* The summary of one index as the manifest keeps it (col/f2/f2_card.h folds it; sample_zones is [ncols][n_sample]) */
typedef struct SiftCardStatsView
{
	uint64		total_live_rows;
	uint64		total_granules;
	uint64		total_bytes;	/* what the parts of the index take */
	uint32		ncols;
	uint32		nparts;
	uint32		nfiles;			/* the parts of every partition: a scan opens each of them before its zones leave a granule */
	uint32		n_sample;
	bool		has_l0;			/* rows not yet in a part exist, and no partition describes them */
	bool		rows_from_pg;	/* the rows of a scan are PostgreSQL's own: the view prices the granules a scan reads, and the groups it makes, not the rows of the relation */
	const SiftColCardStats *cols;
	const SiftCardPartition *parts;
	const SiftSampleGranule *sample;
	const SiftCardZone *sample_zones;
	const SiftCardZone *const *col_zones;	/* [ncols] lazy per-leaf sample zones when sample_zones is NULL */
	void	  (*ensure_col) (const struct SiftCardStatsView *s, uint32 col);
	const SiftCardScopeRoot *scope;	/* sorted by key */
	uint32		n_scope;
	uint64		scope_total_rows;	/* the sum of the nrows of the roots (0: not folded, the roots are summed) */
	const SiftCardJoint *joints;	/* merged column-pair joint NDV from SEC_MERGEABLE_STATS */
	uint32		n_joints;
} SiftCardStatsView;

static inline const SiftColCardStats *
sift_card_col(const SiftCardStatsView *s, uint32 col)
{
	if (s == NULL || col >= s->ncols)
		return NULL;
	if (s->ensure_col != NULL)
		s->ensure_col(s, col);
	return &s->cols[col];
}

static inline SiftCardZone
sift_card_zone(const SiftCardStatsView *s, uint32 col, uint32 g)
{
	if (s->col_zones != NULL)
	{
		if (s->ensure_col != NULL)
			s->ensure_col(s, col);
		return s->col_zones[col] != NULL ? s->col_zones[col][g] : (SiftCardZone) {.min = INT64_MIN,.max = INT64_MAX};
	}
	return s->sample_zones[(size_t) col * s->n_sample + g];
}

typedef enum SiftCardPredKind
{
	SCP_IS_NULL,
	SCP_IS_NOT_NULL,
	SCP_KEY_EXISTS,				/* jsonb_exists(doc, key), doc ? key */
	SCP_KEY_ABSENT,				/* NOT jsonb_exists(doc, key) */
	SCP_EQ,
	SCP_IN,
	SCP_RANGE,					/* lo <= leaf <= hi, an open side has no has_ flag; the caller turns < and > into inclusive bounds of an integer leaf */
	SCP_LIKE_PREFIX,
	SCP_SCOPE_IN				/* the member rows of the scope keys */
} SiftCardPredKind;

typedef struct SiftCardPred
{
	SiftCardPredKind kind;
	uint16		col;
	bool		has_lo;
	bool		has_hi;
	int64		lo;
	int64		hi;
	const uint64 *vals;			/* EQ (one), IN, SCOPE_IN: the values, or their hashes when is_hash */
	uint32		nvals;
	bool		is_hash;
	bool		unknown_len;	/* IN over a parameter array: its length is not known */
	bool		dict_absent;	/* a dictionary of the leaf proves that the value is not in it */
	uint32		dict_lo;		/* LIKE: the codes of the prefix in a dictionary of dict_n values (dict_n 0: no dictionary) */
	uint32		dict_hi;
	uint32		dict_n;
} SiftCardPred;

typedef struct SiftCardQuery
{
	const SiftCardPred *preds;
	uint32		npreds;
	bool		has_window;		/* the partitions are those that overlap [win_lo, win_hi] */
	int64		win_lo;
	int64		win_hi;
	int32		lead_col;		/* the leaf the scan or sort leads with, -1 for none */
	const uint16 *payload_cols;
	uint32		npayload;
	bool		has_uncovered;	/* quals remain that no leaf describes */
} SiftCardQuery;

typedef struct SiftCardEst
{
	double		total_live_rows;
	double		est_rows;
	double		selectivity;
	double		g_eff;
	double		g_total;
	double		b_pred_comp;
	double		b_pay_dec;
	double		key_correlation;
	double		confidence;
	bool		exact_zero;
	bool		used_scope_l2;
	double		decided[SIFT_CARD_MAX_PREDS];	/* of each predicate, the share of the rows of the granules kept whose zone decides it for every row (sampled granules; 0 without a sample) */
	bool		shared[SIFT_CARD_MAX_PREDS];	/* of an equality or IN list, a sampled zone holding its values holds others: their share is the share of one value of its range */
	bool		has_uncovered_quals;
} SiftCardEst;

extern void sift_card_estimate(const SiftCardStatsView *s, const SiftCardQuery *q, SiftCardEst *out);

/* the operators the scan spends before its first row: the source opened and its first unit decoded (0.1 ms measured warm), and for each partition it reads, the open of its own index (40 us) */
#define SIFT_OPEN_OPS			40000.0

typedef struct SiftCostInputs
{
	double		g_eff;			/* granules left by the zone maps and the primary index */
	double		b_dec;			/* bytes decoded from the columns the query reads, over those granules */
	double		b_io;			/* bytes those columns take in storage over the same granules: what a page read costs (b_dec when nothing is stored smaller) */
	double		n_groups;		/* output groups (estimate_num_groups), >= 1 */
	double		f_join;			/* fanout of the star-schema lookups, >= 1 (1: one table) */
	double		r_bw_cpu;		/* cpu_operator_costs per 64 bytes decoded (12: about 2.7 GB/s, what a warm scan of a column of numbers measures) */
	double		f_cold;			/* share of those bytes that is not in shared buffers or the cache of the operating system, and costs a page read */
	double		n_ship;			/* records the workers hand to the merge when they ship more than the groups (a count(DISTINCT) ships its values), else 0 */
	Cost		qual_row;		/* what the tests of a row decoded cost beyond its decode: the quals PostgreSQL's executor runs (agg/qual/ffi.h), the search of an IN list */
} SiftCostInputs;

#define SIFT_COST_R_BW_CPU		12.0

/* The share of the pages of a relation that is neither in shared buffers nor in the cache of the operating system (effective_cache_size): what f_cold is for a scan of it */
extern double sift_agg_cold_share(double pages);

/* The operators (cpu_operator_cost units) the scan spends decoding the bytes and aggregating the rows, before the page reads and the lookups */
extern void sift_agg_estimate_cost(const SiftCostInputs *in, double selectivity, bool is_preagg, bool is_streaming,
								   double fixed_cost, int n_workers, Cost *startup_out, Cost *total_out);

/*
 * The number of workers (0: serial) that prices lowest, at most max_workers; startup and total are those of the choice.
 * fixed_cost is what the scan pays before its first row and no worker shortens: the open of its indexes, the plans and the lookup tables of its joins.
 */
extern int	sift_agg_choose_workers(const SiftCostInputs *in, double selectivity, bool is_preagg, bool is_streaming,
									double fixed_cost, int max_workers, Cost *startup_out, Cost *total_out);

struct SiftPreaggIndexSpec;

extern bool sift_agg_range_join_periods(PlannerInfo *root, RelOptInfo *rel,
										const SiftAggSpec *spec,
										AttrNumber *att_out,
										double (*cb)(double lo, double hi, void *ctx),
										void *ctx,
										double *window_days_out,
										double *cb_sum_out);
extern bool sift_agg_spec_range_days(PlannerInfo *root, RelOptInfo *rel, Relation heap, Relation index, const SiftAggSpec *spec, double *full_days, double *window_days, double *span_days);
extern bool sift_preagg_plan_is_month_only(const struct SiftPreaggIndexSpec *definition);
extern const struct SiftPreaggIndexSpec *sift_agg_derived_preagg_catalog_def(Relation heap, Relation index, Relation base);

typedef struct SiftAggCostIn
{
	Cost		open;
	Cost		qual_row;
	double		tuples;			/* the rows of the relation */
	double		rows;			/* the rows that pass its quals */
	double		pages;			/* of the relation */
	double		f_prune;		/* the share of the granules the quals leave */
	double		row_frac;		/* the share of the rows kept as rows (write buffers): each is decoded and vetted, whatever the quals leave */
	double		groups;
	double		f_join;			/* star-join fanout (>= 1.0; 0 treated as 1.0) */
	int			ncols_read;		/* the attributes of the host the statement reads: keys, aggregate arguments, quals */
	int			natts;			/* the attributes of the relation, which its pages hold alike */
} SiftAggCostIn;

extern double sift_agg_range_join_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec, const SiftCardStatsView *view, double granules);
extern Cost sift_agg_open_cost(PlannerInfo *root, const RelOptInfo *rel, const SiftAggSpec *spec, Oid relid, bool is_table);
extern void sift_agg_scan_cost(const SiftAggCostIn *in, Cost *startup, Cost *total);

/* The number of attributes of the host the spec reads: the keys, the arguments of the aggregates, the columns of the FILTER clauses and of the quals */
extern int	sift_agg_spec_ncols_read(const SiftAggSpec *spec);

/* The clauses of a relation as the estimator's query: preds and vals are its storage; rest holds the clauses no predicate describes */
typedef struct SiftAggCardQuery
{
	SiftCardPred preds[SIFT_CARD_MAX_PREDS];
	uint64	   *vals;
	uint32		nvals;
	uint32		cap;			/* the values vals has room for */
	SiftCardQuery q;
	List	   *rest;
	const OpExpr *eq[SIFT_CARD_MAX_PREDS];	/* the clause of each equality to a constant */
} SiftAggCardQuery;

extern void sift_agg_card_query(const List *clauses, Index relid, const IndexOptInfo *ix, SiftAggCardQuery *out);

/* rel->rows from the statistics; false (rel untouched) when the estimate is not trusted or the relation is under row security */
extern bool sift_agg_card_rel(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view);

/* The first leaf of the statistics of the column (0-based) of the index: a column that is an array or a document takes several leaves, so a later column is not at its own position */
extern int sift_agg_card_leaf(const IndexOptInfo *ix, int col);

/* The groups of the keys (Vars of the index) over rows rows, a key without a distinct count of its own taken from PostgreSQL; -1 when no key has one or the relation is under row security */
/*
 * Of each leaf of the index, the share of the rows of the granules the quals keep whose column the scan still decodes to test them: a granule whose zone decides every
 * predicate on the leaf is tested without it (sampled granules; a leaf a clause the statistics cannot describe reads keeps 1). NULL without statistics: every row.
 */
extern double sift_agg_card_groups(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, const List *group_exprs, double rows);

/* The attribute of the table the parts of the index are sorted by first (0: none) */
extern AttrNumber sift_agg_lead_heap_att(const IndexOptInfo *ix);

/*
 * The share of the granules (in *sel: of the rows) the quals of rel leave that do not read the key the parts of ix are sorted by first, at most cap: a join that keeps the granules of
 * some keys (sift_agg_join_key_share) keeps that share of them, as the parts hold the rows of each key ordered by the columns after it
 */
extern double sift_agg_off_key_sel(PlannerInfo *root, RelOptInfo *rel, AttrNumber lead, double cap);

/* What the scan pays for the spill of the groups that do not fit the memory of a hash aggregate, priced as PostgreSQL prices its own; *need_bytes: the bytes of the groups */
extern Cost sift_agg_group_spill_cost(const SiftAggSpec *spec, double groups, double rows, double *need_bytes);

/* The inputs of that cost (agg/cost/ffi.h) for a scan that spreads over workers: the bytes decoded, the share of the decoded rows that pass the quals, and the open the workers do not share */
typedef struct SiftAggAggPrice
{
	SiftCostInputs in;
	double		selectivity;
	Cost		open;
	double		rows_in_units;
	double		budget_rows;	/* rows_in_units before F2 preagg scaling: the granules workers actually claim */
	double		granule_rows;	/* the rows of a granule of the index: what a participant of a parallel scan claims at a time */
	double		answered;		/* the share of the rows of the index its pre-aggregates answer (sift_agg_preagg_answered) */
	double		range_prune;	/* the granule prune share from base/range/join-range quals before route/key_runs */
} SiftAggAggPrice;

/* the price of the scan of an index for a spec whose pruning and route are fixed: one for any groups, which the cost of the scan sets */
extern SiftAggAggPrice sift_agg_agg_price(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec);
extern void sift_agg_price_cost(const SiftAggAggPrice *price, double groups, Cost *startup, Cost *total);

extern void sift_agg_scan_price(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, AttrNumber key, const List *vqual, Cost *open, Cost *total);

/* Per row decoded, the search of the constants of the IN lists among the clauses (over the columns of the table) that a scan of the index ix tests each row against */
extern Cost sift_agg_in_lists_cost(const IndexOptInfo *ix, const List *clauses);

/* What a scan pays to give one row it fetches by its tag: of a sift_table its locate and decode (SIFT_TABLE_FETCH_OPS), of an index the tuple of the heap */
extern Cost sift_agg_fetch_cost(bool is_table);

/* The elements of a constant array (0: NULL or no constant) */
extern uint32 sift_agg_const_array_len(const Node *e);

/* What a sequential read of the relation with its own conditions costs, less the page reads of the share of its pages the cache holds, as sift_agg_dim_cost prices a dimension */
extern Cost sift_agg_rel_read_cost(const RelOptInfo *rel);

/*
 * What the node pays to read a dimension whole: the price of its plan, less the page reads of the share of its pages the cache holds when a sequential scan takes the table or a btree
 * index-only scan reads the whole index (no condition bounds its leading key); a nested loop is its two sides so priced, and either a probe of the cached index of the inner side for
 * each outer row or PostgreSQL's own price of the loop's rescans and joined rows
 */
extern Cost sift_agg_dim_cost(const PlannerInfo *root, const Path *child, const RelOptInfo *fact);

/*
 * The same with the btree reads for the keys of IN lists as the cache holds their pages: their descents (one a key the sorted keys do not find on a page already read), their entries and
 * the heap pages of their rows, as the probes of a nested loop are priced. It chooses among the plans of one dimension (the keyed read or the whole one of a table the statistics say
 * nothing of, whose index PostgreSQL prices for a heap order it does not know; the plans of the join of chained dimensions); the statement keeps PostgreSQL's price of an index read for
 * keys, as the normal plan that reads the same index is priced
 */
extern Cost sift_agg_read_cost(const PlannerInfo *root, const Path *child, const RelOptInfo *fact);

/* What one run of the inner side of a nested loop costs when it probes an index for the row of its outer side (a sub-select run for each row: its plan started again as well); -1 when it does not */
extern Cost sift_agg_probe_run_cost(const Path *inner);

/* The share of the rows of the relation the keys most common values of the column hold above share of its rows: 0 for a flat column of no fewer values than keys/share, or one without statistics */
extern double sift_agg_key_top_excess(PlannerInfo *root, RelOptInfo *rel, AttrNumber att, double keys, double share);

/* The same for the clauses of the sift_table relid: its ctid bounds keep the share of its sampled granules that have a row on a block of the range, as its scan reads them (PostgreSQL prices
 * them by the pages of the relation, which are not its TID space); a format that keeps no TID envelope of its granules, the share of the virtual blocks it handed out that the range covers */
extern double sift_agg_table_prune(PlannerInfo *root, Index relid, const List *clauses, AttrNumber lead_att);
/* The share of the granules of the sift_col index ix the clauses (RestrictInfos of rel) leave: the zones of its sampled granules, its TID envelopes and its lead key */
extern double sift_agg_index_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, List *clauses);

#endif	/* SIFT_AGG_COST_FFI_H */
