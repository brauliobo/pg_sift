/*
 * core/scan_types.h - the views and plain structs a format hands the aggregate engine (agg/): the key ranges and time windows a scan is confined to, the bound of a row Top-N, the
 * dictionary of a chunk, the units of a parallel scan and the address of a heap tuple as a part stores it. They hold no format code; the engine reads them through core/store/ops.h.
 */
#ifndef SIFT_CORE_SCAN_TYPES_H
#define SIFT_CORE_SCAN_TYPES_H

#include "postgres.h"

#include "storage/itemptr.h"

#include "core/range.h"

/* The kind of cell a leaf holds */
typedef enum SiftCellKind
{
	SIFT_CELL_INT = 1,
	SIFT_CELL_STR = 2,
	SIFT_CELL_F8 = 3
} SiftCellKind;

/* The dictionary of a DICT_CODE chunk (SVEC_DICT32): its strings, which code i of dst->data names */
typedef struct SiftGranuleDict
{
	uint32		n;
	const uint32 *off;			/* n + 1 byte offsets */
	const char *bytes;
	bool		part;			/* the dictionary of the whole part, not of the granule */
	uint64		gcx_gen;		/* the granule of the pull that decoded it (SiftF2Pull.gcx_gen), 0: none: what a consumer keeps of it holds while the generation is the same */
} SiftGranuleDict;

/* What a consumer made of a dictionary (gen: its gcx_gen then) still describes d: pointers are reused across granules and pulls, generations are not */
static inline bool
sift_dict_cache_valid(const SiftGranuleDict *d, uint64 gen)
{
	return d->gcx_gen != 0 && d->gcx_gen == gen;
}

/*
 * A consumer that keeps the best K rows by an integer sort leaf says what a row must beat to stay: a granule whose zone of the leaf holds no row that sorts strictly before value is not read,
 * and with ties (a later sort key orders the rows equal to value) none that sorts before or equal to it.
 * The consumer changes the bound as its heap fills; it must outlive the scan, and sink_leaf is the place of the leaf among those given to sift_f2_scan_sink.
 */
typedef struct SiftF2Bound
{
	bool		active;
	bool		desc;
	bool		nulls_first;
	bool		ties;
	bool		worst_null;
	int64		value;
} SiftF2Bound;

/* Every pointer-free provider ref starts with this header. */
typedef struct SiftParPartHdr
{
	uint32		ngranules;
	uint16		flags;
	uint16		child_idx;
	uint64		est_work;		/* estimated work across ngranules (0 = uniform, 1 per granule) */
} SiftParPartHdr;

StaticAssertDecl(sizeof(SiftParPartHdr) == 16, "the scheduling header is sixteen bytes");

typedef void *(*SiftParCdViewRead) (void *arg, uint32 off, MemoryContext mcxt);

typedef struct SiftParPlan
{
	void	   *refs;
	Size		ref_bytes;
	uint32		nrefs;
	uint64	   *staged_dead;	/* provider view passed to morsel_begin, including staged deletes */
	uint32		nstaged;
	const void *cdview;			/* optional serialized CDDIR v2 view for streamed parallel plans */
	uint32		cdview_bytes;
} SiftParPlan;

static inline const SiftParPartHdr *
sift_par_ref(const void *refs, Size ref_bytes, uint32 i)
{
	return (const SiftParPartHdr *) ((const char *) refs + (Size) i * ref_bytes);
}

/*
 * The zone of one column in a unit of a parallel plan (SiftStoreParOps.zones): a unit is a granule of a ref, the refs in order. exact: every value of the unit lies in [min, max], but those of
 * its loose rows, which lie in [lmin, lmax] (values written over the unit since its zone was made); a unit no zone describes (the rows of a write buffer) may hold any value. vals: rows of
 * [min, max] may remain (a value written over a row does not say whether the row was NULL), else the unit has no [min, max].
 */
typedef struct SiftUnitZone
{
	int64		min;
	int64		max;
	uint32		rows;
	uint32		nnull;
	uint32		loose;
	int64		lmin;
	int64		lmax;
	bool		exact;
	bool		vals;
} SiftUnitZone;

