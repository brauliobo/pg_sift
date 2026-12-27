#ifndef SIFT_AGG_COST_FFI_H
#define SIFT_AGG_COST_FFI_H
#include "postgres.h"
#include "core/host.h"
#include "core/sift.h"
#include "nodes/nodes.h"
#include "agg/engine.h"
#include "nodes/pathnodes.h"
#define SIFT_CARD_MCV_MAX			16
#define SIFT_CARD_HIST_BUCKETS		16
#define SIFT_CARD_MAX_PREDS			32
#define SIFT_CSTAT_HAS_RANGE		(UINT16_C(1) << 0)
#define SIFT_CSTAT_HAS_NDV			(UINT16_C(1) << 1)
#define SIFT_CSTAT_HAS_HIST			(UINT16_C(1) << 3)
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
extern double sift_agg_cold_share(double pages);
extern void sift_agg_estimate_cost(const SiftCostInputs *in, double selectivity, bool is_preagg, bool is_streaming,
								   double fixed_cost, int n_workers, Cost *startup_out, Cost *total_out);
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
extern int	sift_agg_spec_ncols_read(const SiftAggSpec *spec);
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
extern bool sift_agg_card_rel(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view);
extern int sift_agg_card_leaf(const IndexOptInfo *ix, int col);
extern double sift_agg_card_groups(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, const List *group_exprs, double rows);
extern AttrNumber sift_agg_lead_heap_att(const IndexOptInfo *ix);
extern double sift_agg_off_key_sel(PlannerInfo *root, RelOptInfo *rel, AttrNumber lead, double cap);
extern Cost sift_agg_group_spill_cost(const SiftAggSpec *spec, double groups, double rows, double *need_bytes);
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
extern SiftAggAggPrice sift_agg_agg_price(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec);
extern void sift_agg_price_cost(const SiftAggAggPrice *price, double groups, Cost *startup, Cost *total);
extern void sift_agg_scan_price(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, AttrNumber key, const List *vqual, Cost *open, Cost *total);
extern Cost sift_agg_in_lists_cost(const IndexOptInfo *ix, const List *clauses);
extern Cost sift_agg_fetch_cost(bool is_table);
extern uint32 sift_agg_const_array_len(const Node *e);
extern Cost sift_agg_rel_read_cost(const RelOptInfo *rel);
extern Cost sift_agg_dim_cost(const PlannerInfo *root, const Path *child, const RelOptInfo *fact);
extern Cost sift_agg_read_cost(const PlannerInfo *root, const Path *child, const RelOptInfo *fact);
extern Cost sift_agg_probe_run_cost(const Path *inner);
extern double sift_agg_key_top_excess(PlannerInfo *root, RelOptInfo *rel, AttrNumber att, double keys, double share);
/* The same for the clauses of the sift_table relid: its ctid bounds keep the share of its sampled granules that have a row on a block of the range, as its scan reads them (PostgreSQL prices
 * them by the pages of the relation, which are not its TID space); a format that keeps no TID envelope of its granules, the share of the virtual blocks it handed out that the range covers */
extern double sift_agg_table_prune(PlannerInfo *root, Index relid, const List *clauses, AttrNumber lead_att);
extern double sift_agg_index_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, List *clauses);
#endif	/* SIFT_AGG_COST_FFI_H */
