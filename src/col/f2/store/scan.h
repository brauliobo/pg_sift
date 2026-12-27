#ifndef SIFT_F2_STORE_SCAN_H
#define SIFT_F2_STORE_SCAN_H

#include "postgres.h"
#include "access/relscan.h"
#include "access/skey.h"
#include "nodes/execnodes.h"
#include "nodes/pg_list.h"
#include "utils/snapshot.h"
#include "col/col.h"
#include "col/f2/sink/ext.h"
#include "col/f2/store/store.h"
#include "core/f2/ffi.h"
#include "lib/ilist.h"
#include "col/f2/f2.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/portable.h"
#include "col/f2/ffi.h"
#include "col/f2/pred/ffi.h"
#include "col/f2/key/plan.h"
#include "col/f2/del/pend.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/f2/tier/ffi.h"
#include "col/granule/filter.h"
#include "col/skip/skip.h"
#include "table/f2/col_delta/ffi.h"
#include "table/f2/access.h"

struct SiftTidBridge;
struct SiftScopeRouter;

typedef enum SiftStorePrune
{
	SIFT_STORE_PRUNE_KEEP = 0,
	SIFT_STORE_PRUNE_SILENT,
	SIFT_STORE_PRUNE_ZONE,
	SIFT_STORE_PRUNE_SKIP,
	SIFT_STORE_PRUNE_BLOOM
} SiftStorePrune;

typedef enum SiftDynPredKind
{
	SIFT_DYNP_I64_RANGE = 0,
	SIFT_DYNP_I64_EQ,
	SIFT_DYNP_STR_EQ
} SiftDynPredKind;

typedef struct SiftDynPred
{
	AttrNumber	attno;
	const char *key;
	uint32		klen;
	SiftDynPredKind kind;
	int64		lo;
	int64		hi;
	const char *str;
	uint32		slen;
	bool		guarded_num;
	bool		unambig_str;
} SiftDynPred;

typedef struct SiftStoreScanOpts
{
	Relation	rel;			/* the sift_table, or the sift_col index when scan is set */
	SiftF2Store *store;
	Snapshot	snap;
	IndexScanDesc scan;			/* sift_col: the index scan, with its keys given to the rescan; NULL for a sift_table */

	const SiftColPred *preds;	/* a sift_table: the predicates, on leaves of the store, that every row handed to the sink satisfies */
	int			npreds;
	const int  *leaves;			/* the leaves the sink reads */
	const bool *nan_leaves;		/* a sift_table: [store->ncols], the leaves whose NaN the sink folds; a NaN in another leaf of a row it takes is refused */
	int			nleaves;
	const uint64 *skip_gens;	/* the parts (by generation, ascending) a projection or the GPU stands for: they are not read */
	int			nskip_gens;
	const struct SiftScanRowMask *row_mask;
	const struct SiftTidBridge *bridge;	/* a hybrid scan: the granules it misses are skipped and the rows not in it dropped */
	const struct SiftScopeRouter *router;	/* a scope route: the parts and granules it misses are skipped */
	uint64	   *bridge_seen;
	uint64	   *bridge_skipped;
	bool		tid_range;		/* a sift_table: the parts and granules with no row on a block of the ctid range [tid_lo, tid_hi) are not read */
	uint64		tid_lo;
	uint64		tid_hi;
	const struct SiftPlanSnapshot *plan;	/* the manifest the caller made its own plan from: read as it is; NULL: the current one */
	bool		tids_unneeded;	/* the sink reads no address of a row: the batches carry none (SiftF2Batch.tid NULL) and the chunk of the addresses is read only for a delete or a bridge */
	bool		deferred_leaves;	/* defer out_want chunk load & decode to SiftF2Batch.load_leaves */
	bool		emit_maybe;		/* the sink takes the rows no predicate could decide on the stored values (SiftF2Batch.maybe) */
	bool		ext_recheck;	/* SiftAgg keeps vqual in bq: V_MAYBE on SIFT_COLOP_IIN or an exc_pass predicate passes to bq instead of erroring */
	struct SiftPinWin *pinwin;	/* a sift_table scan: the granules settled for the snapshot go to the window instead of the sink (col/f2/ffi.h) */
	void		(*pinwin_done) (void *sink_arg);	/* after the last granule, with the scan still open: the owner of the window runs it and the scan replays what the threads left */
	SiftF2GranSink gran_sink;	/* a sift_table: offered each granule before it is loaded, as sift_f2_scan_set_gran_sink offers those of an index; NULL: none */
	void		(*gran_flush) (void *arg);	/* completes offered answers while their part is open */
	void	   *gran_arg;
	const SiftColPrune *zones;	/* the OR tests of the statement on the zones (col/f2/agg/zones.c): a granule one of them rules out is not read */
	int			nzones;
	const SiftDynPred *dyn_preds;	/* Format 2.1 SEC_DYN_JSONB predicates extracted from vqual for granule zone/skip pruning */
	int			ndyn_preds;
	SiftF2GranCounts *grans;	/* not NULL: the granules the scan reads are counted here, as sift_f2_scan_count_granules counts those of an index */
	const SiftF2Bound *bound;	/* a sift_table: what a row must beat to stay in the heap of a row Top-N (sift_f2_scan_set_bound): a granule whose zone of bound_leaf holds none is not read */
	int			bound_leaf;		/* the leaf of the store the first sort column is */
	const bool *dict_leaves;	/* a sift_table: [store->ncols], the text leaves the sink takes as the codes of a granule's dictionary when the chunk has one (sift_f2_scan_set_dict_leaves) */
	SiftF2PartDictSink part_dict_sink;	/* a sift_table: offered the part dictionaries of an all-visible, unpatched whole part before its granules are read (sift_f2_scan_set_part_dict_sink) */
} SiftStoreScanOpts;

