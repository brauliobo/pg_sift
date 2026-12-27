#ifndef SIFT_AGG_PLANNING_H
#define SIFT_AGG_PLANNING_H
#include "catalog/pg_type_d.h"
#include "postgres.h"
#include "access/attnum.h"
#include "nodes/execnodes.h"
#include "agg/vec.h"
#include "agg/vexpr/vexpr.h"
#include "core/host.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "core/limits.h"
#include "agg/kern/kern.h"
#include "core/runtime.h"
typedef enum SiftAggClass
{
	SAGG_C_NONE = 0,
	SAGG_C_I32,					/* int2, int4, date */
	SAGG_C_I64,					/* int8, timestamp, timestamptz */
	SAGG_C_F64,					/* float4, float8 */
	SAGG_C_BOOL,
	SAGG_C_TEXT,					/* text, varchar */
	SAGG_C_DATUM					/* arbitrary PostgreSQL type decoded into SVEC_DATUM */
} SiftAggClass;
#define SIFT_AGG_SCORE_ATTNO		(-1)
#define SIFT_AGG_FOUND_ATTNO(c)	(-2 - (c))
static inline int
sift_agg_attno_found(int attno)
{
	return attno <= SIFT_AGG_FOUND_ATTNO(0) ? SIFT_AGG_FOUND_ATTNO(0) - attno : -1;
}
#define SIFT_AGG_JLEAF_VATT		(1 << 14)
#define SIFT_AGG_JVIRT_VATT		(3 << 13)
#define SIFT_AGG_JVIRT_SPAN		1024
#define SIFT_AGG_JTYPE_VATT		SIFT_AGG_JVIRT_VATT
#define SIFT_AGG_JTEXT_VATT		(SIFT_AGG_JVIRT_VATT + SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JF8_VATT		(SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JB_VATT			(SIFT_AGG_JVIRT_VATT + 3 * SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JPRES_VATT		(SIFT_AGG_JVIRT_VATT + 4 * SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JHELD_VATT		(SIFT_AGG_JVIRT_VATT + 5 * SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JINT_VATT		(SIFT_AGG_JVIRT_VATT + 6 * SIFT_AGG_JVIRT_SPAN)
#define SIFT_AGG_JMEMBER_VATT	(SIFT_AGG_JVIRT_VATT + 7 * SIFT_AGG_JVIRT_SPAN)
static inline bool
sift_agg_vatt_is_json(int attno)
{
	return attno >= SIFT_AGG_JVIRT_VATT;
}
static inline bool
sift_agg_vatt_is_member(int attno)
{
	return attno >= SIFT_AGG_JMEMBER_VATT;
}
static inline int
sift_agg_member_vatt(int jmember, bool jsonb_cast)
{
	return SIFT_AGG_JMEMBER_VATT + 2 * (jmember - 1) + jsonb_cast;
}
static inline int
sift_agg_vatt_leaf(int attno)
{
	return (attno - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
}
static inline bool
sift_agg_vatt_is_presence(int attno)
{
	return attno >= SIFT_AGG_JPRES_VATT && attno < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN;
}
static inline bool
sift_agg_vatt_is_type(int attno)
{
	return (attno >= SIFT_AGG_JTYPE_VATT && attno < SIFT_AGG_JTEXT_VATT) || sift_agg_vatt_is_presence(attno);
}
static inline bool
sift_agg_vatt_raises(int attno)
{
	return (attno >= SIFT_AGG_JF8_VATT && attno < SIFT_AGG_JPRES_VATT) || attno >= SIFT_AGG_JINT_VATT;
}
static inline bool
sift_agg_vatt_is_int_cast(int attno)
{
	return attno >= SIFT_AGG_JINT_VATT && attno < SIFT_AGG_JINT_VATT + SIFT_AGG_JVIRT_SPAN;
}
static inline int
sift_agg_jvatt_base(bool jtype, bool jint, Oid typid)
{
	if (jtype)
		return typid == BOOLOID ? SIFT_AGG_JPRES_VATT : SIFT_AGG_JTYPE_VATT;
	if (jint)
		return SIFT_AGG_JINT_VATT;
	return typid == FLOAT8OID || typid == FLOAT4OID ? SIFT_AGG_JF8_VATT : typid == BOOLOID ? SIFT_AGG_JB_VATT : typid == INT8OID ? SIFT_AGG_JHELD_VATT : SIFT_AGG_JTEXT_VATT;
}
#define SIFT_AGG_MAX_COLS	256
#define SIFT_AGG_MAX_MASKS	SIFT_VEXPR_MAX_MASKS
typedef struct SiftAggInCol
{
	AttrNumber	attno;			/* of the index, 1-based, as SiftAggCol.attno */
	Oid			typid;
	SiftVecType type;
	int16		scale;
	uint8		prec;
	const List *path;			/* attno is a jsonb document's leaf (SIFT_AGG_JLEAF_VATT + its leaf), the column the float8 of the member these keys lead to: the document's heap row gives it when the leaf cannot */
	const Const *numeric_match; /* attno is a float8 leaf or map member tested for jsonb_eq with an exact integer constant */
	bool		jsonb_cast;		/* attno is a key's leaf read as (doc -> 'key')::float8 (SiftAggCol.jsonb_cast): a value the leaf cannot hold is cast from its jsonb, not from its `->>` text */
	bool		jint;			/* attno is a key's integer leaf read as an integer cast (SiftAggCol.jint); false for JHELD containment integer read */
} SiftAggInCol;
static inline SiftVec
sift_agg_in_vec(const SiftAggInCol *ic, void *data, uint64 *valid, uint64 *nan, uint16 n, int16 typlen, bool typbyval)
{
	const bool	datum = ic->type == SVEC_DATUM;
	return (SiftVec) {.data = data,.valid = valid,.nan = nan,.len = n,.dense = true,.type = ic->type,.scale = ic->scale,
		.typid = datum ? ic->typid : InvalidOid,.typlen = datum ? typlen : 0,.typbyval = datum && typbyval};
}
typedef struct SiftAggInMask
{
	AttrNumber	attno;
	char	   *key;			/* NULL: the boolean column itself */
} SiftAggInMask;
struct SiftSipFilter;
struct SiftSipStats;
typedef struct SiftSourceParState
{
	const void *refs;			/* nrefs pointer-free format refs (ref_bytes stride each) */
	uint32		nrefs;
	uint32		ref_bytes;
	const uint64 *staged_dead;	/* leader transaction's staged dead row addresses */
	uint32		nstaged;
	uint64	   *next_unit;		/* atomic cursor in DSM: next logical granule index to claim */
} SiftSourceParState;
typedef struct SiftAggInput
{
	Oid			indexoid;		/* the table when is_table: its attributes are the columns, as the attributes of an index are */
	bool		is_table;
	int			nkeys;			/* the columns of the index: the attribute of the table each holds, 0 for an expression; the attributes of a table (keys is not used) */
	AttrNumber	keys[INDEX_MAX_KEYS];
	int			ncols;
	SiftAggInCol col[SIFT_AGG_MAX_COLS];
	int			nmasks;
	SiftAggInMask mask[SIFT_AGG_MAX_MASKS];
	EState	   *estate;			/* the execution the program runs in (the values of PARAM_EXEC): NULL while a path is made */
	const AttrNumber *part_att;	/* a table read as a partition that numbers its columns otherwise (SiftAggRelSource.part_att): its attribute for each attribute the program names; NULL: the same */
	const struct SiftSipFilter *sip;	/* runtime join filter for Layer A granule pruning; NULL: none */
	int			sip_slot;		/* column slot in col[] carrying the join key */
	struct SiftSipStats *sip_stats;	/* optional granule probe/prune counters */
	const SiftSourceParState *par;	/* parallel unit plan & atomic cursor in DSM; NULL: serial */
} SiftAggInput;
typedef struct SiftAggBatch
{
	uint16		n;
	const SiftVec *col;
	const SiftVexprMaskIn *masks;
	const uint64 *mask;			/* the rows taken, NULL: all n */
	const uint64 *tag;			/* a number per row that names it to fetch (a row id of the source), NULL when the operator reads no other column */
	const uint64 *const *raises;	/* of each column, the rows taken whose value the cast of the statement raises for (NULL: none of the column); NULL: no column raises. The operator raises
									 * one of them (SiftAggSource.raise) for a row PostgreSQL casts the value of */
} SiftAggBatch;
typedef struct SiftAggSource SiftAggSource;
typedef struct SiftAggVexpr SiftAggVexpr;
typedef struct SiftAggGranCounts
{
	uint64		read;
	uint64		pruned_zone;
	uint64		pruned_skip;
	uint64		pruned_search;	/* the units none of whose rows is in the match set of the scan's bridge (SiftAggScanStats.grans_pruned_search) */
	uint64		bridge_rows;	/* the rows of the units read that the bridge keeps */
	uint64		rows;
	uint64		vetted;
	uint64		log_vetted;
	uint64		reread;			/* the rows whose value the leaves cannot hold, read again from the heap row */
	uint64		point_rows;		/* the rows a point directory named for a key (SiftAggScanStats.point_rows) */
} SiftAggGranCounts;
struct SiftAggSource
{
	bool		(*next) (SiftAggSource *s, SiftAggBatch *out);
	void		(*skip) (SiftAggSource *s, const int64 *part_key, const bool *part_nulls);
	bool		(*fetch) (SiftAggSource *s, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull);
	void		(*close) (SiftAggSource *s);
	void		(*raise) (SiftAggSource *s, int col, uint64 tag);
	void		(*granules) (SiftAggSource *s, SiftAggGranCounts *out);
};
extern uint16 sift_agg_vexpr_filter(SiftVexprCtx *ctx, const SiftAggVexpr *quals, const SiftAggBatch *b, uint64 *out);
extern SiftAggVexpr *sift_agg_vexpr_dup(MemoryContext cx, const SiftAggVexpr *quals);
extern void sift_agg_vexpr_cover(const SiftAggVexpr *quals, const SiftAggInput *in, const SiftAggBatch *b);
typedef struct SiftBatchIter
{
	const SiftBatchSel *bs;
	uint32		i;
	uint32		word;
	uint64		bits;
} SiftBatchIter;
static inline bool
sift_vec_nan_at(const SiftVec *v, uint32 r)
{
	return v->nan != NULL && ((v->nan[r >> 6] >> (r & 63)) & 1);
}
enum
{
	SIFT_CELL_STATE_NULL,
	SIFT_CELL_STATE_VALUE,
	SIFT_CELL_STATE_NAN
};
typedef struct SiftBytes
{
	MemoryContext cx;
	uint8	   *buf;
	uint32		len;
	uint32		cap;
} SiftBytes;
typedef struct SiftHugeBytes
{
	MemoryContext cx;
	uint8	   *buf;
	Size		len;
	Size		cap;
} SiftHugeBytes;
static inline uint8 *
sift_hbytes_room(SiftHugeBytes *b, Size more)
{
	const Size	need = b->len + more;
	if (need < b->len)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("byte buffer size overflow"),
						errhint("Use shorter or fewer key and value columns.")));
	if (need > b->cap)
	{
		Size		ncap = b->cap >= 1024 ? b->cap : 1024;
		while (ncap < need)
			ncap = ncap <= SIZE_MAX / 2 ? ncap * 2 : need;
		b->cap = ncap;
		if (b->buf == NULL)
			b->buf = MemoryContextAllocExtended(b->cx, b->cap, MCXT_ALLOC_HUGE);
		else
			b->buf = repalloc_extended(b->buf, b->cap, MCXT_ALLOC_HUGE);
	}
	return b->buf != NULL ? b->buf + b->len : NULL;
}
extern PGDLLIMPORT const CustomPathMethods sift_agg_asof_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_first_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_group_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_join_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_push_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_scope_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_sip_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_stream_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_topn_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_two_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_window_path_methods;
extern bool sift_is_agg_path(const CustomPath *cp);
extern bool sift_is_agg_scan(const CustomScan *cs);
extern bool sift_is_agg_family_scan(const CustomScan *cs);
extern bool sift_is_agg_scan_excl_join_filter(const CustomScan *cs);
extern bool sift_is_scope_scan(const CustomScan *cs);
extern Oid	sift_agg_proj_sort_derived_oid(const CustomScan *scan);
extern bool sift_has_agg_spec(const CustomScan *cs);
#define SIFT_AGG_ARM_SINGLE		"single"
#define SIFT_AGG_ARM_TWO_LEVEL	"two_level"
/*
 * X(ID, slug, sentence, limit, by_design, action): the one table of refusals. The slug is the stable name (docs/USAGE.md lists them). limit is 1 for a slug that is always a fixed limit of the extension
 * (core/limits.h): the query has more of something than the scan holds, and the detail names the limit and its value. by_design is 1 when the normal plan is the answer (a setting, a row lock,
 * a volatile function, no total order, no index, a choice by cost) and 0 when the pushdown lacks the shape.
 * action is the one line an operator reads after the sentence: what to change in the statement, the index or a setting, or "None needed" when the normal plan is the answer.
 */
