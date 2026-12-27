#ifndef SIFT_COL_F2_SCAN_INT_H
#define SIFT_COL_F2_SCAN_INT_H

#include "access/relscan.h"
#include "utils/rel.h"
#include "col/f2/key/marks.h"
#include "core/f2/manifest/manifest.h"
#include "postgres.h"
#include "executor/tuptable.h"
#include "nodes/tidbitmap.h"
#include "utils/tuplesort.h"
#include "col/am/ffi.h"
#include "col/f2/f2.h"
#include "agg/filter_adapt.h"
#include "col/f2/portable.h"
#include "col/f2/ffi.h"
#include "col/f2/pred/ffi.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/sink/ext.h"
#include "col/f2/part/ffi.h"
#include "col/f2/del/pend.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/granule/filter.h"
#include "col/skip/skip.h"
#include "core/tidbridge.h"
#include "col/f2/meta.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/col_delta/idx.h"

struct SiftPlanSnapshot;

/* A row comparison on the leading key columns, in the order of the values: (key 0, .., n - 1) op (vals), op one of SIFT_KOP_LT, LE, GT, GE (col/f2/key/plan.h) */
typedef struct SiftRowBound
{
	int			op;
	int			n;
	SiftKeyVal	vals[SIFT_KEY_COLS_MAX];
} SiftRowBound;

#define SIFT_ROW_BOUNDS_MAX	4

/* The rows of the index come in the order PostgreSQL derives from its key columns and their options: format major 2, key_order the key columns in that order and as they are ordered, each of a type whose values are integers */
extern bool sift_f2_native_order_matches(Relation index);

/* The first partition of the plan that reaches the bound lo (NULL: the first) */
extern int	sift_f2_first_reaching(const struct SiftPlanSnapshot *plan, const uint8 *lo);

/* The last partition from `from` on that reaches the bound hi (NULL: the last), -1 + from when none does */
extern int	sift_f2_last_overlapping(const struct SiftPlanSnapshot *plan, int from, const uint8 *hi);

/* A leaf of one integer column whose stored values are the values of the column */

/* The planner of sift_col: no index keeps the order of its columns for a plan unless sift_f2_native_order_matches (f2_cost.c) */
extern void sift_f2_ord_plan_init(void);

#ifdef SIFT_TESTING
#define F2_STAT_ADD(field, n)	(sift_f2_scan_stats.field += (n))
#else
#define F2_STAT_ADD(field, n)	((void) (n))
#endif
#define F2_STAT(field)	F2_STAT_ADD(field, 1)
#define F2_GRANS(s, field)	((s)->grans != NULL ? (void) (s)->grans->field++ : (void) 0)

#define F2_TID_BATCH	4096

/* The addresses of a bitmap scan go to the bitmap (which bounds itself by work_mem) a batch at a time: nothing of the scan is held */
typedef struct F2TbmSink
{
	TIDBitmap  *tbm;
	int			ne;
	int			nm;
	ItemPointerData exact[F2_TID_BATCH];
	ItemPointerData maybe[F2_TID_BATCH];
} F2TbmSink;

typedef struct SiftF2Stream SiftF2Stream;

/* The rows of a granule a scan reads: those of [lo, hi) that pass its predicates, the first keep of them (fwd) or the last (else); hi == 0: all of them; keep == 0: no more than the range. end says where the rows taken stop: [lo, end) (fwd), [end, hi) */
typedef struct SiftF2RowWin
{
	uint16		lo;
	uint16		hi;
	uint16		keep;
	bool		fwd;
	uint16		end;
} SiftF2RowWin;

typedef struct SiftPinReplayGranule
{
	const SiftLazyGranule *granule;
	const bool *decided;
} SiftPinReplayGranule;

