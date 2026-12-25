/*
 * col/f2/scan/int.h - what the files of the scan of an index of format major 2 (col/f2/scan/scan.c, fetch.c) share: the collected addresses of a scan and how it is run.
 */
#ifndef SIFT_COL_F2_SCAN_INT_H
#define SIFT_COL_F2_SCAN_INT_H

#include "postgres.h"

#include "access/relscan.h"
#include "executor/tuptable.h"
#include "nodes/tidbitmap.h"
#include "utils/tuplesort.h"

#include "col/am/preds.h"
#include "col/f2/f2.h"
#include "agg/filter_adapt.h"
#include "col/f2/lazy.h"
#include "col/f2/marks.h"
#include "col/f2/pred/pred.h"
#include "col/f2/del/delvec.h"
#include "col/f2/sink/sink.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/del/pend.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/granule/filter.h"
#include "col/skip/skip.h"
#include "col/f2/scan/ord_stream.h"
#include "core/popcount.h"
#include "core/tidbridge.h"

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
	struct SiftPinWin *pinwin;	/* the granules the compute threads of the backend filter and decode: the scan hands them over instead of reading them (col/f2/pin_win.h) */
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

extern void sift_f2_scan_stride_begin(Relation rel, const F2Scan *s, SiftF2PartPin *pin, PartPreds *pp);
extern void sift_f2_scan_stride_mask(Relation rel, const SiftPart *part, const PartPreds *pp, uint32 g, int nrows, uint64 *active);
extern struct SiftPointCands *sift_f2_scan_point(Relation rel, const F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin,
												bool patched, struct SiftPointCands *cands);

extern const SiftLfOps sift_f2_granule_filter_ops;
extern void load_pred_chunks(Relation rel, const F2Scan *s, const SiftColSchema *schema, SiftLazyGranule *lg, const bool *decided);
extern void load_payload_chunks(Relation rel, const F2Scan *s, SiftLazyGranule *lg, bool need_tids);
extern void load_rest(Relation rel, const F2Scan *s, const SiftColSchema *schema, SiftLazyGranule *lg, const bool *decided, bool need_tids);
/* The rows of the granule that pass every predicate the chunks could tell, and the predicates they decided */
extern uint32 sift_f2_filter_chunks(Relation rel, F2Scan *s, uint32 g, SiftLazyGranule *lg, const SiftGranuleView *v, const PartPreds *pp, const bool *exceptions, bool *decided, uint64 *active);

#define SIFT_F2_HEAP_DECIDE_ROWS	64

/* col/f2/scan/zones.c: the leaves the zone tests of the scan read are set in leaves (the patches of a column delta on them are exceptions of their zones); granule g of the pinned part, of nrows rows, holds no row that passes one of the zone tests of the scan */
extern void sift_f2_zones_leaves(const F2Scan *s, bool *leaves);
extern bool sift_f2_zones_exclude(Relation rel, const F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, uint32 g, uint32 nrows, const SiftVariantExcSummary *exc, int nexc);
extern bool sift_f2_zones_exclude_part(Relation rel, const F2Scan *s, const SiftColSchema *schema, const SiftPart *part, const SiftSecDirEntry *zs,
									   const SiftZone *const *zone_by_leaf, uint32 g, uint32 nrows,
									   const SiftVariantExcSummary *exc, int nexc);
extern bool *sift_f2_zones_filter_batch(Relation rel, const F2Scan *s, const SiftColSchema *schema, const SiftPart *part, const SiftSecDirEntry *zs,
									   const SiftZone *const *zone_by_leaf, const uint32 *gids, const SiftGranuleDesc *gds, uint32 ng,
									   const SiftVariantExcSummary *exc, int nexc);

/* col/f2/scan/verdict.c */
extern Verdict sift_f2_heap_verdict(const F2Scan *s, const bool *decided);
extern bool sift_f2_scan_few_rows(const uint64 *active, int n);
extern uint32 sift_f2_scan_window(F2Scan *s, uint64 *active, int n);
extern int	sift_f2_scan_rows_to(const uint64 *active, int n);
extern Verdict sift_f2_row_verdict(const SiftColSchema *schema, const F2Scan *s, const ColView *views, const bool *decided, int r);
extern void sift_f2_sink_verdict(const F2Scan *s, Verdict v, uint64 *live, uint64 *maybe, int r);

