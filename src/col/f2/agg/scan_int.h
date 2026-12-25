/*
 * agg/scan_int.h - the state of the scan of an index of format major 2 or of a sift_table (scan.c): the columns, bins and derived vectors of one batch, and the context the scans of the parallel
 * participants and the folds share with it.
 */
#ifndef SIFT_COL_F2_AGG_SCAN_INT_H
#define SIFT_COL_F2_AGG_SCAN_INT_H

#include "postgres.h"

#include "agg/engine.h"
#include "agg/group/int.h"
#include "col/f2/agg/scan.h"
#include "agg/qual/bqual.h"
#include "col/f2/agg/colstat.h"
#include "agg/win/datebin_pg.h"
#include "agg/expr/str.h"
#include "agg/expr/pg.h"
#include "agg/pipe.h"
#include "col/f2/agg/preagg.h"
#include "agg/topn/rows.h"
#include "agg/vet.h"
#include "col/f2/scope/route.h"
#include "col/f2/store/scan.h"
#include "core/f2/par_part.h"

/* the member a column reads by a path (SiftAggCol.jmember): of a map, its group leaf and the leaf of its keys (the column's own leaf holds the values), and the member's key; of a path the index declares, group -1 */
typedef struct AggMember
{
	int			group;
	int			key;
	const char *name;
	uint32		len;
	text	   *key_datum;
	List	   *path;			/* the keys from the document to the member, name the last */
	const Const *numeric_match;
	AttrNumber	doc_att;		/* the attribute of the row read again (AggScan.reread) that holds the document */
	bool		length;			/* the column is jsonb_array_length of the list whose group is the column's own leaf (no key leaf) */
} AggMember;

/* Per-consumer dictionary-domain capabilities of a text AggCol */
#define AGG_DCAP_GROUP	(1u << 0)	/* GROUP BY key (or eligible row Top-N sort key) */
#define AGG_DCAP_DIST	(1u << 1)	/* COUNT(DISTINCT ...) or multi-column DISTINCT */
#define AGG_DCAP_FILTER	(1u << 2)	/* FILTER (WHERE ...) or batch WHERE qual (bq) */
#define AGG_DCAP_COUNT	(1u << 3)	/* COUNT(col): validity-only consumer */
#define AGG_DCAP_BLOCK	(1u << 7)	/* consumer requires materialized SVEC_STRVIEW */

typedef enum AggStage
{
	SAGG_STAGE_UNCAST_WHERE = 0,
	SAGG_STAGE_WHERE = 1,
	SAGG_STAGE_JOIN = 2,
	SAGG_STAGE_GROUP_FILTER = 3,
	SAGG_STAGE_ARG = 4
} AggStage;

#include "col/f2/agg/late_stats.h"
typedef SiftAggDocCacheEntry AggDocCacheEntry;

typedef struct AggMapLayout
{
	int			group_leaf;
	const int64 *len_ptr;
	SiftArrayLayout lay;
} AggMapLayout;

#define SIFT_AGG_MAX_MAP_LAYOUTS	8