typedef struct F2Scan
{
	SiftColScanHeader hdr;		/* first: the access method routes the scan by it */
	SiftF2Sink	sink;			/* not NULL: the rows go to it, and nothing is collected */
	void	   *sink_arg;
	SiftF2PartSink part_sink;	/* a sink that is offered each part before it is read (SiftF2PartSink) */
	SiftF2PartDictSink part_dict_sink;	/* a sink that is offered the dictionaries of each part that has no predicate (SiftF2PartDictSink) */
	SiftF2ZoneSink zone_sink;	/* a sink that is offered the zones of each part it reads no key or predicate of (SiftF2ZoneSink) */
	const SiftF2Bound *bound;	/* a sink that keeps the best rows by a leaf: the granules that cannot beat its worst are not read */
	int			bound_sink_leaf;
	void	   *gran_arg;
	SiftF2GranSink gran_sink;	/* a sink that is offered each granule before it is read (SiftF2GranOffer) */
	const SiftPartDesc *part;	/* the part being scanned; NULL for a slab */
	const struct SiftPointCands *cands;	/* the rows of the part being scanned that the point directory names for a predicate: the others are not looked at */
	bool		tids_unneeded;	/* the sink will not read the addresses of the rows of this part */
	const int  *sink_leaves;	/* the leaves the sink reads of a granule: loaded with those of the predicates */
	int			nsink_leaves;
	bool		sink_maybe;		/* the sink takes the rows no predicate could decide on the stored values */
	bool		sink_deferred;	/* defer sink_leaves chunk load & decode to SiftF2Batch.load_leaves */
	const bool *sink_dict;		/* per sink leaf: taken as dictionary codes when the chunk has them */
	MemoryContext cx;
	MemoryContext part_cx;		/* per-part allocations during scan_part, reset between parts */
	MemoryContext caller_cx;	/* caller context restored around sinks during sift_f2_scan_collect */
	SiftColPred *preds;
	SiftPredSet *psets;			/* the constants of each IN predicate, hashed when the list is long (f2_pred.h) */
	int			npreds;
	SiftF2KeySet keys;
	const SiftScanSpans *union_keys;
	SiftF2TimeWin time;
	bool		possible;
	bool		prepared;
	bool		collected;
	bool		recheck_all;	/* a qual the predicates only approximate (a NaN, a numeric out of the range of its leaf) */
	TupleDesc	itupdesc;		/* the attributes of the index: what the returned columns of an index-only scan are typed by */
	HeapTuple	htup;			/* the tuple of an index-only scan: the returned attributes, every other NULL (a heap tuple, for an attribute that has no limit of an index tuple's 8 kB) */
	Bitmapset  *want;			/* an index-only scan: the attributes its plan node reads (project), else every one the index can return */
	bool		project;
	int			nret;			/* the attributes an index-only scan returns, and the leaf of each: their values are kept with each address */
	int			ret_att[INDEX_MAX_KEYS];
	int			ret_leaf[INDEX_MAX_KEYS];
	MemoryContext rowcx;		/* the values of one row of the sort, reset after each */
	struct SiftF2Stream *stream;	/* the addresses of an unordered scan that returns no column, until they outgrow work_mem (scan/stream.c) */
	Tuplesortstate *sort;		/* the addresses of an ordered scan, with the values of an index-only scan, in a sort that spills past work_mem; its key is the address and the flag of recheck */
	TupleTableSlot *put;
	TupleTableSlot *get;
	int64		ntids;			/* the addresses the scan found */
	F2TbmSink  *tbm;			/* a bitmap scan: the bitmap it fills */
	SiftCfiltPred *cf;			/* the predicates that can run on a chunk as it is stored: cf_ok says which */
	bool	   *cf_ok;
	SiftLazyFilter lf;			/* the predicates on the chunks in the order the scan learned over its granules, and what they read */
	SiftKeyPlan keyplan;		/* the ranges of the whole key the predicates leave (col/f2/key/plan.h) */
	bool		compiled;
	const SiftTidBridge *bridge;	/* a hybrid scan: the granules it misses are skipped and the rows not in it dropped (hybrid_exec.c counts them) */
	uint64	   *bridge_seen;
	uint64	   *bridge_skipped;
	uint64	   *bridge_parts_skipped;
	bool		tid_range;		/* the rows of a ctid range [tid_lo, tid_hi) (block << 16 | offset): a part or a granule whose rows lie on no block of it is not read */
	uint64		tid_lo;
	uint64		tid_hi;
	const struct SiftScopeRouter *router;	/* a scan for the facts of one scope key: the granules the summary of the scope does not name for it are skipped (f2_scope_route.h) */
	float4	   *bscores;		/* the scores of the rows of the granule or slab last probed against the bridge */
	const SiftColPred *ext_preds;	/* the predicates of a hybrid scan, appended to the index quals' (bridge.c) */
	int			n_ext_preds;
	bool		ext_recheck;	/* SiftAgg keeps vqual in bq: V_MAYBE on ext_preds passes to bq instead of erroring */
	bool		heap_decide;	/* a sink that takes undecided rows (sift_f2_scan_sink_maybe): the few rows a bridge leaves in a granule are left to the heap, their columns not decoded */
	bool		survey;			/* count the granules the zones and the skipping indexes leave, read none (sift_f2_scan_survey) */
	uint64		survey_granules;
	struct SiftCdiScan *cd;		/* the column delta chain of the partition being read (col/f2/col_delta/idx.h), NULL until a part with one is */
	const uint64 *skip_gens;	/* a scan of the rest of a relation: the parts (by generation, ascending) a projection stands for and the scan leaves out */
	int			nskip_gens;
	const struct SiftScanRowMask *row_mask;
	const struct SiftPlanSnapshot *pinned_plan;	/* a scan of the rest of a relation a projection executor pins: the manifest it read, so that the served parts and the rest are one partition of one version */
	struct MorselCx *morsel;	/* a participant of a parallel scan: what it keeps between the runs of granules it takes (f2_par.c) */
	SiftRowBound rowcmp[SIFT_ROW_BOUNDS_MAX];	/* the row comparisons of the keys: an ordered scan gives only the rows they accept */
	int			nrowcmp;
	SiftF2RowWin rowwin;		/* an ordered scan reads a granule in windows of rows */
	struct SiftOrdStream *ord;	/* the ordered scan of the index, once its first row was asked (scan/ord_stream.c) */
	bool		ord_off;		/* the index is not ordered natively: its rows come as the addresses give them */
	uint32		rescans;		/* the keys the scan was given: one given others again reads decoded granules */
	struct SiftRescanScan *rescan;	/* what it keeps between the rescans (scan/rescan_cache.c) */
	bool		has_rescan_snap;
	bool		rescan_keys_byval;
	bool		replayed;
	Snapshot	last_snap;
	CommandId	last_curcid;
	CommandId	last_cmdid;
	uint64		last_manifest_ver;

	const SiftColPrune *zones;	/* the zone tests beyond the predicates (sift_f2_scan_set_zones): a granule one of them rules out is not read */
	int			nzones;
	const struct SiftDynPred *dyn_preds;	/* SEC_DYN_JSONB predicates extracted from vqual for granule zone/skip pruning */
	int			ndyn_preds;
	SiftF2GranCounts *grans;	/* not NULL: the granules the scan read and those it ruled out are counted here (sift_f2_scan_count_granules) */
	uint64		dirty_rows;		/* rows of dirty granules read when grans == NULL */
	struct SiftPinWin *pinwin;	/* the granules the compute threads of the backend filter and decode: the scan hands them over instead of reading them (col/f2/ffi.h) */
	const SiftPinReplayGranule *preloaded;
} F2Scan;

