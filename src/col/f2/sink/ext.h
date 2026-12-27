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

/*
 * The rows of a granule or of the slab of a partition that every predicate of a scan accepted exactly (the dead and the pending deletes left out): tid[r] is the heap address of
 * row r, live has a bit for each of the n rows, and views[leaf] holds the rows of each leaf the consumer named. They live until the sink returns.
 */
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

/* Runs the scan of the index (its keys given to the rescan) with every accepted row sent to the sink, whose leaves are decoded for it */
extern void sift_f2_scan_sink(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves);

/*
 * A scan with no predicate offers each part to its consumer before a byte of it is read, one with predicates offers each part it will read granules of (countable is then false), and then hands
 * it the batches of the part with the descriptor in SiftF2Batch.part. countable: no key
 * range, deletion vector, pending delete or bridge touches the part, so d->nrows are its rows; the consumer returns true when that answers it and the part is then not scanned. It sets
 * *tids_unneeded when it will not read the addresses of the rows (the batches then have none, unless a pending delete needs them to be decoded).
 */
typedef bool (*SiftF2PartSink) (void *arg, const SiftPartDesc *d, bool countable, bool *tids_unneeded);

/*
 * A sink that takes leaves as codes (sift_f2_scan_set_dict_leaves) may be offered, before a part with no predicate, pending delete, deletion vector, bridge or column patch is read, the dictionaries of the
 * whole part of those leaves (dicts[j] of sink leaf j: n 0 when the part has none, or the leaf is not taken as codes): when the strings of a leaf are all the sink wants of it, they are all it needs of
 * the part, and it returns true: no granule of the part is read.
 */
typedef bool (*SiftF2PartDictSink) (void *arg, const SiftPartDesc *d, const SiftGranuleDict *dicts);

/*
 * A granule the scan is about to read, offered to the consumer before a byte of it is decoded (the pruning, the zones and the skipping indexes have left it): its place, the predicates of the scan, which of
 * them the zones or the indexes found true of every row (decided[k]) and the zone of the leaf of each (NULL: none), whether a value the zone holds is one the leaf could not keep (exceptions[k]), its deletion
 * vector for the snapshot and whether a pending delete may be in it. A consumer that answers the granule from what it stores returns true and the granule is not read.
 */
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

/* The column of the part of the offer that holds a leaf of the scan, -1: none */
static inline int
sift_f2_offer_leaf(const SiftF2GranOffer *o, int leaf)
{
	return o->phys == NULL ? leaf : o->phys[leaf];
}

typedef bool (*SiftF2GranSink) (void *arg, const SiftF2GranOffer *offer);

/*
 * The least and the greatest value of each sink leaf over the granules of a part that no key, predicate, deletion vector, pending delete, bridge, column delta or
 * exception touches, offered after the part is pinned and before a granule of it is read: the consumer returns true when that answers it and the part is then not scanned. zone[j] is the
 * sink leaf j; a part whose zones are not integers (or have a granule with no value) is not offered.
 */
typedef struct SiftF2PartZone
{
	int64		min;
	int64		max;
} SiftF2PartZone;

typedef bool (*SiftF2ZoneSink) (void *arg, const SiftPartDesc *d, const SiftF2PartZone *zone);

/* Zone tests beyond the predicates of the keys (an OR of ranges, col/api/source.h), which must outlive the scan: a granule one of them rules out is not read; call it before the scan runs */

/* The granules a scan read, and those the zones and the skipping indexes ruled out before it read them (EXPLAIN of the aggregate scan) */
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

/* The granules the scan would filter and decode go to the window instead, which the compute threads of the backend work through (col/f2/ffi.h): call it before the scan runs */

extern void sift_f2_par_plan_build(IndexScanDesc scan, SiftParPlan *out);
/* A participant: the sink and the leaves it reads, as for sift_f2_scan_sink; then the runs of granules [first, first + n) of a unit, any number of times */
extern void sift_f2_scan_morsel_begin(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves, const struct SiftPendDelIndex *staged);
extern void sift_f2_scan_morsel(IndexScanDesc scan, const SiftParPartRef *ref, uint32 first, uint32 n);

/* A hybrid scan: the granules the bridge misses are skipped and the rows not in it dropped before any column is decoded; seen and skipped count the granules */

/* The parts of the generations given (ascending; they must outlive the scan) are not read: the slabs, the pending deletes and every other part are as in any scan. Call it after the rescan. */

/* The scan reads the manifest of the plan given (which must outlive it) and flushes no stage: the caller made the plan after its own flush, so the parts it left out and the rows the scan reads are one version of the relation, whatever commits meanwhile (and a hot standby has nothing to flush) */
struct SiftPlanSnapshot;
extern void sift_f2_scan_set_plan(IndexScanDesc scan, const struct SiftPlanSnapshot *plan);