typedef struct AggCol
{
	int			leaf;
	int			attno;
	int			scale;
	bool		json;
	bool		jtype;			/* json: the column is the JSON type of the key (SiftAggCol.jtype), not its value */
	bool		jsonb_cast;		/* json: SiftAggCol.jsonb_cast, a value of the exception that is no number raises */
	bool		jint;			/* json: SiftAggCol.jint, the integer cast of the text of an integer leaf */
	uint8		jbase;			/* jtype: the SIFT_COLTAG_* of a row that holds a value of the leaf (a number, a string, a boolean) */
	Oid			typid;
	SiftAggClass cls;
	bool		nan_ok;			/* a numeric whose every use is the argument of an aggregate that folds a NaN (sift_agg_agg_takes_nan) */
	SiftVec		vec;
	void	   *buf;			/* owned SIFT_VEC_ALIGN buffer (vec.data borrows ColView when zero-copy) */
	uint64		valid[SIFT_VEC_WORDS];
	uint64		nan[SIFT_VEC_WORDS];
	bool		key_only;		/* a key and no argument: a numeric/uuid key can stay native (datum.c) */
	uint8		dict_caps;		/* AGG_DCAP_* bits from every consumer of this column */
	SiftKeyDict kdict;			/* the dictionary of the batch (prefix is SiftGranuleDict) and its part gen */
	const SiftColDef *def;		/* a DATUM column: its head leaf (the leaves after it that its value is made of are lane columns) */
	int16		typlen;			/* a DATUM column: the length and the passing of its type */
	bool		typbyval;
	bool		bare;			/* is_table, and the cell holds the bare bytes of the value (sift_f2_type_bare_bytes), not its datum image */
	bool		is_table;		/* the leaf is a cell of a sift_table: the datum of the attribute, not the bytes a sift_col index or the path of a document holds */
	bool		lane;			/* a leaf the datum of the column before it is made of: it is decoded with that one, and has no vector of its own */
	bool		member_key;		/* lane: the #key leaf of a map member, decoded as dictionary codes when available */
	uint8		stage;			/* AggStage: earliest execution stage that needs this column */
	int			jmember;		/* SiftAggCol.jmember: the column reads a member of a document by a path (col/f2/agg/member.c) */
	const AggMember *member;		/* jmember: the member it reads (of a path the index declares, the column's own leaf holds it) */
	const SiftGranuleDict *member_dict;	/* last dict resolved for member->name */
	uint64		member_dict_gen;	/* AggScan.batch_gen when member_dict was resolved */
	uint32		member_code;	/* resolved dict code in member_dict, UINT32_MAX if absent */
	uint64		gates;			/* bit f - 1: an aggregate with FILTER clause f takes the column (SiftAggCall.fclause) */
	bool		fcol_used;		/* a FILTER clause reads this column (gated by preceding conjuncts in gate_raises) */
	bool		ungated;		/* something else reads the column on every row the batch quals keep: a key, an aggregate with no FILTER, a derivation */
	uint64		fclause_reads;	/* bit f: FILTER clause f reads this column directly */
	bool		non_filter_use;	/* true when a non-FILTER consumer (WHERE/JOIN/GROUP/agg/derived) reads this column */
} AggCol;

static inline bool
col_dict_ok(const AggCol *c)
{
	return c->cls == SAGG_C_TEXT && !c->json &&
		(c->dict_caps & (AGG_DCAP_GROUP | AGG_DCAP_DIST | AGG_DCAP_FILTER | AGG_DCAP_COUNT)) != 0 &&
		!(c->dict_caps & AGG_DCAP_BLOCK);
}

static inline AggCol *
col_gate(AggCol *c, int gate)
{
	c->gates |= gate > 0 ? UINT64CONST(1) << (gate - 1) : 0;
	c->fcol_used |= gate < 0;
	c->ungated |= gate == 0;
	return c;
}

/* a key that is date_bin() of a column, or its date_trunc('month'): the batch of the column binned into out, as the vector of the key */
typedef struct AggBin
{
	int			key;
	SiftDateBin bin;
	const SiftVec *src;
	int64	   *out;
	uint64	   *nulls;			/* [SIFT_VEC_WORDS] zero: the validity of the keys of a batch no row of which is computed */
	SiftVec		vec;
} AggBin;