/* The rows of the relation to the sink: granules of up to 8192 rows, as sift_f2_scan_sink hands them */
extern void sift_f2_store_scan_sink(const SiftStoreScanOpts *opts, SiftF2Sink sink, void *sink_arg);

/*
 * The same rows pulled, a granule at a time and so with no more in memory than the granules in hand, for a sift_table and a sift_col index alike (the rows of an index are those its deletion vectors
 * and pending deletes leave: the reader asks the heap about the rest). A scan hands out runs of parts: a run is the parts of one partition, or, ordered, of every partition that starts at the same
 * lower bound, so that the rows of the runs come in key order and a reader that merges the parts of a run by the key (store->key_cols, store->spec.sort_flags) has the rows of the relation in key order.
 * The predicates, the leaves and the other fields of the options are those of sift_f2_store_scan_sink; scan is not used.
 */
typedef struct SiftStoreScan SiftStoreScan;
typedef struct SiftStorePart SiftStorePart;

/* In the current memory context, which must outlive the scan */
extern SiftStoreScan *sift_f2_store_scan_open(const SiftStoreScanOpts *opts);

/* The parts of the next run (a List of SiftStorePart, NIL after the last), whose granules the caller has taken before it asks again: the parts of the run before are closed by this call */
extern List *sift_f2_store_scan_next_run(SiftStoreScan *s, bool ordered);

/* The next granule of the part that has a row for the batch; valid until the next call for the part; false at its end. A part opens at its first call and holds no more than its granule */
extern bool sift_f2_store_part_next(SiftStorePart *p, SiftF2Batch *b);

extern void sift_f2_store_scan_close(SiftStoreScan *s);

extern void sift_f2_store_scan_morsel_begin(SiftStoreScan *s, const uint64 *view);
extern void sift_f2_store_scan_morsel(SiftStoreScan *s, const SiftParPartRef *ref, uint32 first, uint32 n, SiftF2Sink sink, void *arg);

/* The key of a quals' comparison whose operand is a parameter: the value it has when the scan starts is the argument of key */
typedef struct SiftStoreRuntimeKey
{
	int			key;
	ExprState  *expr;
	Oid			type;
} SiftStoreRuntimeKey;

/* The quals of the statement's scan of a table: as the keys of an index scan (the predicates of a projection are made from them) and as the predicates on the leaves the store scan decides; possible false: no row qualifies. With runtime keys (nrt > 0) the predicates are those of the last sift_f2_store_bind_quals, made in cx */
typedef struct SiftStoreQuals
{
	ScanKeyData *keys;
	int			nkeys;
	SiftColPred *preds;
	int			npreds;
	bool		possible;
	bool		recheck;		/* a predicate is IS NOT NULL for a key its leaf cannot test exactly (ColKeys.recheck): the heap has to apply the quals */
	MemoryContext cx;
	int			nrt;
	SiftStoreRuntimeKey *rt;
} SiftStoreQuals;

/* quals: comparisons, IN lists and null tests of INDEX_VAR attributes (the attributes of the table) against constants or parameters, as agg/plan/plan.c keeps them; allocated in cx */
extern void sift_f2_store_compile_quals(Relation rel, const SiftF2Store *store, const List *quals, List *jsonqual, MemoryContext cx, SiftStoreQuals *out);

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

extern SiftStorePrune sift_store_granule_prune(SiftStorePart *p, uint32 g, bool count_stats, bool *out_decided, bool *out_exceptions);

/* scan.c */
extern bool sift_store_granule_answered(SiftStorePart *p, uint32 g);

typedef struct SiftPruneLeaf
{
	uint64		att_bit;
	int32		phys_col;
	bool		has_query;
} SiftPruneLeaf;

#endif	/* SIFT_F2_STORE_SCAN_H */
