#ifndef SIFT_COL_F2_LOOKUP_FFI_H
#define SIFT_COL_F2_LOOKUP_FFI_H

#include "col/api/journal.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/preagg/v2.h"
#include "col/granule/granule.h"
#include "postgres.h"
#include "col/f2/ffi.h"
#include "host_pg/ffi_pg.h"
#include "col/f2/derived/derived.h"
#include "col/f2/preagg/storage.h"
#include "access/transam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_index.h"
#include "executor/executor.h"
#include "utils/hsearch.h"
#include "col/pg.h"
#include "lib/ilist.h"
#include "core/memtrack.h"

typedef struct SiftDerivedListBuild SiftDerivedListBuild;
typedef struct SiftDerivedListCache SiftDerivedListCache;
typedef struct SiftDerivedLookupProbe SiftDerivedLookupProbe;

typedef struct SiftDerivedListStamps
{
	Oid			journal[2];
	Oid			entity;
	SiftConnStamp stamp[2];
} SiftDerivedListStamps;

typedef struct SiftDerivedListBuildView
{
	SiftLookupStatus status;
	Snapshot	snapshot;
	SiftDerivedListStamps stamps;
	const SiftDerivedLookupProbe *probe;
	Size		probe_bytes;
	SiftDerivedListHdr header;
	char	   *where;
	MemoryContext cx;
	SiftDerivedListCache *cache;
	bool		owns_snapshot;
	bool		cache_failed;
} SiftDerivedListBuildView;

extern void sift_derived_list_view_end(SiftDerivedListBuildView *view);
extern SiftDerivedListBuild *sift_derived_list_begin(Relation index, int ncols, const struct SiftPreaggDecl *decl, SiftDerivedListBuildView *view, const uint8 *int_card, const SiftRows *rows);
extern bool sift_derived_list_matches_view(const SiftDerivedListPart *part, const SiftDerivedListBuildView *view);
extern bool sift_derived_list_add(SiftDerivedListBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 bytes, const bool *selected);
extern void *sift_derived_list_finish(SiftDerivedListBuild *b, uint32 ng, const SiftDictEnc *const *images, uint64 *len);

#ifdef SIFT_TESTING
extern int sift_test_derived_entity_batches;
extern PGDLLIMPORT bool sift_test_lookup_reverse_dims;
#endif

typedef struct SiftLookupRawHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		ngranules;
	uint16		ncubes;
	uint16		n_raw;
	uint32		dict_off[2];
	uint32		dict_len[2];
	uint32		preagg_off;
	uint32		preagg_len;
} SiftLookupRawHdr;

StaticAssertDecl(sizeof(SiftLookupRawHdr) == 40, "SiftLookupRawHdr must be 40 bytes");

typedef struct SiftLookupRawCubePart
{
	SiftLookupRawHdr hdr;
	SiftPartDict dict[2];
	SiftPreaggPart *preagg;
	const char *pa_sec;
	uint64		pa_len;
} SiftLookupRawCubePart;

struct SiftDerivedListCache;

typedef struct SiftPlanBudget
{
	uint64		cap;
	uint64		spent;
	bool		exhausted;
} SiftPlanBudget;

typedef struct SiftLookupRouteView SiftLookupRouteView;

typedef struct SiftLookupPartImpact
{
	uint32		ngranules;
	uint32		dirty_granules;
	uint32		route_only_granules;
	uint32		kinds;
	bool		stamps_current;
	bool		base_pruned;
	bool		reusable;
} SiftLookupPartImpact;

struct SiftLookupDirtyView;

typedef struct SiftLookupPlanCtx
{
	SiftLookupRouteView *route;
	SiftPlanBudget *budget;
	const struct SiftLookupDirtyView *cert_dirty;
	int			cert_fk;
	bool		cert_all_clean;
	bool		cert_dirty_ready;
	bool		cert_route_exact;
	const uint8 *cert_affected_bm;
	bool		cert_any_moved;
} SiftLookupPlanCtx;

