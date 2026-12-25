/*
 * col/f2/store/scan_int.h - what the files of the scan of a sift_table share: the scan, the part it reads and the verdict of a predicate on a stored value (col/f2/store/scan.c).
 */
#ifndef SIFT_COL_F2_STORE_SCAN_INT_H
#define SIFT_COL_F2_STORE_SCAN_INT_H

#include "postgres.h"

#include "lib/ilist.h"

#include "col/f2/f2.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/lazy.h"
#include "col/f2/point_dir.h"
#include "col/f2/pred/pred.h"
#include "col/f2/store/scan.h"
#include "col/f2/view.h"
#include "col/f2/key/plan.h"
#include "col/f2/del/pend.h"
#include "col/f2/pin_win.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/f2/tier/prefetch.h"
#include "col/granule/filter.h"
#include "col/skip/skip.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/tbl.h"

/* What decides, per host, which rows of a granule are there for the snapshot: granule (when not NULL) is called when the granule is loaded, row for each of its rows */
typedef struct RowVis
{
	void		(*granule) (SiftStorePart *p);
	bool		(*row) (SiftStorePart *p, uint16 r);
} RowVis;

struct SiftStoreScan
{
	const SiftStoreScanOpts *o;
	SiftF2Store *store;
	const RowVis *vis;
	MemoryContext cx;
	dlist_head	live;			/* the parts that hold a pin */
	MemoryContextCallback cb;	/* gives the pins back when the scan is abandoned */
	SiftF2Rel	f;
	SiftF2KeySet ks;
	SiftKeyPlan plan;
	SiftF2TimeWin tw;
	SiftTblVis	tvis;			/* a sift_table */
	SiftColDeltaScan *delta;	/* a sift_table */
	const SiftPendDelIndex *staged_px;	/* the deletes of the transaction not yet in a pending delete, as a set: a sift_col scan reads them from the stage, a parallel table scan is given them */
	struct MorselPart *morsel;	/* a parallel table scan: the part the last run of granules was of */
	bool	   *want;			/* all leaves needed (out_want | pred_want) */
	bool	   *out_want;		/* projected output leaves only (Stage 3) */
	bool	   *pred_want;		/* the leaves of o->preds, loaded lazily during Stage 2 */
	SiftPredSet *psets;			/* the constants of each IN predicate, hashed when the list is long */
	SiftCfiltPred *cf;			/* compiled compressed-chunk predicates [o->npreds] */
	bool	   *cf_ok;			/* which predicates support compressed-chunk filtering */
	SiftLazyFilter lf;			/* adaptive PREWHERE lazy filter across granules */
	int		   *check_cols;		/* the wanted leaves that are not NaN leaves: the ones whose unsure cells a table scan refuses */
	int			ncheck;
	bool		possible;
	SiftF2Sink	sink;			/* sift_f2_store_scan_sink: where the granules a thread left go */
	void	   *sink_arg;
	bool		replaying;		/* the granules of the window are being read: none goes back to it */
	bool	   *offer_decided;	/* a sift_table with a granule sink: which predicates zones/skip already decided */
	const SiftZone **offer_zones;
	bool	   *offer_exceptions;
	const SiftPlanSnapshot *view;
	int			next;			/* the next partition of the view */
	List	   *run;			/* the SiftStorePart of the partitions of the run last given */
	List	   *pxs;			/* the SiftPendDelIndex of those partitions */
};

/* What a part holds while it is read: the run holds a SiftStorePart for every part of its partitions, only the one being read holds this */
typedef struct SiftPartRead
{
	const uint64 *row_mask;
	MemoryContext gcx;
	SiftF2Spans spans;
	int			nspans;
	int			span;
	uint32		g;				/* the next granule of the span */
	int			pf_span;		/* lookahead prefetch cursor across spans */
	uint32		pf_g;
	uint32		pf_win;			/* lookahead prefetch window counter */
	uint32		pf_checked_g[SIFT_TIER_PF_WINDOW_GRANULES];	/* granules offered to gran_sink during lookahead prefetch */
	bool		pf_checked_ans[SIFT_TIER_PF_WINDOW_GRANULES];
	uint8		pf_nchecked;
	uint8		pf_check_cur;
	const int16 *phys;			/* a sift_table with a granule sink: the column of the part that holds each leaf as it is (SiftF2GranOffer.phys) */
	const bool *phys_want;		/* the physical columns of the part needed by the scan */
	const bool *phys_pred_want;	/* physical columns of predicates only (for selective PREWHERE prefetch) */
	bool		all_phys_want;	/* true when every physical column of the part is needed */
	bool		has_out_only;	/* true when output leaves include columns outside pred_want */
	SiftColPred *phys_preds;	/* copy of o->preds with col remapped to physical column */
	SiftCfiltPred *cf;			/* part-local compressed-chunk predicates with part dicts attached */
	bool	   *cf_ok;
	struct SiftPruneLeaf *leaves;	/* each predicate as the pruning of a granule sees it [o->npreds] */
	SiftSkipReader *skip;		/* SEC_SKIP_INDEX of this part (NULL if none) */
	SiftSkipQuery **sq;			/* compiled skip queries [o->npreds] */
	SiftPointCands cands;		/* SEC_POINT candidate rows for this part */
	bool		has_cands;
	bool		part_pruned;	/* part dictionary ruled out every row of this part */
	bool	   *decided;		/* per-predicate decided flags for the loaded granule */
	bool	   *exceptions;		/* per-predicate exception/col_delta flags for the loaded granule */
	SiftF2GranuleBuf *gb;
	const uint64 *tids;
	int		   *active;			/* the check_cols of the scan that carry tags in the granule loaded */
	int			nactive;
	ColView    *views;
	bool		pend_hit;
	bool		any_dead;
	uint64		dead[SIFT_DV_MASK_WORDS];
	uint64		live[SIFT_DV_MASK_WORDS];
	uint64		maybe[SIFT_DV_MASK_WORDS];
	uint32	   *order;			/* a scan with a bound: the granules of the spans, best first by the zone of the bound's leaf; NULL: the spans in order */
	uint32		norder;
	uint32		next;
} SiftPartRead;