struct SiftAggScan
{
	const SiftAggSpec *spec;
	SiftAggGroup *group;
	SiftAggRows *rows;			/* a row Top-N: the kept rows go here instead of the group */
	SiftAggBatchFn emit;			/* where the batches go instead of the group: the engine of a participant of a parallel run */
	void	   *emit_arg;
	SiftAggGroup *into;			/* the group of the participant emit folds the batches of the morsel into: its FILTERs say the rows of a filtered argument (NULL: none) */
	SiftAggScanStats *stats;
	SiftAggVet	vet;
	Relation	rows_rel;		/* where a row whose member the leaves cannot answer is read again by its address: the heap of an index, or the sift_table */
	Snapshot	rows_snap;
	SiftAggVet	reread;			/* the fetch of those rows, begun at the first (sift_f2_agg_member_end ends it) */
	bool		members;		/* a column reads a member its leaves may not answer (of a map, or the integer cast of a float8 leaf): the batches keep the addresses of their rows */
	SiftAggPreagg *preagg;		/* the cubes of the granules a part keeps (col/f1/preagg/preagg.h) */
	int			ncols;
	int			cols_cap;
	AggCol	   *cols;
	const SiftVec *scope_member;
	SiftVec   **keyvec;
	SiftVec   **argvec;
	int			nbins;
	AggBin	   *bins;
	int			nderived;
	SiftAggDerived  *derived;
	bool		is_table;		/* the host is a sift_table: the cells of its leaves are the datum of the attribute */
	Relation	host;			/* the index, or the sift_table, the scan reads: the columns of the quals the keys do not say are those of its input */
	SiftAggBq   *bq;				/* those quals (SiftAggSpec.vqual), run over every batch */
	SiftAggBq   *bq_uncast;		/* those of them that convert no value of a JSON key that can raise: the rows PostgreSQL keeps before the cast of the others runs (NULL: none) */
	SiftBatchSel bs;
	uint64		read_again[SIFT_VEC_WORDS];	/* the rows of the batch whose value of a JSON key the leaf could not hold, read from the payload of its exception */
	MemoryContext cx;			/* what the setup of the scan allocates, deleted by sift_f2_agg_scan_end */
	MemoryContext batch_cx;
	uint32		shortcuts;		/* the SC_* ways past the rows of the scan the statement may take (col/f2/agg/scan.c), decided once it is set up */
	bool		count_only;
	bool		minmax_only;	/* every aggregate is a MIN or MAX of an integer column and nothing else is asked: the zones of a part answer it */
	const SiftPartDesc *visible_part;	/* the part whose rows part_offer found all-visible: its batches are not vetted */
	AggVisMap	vis;
	AggColStat  *stat;			/* an ungrouped aggregate of integer columns: the totals of the parts it has read whole */
	const SiftColDef *defs;		/* the leaves of the index or table, by id */
	struct SiftAggStarRun *star;	/* the dimensions of a star join (NULL: none) */
	SiftAggPipe *pipe;			/* the dimensions of a star join (agg/pipe.h) */
	const int  *first;			/* the first leaf of each attribute of the host */
	SiftVec   **fact;			/* the vectors of the columns, for the pipe, and for a row Top-N the heap addresses of the rows (tidvec) after them */
	SiftVec		tidvec;
	const SiftClause *gate;		/* an arm of a pass over the union of the keys of its arms: the rows it takes */
	bool		shared_batch;	/* true when cur_batch->views is shared across multiple arms in a cohort */
	const SiftScopeRouter *router;	/* a scan for the facts of one scope key: the granules the summary of the scope does not name for it are not read (f2_scope_route.h) */
	bool		all_visible;	/* the run of granules being read is of a frozen part with no deletion: its rows need no look at the heap */
	bool		plan_fenced;	/* the visibility fence starts from the manifest the leader planned the units at (SiftParPartRef.manifest_ver) */
	IndexScanDesc scan;			/* a scan that is begun apart from its run (sift_agg_scan_begin) */
	SiftStoreScan *store_scan;	/* the same for a sift_table, which has no index to scan */
	bool		unsatisfiable;	/* a sift_table whose quals no row satisfies */
	int		   *leaves;
	int			nleaves;
	SiftAggRecheck recheck;		/* a fold: whether the heap keeps a row the stored values could not decide */
	void	   *recheck_arg;
	int			nstore;			/* a fold: the columns that are a column of the index; the others (the score) are the caller's */
	SiftAggFoldCol *pub;
	SiftClause *gate_clause;	/* the FILTER clauses of the statement when a column that can raise is read under them only: a row raises when one of its gates keeps it (NULL: none) */
	bool		has_gated_args;	/* true when gate_clause can skip filling FILTER-only ARG columns */
	uint64		fclause_provable;	/* bit f: FILTER clause f can be proven TRUE per granule from zones */
	uint64		batch_filter_all_true;	/* bit f: FILTER clause f is proven TRUE for every row in cur_batch */
	const SiftF2Batch *cur_batch;	/* active batch during sift_f2_agg_sink (provides deferred leaf/elem loaders) */
	uint64		batch_gen;		/* monotonic per-granule generation invalidating pointer-keyed caches */
	AggDocCacheEntry *doc_cache;	/* per-slice (tid, att) doc reread cache in batch_cx */
	int			doc_cache_n;
	int			doc_cache_cap;
	uint64		doc_cache_last_tid;
	bool		doc_cache_has_tid;
	const ColView *map_lay_views;	/* granule views pointer for cached SiftArrayLayouts */
	int			map_lay_n;
	AggMapLayout map_lay[SIFT_AGG_MAX_MAP_LAYOUTS];
	MemoryContext map_lay_cx;
	struct SiftAggParScan *par;	/* the granules of the scan that the compute threads of the backend fold (agg/par/run.h) */
	struct SiftAggPinRun *pin;	/* the same for the statements of par/pinrun.h */
	SiftF2GranCounts grans;		/* the granules of the index scan, added to stats after each pass and morsel */
	uint64		grans0;			/* stats->grans when scan began, to count scanned units without preagg */
};