struct SiftColDeltaPartMap;

/* What a scan knows of the predicates for one part: the dictionaries of its strings, the skipping indexes, the predicates that run on its chunks */
typedef struct PartPreds
{
	SiftSkipReader *skip;
	SiftSkipQuery **sq;
	SiftCfiltPred *cf;			/* a copy of the scan's, with the dictionary of the part tested once */
	const struct SiftColDeltaPartMap *cd_map;	/* column delta overlay bound to this part (NULL: unpatched or admitted unpatched replay) */
	const SiftVariantExcSummary *exc;	/* the leaves of the part that hold a value the chunks cannot judge, with those a column patch rewrites */
	int			nexc;
	const SiftVariantExcSummary *patch;	/* column delta patches only (no SEC_VARIANT_EXC): key-exists checks these alone */
	int			npatch;
	int			stride_leaf;
	int64		stride_lo;
	int64		stride_hi;
	const SiftZone *stride_zones;
	const struct SiftDaymask *daymask;
	bool		dm_use;
	int64		dm_lo;
	int64		dm_hi;
	const SiftKeyMarks *sub_km;
	const SiftKeyPlan *sub_plan;
	bool		sub_time_use;
	int64		sub_time_lo;
	int64		sub_time_hi;
} PartPreds;

extern const SiftLfOps sift_f2_granule_filter_ops;
extern void load_rest(Relation rel, const F2Scan *s, const SiftColSchema *schema, SiftLazyGranule *lg, const bool *decided, bool need_tids);
/* The rows of the granule that pass every predicate the chunks could tell, and the predicates they decided */
extern uint32 sift_f2_filter_chunks(Relation rel, F2Scan *s, uint32 g, SiftLazyGranule *lg, const SiftGranuleView *v, const PartPreds *pp, const bool *exceptions, bool *decided, uint64 *active);

