#ifndef SIFT_COL_F2_SINK_EXT_H
#define SIFT_COL_F2_SINK_EXT_H
#include <math.h>
#include "access/relscan.h"
#include "col/col.h"
#include "col/f2/del/delvec_delta.h"
#include "col/granule/granule.h"
#include "core/cachebudget.h"
#include "core/scan_types.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/ffi.h"
#include "postgres.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "agg/vec.h"
#include "agg/vexpr/vexpr.h"
#include "col/f2/f2.h"
typedef void (*SiftF2BatchLoadLeaves) (void *ctx, const int *leaves, int nleaves, const uint64 *mask, int n);
typedef void (*SiftF2BatchLoadElems) (void *ctx, int leaf, const uint16 *elems, int nelems);
typedef bool (*SiftF2BatchLeafZone) (void *ctx, int leaf, SiftZone *zone_out, uint32 *nrows_out);
typedef struct SiftF2Batch
{
	const ColView *views;
	const uint64 *tid;
	const uint64 *live;
	const float4 *scores;		/* a scan with a TID bridge: the score of each row of the bridge (what the bridge keeps, 0 without), the rows not in it already dropped from live; NULL without a bridge */
	const uint64 *maybe;		/* the rows a predicate could not decide on the stored values (a value the leaf could not hold: a NaN): neither live nor dead; always empty for sift_f2_scan_sink */
	const SiftPartDesc *part;	/* the part the rows are of; NULL for the slab of a partition */
	int			n;
	SiftF2BatchLoadLeaves load_leaves;	/* optional: demand-load deferred sink leaves for surviving rows */
	SiftF2BatchLoadElems load_elems;	/* optional: demand-load element leaf for matching elements only */
	SiftF2BatchLeafZone leaf_zone;		/* optional: per-granule unpatched, exception-free zone for leaf */
	void	   *load_ctx;
} SiftF2Batch;
typedef void (*SiftF2Sink) (void *arg, const SiftF2Batch *b);
extern void sift_f2_scan_sink(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves);
typedef bool (*SiftF2PartSink) (void *arg, const SiftPartDesc *d, bool countable, bool *tids_unneeded);
typedef bool (*SiftF2PartDictSink) (void *arg, const SiftPartDesc *d, const SiftGranuleDict *dicts);
typedef enum SiftF2GranVis
{
	SIFT_GVIS_HEAP,				/* a sift_col index: the heap says what each row is, so the consumer knows them when the heap pages of the granule are all-visible */
	SIFT_GVIS_SETTLED,			/* a sift_table: the inserters of every row are settled for the snapshot, and the deletes it sees are those of the deletion vector and the pending deletes */
	SIFT_GVIS_PER_ROW			/* a sift_table: the rows are asked one by one (an inserter that is not settled, a snapshot that is not MVCC, a serializable transaction) */
} SiftF2GranVis;
typedef struct SiftF2GranOffer
{
	Relation	rel;
	const SiftPart *part;
	const SiftPartDesc *desc;
	const struct SiftColSchema *schema;
	uint32		g;
	const SiftGranuleDesc *gd;
	const SiftDvGran *dead;
	Snapshot	snap;
	const SiftColPred *preds;
	struct SiftPredSet *psets;
	int			npreds;
	const bool *decided;
	const SiftZone *const *zones;
	const bool *exceptions;
	bool		pend_hit;		/* a pending delete may be in the granule */
	const struct SiftColDeltaGranMap *patch;	/* the column deltas of the granule the snapshot sees, NULL: none */
	const int16 *patch_attno;	/* the attribute a patch names for each leaf of the scan; NULL: any patch may change any leaf */
	const struct SiftPendDelIndex *px;	/* the addresses the pending deletes and the deletes of the transaction take from the snapshot; NULL: none */
	SiftF2GranVis vis;
	const int16 *phys;			/* the column of the part that holds each leaf the scan names, -1: none that holds its cells as they are; NULL: the part has the leaves of the scan */
	bool		rows_pass;		/* a pull (col/f2/sink/ext.h): the zones of the granule say that every row passes the predicates of the rows of the pull */
} SiftF2GranOffer;
typedef bool (*SiftF2GranSink) (void *arg, const SiftF2GranOffer *offer);
typedef struct SiftF2PartZone
{
	int64		min;
	int64		max;
} SiftF2PartZone;
typedef bool (*SiftF2ZoneSink) (void *arg, const SiftPartDesc *d, const SiftF2PartZone *zone);
typedef struct SiftF2GranCounts
{
	uint64		scanned;
	uint64		pruned_zone;
	uint64		pruned_bloom;
	uint64		pruned_skip;
	uint64		pruned_dict;
	uint64		pruned_search;	/* the granules none of whose rows is in the match set of a bridge: not read, or only their TIDs */
	uint64		pruned_tid;		/* granules ruled out by TID range or row mask */
	uint64		pruned_router;	/* granules ruled out by scope router */
	uint64		l0_slabs_read;	/* write-buffer L0 slabs read (not counted as granules) */
	uint64		bytes_compressed;	/* compressed chunk bytes loaded from storage */
	uint64		bytes_decoded;	/* decoded column bytes materialized in memory */
	SiftScanCacheStats cache;	/* per-scan cache hits/misses by class */
	uint64		bridge_rows;	/* the rows of the granules read that the bridge keeps */
	uint64		point_rows;		/* the rows of the granules read that the point directory named for a predicate: the others were not looked at */
	uint64		aio_batches;	/* async prefetch read batches and blocks */
	uint64		aio_blocks;
	uint64		dirty_rows;
	uint64		sparse_decodes;	/* framed chunks read via partial frame-only I/O */
} SiftF2GranCounts;
extern void sift_f2_par_plan_build(IndexScanDesc scan, SiftParPlan *out);
extern void sift_f2_scan_morsel_begin(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves, const struct SiftPendDelIndex *staged);
extern void sift_f2_scan_morsel(IndexScanDesc scan, const SiftParPartRef *ref, uint32 first, uint32 n);
struct SiftPlanSnapshot;
extern void sift_f2_scan_set_plan(IndexScanDesc scan, const struct SiftPlanSnapshot *plan);
struct SiftColPred;
#define SIFT_F2_PULL_MAX_CHILD	16
typedef struct SiftF2PullCol
{
	int			leaf;
	SiftVecType type;
	int16		scale;
	bool		kind;			/* an element leaf: not its values but, as SVEC_I64 for each element, whether it holds a value (1), the member is a JSON null (7) or it is missing (0); the leaf is also a column of the spec that is not a kind */
	bool		null_raises;
	bool		jtype;			/* table column: the JSON type name ("string", "number", ...) of the leaf as SVEC_STRVIEW */
	uint8		jbase;			/* jtype: the SIFT_COLTAG_* of a row that holds a value of the leaf */
	uint8		int_bits;		/* an element column of type SVEC_F64 read as the integers of this many bits its jsonb cast gives (sift_unnest_int_cells); 0: as it is */
	bool		nan;			/* a numeric column read as its scaled integer: a null cell tagged SIFT_COLTAG_UNSURE is a NaN (SiftVec.nan), which the consumer folds or refuses */
} SiftF2PullCol;
typedef struct SiftF2PullMask
{
	int			leaf;
} SiftF2PullMask;
typedef struct SiftF2PullGroup
{
	int			leaf;
	SiftArrKind image;			/* 0: a leaf of lengths */
	bool		absent_empty;	/* the consumer takes the array of a document through ->: one that is no object has no element and is no poison (a lax jsonpath unwraps an array: it reads the row) */
	int			nchild;
	SiftF2PullCol child[SIFT_F2_PULL_MAX_CHILD];
} SiftF2PullGroup;
typedef struct SiftF2PullSpec
{
	int			ncols;
	SiftF2PullCol *col;			/* [ncols], caller-owned */
	int			nmasks;
	SiftF2PullMask *mask;		/* [nmasks], caller-owned */
	int			ngroups;
	SiftF2PullGroup *group;		/* [ngroups], caller-owned */
	int			npred;
	const SiftColPred *pred;
	int			nzones;
	const SiftColPrune *zones;	/* multi-range / disjunctive zone tests (col/col.h), ANDed with pred */
	int			nelem_pred;
	const SiftColPred *elem_pred;
	SiftF2GranSink gran_sink;
	void		(*gran_flush) (void *arg);	/* completes offered answers while their part is open */
	void	   *gran_arg;
	const bool *gran_bail;		/* set by gran_sink to stop the pull before prefetching/decoding raw granules */
	const struct SiftScopeRouter *router;
	const uint64 *skip_gens;
	int			nskip_gens;
	const struct SiftPlanSnapshot *plan;
	bool		skip_slabs;		/* skip L0 slabs already resolved and fanned out by a lead shared scan */
} SiftF2PullSpec;
typedef struct SiftF2ElemStream
{
	SiftArrayLayout layout;
	uint32		n_elems;
	uint32		elem_lo;		/* absolute element range [elem_lo, elem_hi) of the rows in this slice */
	uint32		elem_hi;
	const void *child_data[SIFT_F2_PULL_MAX_CHILD];
	const uint64 *child_valid[SIFT_F2_PULL_MAX_CHILD];
	SiftVecType child_type[SIFT_F2_PULL_MAX_CHILD];
	const SiftGranuleDict *child_dict[SIFT_F2_PULL_MAX_CHILD];
	const uint64 *poison;
	const uint64 *doc_valid;
	uint64		gcx_gen;		/* the granule the slice is of: a dictionary of it has this SiftGranuleDict.gcx_gen */
} SiftF2ElemStream;
typedef struct SiftF2ExtBatch
{
	uint16		n;
	const SiftVec *col;
	const SiftVexprMaskIn *masks;
	const uint64 *tid;
	const uint64 *live;
	const SiftF2ElemStream *elem;	/* one for each group of the spec; NULL when it names none */
	bool		visible;		/* live is what the snapshot sees (a sift_table): no row needs the heap to say it */
	const SiftPartDesc *part;	/* the part the rows are of; NULL for the slab of a partition */
	uint32		granule;		/* granule ordinal within part when part != NULL */
} SiftF2ExtBatch;
typedef struct SiftF2PullStats
{
	int64		partitions_skipped;		/* by the key range of the partition, or by the time bounds of its parts when it has no slab */
	int64		parts_skipped;			/* by the key range or the time bounds of the part */
	int64		granules_key_skipped;	/* of the parts read: outside the key marks, or the zones of the lead key column */
	int64		granules_router_skipped; /* ruled out by the scope router */
	SiftScanCacheStats cache;
	int64		granules_zone_skipped;	/* by the zones of the leaves of pred */
	int64		granules_dict_skipped;	/* by the dictionary of a leaf of pred in the part */
	int64		granules_bloom_skipped;	/* by a bloom or trigram skip index of a leaf of pred */
	int64		granules_skip_skipped;	/* by an exact-set or bitset skip index of a leaf of pred */
	int64		granules_elem_skipped;	/* by the zones of the element leaves of elem_pred: no element passes, and no row the layout cannot hold is live: nothing of the granule was read */
	int64		granules_elem_dict_skipped;	/* the same by the dictionary of an element leaf in the part */
	int64		granules_elem_elided;	/* the same, but a live row the layout cannot hold: its columns were read, and no element chunk */
	int64		granules_read;
	int64		child_chunks;			/* the chunks of element columns asked of the storage: none when the spec names the lengths and no element column, or the granule has no element */
	int64		child_streams_skipped;	/* element streams skipped because row masks left no surviving elements */
	int64		child_dict_granules;	/* element columns decoded as dictionary codes, and as strings in a granule whose chunk is no dictionary */
	int64		child_dict_sparse;		/* element dictionary columns decoded only across surviving runs */
	int64		child_str_granules;
	int64		dirty_rows;
	int64		aio_batches;			/* the read-ahead batches asked of the storage for the granules about to be read, and their blocks */
	int64		aio_blocks;
} SiftF2PullStats;
typedef struct SiftF2Pull SiftF2Pull;
extern SiftF2Pull *sift_f2_pull_begin(Relation rel, Snapshot snap, const SiftF2PullSpec *spec);
extern const SiftF2ExtBatch *sift_f2_pull_next(SiftF2Pull *p);
struct SiftPendDelIndex;
extern void sift_f2_pull_end(SiftF2Pull *p);
#endif	/* SIFT_COL_F2_SINK_EXT_H */