struct SiftStorePart
{
	SiftStoreScan *s;
	dlist_node	node;			/* in SiftStoreScan.live while the part is open */
	const SiftPartitionEntry *e;
	const SiftPartDesc *d;
	const SiftPendDelIndex *px;
	SiftF2PartPin *pin;			/* held while the part is read, outside its context: an abandoned scan gives it back */
	SiftF2PinSlot pin_slot;
	SiftTierPrefetch *remote_pf;	/* active async prefetch pipeline for remote parts; cancelled on pin release / abort */
	MemoryContext cx;
	SiftPartRead *r;
	bool		started;
	bool		has_col_delta;
	int64		rank;			/* a scan with a bound: the rank of the best granule of the part (granule_rank), its place among the parts of the run */
};

/* scan_views.c */
extern void sift_store_ensure_want_chunks(SiftStorePart *p, const bool *want, bool need_tids);
extern void sift_store_scan_load_views(SiftStorePart *p, const bool *want, const uint64 *mask, const uint16 *rows, int nrows);
extern void sift_store_deferred_load_leaves(void *ctx, const int *leaves, int nleaves, const uint64 *mask, int n);
extern void sift_store_deferred_load_elems(void *ctx, int leaf, const uint16 *elems, int nelems);
extern bool sift_store_deferred_leaf_zone(void *ctx, int leaf, SiftZone *zone_out, uint32 *nrows_out);
extern void sift_store_scan_init_phys(SiftStorePart *p);
extern bool sift_store_part_dicts_answer(SiftStorePart *p);
extern void sift_store_scan_refuse_unsure(SiftStorePart *p);

/* scan_filter.c */
extern bool sift_store_part_wanted(const SiftStoreScan *s, bool has_cd, const SiftPartDesc *d, const bool dirty[SIFT_MANIFEST_TIME_COLS]);
extern void sift_store_partition_dirty(const SiftPartTailView *tv, bool dirty[SIFT_MANIFEST_TIME_COLS]);
extern bool sift_store_partition_in_window(const SiftStoreScan *s, const SiftPartTailView *tv, const SiftPartitionEntry *e, const bool dirty[SIFT_MANIFEST_TIME_COLS]);
extern void sift_store_filter_compile(SiftStoreScan *s);
extern bool sift_store_filter_part_init(SiftStorePart *p);
extern SiftStorePrune sift_store_granule_prune(SiftStorePart *p, uint32 g, bool count_stats, bool *out_decided, bool *out_exceptions);
extern uint32 sift_store_filter_chunks(SiftStorePart *p, uint32 g, uint64 *active);
extern bool sift_store_pred_likely_selective(const SiftStorePart *p);
extern bool sift_store_init_point_cands(SiftStorePart *p, int n, uint64 *candidates);
extern int	sift_store_extract_sparse_rows(const uint64 *mask, uint32 live, int n, uint16 *rows);
extern void sift_store_filter_deferred_pdel(SiftStorePart *p, int n, bool is_table);
extern void sift_store_eval_undecided(SiftStorePart *p, int n, uint32 live, uint64 *candidates);

/* scan.c */
extern bool sift_store_granule_answered(SiftStorePart *p, uint32 g);

/* prefetch.c */
extern void sift_store_prefetch_window(SiftStorePart *p, uint32 cur_g);
extern void sift_store_prefetch_morsel(SiftStorePart *p, uint32 g_lo, uint32 g_hi);
extern void sift_store_prefetch_advance(SiftStorePart *p, uint32 cur_g);
extern void sift_store_prefetch_close(SiftStorePart *p);
extern bool sift_store_prefetch_was_offered(SiftPartRead *r, uint32 g, bool *answered);

typedef struct SiftPruneLeaf
{
	uint64		att_bit;
	int32		phys_col;
	bool		has_query;
} SiftPruneLeaf;

#endif							/* SIFT_COL_F2_STORE_SCAN_INT_H */
