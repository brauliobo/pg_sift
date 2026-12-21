#ifndef SIFT_DERIVED_LIST_CACHE_H
#define SIFT_DERIVED_LIST_CACHE_H

#include "access/transam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_index.h"
#include "executor/executor.h"
#include "utils/hsearch.h"

#include "col/granule/granule.h"
#include "col/ixscan.h"
#include "lib/ilist.h"

#include "col/f2/lookup/build.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/lookup/sec.h"
#include "core/memtrack.h"

#define DERIVED_LOOKUP_MAX_KEYS 8
#define DERIVED_LOOKUP_HEAP_PAGES 1024
#define DERIVED_DICT_BYTES (UINT64CONST(32) << 20)

typedef struct SiftDerivedStr
{
	uint32		len;
	uint32		hash;
	char		data[FLEXIBLE_ARRAY_MEMBER];	/* NUL-terminated */
} SiftDerivedStr;

static inline Size
sift_derived_str_size(uint32 len)
{
	return offsetof(SiftDerivedStr, data) + (Size) len + 1;
}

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

typedef struct SiftDerivedLookupKey
{
	const char *p[3];
	uint32		len[3];
} SiftDerivedLookupKey;

typedef struct SiftDerivedLookupEntry
{
	SiftDerivedLookupKey key;
	dlist_node lru;
	Size		charge;
	const SiftDerivedStr *out[2];
	uint32		dict_code[2];
	uint32		dict_gen;
	bool		found;
	bool		invalid;
} SiftDerivedLookupEntry;

typedef struct SiftDerivedEntitySlot
{
	int64		key;
	const SiftDerivedStr *attr; /* NULL = empty; ENTITY_ATTR_NULL = missing or NULL attr */
} SiftDerivedEntitySlot;

struct SiftDerivedListCache
{
	SiftMemTracker *validation;
	MemoryContext cx;
	MemoryContext str_cx;
	MemoryContext lookup_cx;
	MemoryContext scan_cx;
	MemoryContext scratch_cx;
	SiftListLookupResolved r;
	SiftDerivedListHdr h;
	MemoryContext dirty_cx;
	HTAB	   *dirty_views;
	uint32		dirty_view_count;
	Size		dirty_view_bytes;
	int			ncols;
	Snapshot	snap;
	Oid			owner;
	Bitmapset  *fact_pk;

	/* Interned strings for entity_attr and lookup outputs */
	struct str_pool_hash *str_pool;

	/* Entity resolution: indexed probe + bounded 4-way cache (or small-table fallback) */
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
	SiftDerivedEntitySlot *entity_slots;
	uint32		entity_cap;
	uint32		entity_clock;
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
	struct lookup_table_hash *lookup;
	dlist_head	lookup_lru;
	Size		lookup_bytes;
	EState	   *estate;
	ExprState  *qual;
	TupleTableSlot *slot;
	bool		qual_direct;
	bool		published;
	uint32		next_part_id;
};

static inline bool
sift_validation_room(SiftDerivedListCache *c, Size reserve)
{
	return !c->validation || !sift_mem_would_exceed(c->validation, reserve);
}

extern const SiftDerivedStr *sift_derived_str_intern_datum(SiftDerivedListCache *c, Datum value, MemoryContext fallback_cx, Size budget);
extern void sift_derived_lookup_cache_init(SiftDerivedListCache *c);
extern SiftDerivedLookupProbe *sift_derived_lookup_plan(const SiftListLookupResolved *r, Snapshot snap, MemoryContext cx, Size *size, SiftLookupStatus *status);
extern void sift_derived_lookup_open_probe(SiftDerivedListCache *c, const SiftDerivedLookupProbe *probe);
extern bool sift_derived_qual_direct(List *qual);
extern bool sift_derived_scan_lookup(SiftDerivedListCache *c);
extern SiftDerivedListCache *sift_derived_cache_open(const SiftListLookupSource *source, int ncols, const SiftDerivedListBuildView *view, Snapshot snap, MemoryContext parent_cx, SiftMemTracker *validation);
extern void sift_derived_cache_end_scans(SiftDerivedListCache *c);
extern void sift_derived_cache_close(SiftDerivedListCache *c, LOCKMODE lock);
extern void sift_derived_cache_prefetch_fks(SiftDerivedListCache *c, int64 *fks, int nfks, MemoryContext scratch_cx);
extern void sift_derived_cache_prefetch_entities(SiftDerivedListCache *c, const SiftColIn *fk, const SiftColIn *flag, int nrows, const bool *selected, MemoryContext granule_cx);
extern bool sift_derived_cache_entity(SiftDerivedListCache *c, int64 fk, const SiftDerivedStr **out);
extern SiftDerivedLookupEntry *sift_derived_cache_probe(SiftDerivedListCache *c, const SiftDerivedLookupKey *key, SiftDerivedLookupEntry *scratch);
extern uint32 sift_derived_str_hash(const char *p, uint32 len);
extern SiftDerivedListBuildView sift_derived_cache_prepare_view(const SiftListLookupResolved *r, MemoryContext cx);

#endif