extern void sift_f2_sink_verdict(const F2Scan *s, Verdict v, uint64 *live, uint64 *maybe, int r);

extern int	sift_f2_scan_append_ext(F2Scan *s, int kept);

/* The predicates that run on a chunk as it is stored, for the dictionaries of one part: cf (the compiled predicates of the scan, copied) gets the caches of the part; false when a predicate rules out every row of the part */
extern bool sift_f2_part_cfilt(Relation rel, const SiftPart *part, const SiftColSchema *schema, const SiftVariantExcSummary *exc, int nexc, const SiftColPred *preds, int npreds, const bool *cf_ok,
							   SiftCfiltPred *cf);

/* col/f2/scan/sparse_part.c */
extern bool sift_f2_select_entry(const SiftPartitionEntry *e, const SiftPartTailView *tv,
								 const SiftF2KeySet *keys, const SiftF2TimeWin *time, SiftF2TimeWin *win);
extern bool sift_f2_slab_wanted(Relation rel, const F2Scan *s, const SiftPartitionEntry *e, const SiftPartTailView *tv);

extern void sift_f2_scan_prepare(IndexScanDesc scan, F2Scan *s);
extern bool sift_f2_call_part_sink(F2Scan *s, const SiftPartDesc *d, bool clean, bool *tids_unneeded);
extern void sift_f2_scan_collect(IndexScanDesc scan, F2Scan *s);
extern const struct SiftPlanSnapshot *sift_f2_scan_plan_get(Relation rel, const F2Scan *s);
extern void sift_f2_scan_count(IndexScanDesc scan);
extern void sift_f2_scan_sort_put(F2Scan *s, const SiftColSchema *schema, uint64 tid, bool maybe, const ColView *views, int r);
extern HeapTuple sift_f2_returned_tuple(IndexScanDesc scan, F2Scan *s);

static inline void
sift_f2_scan_emit_tid(IndexScanDesc scan, F2Scan *s, uint64 t)
{
	sift_f2_tid_set(&scan->xs_heaptid, t >> 1);
	scan->xs_recheck = (t & 1) != 0;
	if (scan->xs_want_itup)
		scan->xs_hitup = sift_f2_returned_tuple(scan, s);
}

/* No key, zone test, bridge, row mask, scope route, ctid range or row comparison leaves a row of a part out: what a part keeps of all its rows (its count, totals, zones, dictionaries) may answer it */
static inline bool
sift_f2_scan_whole_parts(const F2Scan *s)
{
	return s->npreds == 0 && s->nzones == 0 && s->ndyn_preds == 0 && s->bridge == NULL && s->row_mask == NULL && s->router == NULL && !s->tid_range && s->nrowcmp == 0;
}