/* col/f2/scan/bridge.c */
extern bool sift_f2_scan_bridge_part_skip(F2Scan *s, bool has_col_delta, const SiftPartDesc *d);
/* the match set of the bridge has no TID in the span of granule g: counted as pruned by the search */
extern bool sift_f2_scan_bridge_granule_miss(F2Scan *s, const struct SiftColDeltaPartMap *cd_map, uint32 g, const SiftTidIndexEntry *tix);
extern bool sift_f2_scan_tid_part_skip(const F2Scan *s, bool has_col_delta, const SiftPartDesc *d);
extern bool sift_f2_scan_tid_granule_miss(const F2Scan *s, const struct SiftColDeltaPartMap *cd_map, uint32 g, const SiftTidIndexEntry *tix);
/* the rows of granule g the match set keeps in active (all n of them without a bridge); the granule counts as scanned, or as pruned by the search when it keeps none */
extern int	sift_f2_scan_bridge_probe(Relation rel, F2Scan *s, const struct SiftColDeltaPartMap *cd_map, uint32 g, SiftLazyGranule *lg, const SiftGranuleView *v, const SiftDvGran *dg, const SiftPendDelIndex *px, bool pend_hit,
									  Snapshot snap, uint64 *active, uint64 **tids_out, uint64 *dead_out, bool *any_dead_out, bool *dv_done_out);
extern uint64 *sift_f2_scan_slab_bridge(F2Scan *s, const uint64 *tids, int n);
extern int	sift_f2_scan_append_ext(F2Scan *s, int kept);

/* The predicates that run on a chunk as it is stored, for the dictionaries of one part: cf (the compiled predicates of the scan, copied) gets the caches of the part; false when a predicate rules out every row of the part */
extern bool sift_f2_part_cfilt(Relation rel, const SiftPart *part, const SiftColSchema *schema, const SiftVariantExcSummary *exc, int nexc, const SiftColPred *preds, int npreds, const bool *cf_ok,
							   SiftCfiltPred *cf);
extern bool sift_f2_scan_part_preds(Relation rel, const F2Scan *s, const SiftColSchema *schema, const SiftPart *part, const SiftVariantExcSummary *exc, int nexc, PartPreds *pp);
extern void sift_f2_seed_filter(Relation rel, const SiftPart *part, const SiftPartDesc *d, const SiftColPred *preds, int npreds, SiftAdaptiveFilter *af);
extern void sift_f2_scan_emit(F2Scan *s, const SiftColSchema *schema, uint64 tid, Verdict v, const ColView *views, int r);
extern int	sift_f2_scan_sparse_rows(Relation rel, const F2Scan *s, const SiftColSchema *schema, const SiftPart *part, const SiftGranuleDesc *gd, bool exceptions[], bool *decided, uint16 *rows);
extern bool sift_f2_cfilt_apply_res(SiftCfiltResult res, uint64 *mask, const uint64 *recheck, bool has_recheck,
									uint32 nrows, uint64 *active, uint32 *nactive, bool *decided);
extern int	sift_f2_scan_active_rows(const uint64 *active, uint32 live, int n, uint16 *rows);
extern bool sift_f2_scan_bitmap_answers(const F2Scan *s, const bool *decided, bool pend_hit, bool few);
extern void sift_f2_scan_sink_bitmap(F2Scan *s, const SiftColSchema *schema, const SiftDvGran *dg, Snapshot snap, const uint64 *active, int n);

/* col/f2/scan/sparse_part.c */
extern bool sift_f2_select_entry(const SiftPartitionEntry *e, const SiftPartTailView *tv,
								 const SiftF2KeySet *keys, const SiftF2TimeWin *time, SiftF2TimeWin *win);
extern bool sift_f2_entry_meets_keys(const SiftPartitionEntry *e, const SiftF2KeySet *ks);
extern bool sift_f2_slab_wanted(Relation rel, const F2Scan *s, const SiftPartitionEntry *e, const SiftPartTailView *tv);
extern void sift_f2_scan_run_granule(Relation rel, F2Scan *s, const SiftColSchema *schema, const SiftPart *part, const PartPreds *pp, const SiftDvGran *dg,
									 const SiftPendDelIndex *px, Snapshot snap, MemoryContext gcx, uint32 g, SiftLazyGranule *lg,
									 bool *decided, const bool *exceptions, const uint64 *mask, int ncand, const uint16 *cand, bool pend_hit,
									 const SiftZone *stride_zone, MemoryContext outer_cx);
extern bool sift_f2_sparse_part_scan(Relation rel, F2Scan *s, const SiftF2Rel *f, const SiftColSchema *schema, const SiftPartitionEntry *e,
									 const SiftPartTailView *tv, uint64 snap_manifest_ver, const SiftPartDesc *d, const SiftPendDelIndex *px, Snapshot snap);
extern void sift_f2_sparse_preload_zones(Relation rel, const SiftPart *part, const SiftSecDirEntry *zs, const SiftColSchema *schema,
										 const SiftColPred *preds, int npreds, const uint32 *gids, uint32 ng, SiftZone *pred_z, bool *has_pred_z);

/* Two-stage view decoding for late materialization: undecided predicate leaves first, then payload leaves for surviving rows */
extern void sift_f2_scan_decode_pred_views(const F2Scan *s, const SiftColSchema *schema, const SiftGranuleView *v, const bool *decided, int n, const uint16 *rows, int nrows, ColView *views);
extern uint64 sift_f2_colview_decoded_bytes(const ColView *cv, int n, const uint16 *rows, int nrows);
extern void sift_f2_scan_decode_payload_views(const F2Scan *s, const SiftColSchema *schema, const SiftGranuleView *v, int n, const uint16 *rows, int nrows, ColView *views);
extern int	sift_f2_scan_used_cols(const F2Scan *s, const SiftColSchema *schema, bool *used, bool *all_used);