typedef struct SiftAggScan AggScan;

typedef struct AggSliceFill
{
	AggScan	   *s;
	const ColView *views;
	const float4 *score;
	const uint64 *tid;
	uint64		part_gen;
	int			off;
	int			n;
	MemoryContext cx;
} AggSliceFill;

extern void sift_f2_agg_filter_proof_setup(AggScan *s);
extern void sift_f2_agg_batch_prove_filters(AggScan *s, const SiftF2Batch *b);
extern void sift_f2_agg_fill_elided_slice(void *arg);

static inline void *
sift_f2_agg_col_buf(AggScan *s, AggCol *c)
{
	if (c->buf == NULL)
		c->buf = MemoryContextAllocAligned(s->cx, SIFT_VEC_LEN * (c->cls == SAGG_C_TEXT || c->cls == SAGG_C_DATUM || c->json ? sizeof(SiftStrView) : sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	return c->buf;
}

static inline bool
sift_f2_agg_col_elided(const AggScan *s, const AggCol *c)
{
	return !c->non_filter_use && c->fclause_reads != 0 &&
		(c->fclause_reads & ~s->batch_filter_all_true) == 0;
}

static inline void
sift_f2_agg_batch_begin(AggScan *s, const SiftF2Batch *b)
{
	s->cur_batch = b;
	s->batch_gen++;
	s->map_lay_views = NULL;
	s->map_lay_n = 0;
	sift_f2_agg_batch_prove_filters(s, b);
}

/* the rows of a batch whose casts raise (sift_f2_agg_raise_kept): of each column the rows whose cast raises, the rows PostgreSQL casts them for, and the rows it meets an error in */
typedef struct AggRaises
{
	uint64	   *const *cols;	/* NULL: no cast raises */
	SiftBatchSel kept;			/* the rows the batch quals keep */
	SiftBatchSel uncast;		/* the rows the quals PostgreSQL tests before a cast keep */
	uint64		rows[SIFT_VEC_WORDS];
	uint64		where[SIFT_VEC_WORDS];	/* of those, the rows whose first error is the cast of a batch qual */
} AggRaises;

/* col/f2/agg/scan.c: what the scan of a sift_table (col/f2/agg/scan_table.c) shares with the scan of an index */
extern void sift_f2_agg_scan_setup(AggScan *s, const SiftColDef *defs, const int *first, struct SiftAggStarRun *star);
/* the end of a scan: the rows it read again for their members, and what its setup allocated */
extern void sift_f2_agg_scan_end(AggScan *s);

/* Where a participant of a parallel scan is in the refs of its plan: the ref of the unit it took last, and the units of the refs before it */
typedef struct F2MorselCursor
{
	uint32		ref;
	uint64		base;
} F2MorselCursor;

/* source.c: the next unit the participant takes, its ref and in *g its granule in the ref; NULL when every unit is taken */
extern const SiftParPartRef *sift_f2_agg_morsel_next(F2MorselCursor *c, const SiftSourceParState *par, uint32 *g);
extern int *sift_f2_agg_scan_leaves(const AggScan *s, int *nleaves);
/* The place among the scan's columns of the first sort column of a row Top-N, -1 when the sort key is computed from a column (a date bin) and no column of the scan holds its values */
extern int sift_f2_agg_rows_bound_leaf(const AggScan *s);
extern void sift_f2_agg_scan_set_rows_bound(const AggScan *s, IndexScanDesc scan);
#define SC_DICT_COLS	(SIFT_AGG_MAX_KEYS + 16)

/* Per column of the scan: a text the sink takes as the codes of a granule's dictionary when the chunk has one */
extern bool *sift_f2_agg_dict_leaves(const AggScan *s);
extern bool sift_f2_agg_can_part_dict(const AggScan *s);
extern bool sift_f2_agg_part_dict_offer(void *arg, const SiftPartDesc *d, const SiftGranuleDict *dicts);
extern void sift_f2_agg_configure_scan(AggScan *s, IndexScanDesc scan, Relation index, const SiftColPrune *zones, int nzones,
									   bool *dict_leaves, bool (*part_sink) (void *, const SiftPartDesc *, bool, bool *));
extern void sift_f2_agg_sink(void *arg, const SiftF2Batch *b);
/* zones.c: the OR quals of the spec, and its equalities of a periodic calendar step, as zone tests of the granules of the index (*n of them; the second kind counted in stats) */
struct SiftF2Store;
extern bool sift_f2_agg_or_zone_test(Relation host, const struct SiftF2Store *store, const SiftColSchema *schema,
									 const int *first, EState *estate, const BoolExpr *or_expr, SiftColPrune *out);
extern bool sift_f2_agg_range_test(const SiftAggInput *in, const SiftColSchema *schema, const int *first, const Node *q, SiftColPrune *out);
extern void sift_f2_agg_time_bound_zones(const SiftAggSpec *spec, const SiftAggInput *in, const SiftColSchema *schema, const int *first, ParamListInfo params, SiftColPrune *zones, int *n);
extern void sift_f2_agg_star_zone_tests(const struct SiftAggStarRun *star, const SiftColSchema *schema, const int *first, bool table, SiftColPrune *zones, int *n);
extern const SiftColPrune *sift_f2_agg_zone_tests(const SiftAggSpec *spec, Relation host, const struct SiftAggStarRun *star, int *n, SiftAggScanStats *stats);
extern const SiftDynPred *sift_f2_agg_dyn_preds(const SiftAggSpec *spec, Relation host, int *n);
extern void sift_f2_agg_scan_set_dyn(IndexScanDesc scan, const SiftAggSpec *spec, Relation index);
extern void sift_f2_agg_ext_preds(const SiftAggSpec *spec, Relation rel, const SiftColSchema *schema, const int *first, SiftColPred **out, int *nout);
extern void sift_f2_agg_scan_set_ext(IndexScanDesc scan, const SiftAggSpec *spec, Relation index);
/* The granules the scan counted since the last call, added to its stats */
extern void sift_f2_agg_flush_grans(AggScan *s);
extern void sift_f2_agg_derive_columns(AggScan *s);
extern void sift_f2_agg_bin_keys(AggScan *s, const SiftBatchSel *bs);
/* The rows of the slice of n rows from off that are live and visible, in s->bs */
extern uint16 sift_f2_agg_vet_slice(AggScan *s, const SiftPartDesc *part, const uint64 *live, const uint64 *tid, SiftVetWhy why, int off, int n);
extern void sift_f2_agg_fold_slice(AggScan *s, const ColView *views, const float4 *score, const uint64 *tid, uint64 part_gen, int off, int n);
extern bool sift_f2_agg_batch_visible(const AggScan *s, const SiftF2Batch *b);
/* col/f2/agg/scan_table.c */
struct SiftScopeWeights;
extern bool sift_f2_agg_unit_weights(const struct SiftScopeWeights *w);
extern bool sift_f2_agg_has_key(const ScanKeyData *keys, int nkeys, AttrNumber attno);
extern void sift_f2_agg_scan_table_morsels(AggScan *s, Relation rel, const SiftStoreQuals *quals, Snapshot snap, struct SiftAggStarRun *star);
extern void sift_f2_agg_scan_table_run(AggScan *s, Relation rel, const SiftStoreQuals *quals, Snapshot snap, const uint64 *skip, int nskip, struct SiftAggStarRun *star,
								  SiftAggChunkFn next_chunk, void *chunk_arg);

/* col/f2/agg/scan_fill.c: the vectors of the columns of a batch from the decoded views of its leaves */
/* The view of the text of row of the column: the bytes stay where the view of the store holds them */
extern SiftStrView sift_f2_agg_text_view(const ColView *cv, int row, bool table);
extern void sift_f2_agg_ensure_col_leaves(AggScan *s, int i, const uint64 *mask, bool count_payload);
extern void sift_f2_agg_fill_one_col(AggScan *s, int i, const ColView *views, const uint64 *tid, const float4 *score, uint64 part_gen, int off, int n, const uint64 *mask, int active, uint64 ***raises);
extern bool sift_f2_agg_fold_prepare(AggScan *s, const ColView *views, const float4 *score, const uint64 *tid, uint64 part_gen, int off, int n);
/* The vectors of the columns of the scan, and the FILTER clauses that gate a column that can raise when nothing else reads it (AggScan.gate_clause) */
extern void sift_f2_agg_cols_setup(AggScan *s);
/* The rows of a star join whose casts raise, before the batch quals run: each error raised where PostgreSQL meets it, and the rows that raise nothing out of the batch */
extern void sift_f2_agg_raise_at(AggScan *s, const ColView *views, const uint64 *tid, const AggRaises *r, int off, int i);
extern void sift_f2_agg_raise_row(AggScan *s, const AggCol *c, const ColView *views, const uint64 *tid, int r);
extern bool sift_f2_agg_col_raises(const AggScan *s, const AggRaises *r, int k, int i);
extern bool sift_f2_agg_cut_equi_filter(AggScan *s, int n);
extern bool sift_f2_agg_pipe_raise_row(AggScan *s, const ColView *views, const uint64 *tid, const AggRaises *r, int off, int n, int i);
extern void sift_f2_agg_pipe_raises(AggScan *s, const ColView *views, const uint64 *tid, const AggRaises *r, int off, int n);
extern void sift_f2_agg_refuse_nans(const AggScan *s);
/* col/f2/agg/datum.c: the datums of a column of a type no native vector holds: the rows of mask (all n when it is NULL) made in cx */
extern void sift_f2_agg_fill_datum(AggCol *c, const ColView *views, int off, int n, MemoryContext cx, const uint64 *mask);
/* The datum of row r of the column of an index whose head leaf (then its lanes) head is; false for a NULL */
extern bool sift_f2_index_datum(const SiftColDef *def, Oid typid, int16 typlen, bool typbyval, const ColView *head, int r, MemoryContext cx, Datum *d);
/* The datum of row r of the column of a sift_table; false for a NULL */
extern bool sift_f2_table_datum(const SiftColDef *def, Oid typid, int16 typlen, bool bare, const ColView *cv, int r, MemoryContext cx, Datum *d);
/* the values of the exceptions of the rows the batch keeps; the rows whose cast raises, NULL: none */
/* jsonb_typeof of the key of a leaf: the name of the type each row's chunk keeps (a value of the leaf's own type, an exception's tag, a JSON null), NULL for a row with no value for the key */
/* col/f2/agg/member.c: the member a column reads by a path, of a map found by its key in the elements of each row; the rows the batch keeps whose cast raises, NULL: none */
extern AggMember *sift_f2_agg_member_new(const AggScan *s, const SiftAggCol *c);
extern uint64 *sift_f2_agg_fill_member(AggScan *s, AggCol *c, const ColView *views, const uint64 *tid, int off, int n, const uint64 *mask);
/* PostgreSQL's error for the cast of the member of row r of the batch */
extern void sift_f2_agg_member_raise(AggScan *s, const AggCol *c, const ColView *views, const uint64 *tid, int r);
/* A PostgreSQL Expr that raises the exact error of member row r when evaluated (NULL if not lazy-raisable) */
extern Expr *sift_f2_agg_member_raise_expr(AggScan *s, const AggCol *c, const ColView *views, const uint64 *tid, int r);
/* the end of the rows the scan read again for their members */
extern void sift_f2_agg_member_end(AggScan *s);

#endif							/* SIFT_COL_F2_AGG_SCAN_INT_H */