static inline void
f2_note_dirty_granule(F2Scan *s, uint32 nrows)
{
	if (s->grans != NULL)
		s->grans->dirty_rows += nrows;
	else
		s->dirty_rows += nrows;
}

/* Every key held, in order, to put; the stream is empty after it */
extern void sift_f2_stream_drain(F2Scan *s, void (*put) (F2Scan *s, uint64 key));

/* Ends the collection: the keys are put in order */
extern void sift_f2_stream_finish(F2Scan *s);

/* The part a scan has open: its pin, and what the scan knows of its predicates; a run of granules of the part reads through it, and so does the next run of the same part */
typedef struct PartCx
{
	SiftF2PartPin *pin;
	PartPreds	pp;
	SiftPointCands pc;
} PartCx;

/* A unit of a scan: a part of a partition, or (d NULL) the L0 slab of it; px: what the snapshot sees deleted by a pending delete of the partition, or NULL */
typedef struct F2Unit
{
	const SiftPartitionEntry *e;
	const SiftPartDesc *d;
	const SiftPendDelIndex *px;
	const SiftPartTailView *tv;
	uint64		manifest_ver;
} F2Unit;

typedef void (*F2UnitFn) (F2Scan *s, Relation rel, const F2Unit *u, void *arg);

/* False when the predicates rule out every row of the part; else the scan is set to read its granules */
extern bool part_open(Relation rel, F2Scan *s, const SiftColSchema *schema, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver, SiftF2PartPin *pin, Snapshot snap, uint32 only_g, PartCx *cx);
/* The granules [lo, hi) of the open part */
extern void scan_span(Relation rel, F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, const PartPreds *pp, uint32 lo, uint32 hi, const SiftPendDelIndex *px, Snapshot snap);
extern void scan_slab(Relation rel, F2Scan *s, const SiftF2Rel *f, const SiftColSchema *schema, const SiftPartitionEntry *e, BlockNumber l0_head, const SiftPendDelIndex *px, Snapshot snap);
extern void compile_preds(F2Scan *s, const SiftColSchema *schema);
/* The units of the plan the key ranges, the time window and the parts to skip leave; want_px: each carries the pending deletes of its partition and staged those of the transaction */
extern bool sift_f2_part_wanted(F2Scan *s, const SiftPartTailView *tv, const SiftPartDesc *d);
extern void walk_units(Relation rel, F2Scan *s, const SiftPlanSnapshot *plan, Snapshot snap, const uint64 *staged, int nstaged, bool want_px, F2UnitFn fn, void *arg);

static inline bool
sift_f2_frontier_ready(const F2Scan *s)
{
	return s->bound != NULL && !s->survey && s->sink != NULL && s->sink_leaves != NULL && s->bound_sink_leaf >= 0 && s->bound_sink_leaf < s->nsink_leaves;
}

typedef struct OrdRow
{
	uint64		tid;
	int64		key[SIFT_BOUND_COMPS];
	uint32		row_idx;
	uint32		retnull;
	uint8		knull;
	uint8		maybe;
	Datum		ret[FLEXIBLE_ARRAY_MEMBER];
} OrdRow;

/* The rows [lo, hi) of the gi-th granule of a cursor, in the order of the granule */
typedef struct OrdWin
{
	uint32		gi;
	uint16		lo;
	uint16		hi;
} OrdWin;