#define SIFT_AGG_REFUSALS(X) \
	X(OTHER, "other", "the shape is not one the aggregate pushdown proves, and no more specific reason is recorded", 0, 0, "Try a simpler form of the statement (one table, a plain GROUP BY) to find the part that is refused, and report the statement if it should be accepted.") \
	X(NO_SOURCE, "no_source", "no sift_col index or sift_table covers the table", 0, 1, "Create a columnar index: CREATE INDEX ON <table> USING sift_col (<filter_and_group_cols>);") \
	X(WHERE, "where", "a condition of the WHERE or ON clause is not one the scan can test", 0, 0, "Test a column of the index with a comparison, IN, BETWEEN, LIKE or IS NULL, or add the column or expression the condition reads to the sift_col index.") \
	X(AGGREGATE, "aggregate", "an aggregate, or its FILTER, DISTINCT or ORDER BY, is not one the scan computes", 0, 0, "Use aggregates supported by SiftAgg (see docs/AGG.md) without the unsupported clause, or compute the remaining aggregates in an outer query.") \
	X(KEY, "key", "a GROUP BY key, a grouping set or an output of the statement is not one the scan computes", 0, 0, "Group by columns of the index or expressions of them (date_trunc, date_bin, arithmetic), and compute the other outputs in an outer query.") \
	X(JSONB, "jsonb", "the statement reads both the JSON type and the value of a key, and the leaf of the key cannot hold the values of the other types its type test leaves out", 0, 0, "Test the type in the WHERE clause (jsonb_typeof(doc -> 'k') = 'number'), whose scan keys drop the other rows before the value is read.") \
	X(JSON_ORDER, "json_order", "a cast of a JSON value that can raise would run for a row the normal plan tests first and drops", 0, 0, "Guard the cast with a type test of the same key (jsonb_typeof(doc -> 'k') = 'number'), or declare the path with the type it is cast to.") \
	X(FORMAT, "format", "the format of the index or sift_table lacks a capability the statement needs", 0, 0, "Rebuild the index or sift_table in the current format (REINDEX, VACUUM FULL), or compute the part the detail names in an outer query.") \
	X(SCOPE, "scope", "a join to the scope relation of a scope index is not one the scope read proves equal to the join: the join runs as written", 0, 0, "Join the scope relation by its declared member column to the declared column of the table, bind its scope key with an equality or an IN list of constants or parameters, and read no other column of it; the detail names what differs.") \
	X(TOPN_SHAPE, "topn_shape", "the ORDER BY with LIMIT is not over the scanned table's columns with a condition the scan tests", 0, 0, "ORDER BY columns of the scanned table with a WHERE filter the scan tests, followed by LIMIT; compute DISTINCT, set operations and windows that are not aggregates over the whole set in an outer query.") \
	X(COST, "cost", "the normal plan is estimated cheaper than the scan", 0, 1, "None needed, the normal plan is estimated cheaper (compare scan_cost vs normal_cost); run ANALYZE <table> if row estimates are stale.") \
	X(JOIN, "join", "the statement joins more tables than the scan looks up, or joins them in a way it does not", 0, 0, "Join the fact table to at most 16 small tables, each on equalities of its keys, or aggregate the rest of the join in an outer query.") \
	X(TWO_ARMS, "two_arms", "the arms of the two level aggregate are not UNION ALL branches of aggregates over one scan, each grouped by a unique row id", 0, 0, "Write the arms as UNION ALL branches of aggregates over one scan, each grouped by a unique row id.") \
	X(WINDOW_FIRST, "window_first", "the first rows of each group, asked with a window function (rn = 1, rn <= N), are not the one window of a sub-select the scan computes", 0, 0, "Ask the first rows of each group with one window (row_number(), rank() or dense_rank() OVER (PARTITION BY .. ORDER BY ..)) in the sub-select, and compute the others in an outer query.") \
	X(PREDICATE, "predicate", "the query does not imply the predicate of the derived or base index", 0, 0, "Include the partial index predicate in the query's WHERE clause, or build an index that covers the rows requested.") \
	X(UNLINKED, "unlinked", "the derived index has no usable stored parts for its base", 0, 0, "Run sift.maintain on the derived index to populate or refresh it.") \
	X(DETACHED, "detached", "the derived index has no usable columnar base", 0, 0, "Create or identify a covering Format 2 sift_col index, bind it with ALTER INDEX SET (base = ...), and run sift.maintain.") \
	X(STALE, "stale", "the stored parts belong to an earlier base or index definition", 0, 0, "Run sift.maintain on the derived index to rebuild its stored parts.") \
	X(SERIALIZABLE, "serializable", "the stored summary cannot cover the scan under SERIALIZABLE", 0, 1, "Keep SERIALIZABLE to use the regular plan, or use READ COMMITTED if the query can use that isolation level.") \
	X(TRACKING_UNSEALED, "tracking_unsealed", "the base index has no current delete tracking seal", 0, 1, "Enable track_changes on the base index and run sift.maintain on it.") \
	X(SNAPSHOT, "snapshot", "the stored summary is unavailable to this snapshot", 0, 1, "Start a new transaction to use a newer snapshot.") \
	X(STAGED, "staged", "the stored summary cannot cover this transaction's staged writes", 0, 1, "Commit the writes before reading the stored summary.") \
	X(DERIVED_SHAPE, "derived_shape", "the query does not match the stored order, grouping, measures or lookup keys", 0, 0, "Inspect the index definition and use its ordering, grouping, measures or lookup keys, or build a derived index for the query.") \
	X(NO_MATCHING_CUBE, "no_matching_cube", "no stored cube covers the requested window or grain", 0, 1, "Add a derived summary matching the query window or grain.") \
	X(GROUP_MEMORY, "group_memory", "the groups do not fit the memory of a hash aggregate, and the spill of their partial states makes the scan dearer than the normal plan", 0, 1, "None needed, the normal plan spills for less; raise work_mem or hash_mem_multiplier to hold the groups in memory.")