#define DERIVED_LOOKUP_MAX_KEYS 8
#define DERIVED_DICT_BYTES (UINT64CONST(32) << 20)

typedef struct SiftDerivedStr
{
	uint32		len;
	uint32		hash;
	char		data[FLEXIBLE_ARRAY_MEMBER];	/* NUL-terminated */
} SiftDerivedStr;

static inline bool
sift_derived_btree_usable(Relation idx, Snapshot snap)
{
	return idx && snap && idx->rd_rel->relam == BTREE_AM_OID && idx->rd_index->indisvalid &&
		(!idx->rd_index->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(idx->rd_indextuple->t_data), snap->xmin));
}

static inline bool
sift_derived_btree_xmin_pending(Relation idx, Snapshot snap)
{
	return idx && snap && idx->rd_rel->relam == BTREE_AM_OID && idx->rd_index->indisvalid &&
		idx->rd_index->indcheckxmin && !TransactionIdPrecedes(HeapTupleHeaderGetXmin(idx->rd_indextuple->t_data), snap->xmin);
}

static inline bool
sift_derived_has_index_predicate(Relation idx)
{
	return !heap_attisnull(idx->rd_indextuple, Anum_pg_index_indpred, NULL);
}

static inline Size
sift_derived_cache_charge(Size need)
{
	/* AllocSet grows by at most one regular block or a dedicated aligned allocation with headers. */
	return Max(SIFT_MEM_MAX_BLOCK, MAXALIGN(need) + SIFT_MEM_INIT_BLOCK);
}

static inline bool
sift_derived_cache_room(MemoryContext cx, Size need, Size budget)
{
	return MemoryContextMemAllocated(cx, true) + sift_derived_cache_charge(need) <= budget;
}

struct SiftDerivedListCache
{
	SiftMemTracker *validation;
	MemoryContext cx;
	MemoryContextCallback rs_cb;
	void	   *rs_cache;
	MemoryContext str_cx;
	MemoryContext lookup_cx;
	MemoryContext scan_cx;
	MemoryContext scratch_cx;
	SiftListLookupResolved r;
	SiftDerivedListHdr h;
	MemoryContext dirty_cx;
	int			ncols;
	Snapshot	snap;
	Oid			owner;
	Bitmapset  *fact_pk;

	/* Entity resolution: indexed probe + Rust 4-way cache (or small-table fallback) */
	MemoryContext entity_wide_cx;
	Relation	entity_idx;
	Oid			entity_pk_type;
	RegProcedure entity_pk_eq;
	int16		entity_pk_typlen;
	bool		entity_pk_byval;
	char		entity_pk_align;
	SiftIxScan	entity_scan;
	bool		entity_scan_init;
	HTAB	   *entity_full;
	int64		last_fk;
	const SiftDerivedStr *last_attr;
	bool		last_fk_valid;

	/* Lookup resolution: btree probe or preloaded hash table */
	Relation	btree;
	unsigned	btree_mask;
	int			nprobe;
	int8		probe_dyn[DERIVED_LOOKUP_MAX_KEYS];
	ScanKeyData probe_sk[DERIVED_LOOKUP_MAX_KEYS];
	IndexScanDesc lookup_scan;
	EState	   *estate;
	ExprState  *qual;
	TupleTableSlot *slot;
	bool		qual_direct;
	bool		published;
	uint32		next_part_id;
};

extern SiftDerivedListCache *sift_derived_cache_open(const SiftListLookupSource *source, int ncols, const SiftDerivedListBuildView *view, Snapshot snap, MemoryContext parent_cx, SiftMemTracker *validation);
extern void sift_derived_cache_close(SiftDerivedListCache *c, LOCKMODE lock);

static inline bool
sift_validation_room(SiftDerivedListCache *c, Size reserve)
{
	return !c->validation || !sift_mem_would_exceed(c->validation, reserve);
}

#endif	/* SIFT_COL_F2_LOOKUP_FFI_H */