typedef struct OrdCursor
{
	struct SiftOrdStream *os;
	SiftF2PartPin *pin;			/* NULL for the slab */
	SiftF2PinSlot pin_slot;
	PartCx		pcx;
	const SiftPointCands *cands;
	const SiftPartitionEntry *e;
	const SiftPartDesc *d;
	const SiftPendDelIndex *px;
	const SiftPartTailView *tv;
	uint64		manifest_ver;
	BlockNumber l0_head;
	bool		cached;			/* its granules are read decoded, whole (sift_rescan_part_ok) */
	SiftF2Spans spans;
	uint32	   *span_ends;
	int			nspans;
	uint32		ngran;
	bool		loaded;			/* the live rows of the window win are in rows */
	OrdWin		win;
	int			nwin;			/* the windows the cursor moved through since it was primed: the next one is larger */
	char	   *rows;
	int			nrows;
	int			cap;
	int			pos;			/* the cursor is between rows pos - 1 and pos */
	int			head;			/* the row the cursor gives next in the direction of the scan, -1: none */
	Tuplesortstate *slab_sort;	/* slab-local sort when slab is oversized or has by-ref returned columns */
	TupleTableSlot *slab_put;
	TupleTableSlot *slab_get;
	int64		slab_nrows;
	int64		slab_pos;
	int64		slab_cursor;
	bool		slab_fwd;
	bool		slab_sorting;
	bool		slab_slot_valid;
	SiftCdiMapSlot cd_map;		/* the column deltas of the part, built once for all the windows of the merge */
} OrdCursor;

typedef struct OrdPos
{
	bool		loaded;
	OrdWin		win;
	int			pos;
	int64		slab_pos;
	int64		slab_cursor;
	bool		slab_marked;
} OrdPos;

typedef struct OrdMark
{
	bool		valid;
	bool		fwd;
	bool		ended;
	int			part;
	int			last;
	int			ncur;
	OrdPos	   *pos;
} OrdMark;

typedef struct SiftOrdStream
{
	F2Scan	   *s;
	Relation	rel;
	Snapshot	snap;
	const SiftPlanSnapshot *plan;
	const SiftF2Rel *f;
	const SiftColSchema *schema;
	const SiftPendDelIndex *staged_px;
	struct SiftRescanScan *rc;			/* not NULL: the granules of a part are read decoded (scan/rescan_cache.c) */
	int			nkey;
	int			key_leaf[SIFT_BOUND_COMPS];
	bool		nulls_first[SIFT_BOUND_COMPS];
	bool		desc[SIFT_BOUND_COMPS];
	int			leaves[SIFT_BOUND_COMPS + INDEX_MAX_KEYS];
	int			nleaves;
	int			all_leaves[SIFT_BOUND_COMPS + INDEX_MAX_KEYS];
	int			nall_leaves;
	int			byref_leaves[INDEX_MAX_KEYS];
	int			nbyref_leaves;
	int			ret_slot[INDEX_MAX_KEYS];
	int			nret_byval;
	Size		stride;
	int			window_rows;
	bool		sort_forward;
	int			plo;			/* the partitions that can hold a row, in the order of the key */
	int			phi;
	int			part;			/* the partition the cursors read; plo - 1 before the first and phi + 1 after the last */
	bool		fwd;
	bool		ended;
	MemoryContext pcx;			/* the cursors of the partition */
	MemoryContext rowcx;		/* scratch context reset per row during sort feed or on-demand materialization */
	MemoryContext mat_cx;		/* holds at most one granule's by-ref chunks for emitted winners */
	uint64		mat_part_gen;
	uint32		mat_g;
	bool		mat_valid;
	SiftLazyGranule mat_lg;
	SiftGranuleView mat_v;
	OrdCursor  *cur;
	int			ncur;
	int		   *heap;
	int			nheap;
	int			last;			/* the cursor that gave the last row, -1: none */
	bool		itup_ok;		/* every returned attribute has a fixed size: the row is an index tuple (what the planner reads the ends of a column from); else a heap tuple */
	IndexTuple	itup;
	OrdMark		mark;
} SiftOrdStream;

extern bool part_open_slot(Relation rel, F2Scan *s, SiftCdiMapSlot *slot, const SiftColSchema *schema,
						   const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver,
						   SiftF2PartPin *pin, Snapshot snap, uint32 only_g, PartCx *cx);
extern int	ord_row_cmp(const SiftOrdStream *os, const OrdRow *a, const OrdRow *b);

#endif	/* SIFT_COL_F2_SCAN_INT_H */