/* The rows of one leaf of a batch, decoded as the cell kind the leaf holds */
typedef struct ColView
{
	SiftCellKind kind;
	const int64 *i;
	const double *f;
	const char *const *s;
	const uint32 *slen;
	const bool *isnull;
	const uint8 *tag;
	const bool *keyp;			/* of the leaf of a key: the rows that have the key */
	const char *const *xpay;	/* of the leaf of a key of a document: the payload of the exception of each row whose value of a JSON type the leaf cannot hold is not in it (a jsonb datum), NULL: no row has one */
	const uint32 *xplen;
	const uint32 *dcode;		/* a string leaf the sink asked for as codes (sift_f2_scan_set_dict_leaves) and the chunk holds as a dictionary: s and slen are then NULL */
	const SiftGranuleDict *dict;
} ColView;

/* The keys a scan is confined to (f2_prune.c): the integers of the lead key column its predicates allow, as bounds in the order of the keys of a part (core/range.h) */
typedef struct SiftF2KeyRange
{
	uint8		lo[SIFT_BOUND_BYTES];
	uint8		hi[SIFT_BOUND_BYTES];	/* exclusive */
	bool		has_lo;
	bool		has_hi;
	bool		null_only;
	int64		ilo;
	int64		ihi;
} SiftF2KeyRange;

/* Inline capacity for the lead key ranges and granule spans. */
#define SIFT_F2_MAX_RANGES	16

typedef struct SiftF2KeySet
{
	int			n;
	SiftF2KeyRange range[SIFT_F2_MAX_RANGES];
	union
	{
		const int64 *in_vals;	/* n_in_vals > 0 */
		const SiftF2KeyRange *overflow;	/* n > SIFT_F2_MAX_RANGES */
	};
	uint32		n_in_vals;
	unsigned	flags;
	SiftF2KeyRange hull;			/* of the partitions; unbounded unless every part is in the key (trusted_gen 0) */
	const struct SiftKeyPlan *bound_plan;
	uint8		nbound_keys;
	uint8		bound_flags[SIFT_BOUND_COMPS];
	uint64		trusted_gen;		/* a part of a smaller generation is in another key (col/f2/key_sig.h): its bounds, zones and marks are not of this key */
} SiftF2KeySet;

/* A fusion cohort's lead-key spans, in ascending order, before a store encodes the bounds. */
#define SIFT_FUSE_MAX_SPANS	32

typedef struct SiftScanSpan
{
	int64		lo;
	int64		hi;
} SiftScanSpan;

typedef struct SiftScanSpans
{
	int			n;
	SiftScanSpan span[SIFT_FUSE_MAX_SPANS];
} SiftScanSpans;

/* The integers the predicates allow the time columns (SiftF2Rel.spec.time_cols), as closed ranges; a column no predicate narrows is not used (use[s] false) */
#define SIFT_SCAN_TIME_COLS 2

typedef struct SiftF2TimeWin
{
	bool		use[SIFT_SCAN_TIME_COLS];
	int64		lo[SIFT_SCAN_TIME_COLS];
	int64		hi[SIFT_SCAN_TIME_COLS];
} SiftF2TimeWin;

/* The address of a heap tuple as the part stores it, and back */
static inline uint64
sift_f2_tid(const ItemPointerData *tid)
{
	return ((uint64) ItemPointerGetBlockNumber(tid) << 16) | ItemPointerGetOffsetNumber(tid);
}

static inline void
sift_f2_tid_set(ItemPointer tid, uint64 addr)
{
	ItemPointerSet(tid, (BlockNumber) (addr >> 16), (OffsetNumber) (addr & 0xFFFF));
}

typedef struct SiftScanRowMask
{
	const uint64 *(*rows) (const void *arg, uint64 generation, uint32 granule);
	const void *arg;
} SiftScanRowMask;

static inline bool
sift_scan_mask_empty(const uint64 *mask, uint32 rows)
{
	for (uint32 w = 0; w < (rows + 63) / 64; w++)
		if (mask[w])
			return false;
	return true;
}

static inline void
sift_scan_mask_intersect(const uint64 *mask, uint64 *active, uint32 rows)
{
	if (mask != NULL)
		for (uint32 w = 0; w < (rows + 63) / 64; w++)
			active[w] &= mask[w];
}

#endif							/* SIFT_CORE_SCAN_TYPES_H */