/* The predicates of a hybrid scan that no index qual makes (SIFT_COLOP_IS_EXT: lower(col) LIKE 'p%', array && and @>) join those of the index quals; *parts_skipped counts the parts the bridge's key envelope rules out */
struct SiftColPred;

#define SIFT_F2_PULL_MAX_CHILD	16

/* A leaf the consumer wants: its decoding. An element leaf of text may ask for SVEC_DICT32: the codes of its dictionary where the granule holds it as one, its strings (SVEC_STRVIEW) where it does not */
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

/* A boolean the consumer wants: the leaf of a key of a jsonb document, whose chunks keep on which rows the key is there */
typedef struct SiftF2PullMask
{
	int			leaf;
} SiftF2PullMask;

/*
 * An array column: the leaf of its lengths (SIFT_CENC_LIST_LEN) and its element leaves; or, with image, the head of an array the index keeps as its image alone (paths 'auto:'), whose one child
 * (the head again, SVEC_I64 or SVEC_STRVIEW) is the elements of its images of that kind, walked in place (col/f2/pred/ffi.h), with a row whose image the walk does not take as poison
 */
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
	/*
	 * What the rows the consumer keeps satisfy, ANDed, on the leaves of the rows (npred) and on the element leaves of group 0 (nelem_pred, on the same element). The arrays are the consumer's and
	 * live as long as the pull. elem_pred only when a row none of whose elements passes gives the consumer nothing (an inner join, EXISTS), not for a left join: a granule in which no element
	 * can pass is not read, or is read with no element for the rows the elements cannot hold (the consumer reads their arrays from the heap).
	 */
	int			npred;
	const SiftColPred *pred;
	int			nzones;
	const SiftColPrune *zones;	/* multi-range / disjunctive zone tests (col/api/source.h), ANDed with pred */
	int			nelem_pred;
	const SiftColPred *elem_pred;
	/* A sink offered each granule of a part the predicates leave, before a byte of it is read (f2_sink.h): when it answers the granule from what the part stores it returns true and the pull skips it */
	SiftF2GranSink gran_sink;
	void		(*gran_flush) (void *arg);	/* completes offered answers while their part is open */
	void	   *gran_arg;
	const bool *gran_bail;		/* set by gran_sink to stop the pull before prefetching/decoding raw granules */
	/* The granules of a scope's keys that its summary names (col/f2/scope/ffi.h): the parts and granules it does not want are not read; NULL: every one */
	const struct SiftScopeRouter *router;
	/* Parts (by generation, ascending) already answered by whole-part summaries; plan is the snapshot they were taken from. */
	const uint64 *skip_gens;
	int			nskip_gens;
	const struct SiftPlanSnapshot *plan;
	bool		skip_slabs;		/* skip L0 slabs already resolved and fanned out by a lead shared scan */
} SiftF2PullSpec;

/*
 * The elements of the rows of a slice. layout is of the slice (its parents are the rows of the slice, its offsets those of the elements of the granule); a child column has a value for each
 * element of the granule: child[c] is the column of the spec, data and valid as of a SiftVec of n_elems values (valid: n_elems bits, NULL: all valid). child_type[c] is how it is decoded: the type of
 * the spec, but SVEC_STRVIEW for a column that asked for SVEC_DICT32 and whose chunk of this granule is not a dictionary; child_dict[c] is then NULL. poison: the rows of the slice one of whose
 * arrays the columns cannot hold (the document was not an array, a list longer than the index keeps, or the rows come from the slab, which keeps no layout): the consumer reads them from the heap.
 */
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

/* What the predicates of the spec left of the index, and how the element columns were decoded */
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

/*
 * A scan of the index or the sift_table rel over the snapshot (the transaction's staged rows are flushed first); every part and every slab the predicates of the spec leave. A group whose leaf is
 * -1 has no layout: every row is poison. A table reads no mask; its store offers the granules to the sink, with the columns of each part that hold the leaves (SiftF2GranOffer.phys).
 */
extern SiftF2Pull *sift_f2_pull_begin(Relation rel, Snapshot snap, const SiftF2PullSpec *spec);
/* The next slice, valid until the next call; NULL after the last */
extern const SiftF2ExtBatch *sift_f2_pull_next(SiftF2Pull *p);
/*
 * A pull of an index by the units of a parallel plan (col/f2/par.c), for a participant of the run: the deletes of the leader's transaction are the list of the plan (the stage is not flushed, a
 * worker writes nothing), and nothing is read until sift_f2_pull_unit names a unit. Then sift_f2_pull_next gives the granules [first, first + n) of the unit (or its slab) that the predicates leave,
 * and NULL after them.
 */
struct SiftPendDelIndex;
/* The payload (a jsonb datum, len bytes) of row `row` of the slice just given, of column i of the spec when it is a leaf of a key of a document and the row holds a value of a JSON type the leaf cannot store (it is NULL in the column); NULL for any other row. Valid until the next slice */
extern void sift_f2_pull_end(SiftF2Pull *p);

#endif	/* SIFT_COL_F2_SINK_EXT_H */