typedef enum AggRefusal
{
	AGG_REFUSE_NONE = 0,
#define AGG_REFUSAL_ID(id, slug, text, limit, by_design, action) AGG_REFUSE_##id,
	SIFT_AGG_REFUSALS(AGG_REFUSAL_ID)
#undef AGG_REFUSAL_ID
	AGG_REFUSE_COUNT
} AggRefusal;
extern const char *sift_agg_limit_name(int lim);
typedef struct SiftRefusalCandidate
{
	Oid			indexoid;
	Oid			amoid;
	int			cube_ordinal;	/* -1 when not applicable */
	double		coverage;		/* < 0 when not applicable, else [0.0, 1.0] (effective dim/calendar coverage) */
	double		linked_ratio;	/* < 0 when not applicable, else [0.0, 1.0] (linked_rows / rows) */
} SiftRefusalCandidate;
typedef struct SiftRefusalNote
{
	const char *arm;
	const char *slug;
	const char *reason;
	const char *candidate;
	Oid			candidate_oid;
	const char *candidate_name;
	const char *candidate_am;
	int			cube_ordinal;
	double		scan_cost;
	double		normal_cost;
	double		coverage;
	double		linked_ratio;
} SiftRefusalNote;
extern void sift_agg_arm_used(int level, const char *arm);
extern double sift_agg_normal_cost(const RelOptInfo *rel, double k);
typedef enum SiftAggRefusalCat
{
	SAGG_RCAT_SHAPE = 0,
	SAGG_RCAT_EVAL_ORDER,
	SAGG_RCAT_BUDGET,
	SAGG_RCAT_CHILD_UNAVAIL
} SiftAggRefusalCat;
extern void sift_agg_arm_refused_cat(const char *arm, AggRefusal why, SiftAggRefusalCat cat, const char *detail);
extern void sift_agg_arm_candidate_priced(const char *arm, const SiftRefusalCandidate *cand, double scan, double normal);
extern void sift_agg_arm_candidate_refused(const char *arm, const SiftRefusalCandidate *cand, AggRefusal why, const char *detail, bool of_shape);
extern void *sift_agg_arms_save(void);
extern void sift_agg_arms_restore(void *saved, const char *cost_arm, unsigned propagate_mask, double scan_cost, double normal_cost);
extern bool sift_agg_arms_noted(void);
extern bool sift_explain_refusals;
extern void agg_explain_begin(void);
extern void agg_refusals_begin(void);
struct PlannedStmt;
extern void agg_explain_planned(const struct PlannedStmt *ps);
extern List *agg_explain_take(void);
extern void sift_agg_note_preagg_used(Oid index_oid);
#define SIFT_SIP_EXACT_MAX		64
#define SIFT_SIP_MAX_FPR		0.30
#define SIFT_SIP_FLAG_READY			(UINT32_C(1) << 0)	/* finalized: every other flag is valid */
#define SIFT_SIP_FLAG_EMPTY			(UINT32_C(1) << 1)	/* no key: nothing joins */
#define SIFT_SIP_FLAG_HAS_RANGE		(UINT32_C(1) << 2)	/* min_key and max_key hold the keys (an integer or date key, not a hash only) */
#define SIFT_SIP_FLAG_HAS_EXACT		(UINT32_C(1) << 3)	/* exact_keys is every distinct key, sorted */
#define SIFT_SIP_FLAG_HAS_BLOOM		(UINT32_C(1) << 4)	/* the blocks are probed */
typedef struct SiftSipFilter
{
	uint32		state_flags;	/* atomic */
	SiftVecType key_type;		/* SVEC_I32, SVEC_I64, SVEC_STRVIEW, or SVEC_DATUM (uuid): integers sign-extended */
	uint16		n_exact;
	bool		exact_open;		/* every key so far is in exact_keys */
	bool		hash_only;		/* a hash was inserted: the keys have no range and no exact set */
	int64		min_key;		/* INT64_MAX and INT64_MIN until a key is inserted */
	int64		max_key;
	int64		exact_keys[SIFT_SIP_EXACT_MAX];
	uint32		n_blocks;		/* a power of 2, SIFT_SIP_MIN_BLOCKS up to the size allowed */
	uint64		n_inserted;		/* the rows of the build side that were inserted, distinct or not */
	/* the n_blocks Bloom blocks follow, at SIFT_SIP_HDR_BYTES */
} SiftSipFilter;
#define SIFT_SIP_HDR_BYTES		TYPEALIGN(SIFT_SBBF_BLOCK_BYTES, sizeof(SiftSipFilter))
static inline SiftSbbfBlock *
sift_sip_blocks(const SiftSipFilter *sip)
{
	return (SiftSbbfBlock *) ((char *) sip + SIFT_SIP_HDR_BYTES);
}
typedef struct SiftSipStats
{
	uint64		granules_probed;
	uint64		granules_pruned;
	uint64		rows_in;
	uint64		rows_out;
} SiftSipStats;
/* The most bytes of blocks a filter may take: Min(SIFT_SIP_MAX_BYTES, work_mem / 8) */
extern uint64 sift_sip_budget_for_kb(uint64 work_mem_kb);
static inline uint64
sift_sip_budget_bytes(void)
{
	return sift_sip_budget_for_kb((uint64) work_mem);
}
/* An empty filter for about est_ndv distinct keys, its blocks within max_bytes (a power of 2 of blocks, at least SIFT_SIP_MIN_BLOCKS); all in cxt */
extern SiftSipFilter *sift_sip_create(MemoryContext cxt, SiftVecType key_type, uint64 est_ndv, uint64 max_bytes);
extern void sift_sip_free(SiftSipFilter *sip);
extern void sift_sip_insert_i64(SiftSipFilter *sip, int64 key);
extern void sift_sip_finalize(SiftSipFilter *sip);
extern void sift_sip_merge_atomic(SiftSipFilter *dst, const SiftSipFilter *src);
static inline uint32
sift_sip_flags(const SiftSipFilter *sip)
{
	return __atomic_load_n(&sip->state_flags, __ATOMIC_ACQUIRE);
}
static inline bool
sift_sip_is_empty(const SiftSipFilter *sip)
{
	const uint32 f = sift_sip_flags(sip);
	return (f & SIFT_SIP_FLAG_READY) && (f & SIFT_SIP_FLAG_EMPTY);
}
extern bool sift_sip_probe_granule(const SiftSipFilter *sip, int64 zmin, int64 zmax, SiftSipStats *st);
extern uint16 sift_sip_probe_vec(const SiftSipFilter *sip, const SiftVec *keys, uint64 *io_mask, SiftSipStats *st);
typedef struct SiftSipProbeState
{
	SiftSipStats stats;
	double		ewma_hit_rate;	/* the share of the rows that passed, in [0, 1] */
	uint32		batches_probed;
	uint32		granules_skipped_probe;	/* the granules run with the probe stopped */
	uint32		auto_disables;
	uint32		auto_reenables;
	uint32		reprobe_in;		/* the rows of the granule that looks again, and the ones that passed */
	uint32		reprobe_out;
	bool		vec_disabled;
	bool		reprobing;
	SiftAdaptOp *op;			/* the conjunct of the scan's pipeline that stands for the probe, told when it is stopped; NULL if none */
} SiftSipProbeState;
extern uint16 sift_sip_probe_vec_adapt(const SiftSipFilter *sip, SiftSipProbeState *ps, const SiftVec *keys, uint64 *io_mask);
extern void sift_sip_adapt_granule_end(SiftSipProbeState *ps);
/* The rate at which a key that is not in the filter passes it, measured from the bits set in the blocks: 0 for an exact filter, 1 without blocks */
extern double sift_sip_fpr(const SiftSipFilter *sip);
extern bool sift_refuse_notice;
extern bool sift_refuse_count;
#endif	/* SIFT_AGG_PLANNING_H */