extern ColKeys sift_f2_scan_col_keys(Relation index);
extern void sift_f2_scan_prepare(IndexScanDesc scan, F2Scan *s);
extern bool sift_f2_rescan_replay(IndexScanDesc scan, F2Scan *s, ScanKey scankey, int nscankeys, int norderbys);
extern void sift_f2_call_sink(F2Scan *s, const SiftF2Batch *b);
extern bool sift_f2_call_part_sink(F2Scan *s, const SiftPartDesc *d, bool clean, bool *tids_unneeded);
extern bool sift_f2_pending_granule(const struct SiftColDeltaPartMap *cd_map, uint32 g, const SiftPendDelIndex *px, const SiftTidIndexEntry *tix);
extern bool sift_f2_call_gran_sink(F2Scan *s, Relation rel, SiftF2PartPin *pin, const PartPreds *pp, const SiftColSchema *schema, uint32 g, uint32 g0, const SiftZone *const *zones,
									const SiftDvGran *dg, Snapshot snap, bool *decided, const SiftZone **offer_zones,
									bool *offer_exc, bool pend_hit, const SiftPendDelIndex *px);
extern bool sift_f2_batch_leaf_zone(Relation rel, const SiftPart *part, const PartPreds *pp, uint32 g, uint32 nrows, bool has_cdi,
									int leaf, SiftZone *zone_out, uint32 *nrows_out);
typedef struct F2DeferredLoadCtx
{
	Relation	rel;
	F2Scan	   *s;
	const SiftPart *part;
	const PartPreds *pp;
	const SiftColSchema *schema;
	SiftLazyGranule *lg;
	const SiftGranuleView *v;
	uint32		g;
	ColView	   *views;
	const uint64 *live;
	const uint64 *maybe;
	int			n;
	bool		has_cdi;
	MemoryContext gcx;
	MemoryContext outer_cx;
} F2DeferredLoadCtx;
extern void sift_f2_deferred_load_elems(void *ctx, int leaf, const uint16 *elems, int nelems);
extern bool sift_f2_deferred_leaf_zone(void *ctx, int leaf, SiftZone *zone_out, uint32 *nrows_out);
typedef struct GranuleWindow
{
	bool		skipped[SIFT_PF_WINDOW_GRANULES];
	bool	   *decided;		/* SIFT_PF_WINDOW_GRANULES rows of npreds */
	bool	   *exceptions;		/* SIFT_PF_WINDOW_GRANULES rows of npreds */
	uint32		base, end;
} GranuleWindow;
extern void sift_f2_prefetch_window(Relation rel, F2Scan *s, SiftF2PartPin *pin, const PartPreds *pp, const SiftColSchema *schema, const SiftGranuleDesc *dir,
									const SiftZone *const *zones, const SiftZone *bound_zones, uint32 g0, GranuleWindow *w,
									const SiftTidIndexEntry *tix, Snapshot snap,
									const SiftZone **offer_zones, bool *offer_exc, const SiftPendDelIndex *px);
extern bool sift_f2_part_dicts_answer(Relation rel, F2Scan *s, const SiftPartitionEntry *e, bool has_col_delta, SiftF2PartPin *pin, const SiftPendDelIndex *px);
extern bool sift_f2_zones_answer(Relation rel, F2Scan *s, SiftF2PartPin *pin, const SiftPartitionEntry *e, bool has_col_delta, const SiftPartDesc *d, const SiftPendDelIndex *px);
extern void sift_f2_scan_collect(IndexScanDesc scan, F2Scan *s);
extern const struct SiftPlanSnapshot *sift_f2_scan_plan_get(Relation rel, const F2Scan *s);
extern void sift_f2_scan_count(IndexScanDesc scan);
extern void sift_f2_scan_sort_put(F2Scan *s, const SiftColSchema *schema, uint64 tid, bool maybe, const ColView *views, int r);
extern void sift_f2_scan_sort_end(F2Scan *s);
extern HeapTuple sift_f2_returned_tuple(IndexScanDesc scan, F2Scan *s);
extern bool sift_f2_view_datum(const SiftColDef *d, const ColView *cv, int r, Datum *value, const FormData_pg_attribute *att);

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

static inline int
sift_f2_batch_rows(const SiftF2Batch *b)
{
	int			n = 0;

	for (int w = 0; w < (b->n + 63) / 64; w++)
		n += sift_pc64(b->live[w] | b->maybe[w]);
	return n;
}

static inline void
f2_note_dirty_granule(F2Scan *s, uint32 nrows)
{
	if (s->grans != NULL)
		s->grans->dirty_rows += nrows;
	else
		s->dirty_rows += nrows;
}

#endif
