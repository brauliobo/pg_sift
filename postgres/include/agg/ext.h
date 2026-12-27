#ifndef SIFT_AGG_EXT_H
#define SIFT_AGG_EXT_H
extern void (*const sift_vtbl_agg_exec_host[])(void);
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_plan_pb[])(void);
extern void (*const sift_vtbl_f2_agg_host[])(void);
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
#define sift_card_estimate ((void (*)(const SiftCardStatsView *s, const SiftCardQuery *q, SiftCardEst *out)) sift_vtbl_agg_plan_host_pg[333])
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
#define sift_agg_estimate_cost ((void (*)(const SiftCostInputs *in, double selectivity, bool is_preagg, bool is_streaming, double fixed_cost, int n_workers, Cost *startup_out, Cost *total_out)) sift_vtbl_agg_plan_host_pg[76])
#define sift_agg_choose_workers ((int (*)(const SiftCostInputs *in, double selectivity, bool is_preagg, bool is_streaming, double fixed_cost, int max_workers, Cost *startup_out, Cost *total_out)) sift_vtbl_agg_plan_plan_pb[0])
struct SiftPreaggIndexSpec;
#define sift_agg_range_join_periods ((bool (*)(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, AttrNumber *att_out, double (*cb)(double lo, double hi, void *ctx), void *ctx, double *window_days_out, double *cb_sum_out)) sift_vtbl_agg_plan_host_pg[219])
extern bool sift_agg_spec_range_days(PlannerInfo *root, RelOptInfo *rel, Relation heap, Relation index, const SiftAggSpec *spec, double *full_days, double *window_days, double *span_days);
#define sift_preagg_plan_is_month_only ((bool (*)(const struct SiftPreaggIndexSpec *definition)) sift_vtbl_f2_agg_host[57])
#define sift_agg_derived_preagg_catalog_def ((const struct SiftPreaggIndexSpec *(*)(Relation heap, Relation index, Relation base)) sift_vtbl_f2_agg_host[1])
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
#define sift_agg_scan_cost ((void (*)(const SiftAggCostIn *in, Cost *startup, Cost *total)) sift_vtbl_agg_plan_host_pg[243])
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
#define sift_agg_card_query ((void (*)(const List *clauses, Index relid, const IndexOptInfo *ix, SiftAggCardQuery *out)) sift_vtbl_agg_plan_host_pg[45])
#define sift_agg_card_rel ((bool (*)(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view)) sift_vtbl_agg_plan_host_pg[46])
#define sift_agg_card_leaf ((int (*)(const IndexOptInfo *ix, int col)) sift_vtbl_agg_plan_host_pg[44])
extern double sift_agg_card_groups(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, const List *group_exprs, double rows);
#define sift_agg_group_spill_cost ((Cost (*)(const SiftAggSpec *spec, double groups, double rows, double *need_bytes)) sift_vtbl_agg_plan_host_pg[124])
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
#define sift_agg_price_cost ((void (*)(const SiftAggAggPrice *price, double groups, Cost *startup, Cost *total)) sift_vtbl_agg_plan_host_pg[214])
extern void sift_agg_scan_price(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, AttrNumber key, const List *vqual, Cost *open, Cost *total);
#define sift_agg_fetch_cost ((Cost (*)(bool is_table)) sift_vtbl_agg_plan_host_pg[87])
extern uint32 sift_agg_const_array_len(const Node *e);
extern Cost sift_agg_dim_cost(const PlannerInfo *root, const Path *child, const RelOptInfo *fact);
extern double sift_agg_table_prune(PlannerInfo *root, Index relid, const List *clauses, AttrNumber lead_att);
#include "access/tupdesc.h"
#include "nodes/pg_list.h"
#include "commands/explain.h"
#include "nodes/execnodes.h"
#include "access/genam.h"
#include "nodes/params.h"
#include "utils/tuplestore.h"
#include "utils/array.h"
#include "agg/planning.h"
#include "agg/vec.h"
#include "core/ffi.h"
#define SIFT_AGG_XELEM_COLS	16		/* the columns of an element: at most SIFT_F2_PULL_MAX_CHILD */
#define SIFT_AGG_XTESTS		16		/* the tests of the elements of an array a statement makes of a row (EXISTS, jsonpath): each is a boolean of the row */
#define SIFT_AGG_XSTREAMS	4		/* the arrays of a row whose elements one statement reads: the one its pairs come from and those its tests read */
#define SIFT_AGG_XCMPS		4		/* the comparisons of an element with a column of its row one test has */
#define SIFT_AGG_SERIES_DIM	(SIFT_STAR_MAX_DIMS + 1)
typedef struct SiftAggXSeries
{
	int			lo;
	int			hi;
	int64		step;
	Oid			type;
	bool		left;
} SiftAggXSeries;
typedef struct SiftAggXDim
{
	SiftAggJoinMode mode;
	bool		first_row;		/* a lateral sub-select cut to its first row (agg/ffi.h), read as the first row of each key of its table */
	bool		probed;			/* ... read by probes of the sub-select for the keys of the fact rows */
	bool		at_most_one;	/* a left lookup can match at most one row per probe */
	int			nkeys;
	uint32		null_safe;		/* bit k: key k compares IS NOT DISTINCT FROM (NULL matches NULL) */
	uint32		guard_dims;		/* bit g: quiet emptying dim g must hold rows before this dim runs */
	uint32		guard_any_row;	/* bit g: any tuple from guard dim g (even NULL key) suffices */
	int			fatt[SIFT_STAR_MAX_KEYS];	/* the attribute of the index each key is of the fact table (fsrc SAGG_SRC_ATTR) */
	Oid			ftype[SIFT_STAR_MAX_KEYS];
	SiftAggSrc	fsrc[SIFT_STAR_MAX_KEYS];	/* where the probing side has the key: a column of the index, the element of the unnest (fslot: its column) or a payload column of an earlier dimension (fdim, fslot) */
	int			fdim[SIFT_STAR_MAX_KEYS];
	int			fslot[SIFT_STAR_MAX_KEYS];
	int			kx[SIFT_STAR_MAX_KEYS];		/* a key the probing side computes: 1 + its place in SiftAggExt.kexpr, the other fields of it naming no column (0: the column they name) */
	int			kres[SIFT_STAR_MAX_KEYS];	/* a key the plan of the dimension computes from its columns: its position in the tuples of that plan (0: the column kcol names) */
	Oid			ktype[SIFT_STAR_MAX_KEYS];	/* the type of the key column of the dimension */
	AttrNumber	kcol[SIFT_STAR_MAX_KEYS];	/* the column of the dimension: its attribute while planned, then its position in the tuples of its plan */
	Index		kvarno[SIFT_STAR_MAX_KEYS];	/* the relation of the column when the dimension is a join of several (0: the attribute is the one of the only relation) */
	int			npay;
	AttrNumber	pcol[SIFT_STAR_MAX_PAY];
	Oid			ptype[SIFT_STAR_MAX_PAY];
	double		span;			/* the planner's: the values the statistics say the one integer key of a dimension of unique keys spans, which the table of its dense form is as wide as (0: none) */
	double		plan_rows;		/* planner's estimated row count for this dimension (0: unknown) */
	bool		sparse;			/* the statistics say the keys spread past what the dense form holds: its table starts in the hash form */
	Index		pvarno[SIFT_STAR_MAX_PAY];	/* as kvarno, of each payload column */
	int			pres[SIFT_STAR_MAX_PAY];	/* a payload expression hoisted onto the dimension plan: its 1-based resno (0: plain column pcol/pvarno) */
	uint32		prow_ref;		/* bit c: payload slot c is a packed ctid row-ref (TIDOID from subplan, stored as INT8OID) */
	Oid			scope_summary_oid;	/* scope summary index matching a filter-only strict dim (InvalidOid: none) */
	int			scope_ord;			/* scope ordinal on scope_summary_oid */
	Expr	   *scope_keys;			/* constant key expression (int or int array) for the scope */
} SiftAggXDim;
typedef enum SiftAggElemFn
{
	SAGG_E_UNNEST = 0,
	SAGG_E_RECORDSET,
	SAGG_E_PATH,
	SAGG_E_ELEMS_TEXT,
	SAGG_E_OBJECT_KEYS,
	SAGG_E_ELEMS_INT,
	SAGG_E_MEMBERS,
	SAGG_E_EACH,
	SAGG_E_EACH_TEXT
} SiftAggElemFn;
typedef enum SiftAggValueRead
{
	SAGG_V_NONE = 0,
	SAGG_V_TEXT,
	SAGG_V_RAW,
	SAGG_V_CAST,
	SAGG_V_NUMBER,
	SAGG_V_NUMERIC,
	SAGG_V_INT2,
	SAGG_V_INT4,
	SAGG_V_INT8
} SiftAggValueRead;
typedef struct SiftAggXElem
{
	SiftAggElemFn fn;
	int			attno;
	Oid			type;			/* unnest: the type of the element */
	int			group_leaf;
	SiftArrKind image;			/* unnest of an array the index keeps as its image alone (paths 'auto:'), of elements of this kind: group_leaf and col_leaf[0] are its head, whose images the
								 * store walks for the elements; 0: none */
	char	   *key;			/* recordset: the key of the document whose array it takes apart (jsonb_to_recordset(doc -> 'key')); NULL for the document itself */
	bool		left;			/* LEFT JOIN LATERAL ... ON true: a row with no element is kept with a NULL one */
	bool		semi;			/* EXISTS over the elements: a row once, when an element passes elem_where, and no element */
	SiftAggValueRead vread;		/* jsonb_each, jsonb_each_text: how the statement reads column 1, the value of the member (column 0 is its key) */
	int			ncols;
	int			col_leaf[SIFT_AGG_XELEM_COLS];
	Oid			col_type[SIFT_AGG_XELEM_COLS];
	bool		col_kind[SIFT_AGG_XELEM_COLS];	/* the column is the kind of the value the leaf has in the element (SIFT_ELEM_KIND_*, agg/vec.h), not the value */
	Oid			col_valid_type[SIFT_AGG_XELEM_COLS];	/* the text of a member the statement reads the NULLs of only (`e ->> 'k' IS NULL`, count): the type its typed leaf is read as, whose
													 * validity the column has with no text (a row read from the heap has the text); InvalidOid: a column of values */
} SiftAggXElem;
typedef struct SiftAggXCmp
{
	int			op;
	int			elem;
	int			outer;
	Oid			outer_type;
	int			group;
} SiftAggXCmp;
typedef struct SiftAggXTest
{
	int			need;
	bool		nullable;
	bool		joined;
	int			stream;			/* the array whose elements the test reads (sift_agg_ext_stream) */
	int			doc_leaf;
	int			dim;			/* >= nmain: first lookup dimension probed per element of stream; -1: none */
	int			ndims;			/* number of lookup dimensions for this test (>= 1 when dim >= 0) */
	int			stage;			/* >= 0: main dims [0 .. stage) run before this test's raising exprs; -1: ext->td_after */
	int			ncmps;
	SiftAggXCmp	cmp[SIFT_AGG_XCMPS];
} SiftAggXTest;
#define SIFT_AGG_RESID_COLS	16
typedef enum SiftAggEmptyReads
{
	SAGG_EMPTY_NONE,			/* none: it reads the dimension first */
	SAGG_EMPTY_FIRST,			/* those up to the first its quals keep, in the order of the table: a hash join reads one outer row before it builds its table */
	SAGG_EMPTY_ALL,				/* every row: a nested loop over the fact table, or a hash table of it built first */
	SAGG_EMPTY_NULLS,			/* probe a preserved dimension if it has NULL-key rows */
	SAGG_EMPTY_UNKNOWN			/* a plan not known here (the planner keeps the normal plan) */
} SiftAggEmptyReads;
typedef struct SiftAggExt
{
	int			ndims;
	SiftAggXDim	dim[SIFT_STAR_MAX_DIMS];
	SiftAggXSeries series;
	List	   *kexpr;			/* the probing sides of the keys that are expressions (lower(i.category), o.k + i.n - 3), over the virtual attributes 1.. of rcol like resid: PostgreSQL's evaluator gives their vectors before the dimension is probed */
	List	   *jexpr;			/* the keys and arguments of the joined rows (coalesce(m.tag, '-'), s.kind || o.source), over the same attributes: PostgreSQL's evaluator gives their vectors after the
								 * last dimension, the columns of SIFT_AGG_JOINED_DIM */
	List	   *resid;			/* the conditions of the join that no key says (an inequality, a WHERE over the columns of a left join), over the virtual attributes 1.. of rcol (agg/join/ffi.h); a pair that fails one leaves the join */
	List	   *on[SIFT_STAR_MAX_DIMS];	/* the conditions of the ON clause of dimension d that no key says, over the same virtual attributes: a pair that fails one is no match (a fact row of a left or full join is kept without the dimension row, a row of a right or full join's dimension stays unmatched) */
	int			nrcol;
	SiftAggCol	rcol[SIFT_AGG_RESID_COLS];
	bool		unnest;
	bool		row_tests;		/* the statement has no lateral relation: each row is one pair, and its tests are its flags */
	SiftAggXElem elem;			/* stream 0: the array the lateral relation takes apart, or the first one the tests read */
	int			nstreams;		/* the other arrays the tests read, streams[0 .. nstreams): the scan reads elements of 1 + nstreams arrays */
	SiftAggXElem streams[SIFT_AGG_XSTREAMS - 1];
	List	   *where;			/* unnest: the quals of the fact table over INDEX_VAR attributes, which the scan evaluates on its batches (it has no index keys) */
	List	   *elem_where;		/* unnest: the quals of the element in the order the executor of the statement runs them (agg/unnest/ffi.h): a comparison the scan decides, over the virtual attributes of its
								 * columns (agg/unnest/ffi.h), or a clause PostgreSQL evaluates as (the clause over the inputs of SIFT_AGG_PGX_RELID, the slot and type of each input) */
	int			ntests;			/* tests of the row's elements: the scan gives each row once, with a flag for each test (the attribute SIFT_AGG_XFLAG_VATT + i of a FILTER) */
	SiftAggXTest test[SIFT_AGG_XTESTS];
	List	   *test_quals;		/* of each test: its parts over the element columns, the expression a row the leaves cannot hold is decided by (a jsonpath; NIL for an EXISTS, decided by the function),
								 * and its disjunctions: of each, the arms over the element columns that are no comparison with the row (SiftAggXCmp.group) */
	List	   *elem_names;		/* recordset: the name of each column, as String nodes */
	List	   *elem_array;		/* unnest: the array of a row as an expression of the table's columns when it is not the column of elem.attno itself (doc -> 'key', or an expression of the index), which the rows read from the heap evaluate; NIL otherwise */
	List	   *stream_names;	/* of each stream after the first: the elem_names of its array */
	List	   *stream_arrays;	/* of each stream after the first: its array as an expression of the table's columns, which the rows read from the heap evaluate */
	List	   *heap_where;		/* unnest: the quals of the fact table as the statement has them, which a row read from the heap is tested with (the batches of the index decide the others) */
	List	   *late_probe;		/* unnest: the keys and aggregates that read a column of the element computed late, for a member whose cast raised (agg/unnest/ffi.h) */
	bool		late_joined;	/* unnest: a key, ON or residual condition of the join reads a column of the element computed late: the pair of a member whose cast raised raises when it is made,
								 * as PostgreSQL evaluates the condition before the join can drop the pair */
	bool		quals_first;	/* a qual of the fact table may raise: the keys of the dimensions narrow no fact row ahead of it (scan keys, a filter of an unnest, a scope route), as PostgreSQL tests it before the join */
	bool		cut_equi_only;	/* quals_first cleared via star_filter_covers_cut(): only equi/semi dimensions filter the fact scan ahead of raising quals, never uncovered period dimensions */
	bool		jexpr_row;		/* more than one expression in jexpr may raise: reach_groups evaluates jexpr and folds row by row */
	bool		key_raises;		/* a key probe expression of a dimension may raise: dimension keys do not filter the fact scan ahead of evaluating it */
	List	   *late_where;		/* unnest: the quals of the element as the statement has them, over the member, when elem_where reads a late column (agg/unnest/ffi.h); NIL otherwise */
	SiftAggEmptyReads empty_reads;	/* quals_first: what PostgreSQL's plan reads of the fact table when a dimension of an inner or semi join has no row */
	int			nmain;			/* the main dimensions before an EXISTS (ndims when not semi) */
	int			td_after;		/* main dims [0 .. td_after) run before raising test_dim; [td_after .. nmain) after */
	uint32		td_empty_none;	/* bit d (d >= td_after): every retained PG path skips td when dim d is empty */
	uint32		td_empty_any_row;	/* bit d: PG skips td only when dim d has 0 rows altogether (nnull == 0 too) */
	uint32		dim_empty_none;	/* bit d (d < nmain): every retained PG path skips fact when dim d has 0 rows (nrows == 0 && nnull == 0) */
	uint32		dim_null_skips_fact;
	SiftAggEmptyReads probe_empty;	/* what PostgreSQL's plan evaluates join probe keys on when a dimension has no row */
	List	   *first_quals;	/* SAGG_EMPTY_FIRST: the quals of the fact table over its own columns, in the order PostgreSQL's scan tests them; NIL otherwise */
	List	   *test_inits;		/* SubPlans (InitPlans) adopted from EXISTS sub-selects during planning, moved onto CustomScan.initPlan by sift_agg_plan_path */
} SiftAggExt;
static inline bool
sift_agg_ext_piped(const SiftAggExt *x)
{
	return x != NULL && (x->ndims > 0 || x->series.lo > 0);
}
extern SiftAggCol sift_agg_xdim_key_col(const SiftAggXDim *xd, int k);
extern bool sift_agg_rel_owned(Oid relid, bool is_table);
extern bool sift_agg_input_holds(const SiftAggInput *in, int att, SiftAggClass cls);
extern const SiftCardStatsView *sift_agg_rel_card_view(Oid reloid, bool is_table);
extern SiftAggSource *sift_agg_rel_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted);
#define SIFT_AGG_MAX_BOUNDS	8
typedef struct SiftAggBound
{
	int			slot;
	bool		has_lo;
	bool		has_hi;
	int64		lo;
	int64		hi;
	bool		isnull;			/* a disjunct of an OR range set: the column IS NULL (lo and hi unused) */
} SiftAggBound;
#define SIFT_AGG_MAX_INSETS	4
typedef struct SiftAggRange
{
	int			nbounds;
	SiftAggBound bound[SIFT_AGG_MAX_BOUNDS];
} SiftAggRange;
#define SIFT_AGG_MAX_SETS	4
typedef struct SiftAggRangeSet
{
	int			nranges;
	SiftAggRange *range;
	bool		periodic;		/* the ranges of an equality of a periodic calendar step (agg/periodic.c), which EXPLAIN counts as a filter in source */
} SiftAggRangeSet;
struct SiftAggVexpr
{
	SiftVexprProg prog;
	ZoneOff    *zone;			/* the zone of a timestamptz the program reads: the scan covers the instants of a chunk before it evaluates (zone_cover) */
	int			nbounds;
	SiftAggBound bound[SIFT_AGG_MAX_BOUNDS];
	int			ninsets;
	SiftAggInSet inset[SIFT_AGG_MAX_INSETS];
	int			nsets;
	SiftAggRangeSet set[SIFT_AGG_MAX_SETS];
};
extern void sift_agg_input_init_info(SiftAggInput *in, const IndexOptInfo *ix);
#define sift_agg_input_init_rel ((void (*)(SiftAggInput *in, Relation index)) sift_vtbl_agg_plan_host_pg[134])
#define sift_agg_input_init_table ((void (*)(SiftAggInput *in, Relation tbl)) sift_vtbl_agg_plan_host_pg[135])
extern int sift_agg_input_attno(const SiftAggInput *in, int col);
#define sift_agg_input_bind ((void (*)(SiftAggInput *in, EState *estate)) sift_vtbl_agg_plan_host_pg[132])
extern int	sift_agg_input_add_var(SiftAggInput *in, const Var *v);
extern int	sift_agg_input_add_text(SiftAggInput *in, const Var *v);
extern int	sift_agg_input_add_value(SiftAggInput *in, const Var *v);
extern bool sift_agg_inset_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggInSet *out);
extern void sift_agg_array_elems(ArrayType *a, Datum **elems, bool **nulls, int *n);
extern bool sift_agg_array_ints(MemoryContext keep, const Node *arr, Oid vartype, ParamListInfo params, EState *estate, bool allow_unbound, const int64 **vals, int *n);
extern bool sift_agg_param_value(ParamListInfo params, const Param *p, Datum *value, bool *isnull);
extern Node *sift_agg_bind_param_node(Node *n, ParamListInfo params);
extern void sift_agg_bind_params(SiftAggSpec *spec, ParamListInfo params);
extern void sift_agg_bounds_of(const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, int *n, SiftAggBound *bound);
extern bool sift_agg_or_ranges_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);
extern bool sift_agg_null_range_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);
extern bool sift_agg_ranges_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);
#define sift_agg_periodic_ranges ((bool (*)(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out)) sift_vtbl_agg_plan_host_pg[189])
extern bool sift_agg_vexpr_compile(MemoryContext cxt, const Node *e, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggVexpr *out);
#define sift_agg_vexpr_quals ((bool (*)(MemoryContext cxt, const List *clauses, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggVexpr *out)) sift_vtbl_agg_plan_host_pg[310])
extern void sift_agg_explain_index(ExplainState *es, Oid relid, bool is_table);
extern void sift_agg_explain_count(ExplainState *es, const char *label, int64 value);
extern void sift_agg_stage_target(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *output_rel);
extern Path *sift_agg_postgres_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, PathTarget *target, List *having, double groups);
extern void sift_agg_add_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, List *pathkeys, List *custom_private, List *custom_paths);
extern Path *sift_agg_make_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, List *pathkeys, List *custom_private, List *custom_paths);
extern Path *sift_agg_make_parallel_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, int nworkers, List *pathkeys, List *custom_private, List *custom_paths);
extern Plan *sift_agg_plan_scan(PlannerInfo *root, CustomPath *best, List *tlist, const CustomScanMethods *methods, Oid indexoid, const Node *exprs);
extern bool sift_agg_collect_params(Node *n, List **out);
extern List *sift_agg_scan_tlist(const List *exprs, Index relid, NodeTag extra);
extern Datum sift_agg_numeric_from_i128(SiftI128 v, int scale);
#include "core/cachebudget.h"
#include "col/hll.h"
#include "col/col.h"
#include "nodes/primnodes.h"
#define SIFT_CLAUSE_MAX_PREDS	16
typedef enum SiftPredOp
{
	SPO_EQ,
	SPO_NE,
	SPO_LT,
	SPO_LE,
	SPO_GT,
	SPO_GE,
	SPO_IN,						/* equal to one of the constants */
	SPO_IS_NULL,
	SPO_NOT_NULL,
	SPO_NOT_IN,					/* equal to none of the constants (no NULL among them) */
	SPO_LIKE					/* a text that LIKE matches: the pattern of the shape like whose literal is s (needle) */
} SiftPredOp;
typedef enum SiftPredKind
{
	SPK_INT,
	SPK_F64,
	SPK_STR,
	SPK_NUM,
	SPK_WIDE
} SiftPredKind;
typedef struct SiftPredStr
{
	const uint8 *bytes;
	uint32		len;
} SiftPredStr;
typedef union SiftPredValue
{
	int64		i;
	double		f;
	SiftPredStr s;
	Datum		num;
	sift_w128	wide;
} SiftPredValue;
typedef struct SiftInSet
{
	SiftPredKind kind;
	uint32		n;
	SiftPredValue *values;
	uint32	   *lookup;
	uint32		mask;
	bool		empty;
	bool		has_null;
	bool		has_nan;
} SiftInSet;
extern void sift_in_set_add_numeric(SiftInSet *set, Datum num, int scale);
typedef struct SiftPred
{
	SiftPredOp	op;
	SiftPredKind kind;
	int			group;			/* 0: a conjunct of the clause; n: one of the consecutive arms of the disjunction n, which is a conjunct (the rows of a pred are the ones it is true for, so an OR is their union) */
	int			vec;			/* the column: its index in the vectors given to sift_clause_eval */
	int64		i;
	double		f;
	SiftPredStr s;
	SiftLikeShape like;
	SiftLikeNeedle needle;
	SiftInSet	set;
	bool		empty_array;
} SiftPred;
typedef struct SiftClause
{
	int			npred;
	SiftPred	pred[SIFT_CLAUSE_MAX_PREDS];
} SiftClause;
extern void sift_clause_eval(const SiftClause *c, SiftVec *const *vecs, uint32 n_raw, const uint64 *active, uint64 *out);
#define sift_clause_union_rows ((void (*)(const SiftClause *clauses, SiftVec *const *vecs, uint32 n_raw, const uint64 *active, uint64 gates, uint64 all_true, uint64 *out)) sift_vtbl_agg_exec_host_pg[101])
#define SIFT_PIVOT_MAX_FILTERS	64
typedef struct SiftFilterMasks SiftFilterMasks;
#define sift_fmasks_bits ((const uint64 *(*)(const SiftFilterMasks *m, int f)) sift_vtbl_agg_exec_host[6])
extern bool sift_agg_clause_make_params(MemoryContext cx, const List *quals, SiftAggSpec *spec, SiftClause *out, SiftBytes *canon);
#define sift_agg_numeric_typmod_scale ((int (*)(int32 typmod)) sift_vtbl_agg_plan_host_pg[180])
extern bool sift_agg_clause_bind(MemoryContext cx, const List *quals, const SiftAggSpec *spec, SiftClause *out);
#include "core/compat.h"
#include "core/span.h"
#include "access/relscan.h"
#include "access/skey.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "agg/vk/vk.h"
#include "core/store/ops.h"
#include <stdbool.h>
#include "port/atomics.h"
#include "storage/procnumber.h"
extern PGDLLIMPORT int sift_gpu_mode;
extern PGDLLIMPORT int sift_gpu_min_rows;
extern PGDLLIMPORT char *sift_gpu_device;
extern PGDLLIMPORT int sift_gpu_cache_mb;
extern void sift_gpu_agg_init_gucs(void);
typedef enum SiftGpuMode
{
	SIFT_GPU_OFF,
	SIFT_GPU_AUTO,
	SIFT_GPU_ON
} SiftGpuMode;
typedef struct SiftAggAccIn
{
	int64		n;				/* the values folded: a count, 0 for a state that has none */
	uint64		v0;				/* the low half of an integer sum, a double sum (its bits), a minimum or maximum (a double: its bits) */
	int64		v1;				/* the high half of an integer sum */
	const uint8 *str;			/* the minimum or maximum of a text column: its bytes, which the group copies (NULL: none) */
	uint32		len;
	bool		fsum;			/* native float sum state, including aux */
	int64		aux;
} SiftAggAccIn;
typedef struct SiftAggStrIn
{
	const char *p;
	uint32		len;
} SiftAggStrIn;
extern void sift_agg_group_fold_rec(SiftAggGroup *g, const int64 *key, const SiftAggStrIn *str, uint64 key_nulls, const SiftAggAccIn *acc);
typedef struct SiftGpuIn
{
	int			col;			/* the column slot of the programs below */
	bool		negate;
	uint32		n;
	const int64 *vals;
} SiftGpuIn;
#define SIFT_GPU_ZONE_TESTS 8
typedef struct SiftGpuZoneCmp
{
	int			col;			/* the column slot */
	int			op;
	int64		val;
} SiftGpuZoneCmp;
typedef struct SiftGpuQuery
{
	Relation	rel;			/* the relation of the store: the index of a sift_col, the table of a sift_table */
	Relation	heap;			/* sift_col: its table, whose visibility map says which rows need no test; NULL for a sift_table */
	const SiftGpuOps *ops;		/* the format of the relation */
	SiftStoreSchema sch;		/* its leaf map and the kind of each leaf */
	double		live_rows;		/* the rows its parts hold that are not deleted */
	Snapshot	snap;
	const SiftAggSpec *spec;		/* NULL for a top-N */
	int			ncols;
	int			leaf[SIFT_VK_MAXCOLS];
	int8		mask_col[SIFT_VEXPR_MAX_MASKS];
	const SiftVexprProg *where;
	int			nin;
	const SiftGpuIn *in;
	int			nzone;
	SiftGpuZoneCmp zone[SIFT_GPU_ZONE_TESTS];
	const SiftVexprProg *key[SIFT_VK_MAXKEYS];
	const SiftVexprProg *arg[SIFT_VK_MAXAGGS];
	const SiftVexprProg *filter[SIFT_VK_MAXAGGS];
	const SiftVexprProg *sort;	/* top-N: the expression ordered by */
	SiftVkTopk	topk;			/* the groups: the order of the node that keeps the K best of them (k 0: all groups are wanted) */
	double		est_groups;		/* 0: not known */
	int			parallel_workers;	/* the workers the CPU plan would run besides the leader */
	const struct SiftGpuDictQual *dict;	/* the comparisons of a text column the scan makes: its programs hold a code for each (agg/gpu/scan.h), NULL for none */
} SiftGpuQuery;
struct SiftGpuPlanPriv;
typedef struct SiftGpuPlan
{
	uint32		nparts;			/* the parts of the manifest */
	uint32		ndevice;		/* ... the device reads */
	uint32		ncols;
	uint32		ngran;			/* of the parts the device reads */
	SiftVkGranule *gran;		/* the granule i of the plan has id i */
	SiftVkChunk *chunk;			/* ngran * ncols: the key of each, the rest once loaded */
	uint32	   *est_chunk;		/* per granule: the bytes its chunks take decoded on the device */
	uint64		enc_bytes;		/* the bytes of the chunks as stored, estimated, that the device must be sent when it holds none */
	uint64		rows;			/* the rows the snapshot sees in them */
	uint64		scan_rows;		/* ... in the granules the zones leave to the predicates: what the scan of the CPU reads of them */
	uint64		dead_rows;		/* the rows of their granules the snapshot sees deleted, which the device leaves out (the deletion vectors and the pending deletes) */
	int64		zmin[SIFT_VK_MAXCOLS];	/* of each column, over the granules: the least and the greatest value, and whether every granule says so and whether some holds a NULL */
	int64		zmax[SIFT_VK_MAXCOLS];
	bool		zrange[SIFT_VK_MAXCOLS];
	bool		znulls[SIFT_VK_MAXCOLS];
	bool		cpu_rest;		/* rows are left to the CPU besides the parts the device reads: a part it refuses, the slab of a partition: a result of whole groups cannot be had from the device alone */
	char		why[96];		/* why the last part the device does not read is left to the CPU */
	const SiftGpuOps *ops;		/* the format that made the plan */
	struct SiftGpuPlanPriv *priv;
} SiftGpuPlan;
typedef struct SiftGpuRun
{
	bool		used;
	char		why[160];		/* not used: why */
	double		cpu_ms;			/* what the router estimated */
	double		gpu_ms;
	SiftVkMode	kernel;
	bool		shared;			/* the worker of the server, else a device of the backend's own */
	char		device[128];
	double		pcie_gbps;
	bool		rebar;
	uint32		parts;			/* read by the device, of */
	uint32		parts_all;		/* the parts of the manifest */
	uint64		dead_rows;		/* the rows of the parts read that the snapshot sees deleted */
	uint32		granules;
	uint32		resident;
	uint32		uploaded;
	uint32		batches, partial_jobs;
	uint64		bytes_up;
	uint64		bytes_lz4;
	SiftVkTimes times;
	SiftGpuPlan *plan;
	const uint64 **retry;		/* by plan granule, allocated only after a partial result */
} SiftGpuRun;
typedef struct SiftGpuCand
{
	int64		key;			/* the integer that orders the rows (a double: its order-preserving key) */
	bool		isnull;
	uint32		part_id;
	uint64		part_gen;
	uint32		granule;		/* in the part */
	uint32		row;			/* in the granule */
} SiftGpuCand;
#define SIFT_GPU_EMIT_OPS		64
#define SIFT_GPU_EMIT_POOL		16384
typedef struct SiftGpuEmit
{
	uint32		ops[SIFT_GPU_EMIT_OPS * SIFT_VK_OP_WORDS];
	uint32		nops;
	uint32		pool[SIFT_GPU_EMIT_POOL];
	uint32		npool;
	uint32		nregs;
	uint32		nmasks;
	int			col_reg[SIFT_VK_MAXCOLS];
	int			key_slot[SIFT_VK_MAXKEYS];	/* the column slot of a key that is a plain column, else -1 */
	int			amap[SIFT_VK_MAXAGGS];	/* the aggregate of the job that is the aggregate of the spec, -1 for a COUNT(DISTINCT), which the job does not hold */
	int			dist_slot;		/* the column slot of the value the COUNT(DISTINCT) aggregates count, -1 for none */
	int			dist_reg;		/* ... and its register */
	const char *why;			/* the first reason the device cannot run the query, else NULL */
} SiftGpuEmit;
#define sift_gpu_emit_init ((void (*)(SiftGpuEmit *e)) sift_vtbl_agg_exec_host_pg[110])
#define sift_gpu_emit_agg ((const char *(*)(SiftGpuEmit *e, const SiftGpuQuery *q, SiftVkJob *job)) sift_vtbl_agg_exec_host_pg[109])
#define SIFT_GPU_MARGIN				1.25	/* the device must be this much faster to be chosen */
typedef struct SiftGpuCostIn
{
	SiftVkMode	mode;
	SiftVkFinish finish;		/* HASH: what is read back of the table */
	bool		fast;			/* sift_vk_job_is_fast: a program of columns and comparisons with constants */
	double		rows;
	double		scan_rows;		/* the rows the scan of the CPU reads: those of the granules the zones do not rule out */
	double		enc_bytes;		/* the stored bytes of the columns the query reads */
	double		cold_share;		/* the share of them that is not on the device, 0..1 */
	double		pcie_gbps;
	double		groups;			/* the groups of the result (dense: the slots, hash: the estimate) */
	double		table_words;	/* HASH: the words of the table of the device, which the job clears and the finish reads */
	double		dist_pairs;		/* COUNT(DISTINCT): the pairs of a group and a value the CPU keeps in a hash table (an upper bound: 0 for none) */
	int			ncols;			/* the columns the query reads */
	int			nops;			/* the operations of the program, loads included */
	int			nkeys;
	int			naggs;
	int			njobs;			/* the jobs the scan runs as, each with its own submission (the pieces the dictionaries of the parts cut it in); 0: one */
	int			parallel_workers;	/* the planner's workers; the leader is one more */
} SiftGpuCostIn;
#define sift_gpu_cost_cpu_ms ((double (*)(const SiftGpuCostIn *in)) sift_vtbl_agg_exec_host[15])
#define sift_gpu_cost_gpu_ms ((double (*)(const SiftGpuCostIn *in)) sift_vtbl_agg_exec_host[16])
#define SIFT_GPU_DICT_CMPS	4
typedef struct SiftGpuDictCmp
{
	int			slot;			/* the column slot */
	bool		ne;				/* <> (else =) */
	const char *str;
	uint32		len;
	SiftVexprNode *code;		/* the constant of the comparison */
} SiftGpuDictCmp;
typedef struct SiftGpuDictQual
{
	int			n;
	SiftGpuDictCmp cmp[SIFT_GPU_DICT_CMPS];
	const SiftVexprNode *where;	/* the tree of the WHERE of the scan, whose constants cmp names */
} SiftGpuDictQual;
typedef struct SiftGpuUnit
{
	uint32		g0;				/* the granules [g0, g1) of the plan */
	uint32		g1;
	uint32		part;			/* the first part of it: the one of a unit of a text key */
	bool		skip;			/* no row of it passes (a constant is in no dictionary of its parts): nothing to run */
	SiftVexprProg where;		/* the WHERE with the codes of the unit */
} SiftGpuUnit;
typedef struct SiftGpuUnits
{
	uint32		n;
	SiftGpuUnit *unit;
	bool		text_key;		/* a key of the groups is a text: the groups of two units are of different strings that the numbers of the keys do not tell apart */
} SiftGpuUnits;
extern SiftGpuUnits *sift_gpu_units(const SiftGpuQuery *q, const SiftGpuPlan *p, MemoryContext cx, const char **why);
extern const SiftAggStrIn *sift_gpu_key_strings(const SiftGpuQuery *q, const SiftGpuPlan *p, const SiftGpuUnits *us, const SiftGpuUnit *u, uint32 nkeys, const int *key_slot, const int64 *key, uint64 nulls, SiftAggStrIn *str);
#define SIFT_GPU_SHM_NAME			"sift_gpu_shm"
#define SIFT_GPU_SLOTS				8
#define SIFT_GPU_STAGE_BYTES		((Size) 4 << 20)
typedef struct SiftGpuWireJob
{
	SiftVkMode	mode;
	uint32		ncols;
	uint32		ngran;
	uint32		nchunks;
	uint32		nops;
	uint32		npool;
	uint32		where_slot;
	uint32		nkeys;
	uint8		key_reg[SIFT_VK_MAXKEYS];
	uint32		naggs;
	SiftVkAgg	agg[SIFT_VK_MAXAGGS];
	int64		dense_kmin[2];
	uint32		dense_span[2];
	uint64		est_groups;
	uint64		tables;
	SiftVkFinish finish;
	bool		partial;
	SiftVkTopk	topk;
	uint32		topn_k;
	bool		topn_desc;
	bool		topn_nulls;
	bool		sort_float;
	uint32		sort_reg;
	uint32		max_cand;
	uint64		host_budget;
	SiftVkTabKey tab;
	uint64		chunk_off;
	uint64		gran_off;
	uint64		ops_off;
	uint64		pool_off;
	uint64		wire_bytes;
} SiftGpuWireJob;
typedef struct SiftGpuSlot
{
	pg_atomic_uint64 word;		/* generation << 32 | SiftGpuSlotState */
	pg_atomic_uint32 cancelled;	/* the generation whose backend left: the worker drops the job and frees the slot */
	uint32		owner_gen;		/* the generation owner_pid is of, written after it */
	int32		owner_pid;
	ProcNumber	owner_procno;
	uint32		kind;			/* SiftGpuReqKind */
	uint32		cache_mb;		/* what sift.gpu_cache_mb and sift.gpu_device were in the backend: the worker follows them when no job runs */
	bool		software;		/* sift.gpu = on: a software device may serve the job */
	char		device[64];
	uint32		nkeys;			/* REQ_RESIDENT */
	uint64		tables;			/* REQ_RESIDENT: SiftVkJob.tables */
	SiftGpuWireJob job;
	uint32		status;			/* SiftVkStatus or SIFT_GPU_NEED_BYTES */
	SiftVkResult res;			/* its pointers mean nothing here: acc and cand are at the start of the staging area */
	uint64		acc_bytes;
	uint64		cand_bytes;
	char		error[160];
} SiftGpuSlot;
typedef struct SiftGpuShm
{
	uint32		magic;
	uint32		version;
	pg_atomic_uint32 worker_state;	/* SiftGpuWorkerState */
	ProcNumber	worker_procno;
	pg_atomic_uint32 worker_pid;
	pg_atomic_uint64 heartbeat_us;
	pg_atomic_uint64 failed_at_us;
	pg_atomic_uint64 host_bytes;	/* the host memory the device layer holds (sift_vk_set_account) */
	pg_atomic_uint32 caps_seq;	/* odd while the worker writes caps: a backend copies them again until the sequence is even and has not moved */
	SiftVkCaps	caps;
	char		last_error[160];
	SiftGpuSlot slot[SIFT_GPU_SLOTS];
} SiftGpuShm;
#define SIFT_GPU_SHM_BYTES	(TYPEALIGN(64, sizeof(SiftGpuShm)) + (Size) SIFT_GPU_SLOTS * SIFT_GPU_STAGE_BYTES)
#endif /* SIFT_AGG_EXT_H */
