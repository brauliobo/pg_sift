#include "postgres.h"
#include "core/pg.h"
#include "core/bounds.h"
#include <ctype.h>
#include <math.h>
#include <stdlib.h>
#include "access/detoast.h"
#include "access/genam.h"
#include "access/nbtree.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/reloptions.h"
#include "access/sysattr.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/transam.h"
#include "access/xact.h"
#include "catalog/dependency.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_language_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_proc_d.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "common/hashfn.h"
#include "common/keywords.h"
#include "datatype/timestamp.h"
#include "miscadmin.h"
#include "mb/pg_wchar.h"
#include "storage/sinval.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/parsenodes.h"
#include "nodes/primnodes.h"
#include "optimizer/optimizer.h"
#include "parser/parse_clause.h"
#include "parser/parse_collate.h"
#include "parser/parse_relation.h"
#include "parser/parser.h"
#include "parser/scanner.h"
#include "pgstat.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/varlena.h"
#include "agg/plan/ffi.h"
#include "agg/engine.h"
#include "agg/ffi.h"
#include "col/am/ffi.h"
#include "col/col.h"
#include "col/api/journal.h"
#include "col/ffi.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/ffi.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/part/ffi.h"
#include "col/f2/preagg/storage.h"
#include "col/f2/preagg/ffi.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/sift.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/ffi.h"

static inline Size
sift_derived_cache_charge(Size need)
{
	/* AllocSet grows by at most one regular block or a dedicated aligned allocation with headers. */
	return Max(SIFT_MEM_MAX_BLOCK, MAXALIGN(need) + SIFT_MEM_INIT_BLOCK);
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

static inline bool
sift_derived_cache_room(MemoryContext cx, Size need, Size budget)
{
	return MemoryContextMemAllocated(cx, true) + sift_derived_cache_charge(need) <= budget;
}

static inline bool
sift_validation_room(SiftDerivedListCache *c, Size reserve)
{
	return !c->validation || !sift_mem_would_exceed(c->validation, reserve);
}


extern const char * sift_pdl_string(const void *p0);
const char *
sift_pdl_string(const void *p0)
{
	const Node *n = p0;
	if (!n)
		return 0;
	return strVal(unconstify(Node *, n));
}
extern uint64 sift_pdl_snapshot(const void *p0, const void *p1);
uint64
sift_pdl_snapshot(const void *p0, const void *p1)
{
	memcpy((uint64 *) p1,
		   (uint64[4]){((const Snapshot) p0)->snapshot_type == SNAPSHOT_MVCC,
					   ((const Snapshot) p0)->snapXactCompletionCount, ((const Snapshot) p0)->curcid,
					   ((const Snapshot) p0)->xmin},
		   32);
	return 1;
}
extern uint64 sift_pdl_btree_usable(const void *p0, const void *p1);
uint64 sift_pdl_btree_usable(const void *p0, const void *p1) { return sift_derived_btree_usable((Relation) p0, (Snapshot) p1); }
extern uint64 sift_pdl_xmin_pending(const void *p0, const void *p1);
uint64 sift_pdl_xmin_pending(const void *p0, const void *p1) { return sift_derived_btree_xmin_pending((Relation) p0, (Snapshot) p1); }
extern uint64 sift_pdl_has_predicate(const void *p0);
uint64 sift_pdl_has_predicate(const void *p0) { return sift_derived_has_index_predicate((Relation) p0); }
extern uint64 sift_pdl_no_expr(const void *p0);
uint64 sift_pdl_no_expr(const void *p0) { return heap_attisnull(((const Relation) p0)->rd_indextuple, Anum_pg_index_indexprs, NULL); }
extern uint64 sift_pdl_validation_room(const void *p0, uintptr_t p1);
uint64 sift_pdl_validation_room(const void *p0, uintptr_t p1) { return sift_validation_room((SiftDerivedListCache *) p0, (Size) p1); }
extern uint64 sift_pdl_cache_room(const void *p0, uintptr_t p1);
uint64 sift_pdl_cache_room(const void *p0, uintptr_t p1) { return sift_derived_cache_room((MemoryContext) p0, (Size) p1, DERIVED_DICT_BYTES + (UINT64CONST(4) << 20)); }
extern void * sift_pdl_chunk_context(const void *p0);
void * sift_pdl_chunk_context(const void *p0) { return GetMemoryChunkContext(unconstify(void *, p0)); }
extern uint32 sift_pdl_hash_bytes(const void *p0, uintptr_t p1);
uint32 sift_pdl_hash_bytes(const void *p0, uintptr_t p1) { return hash_bytes((const unsigned char *) p0, (int) p1); }
extern uint64 sift_pdl_popcount(const void *p0, uintptr_t p1);
uint64 sift_pdl_popcount(const void *p0, uintptr_t p1) { return pg_popcount((const char *) p0, (int) p1); }
extern uint64 sift_pdl_interval(uintptr_t p0, const void *p1);
uint64 sift_pdl_interval(uintptr_t p0, const void *p1) { const Interval *iv = DatumGetIntervalP((Datum) p0);

	memcpy((int64 *) p1, (int64[3]){iv->month, iv->day, iv->time}, 24);
	return 1;
}
extern uint64 sift_pdl_cache_fields(const void *p0, const void *p1);
uint64 sift_pdl_cache_fields(const void *p0, const void *p1) { const SiftDerivedListCache *c = p0;

	memcpy((void **) p1,
		   (void *[11]){(void *) &c->rs_cb, (void *) &c->entity_pk_type, (void *) &c->entity_scan,
						(void *) &c->entity_full, (void *) &c->last_fk, (void *) &c->btree,
						(void *) &c->probe_dyn[0], (void *) &c->probe_sk[0], (void *) &c->lookup_scan,
						(void *) &c->estate, (void *) &c->owner},
		   88);
	return 1;
}
extern uint64 sift_pdl_scan_key(const void *p0, const void *p1);
uint64 sift_pdl_scan_key(const void *p0, const void *p1) { const ScanKeyData *sk = p0;

	memcpy((uint64 *) p1,
		   (uint64[5]){(uint64) (int64) sk->sk_attno, sk->sk_subtype, sk->sk_collation, sk->sk_func.fn_oid,
					   sk->sk_argument},
		   40);
	return 1;
}
extern uint64 sift_pdl_scan_argument(const void *p0, uintptr_t p1);
uint64
sift_pdl_scan_argument(const void *p0, uintptr_t p1)
{
	((ScanKeyData *) p0)->sk_argument = (Datum) p1;
	return 1;
}
extern void * sift_pdl_tuple_table(const void *p0);
void * sift_pdl_tuple_table(const void *p0) { return &((const SiftDerivedListCache *) p0)->estate->es_tupleTable; }
extern size_t sift_pdl_scan_key_size(void);
size_t sift_pdl_scan_key_size(void) { return sizeof(ScanKeyData); }
extern size_t sift_pdl_cache_size(void);
size_t sift_pdl_cache_size(void) { return sizeof(SiftDerivedListCache); }
extern uint64 sift_pdl_integer_type(uintptr_t p0);
uint64 sift_pdl_integer_type(uintptr_t p0) { return sift_conn_integer_type((Oid) p0); }
extern int sift_pdl_list_lookup(const void *p0);
int sift_pdl_list_lookup(const void *p0) { return ((const SiftColOptions *) p0)->list_lookup; }
