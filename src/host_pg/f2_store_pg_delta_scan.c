/*
 * host_pg/f2_store_pg_delta_scan.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf
 * primitives, vtables, and callbacks for Format 2 Store, ColDelta, and Scan.
 */
#include "postgres.h"
#include "utils/tuplesort.h"
#include "utils/wait_event.h"
#include "core/bounds.h"
#include "access/subtrans.h"
#include "access/twophase.h"
#include "commands/tablespace.h"
#include "optimizer/optimizer.h"
#include "pgstat.h"
#include "utils/syscache.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/agg/scan.h"
#include "col/f2/agg/scope/int.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_scope.h"
#include "col/f2/agg/unnest/run.h"
#include "col/f2/agg/unnest/two_stream.h"
#include "col/f2/daymask.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/pred/prior.h"
#include "col/f2/scan/bridge_core.h"
#include "col/f2/scan/ord_int.h"
#include "col/f2/scan/stream.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/route.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/store/scan_int.h"
#include "col/f2/store/schema.h"
#include "col/f2/vacuum/parallel.h"
#include "core/dispatch.h"
#include "core/f2/gate.h"
#include "core/page_io.h"
#include "host_pg/ffi_pg.h"

extern void sift_rs_store_invalidate(uint32 hv);
extern uint64 sift_rs_store_oldest(void *ctx);
extern bool sift_rs_store_evict_one(void *ctx);
extern void sift_rs_store_att_bump(Datum a, int c, uint32 h);
extern void sift_rs_store_idx_bump(Datum a, int c, uint32 h);
extern int sift_rs_order_lead_att(Oid relid, bool is_table);
extern bool sift_rs_preagg_keeps_cubes(Oid relid, bool is_table);
extern double sift_rs_preagg_answered(Oid relid, bool is_table, const SiftAggSpec *spec, List *quals);
extern double sift_rs_preagg_stored_share(const SiftAggSpec *spec);
extern Cost sift_rs_preagg_stored_read_cost(const SiftAggSpec *spec, double rows, double stored, Oid *summary_oid_out);
extern bool sift_f2_preagg_cohort_worth_stored(const SiftAggSpec *const *specs, int nspecs, double star_sel, double dead_probe_cost);
extern bool sift_rs_dict_has_dict32(Oid relid, bool is_table, int att);
extern int sift_rs_jsonb_key_leaf(Oid relid, bool is_table, int att, const List *path);
extern bool sift_rs_scope_readable(Relation rel);
extern bool sift_rs_scope_layout(Relation rel, int ord, SiftScopeLayout *out);
extern bool sift_rs_scope_derived_layout(Relation base, Relation summary, SiftScopeLayout *out);
extern bool sift_rs_scope_key_codes(Oid key_type, Oid typid);
extern void sift_rs_scope_key_members(Relation heap, Relation rel, int ord, Snapshot snap, Oid key_type, const Datum *keys, int nkeys, Oid member_type, const ScanKeyData *quals, int nquals, MemoryContext cx, bool by_key, SiftScopeMembers *out, const struct SiftScopeRouter **router);
extern void sift_rs_scope_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);
extern void sift_rs_scope_topk_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
extern bool sift_rs_scope_route_key(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *pairs, IndexOptInfo *ix, AttrNumber fact_att, AttrNumber pairs_att, int *ord, Expr **keys, Oid *summary);
extern bool sift_rs_scope_route_member(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *dim, IndexOptInfo *ix, AttrNumber fact_att, int *ord, Oid *summary);
extern bool sift_rs_scope_key_rows(Oid base_oid, Oid summary_oid, int ord, const int64 *keys, int nkeys, uint64 *rows);
extern bool sift_rs_scope_topk_window_in_reach(Oid base_oid, Oid summary_oid, int ord, const int64 *keys, int nkeys, int64 hi, int want);
extern bool sift_rs_scope_key_summary_state(Oid base_oid, Oid summary_oid, int ord, const int64 *keys, int nkeys, bool *published, int *dirty_members, double *dirty_lookup_pages);
extern bool sift_rs_scope_route_share_est(Oid summary_oid, int ord, const int64 *keys, int nkeys, double *share_out);
extern const struct SiftScopeRouter *sift_rs_scope_build_router(Relation index, Relation summary, int ord, Snapshot snap, const int64 *keys, int nkeys, MemoryContext cx);
extern const struct SiftScopeRouter *sift_rs_scope_build_member_router(Relation index, Relation summary, int ord, Snapshot snap, const int64 *members, int nmembers, MemoryContext cx);
extern bool sift_rs_scope_probe_members(Relation index, Relation summary, int ord, Snapshot snap, const int64 *keys, int nkeys, const int64 *members, int nmembers, bool *keep);
extern void sift_rs_scope_router_counts(const struct SiftScopeRouter *r, int64 *kept, int64 *total);
extern uint16 sift_rs_cd_host_filter_vis(void *vis_ctx, const SiftTidIndexEntry *tidx, const uint64 *tids, uint16 nrows, uint64 *sel_mask);
extern bool sift_rs_cd_host_needs_vet(const SiftF2Store *store, const SiftColMetaPageData *meta);
extern void sift_rs_cd_host_load_options(Relation rel, SiftF2Store *s, MemoryContext cx);
extern void sift_rs_cd_host_reset_shred(Relation rel, const SiftF2Store *store);
extern int sift_rs_cd_host_key_leaf(const SiftF2Store *s, int attno, const char *key, int len);
extern void sift_rs_cd_remap_builds_take(int64 *misses_out, int64 *builds_out);

const SiftOrderOps sift_f2_order_ops = {.sorted_by = sift_f2_ops_sorted_by, .lead_att = sift_rs_order_lead_att, .scan_rows = sift_agg_scan_rows, .rows_serves = SIFT_ROWS_ALL | SIFT_ROWS_MORSELS, .topn_open = sift_f2_agg_topn_open};
const SiftPreaggOps sift_f2_preagg_ops = {.keeps_cubes = sift_rs_preagg_keeps_cubes, .answered = sift_rs_preagg_answered, .stored_share = sift_rs_preagg_stored_share, .stored_read_cost = sift_rs_preagg_stored_read_cost, .cohort_worth_stored = sift_f2_preagg_cohort_worth_stored};
const SiftDictOps sift_f2_dict_ops = {.has_dict32 = sift_rs_dict_has_dict32};
const SiftJsonbOps sift_f2_jsonb_ops = {
	.key_leaf = sift_rs_jsonb_key_leaf, .member_leaf = sift_f2_jsonb_member_leaf, .path_declared = sift_f2_jsonb_path_declared, .key_exists = true, .key_presence = true, .exact_values = true, .array_length = true, .unnest_keys = true, .paths_plan_cheap = sift_f2_jsonb_paths_plan_cheap, .paths_exact = sift_f2_jsonb_paths_exact, .recordset_exact = sift_f2_jsonb_recordset_exact, .float8_paths_bounded = sift_f2_jsonb_float8_paths_bounded, .int_casts = true, .path_casts = true, .doc_presence = true, .row_quals = true, .raise_after_quals = true, .raise_after_filter = true, .raise_in_groups = true, .unnest_raise_rows = true, .tests_raise_in_groups = true, .streams = true, .where_flags = true, .table_elems = true, .unnest_run = sift_agg_unnest_run, .unnest_arms = sift_agg_unnest_run_arms, .unnest_two_level = sift_agg_unnest_two_level, .unnest_two_level_multi = sift_agg_unnest_two_level_multi, .two_lookup_distinct_ok = two_preagg_lookup_distinct_ok, .two_gran_set_new = two_preagg_gran_set_new, .two_scope_eligible = sift_agg_two_scope_eligible, .two_stream_specs = sift_two_stream_specs, .two_scope_level = sift_agg_two_scope_level, .unnest_par = &sift_f2_unnest_par_ops
};
const SiftScopeOps sift_f2_scope_ops = {
	.readable = sift_rs_scope_readable, .readiness = sift_f2s_readiness, .derived_readiness = sift_f2s_derived_readiness, .nscopes = sift_f2_nscopes, .layout = sift_rs_scope_layout, .derived_layout = sift_rs_scope_derived_layout, .excl_ok = sift_f2_scope_excl_ok, .ring_col = sift_f2_scope_ring_eligible, .key_codes = sift_rs_scope_key_codes, .exec = &sift_agg_scope_plan_methods, .key_members = sift_rs_scope_key_members, .upper_paths = sift_rs_scope_upper_paths, .topk_paths = sift_rs_scope_topk_paths, .route_key = sift_rs_scope_route_key, .route_member = sift_rs_scope_route_member, .key_rows = sift_rs_scope_key_rows, .topk_window_in_reach = sift_rs_scope_topk_window_in_reach, .members_covered = sift_f2_scope_members_covered, .key_summary_state = sift_rs_scope_key_summary_state, .route_share_est = sift_rs_scope_route_share_est, .build_router = sift_rs_scope_build_router, .build_member_router = sift_rs_scope_build_member_router, .router_nparts = sift_scope_router_nparts, .router_counts = sift_rs_scope_router_counts, .router_equal = sift_scope_router_equal, .router_intersect = sift_scope_router_intersect, .probe_members = sift_rs_scope_probe_members
};
const SiftF2HostOps sift_col_host_ops = {
	.host_kind = SIFT_F2_HOST_INDEX, .am_kind = SIFT_AM_COL, .base_compat_flags = 0, .hot_tier = true, .filter_granule_vis = sift_rs_cd_host_filter_vis, .needs_heap_vet = sift_rs_cd_host_needs_vet, .load_options = sift_rs_cd_host_load_options, .reset_shred_keys = sift_rs_cd_host_reset_shred, .key_leaf = sift_rs_cd_host_key_leaf
};
static const SiftCacheKind store_cache_kind = {"f2_store_cache", sift_rs_store_oldest, sift_rs_store_evict_one};

static SiftF2Invalidator invalidators[16];
static int ninvalidators = 0;
extern LWLock *sift_maint_par_commit_lock_ptr;
LWLock *sift_maint_par_commit_lock_ptr = NULL;
#ifdef SIFT_TESTING
SiftF2ScanStats sift_f2_scan_stats;
#endif
bool sift_maint_par_commit_lock(void)
{
	if (sift_maint_par_commit_lock_ptr == NULL)
		return false;
	LWLockAcquire(sift_maint_par_commit_lock_ptr, LW_EXCLUSIVE);
	return true;
}
void sift_maint_par_commit_unlock(uint32 holdoff)
{
	if (sift_maint_par_commit_lock_ptr == NULL)
		return;
	InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff + 1);
	LWLockRelease(sift_maint_par_commit_lock_ptr);
}
static void relation_invalidated(Datum a pg_attribute_unused(), int c pg_attribute_unused(), uint32 hv)
{
	for (int i = 0; i < ninvalidators; i++)
		invalidators[i] (hv);
}
void sift_f2_invalidator_register(SiftF2Invalidator fn)
{
	for (int i = 0; i < ninvalidators; i++)
		if (invalidators[i] == fn)
			return;
	SIFT_INVARIANT(ninvalidators < 16, "more than %d Format 2.0 cache invalidators", 16);
	if (ninvalidators == 0)
		sift_syscache_register(RELOID, relation_invalidated, (Datum) 0);
	invalidators[ninvalidators++] = fn;
}
uint32 sift_f2_rel_hash(Relation rel)
{
	return GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(RelationGetRelid(rel)));
}
void sift_f2_invalidate_now(Relation rel)
{
	SharedInvalidationMessage msg = {.cc = {.id = RELOID, .dbId = MyDatabaseId, .hashValue = sift_f2_rel_hash(rel)}};
	relation_invalidated((Datum) 0, RELOID, msg.cc.hashValue);
	SendSharedInvalidMessages(&msg, 1);
}
bool sift_f2_inval_hits(uint32 relhash, uint32 hv)
{
	return hv == 0 || relhash == hv;
}

Datum sift_f2_bare_datum_of(Oid typid, const char *bytes, uint32 len, MemoryContext cx)
{
	struct varlena *v;
	if (typid == NAMEOID)
		return NameGetDatum(memcpy(MemoryContextAllocZero(cx, NAMEDATALEN), bytes, len));
	v = MemoryContextAlloc(cx, len + (len < VARATT_SHORT_MAX ? 1 : VARHDRSZ));
	if (len < VARATT_SHORT_MAX)
	{
		SET_VARSIZE_SHORT(v, len + 1);
		memcpy(VARDATA_SHORT(v), bytes, len);
	}
	else
	{
		SET_VARSIZE(v, len + VARHDRSZ);
		memcpy(VARDATA(v), bytes, len);
	}
	return PointerGetDatum(v);
}
Datum sift_f2_bare_datum(Form_pg_attribute att, const char *bytes, uint32 len, MemoryContext cx)
{
	return sift_f2_bare_datum_of(att->atttypid, bytes, len, cx);
}

extern void sift_store_pack(int kind, uint8 scale, int16 len, Datum value, MemoryContext cx, bool spill, SiftCell *cell);
void sift_store_pack(int kind, uint8 scale, int16 len, Datum d, MemoryContext row_cx, bool spill, SiftCell *c)
{
	if (kind == 0)
		sift_f2_num64_cell(d, scale, row_cx, c);
	else if (kind == 1 || kind == 9 || kind == 10)
	{
		c->s = kind == 1 ? NameStr(*DatumGetName(d)) : kind == 9 ? DatumGetPointer(d) : DatumGetCString(d);
		c->slen = kind == 1 ? strnlen(c->s, NAMEDATALEN) : kind == 9 ? len : strlen(c->s) + 1;
	}
	else if (kind == 2 || kind == 11)
	{
		MemoryContext old = MemoryContextSwitchTo(row_cx);
		struct varlena *v = kind == 2 ? pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d)) : PG_DETOAST_DATUM(d);
		MemoryContextSwitchTo(old);
		c->s = kind == 2 ? VARDATA_ANY(v) : (const char *) v;
		c->slen = kind == 2 ? VARSIZE_ANY_EXHDR(v) : VARSIZE_ANY(v);
		if (spill && (kind == 2 ? c->slen : c->slen - VARHDRSZ) > SIFT_F2_WIDE_THRESHOLD)
			*c = (SiftCell) {.isnull = true, .tag = SIFT_F2_TAG_WIDE_RAW, .xp = (const char *) v, .xplen = VARSIZE_ANY(v)};
	}
	else if (kind == 3 || kind == 4)
		c->f = kind == 3 ? sift_f4_datum_wide(d) : DatumGetFloat8(d);
	else if (kind >= 5 && kind <= 8)
		c->i = kind == 5 ? DatumGetInt64(d) : kind == 6 ? DatumGetInt32(d) : kind == 7 ? DatumGetInt16(d) : (int8) DatumGetChar(d);
}

typedef struct CStoreAttField
{
	uint32 atttypid;
	int32 atttypmod;
	uint32 attcollation;
	bool attisdropped;
	uint8 attgenerated;
	uint16 pad;
	const char *name;
} CStoreAttField;
typedef struct CStoreAttrPackInfo
{
	uint32 atttypid;
	int16 attlen;
	bool attbyval, is_num64, is_bare_bytes;
	uint8 scale, pad[2];
} CStoreAttrPackInfo;
typedef struct CQualInfo
{
	int16 attno;
	bool is_nulltest, argisrow;
	uint32 vartype;
} CQualInfo;
typedef struct SiftCdRestoreCtx
{
	Relation index, heap;
	SiftF2Rel *f;
	IndexInfo *info;
	EState *estate;
	ExprContext *econtext;
	TupleTableSlot *slot;
	SiftCell *cells;
} SiftCdRestoreCtx;
typedef struct SiftCdScanInfo
{
	SiftCdiScan *cd;
	MemoryContext cx;
	const SiftColPred *preds;
	int npreds;
	bool has_bound;
	int bound_leaf;
	bool has_union_keys;
} SiftCdScanInfo;
typedef struct SiftScanPgInfo
{
	void *p[32];
	int n[7];
	uint64 tid_lo, tid_hi;
	uint16 rowwin_hi;
	bool rowwin_fwd;
	uint32 flags;
} SiftScanPgInfo;
typedef struct SiftScanOp
{
	void *p[22];
	uint64 u0, u1, u2;
	uint32 g, g0;
	int k, n;
	bool b0, b1, b2;
} SiftScanOp;

extern MemoryContext sift_cd_pg_mcxt_op(int op, MemoryContext cx);
extern void sift_scan_pg_info(F2Scan *s, SiftScanPgInfo *out);
extern void sift_scan_pg_set(F2Scan *s, int field, uintptr_t val);
extern void sift_scan_pg_misc_cb(int op, SiftScanOp *a);
extern SiftStatus sift_scan_pg_op_try(int op, SiftScanOp *a, SiftErrBuf *err);

MemoryContext sift_cd_pg_mcxt_op(int op, MemoryContext cx)
{
	return op == 0 ? CurrentMemoryContext : op == 1 ? TopTransactionContext : MemoryContextSwitchTo(cx);
}
static int part_rank_cmp(const ListCell *a, const ListCell *b)
{
	int64 x = ((const SiftStorePart *) lfirst(a))->rank, y = ((const SiftStorePart *) lfirst(b))->rank;
	return (x > y) - (x < y);
}

extern Relation sift_store_open_rel(Oid oid);
Relation sift_store_open_rel(Oid oid) { return relation_open(oid, AccessShareLock); }
extern Relation sift_store_try_rel(Oid oid);
Relation sift_store_try_rel(Oid oid) { return try_relation_open(oid, AccessShareLock); }
extern Relation sift_store_try_index(Oid oid);
Relation sift_store_try_index(Oid oid) { return try_index_open(oid, AccessShareLock); }
extern void sift_store_close_rel(Relation rel, bool unlock);
void sift_store_close_rel(Relation rel, bool unlock) { relation_close(rel, unlock ? AccessShareLock : NoLock); }
extern void sift_store_close_index(Relation rel);
void sift_store_close_index(Relation rel) { index_close(rel, NoLock); }
extern void sift_store_close_table(Relation rel);
void sift_store_close_table(Relation rel) { table_close(rel, AccessShareLock); }
extern int sift_store_natts(Relation rel);
int sift_store_natts(Relation rel) { return RelationGetDescr(rel)->natts; }
extern uint64 sift_store_kind(Relation rel);
uint64 sift_store_kind(Relation rel) { return rel->rd_rel->relkind; }
extern uint64 sift_store_pages(Relation rel);
uint64 sift_store_pages(Relation rel) { return (uint64) rel->rd_rel->relpages; }
extern bool sift_store_local(Relation rel);
bool sift_store_local(Relation rel) { return RelationUsesLocalBuffers(rel); }
extern uint64 sift_store_heap_oid(Relation rel);
uint64 sift_store_heap_oid(Relation rel) { return rel->rd_index->indrelid; }
extern uint64 sift_store_blocks(Relation rel);
uint64 sift_store_blocks(Relation rel) { return RelationGetNumberOfBlocks(rel); }
extern const SiftColSchema *sift_store_schema(Relation rel);
const SiftColSchema *sift_store_schema(Relation rel) { return sift_col_rel(rel)->schema; }
extern int64 sift_store_invalidations(void);
int64 sift_store_invalidations(void) { return SharedInvalidMessageCounter; }
extern int64 sift_store_command(void);
int64 sift_store_command(void) { return GetCurrentCommandId(false); }
extern bool sift_store_recovery(void);
bool sift_store_recovery(void) { return RecoveryInProgress(); }
extern Snapshot sift_store_snapshot(void);
Snapshot sift_store_snapshot(void) { return ActiveSnapshotSet() ? GetActiveSnapshot() : NULL; }
extern uint32 sift_store_locator(Relation rel, RelFileLocator *loc);
uint32 sift_store_locator(Relation rel, RelFileLocator *loc)
{
	*loc = rel->rd_locator;
	return RelationGetRelid(rel);
}
extern void sift_store_attributes(Relation rel, CStoreAttField *fields);
void sift_store_attributes(Relation rel, CStoreAttField *fields)
{
	TupleDesc desc = RelationGetDescr(rel);
	for (int i = 0; i < desc->natts; i++)
	{
		Form_pg_attribute att = TupleDescAttr(desc, i);
		fields[i] = (CStoreAttField) {.atttypid = (uint32) att->atttypid, .atttypmod = att->atttypmod, .attcollation = (uint32) att->attcollation, .attisdropped = att->attisdropped, .attgenerated = (uint8) att->attgenerated, .name = NameStr(att->attname)};
	}
}
extern uint32 *sift_store_indexes(Relation rel, int *count);
uint32 *sift_store_indexes(Relation rel, int *count)
{
	List *idxs = RelationGetIndexList(rel);
	uint32 *oids = palloc_array(uint32, Max(list_length(idxs), 1));
	int k = 0;
	foreach_oid(oid, idxs)
		oids[k++] = (uint32) oid;
	list_free(idxs);
	*count = k;
	return oids;
}
extern void sift_store_index_keys(Relation rel, uint32 *pk, uint32 *repl);
void sift_store_index_keys(Relation rel, uint32 *pk, uint32 *repl)
{
	*pk = rel->rd_pkindex;
	*repl = rel->rd_replidindex;
}
extern SiftF2Store *sift_store_build(Relation rel);
SiftF2Store *sift_store_build(Relation rel)
{
	MemoryContext cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache f2 store");
	SiftF2Store *s = MemoryContextAllocZero(cx, sizeof(SiftF2Store));
	s->relid = RelationGetRelid(rel);
	s->locator = rel->rd_locator;
	s->host = rel->rd_rel->relkind == RELKIND_INDEX ? &sift_col_host_ops : &sift_tbl_host_ops;
	s->cx = cx;
	if (s->host->host_kind != SIFT_F2_HOST_INDEX)
		s->row_cx = AllocSetContextCreateInternal(cx, "sift cache f2 row", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, SIFT_MEM_MAX_BLOCK);
	s->natts = RelationGetDescr(rel)->natts;
	s->host->load_options(rel, s, cx);
	return s;
}
extern void sift_store_invalidate(Oid oid);
void sift_store_invalidate(Oid oid)
{
	Relation cr = table_open(RelationRelationId, AccessShareLock);
	HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum(oid));
	if (HeapTupleIsValid(tup))
	{
		CacheInvalidateHeapTuple(cr, tup, NULL);
		ReleaseSysCache(tup);
	}
	table_close(cr, AccessShareLock);
}
extern void sift_store_register(void);
void sift_store_register(void)
{
	sift_f2_invalidator_register(sift_rs_store_invalidate);
	sift_syscache_register(ATTNUM, sift_rs_store_att_bump, (Datum) 0);
	sift_syscache_register(INDEXRELID, sift_rs_store_idx_bump, (Datum) 0);
	sift_cache_register(&store_cache_kind);
}
extern void *sift_store_alloc_huge(MemoryContext cx, Size bytes);
void *sift_store_alloc_huge(MemoryContext cx, Size bytes) { return MemoryContextAllocHuge(cx ? cx : CurrentMemoryContext, bytes); }
extern void sift_store_attr_pack(Relation rel, Form_pg_attribute input, int pos, CStoreAttrPackInfo *pi);
void sift_store_attr_pack(Relation rel, Form_pg_attribute input, int pos, CStoreAttrPackInfo *pi)
{
	Form_pg_attribute att = input != NULL ? input : TupleDescAttr(RelationGetDescr(rel), pos);
	*pi = (CStoreAttrPackInfo) {.atttypid = (uint32) att->atttypid, .attlen = att->attlen, .attbyval = att->attbyval, .is_bare_bytes = sift_f2_attr_bare_bytes(att)};
	pi->is_num64 = sift_f2_attr_num64(att, &pi->scale);
}
extern void sift_store_row(Relation rel, SiftF2Store *store, MemoryContext cx, const ItemPointerData *tid, const Datum *values, const bool *nulls, SiftCell *cells, SiftCell **elem, uint8 *key);
void sift_store_row(Relation rel, SiftF2Store *store, MemoryContext cx, const ItemPointerData *tid, const Datum *values, const bool *nulls, SiftCell *cells, SiftCell **elem, uint8 *key) { sift_f2_row(rel, ((SiftColRel *) store->host_data)->f2, cx, tid, values, nulls, cells, elem, key); }
extern void sift_store_shred(const SiftF2Store *st, MemoryContext cx, const Datum *values, const bool *nulls, SiftCell *cells, SiftCell **elem);
void sift_store_shred(const SiftF2Store *st, MemoryContext cx, const Datum *values, const bool *nulls, SiftCell *cells, SiftCell **elem)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftColRow row = {.ncols = st->ncols, .val = palloc0(st->ncols * sizeof(SiftColValue)), .elem = palloc0(st->ncols * sizeof(SiftColValue *))};
	sift_col_shred_row(st->paths, values, nulls, &row, st->path_first, cx);
	for (int c = 0; c < st->ncols; c++)
		if (sift_f2_leaf_is_path(st, c) && st->parent[c] < 0)
			cells[c] = sift_f2_value_cell(st->kinds[c], &row.val[c]);
	if (st->has_groups)
		sift_f2_overflow_large_groups(st->schema, st->ncols, cells);
	for (int c = 0; c < st->ncols; c++)
	{
		int g = st->parent[c];
		int64 n = g < 0 || cells[g].isnull ? 0 : cells[g].i;
		if (g < 0)
			continue;
		elem[c] = n > 0 ? palloc(n * sizeof(SiftCell)) : NULL;
		for (int64 j = 0; j < n; j++)
			elem[c][j] = sift_f2_value_cell(st->kinds[c], &row.elem[c][j]);
	}
	MemoryContextSwitchTo(old);
}
extern int sift_store_bitmap(const Bitmapset *set, int *dst, int limit, bool *overflow);
int sift_store_bitmap(const Bitmapset *set, int *dst, int limit, bool *overflow)
{
	int cnt = 0;
	for (int m = bms_next_member(set, -1); m >= 0; m = bms_next_member(set, m))
		if (m >= limit)
			*overflow = true;
		else if (dst != NULL)
			dst[cnt++] = m;
		else
			cnt++;
	return cnt;
}
extern int sift_store_strings(const List *list, const char **dst, int limit);
int sift_store_strings(const List *list, const char **dst, int limit)
{
	int k = 0;
	if (dst != NULL)
		foreach_node(String, s, (const List *) list)
			if (k < limit)
				dst[k++] = strVal(s);
	return list_length(list);
}
extern bool sift_store_snapshot_bounds(uint64 *xmin, uint64 *xmax, uint64 *cid);
bool sift_store_snapshot_bounds(uint64 *xmin, uint64 *xmax, uint64 *cid)
{
	Snapshot sn = sift_store_snapshot();
	if (!sn || sn->xcnt || sn->subxcnt || sn->snapshot_type != SNAPSHOT_MVCC)
		return false;
	*xmin = sn->xmin;
	*xmax = sn->xmax;
	*cid = sn->curcid;
	return true;
}
extern uint64 sift_store_att_bloom(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, const SiftPartDesc *part, uint64 version, uint64 bloom);
uint64 sift_store_att_bloom(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, const SiftPartDesc *part, uint64 version, uint64 bloom)
{
	SiftTblVis vis = {.snap = SnapshotAny};
	return sift_col_delta_part_att_bloom(rel, entry, tail, part, &vis, version, bloom);
}
extern bool sift_store_mvcc(Snapshot snap);
bool sift_store_mvcc(Snapshot snap) { return snap->snapshot_type == SNAPSHOT_MVCC; }
extern bool sift_store_quals(List *quals, CQualInfo *dst, int cap, int *count);
bool sift_store_quals(List *quals, CQualInfo *dst, int cap, int *count)
{
	int n = 0;
	bool valid = true;
	foreach_ptr(Expr, clause, (List *) quals)
	{
		List *vars = pull_var_clause((Node *) clause, 0);
		int attno = 0;
		if (vars == NIL || n >= cap)
		{
			valid = false;
			break;
		}
		foreach_node(Var, v, vars)
			if (attno == 0)
				attno = v->varattno;
			else if (attno != v->varattno)
				valid = false;
		if (!valid)
			break;
		dst[n++] = (CQualInfo) {.attno = (int16) attno, .is_nulltest = IsA(clause, NullTest), .argisrow = IsA(clause, NullTest) && ((const NullTest *) clause)->argisrow, .vartype = (uint32) linitial_node(Var, vars)->vartype};
	}
	*count = n;
	return valid;
}
extern int sift_store_index_att(Relation rel, int att);
int sift_store_index_att(Relation rel, int att)
{
	if (!rel->rd_index) return att;
	for (int i = 0; i < rel->rd_index->indnatts; i++)
		if (rel->rd_index->indkey.values[i] == att) return i + 1;
	return -1;
}
extern double sift_store_visible(Relation rel);
double sift_store_visible(Relation rel)
{
	Relation hrel = relation_open(rel->rd_index->indrelid, AccessShareLock);
	double share = hrel->rd_rel->relpages > 0 ? Min(1.0, (double) hrel->rd_rel->relallvisible / hrel->rd_rel->relpages) : 0.0;
	relation_close(hrel, AccessShareLock);
	return share;
}
extern bool sift_store_scoped(Relation rel);
bool sift_store_scoped(Relation rel) { return sift_f2_scoped(rel) && (rel->rd_rel->relkind != RELKIND_INDEX || (sift_col_rel(rel)->track && !sift_col_rel(rel)->stale)); }
extern bool sift_store_windows(Relation rel, const SiftF2Store *s, const ScanKeyData *quals, int att, int nquals, uint64 leaf, int64 *los, int64 *his, uint64 *count);
bool sift_store_windows(Relation rel, const SiftF2Store *s, const ScanKeyData *quals, int att, int nquals, uint64 leaf, int64 *los, int64 *his, uint64 *count)
{
	ColKeys ck = {.defs = s->schema->cols, .ndefs = s->schema->ncols, .first = s->att_first, .idesc = RelationGetDescr(rel)};
	int nw = 0;
	bool valid = true;
	for (int i = 0; i < nquals; i++)
	{
		SiftColPred pred;
		bool use;
		int64 lo, hi;
		if (quals[i].sk_attno != att || (quals[i].sk_flags & SK_ROW_HEADER))
			continue;
		if (!sift_col_key_preds(&quals[i], 1, &ck, &pred) || !sift_f2_time_window_leaf((int) leaf, &pred, 1, &use, &lo, &hi))
		{
			valid = false;
			break;
		}
		if (use)
		{
			los[nw] = lo;
			his[nw++] = hi;
		}
	}
	*count = (uint64) nw;
	return valid;
}
extern bool sift_store_join_stats(Relation owner, int ord, double *pages, double *rows, int64 *via);
bool sift_store_join_stats(Relation owner, int ord, double *pages, double *rows, int64 *via)
{
	const SiftScopeSpec *spec = sift_scope_specs(owner)->s[ord];
	if (spec->joined != NULL)
	{
		Oid foid = owner->rd_index != NULL ? owner->rd_index->indrelid : RelationGetRelid(owner);
		const SiftScopeRel *hops[3] = {&spec->rel, spec->joined, spec->via};
		double vals[3] = {0.0, 0.0, 0.0};
		for (int h = 0; h < 3; h++)
		{
			Oid roid = sift_conn_relation_oid(foid, hops[h]->schema, hops[h]->name, NoLock, true);
			HeapTuple tup = OidIsValid(roid) ? SearchSysCache1(RELOID, ObjectIdGetDatum(roid)) : NULL;
			if (HeapTupleIsValid(tup))
			{
				vals[0] += Max((double) ((Form_pg_class) GETSTRUCT(tup))->relpages, 1.0);
				if (h > 0)
					vals[h] = Max((double) ((Form_pg_class) GETSTRUCT(tup))->reltuples, 0.0);
				ReleaseSysCache(tup);
			}
		}
		*pages = vals[0];
		*rows = vals[1];
		*via = (int64) vals[2];
	}
	return spec->joined != NULL;
}
extern void sift_store_count_scan(Relation rel);
void sift_store_count_scan(Relation rel) { pgstat_count_index_scan(rel); }
extern List *sift_store_append(List *list, void *item);
List *sift_store_append(List *list, void *item) { return lappend(list, item); }
extern void sift_store_sort(List *list);
void sift_store_sort(List *list) { list_sort(list, part_rank_cmp); }
extern int sift_store_items(List *list, void **dst);
int sift_store_items(List *list, void **dst)
{
	int k = 0;
	if (dst)
		foreach_ptr(void, el, list)
			dst[k++] = el;
	return list_length(list);
}
extern void *sift_store_wide(const SiftF2Store *st, Relation rel, const char *ref, MemoryContext cx, int attno, uint64 len, uint64 *size);
void *sift_store_wide(const SiftF2Store *st, Relation rel, const char *ref, MemoryContext cx, int attno, uint64 len, uint64 *size)
{
	Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), attno - 1);
	void *value = DatumGetPointer(st->host->read_wide_blob(rel, ref, len, att->atttypid, att->attlen, cx));
	*size = VARSIZE_ANY(value);
	return value;
}
extern void *sift_store_numeric(int64 value, int scale, uint64 *size);
void *sift_store_numeric(int64 value, int scale, uint64 *size)
{
	void *num = DatumGetPointer(sift_f2_num64_datum(value, scale));
	*size = VARSIZE_ANY(num);
	return num;
}
extern void *sift_store_numeric_exception(const char *data, uint64 len, MemoryContext cx);
void *sift_store_numeric_exception(const char *data, uint64 len, MemoryContext cx) { return DatumGetPointer(sift_f2_num64_exception_datum(data, len, cx)); }
extern void sift_cd_pg_rel_info(Relation rel, RelFileLocator *loc, bool *is_index, bool *unique, int *nkeys, int *natts, uint32 *hash, bool *recovery);
void sift_cd_pg_rel_info(Relation rel, RelFileLocator *loc, bool *is_index, bool *unique, int *nkeys, int *natts, uint32 *hash, bool *recovery)
{
	if (loc) *loc = rel->rd_locator;
	if (is_index) *is_index = rel->rd_rel->relkind == RELKIND_INDEX;
	if (unique) *unique = rel->rd_index && rel->rd_index->indisunique;
	if (nkeys) *nkeys = rel->rd_index ? IndexRelationGetNumberOfKeyAttributes(rel) : 0;
	if (natts) *natts = rel->rd_index ? IndexRelationGetNumberOfAttributes(rel) : 0;
	if (hash) *hash = sift_f2_rel_hash(rel);
	if (recovery) *recovery = RecoveryInProgress();
}
extern void sift_cd_pg_xid_status(TransactionId xid, bool *cur, bool *progress, bool *commit, TransactionId *top, int *open_max);
void sift_cd_pg_xid_status(TransactionId xid, bool *cur, bool *progress, bool *commit, TransactionId *top, int *open_max)
{
	bool current = TransactionIdIsCurrentTransactionId(xid);
	bool active = !current && TransactionIdIsInProgress(xid);
	if (cur) *cur = current;
	if (progress) *progress = active;
	if (commit) *commit = !current && !active && TransactionIdDidCommit(xid);
	if (top) *top = active ? SubTransGetTopmostTransaction(xid) : xid;
	if (open_max) *open_max = MaxBackends + max_prepared_xacts;
}
extern SiftStatus sift_cd_pg_restore_open_try(Relation index, SiftCdRestoreCtx **out, SiftErrBuf *err);
SiftStatus sift_cd_pg_restore_open_try(Relation index, SiftCdRestoreCtx **out, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SiftCdRestoreCtx *rc = palloc0(sizeof(*rc));
		rc->index = index;
		rc->f = sift_f2_rel(rc->index);
		rc->heap = table_open(rc->index->rd_index->indrelid, AccessShareLock);
		rc->info = BuildIndexInfo(rc->index);
		rc->estate = CreateExecutorState();
		rc->econtext = GetPerTupleExprContext(rc->estate);
		rc->slot = table_slot_create(rc->heap, NULL);
		rc->cells = palloc(sizeof(SiftCell) * Max(rc->f->ncols, 1));
		rc->econtext->ecxt_scantuple = rc->slot;
		*out = rc;
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_restore_step_try(SiftCdRestoreCtx *rc, SiftTxnStage *stage, uint64 new_tid, uint64 old_tid, bool has_old, SiftStageBy by, SiftErrBuf *err);
SiftStatus sift_cd_pg_restore_step_try(SiftCdRestoreCtx *rc, SiftTxnStage *stage, uint64 new_tid, uint64 old_tid, bool has_old, SiftStageBy by, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ItemPointerData new_ip, old_ip;
		Datum values[INDEX_MAX_KEYS];
		bool isnull[INDEX_MAX_KEYS];
		uint8 old_key[SIFT_BOUND_BYTES];
		sift_tbl_tid_unpack(&new_ip, new_tid);
		SIFT_INVARIANT(table_tuple_fetch_row_version(rc->heap, &new_ip, SnapshotAny, rc->slot), "the new version of a row the transaction updated is in the heap of \"%s\"", RelationGetRelationName(rc->index));
		FormIndexDatum(rc->info, rc->slot, rc->estate, values, isnull);
		sift_f2_stage_row(rc->index, values, isnull, &new_ip, by);
		if (has_old)
		{
			sift_tbl_tid_unpack(&old_ip, old_tid);
			sift_f2_key_of(sift_col_rel(rc->index), rc->f, rc->cells, &old_ip, values, isnull, old_key);
			sift_stage_delete(stage, old_key, old_tid, by);
		}
		ExecClearTuple(rc->slot);
		ResetExprContext(rc->econtext);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_restore_close_try(SiftCdRestoreCtx *rc, SiftErrBuf *err);
SiftStatus sift_cd_pg_restore_close_try(SiftCdRestoreCtx *rc, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		pfree(rc->cells);
		ExecDropSingleTupleTableSlot(rc->slot);
		FreeExecutorState(rc->estate);
		table_close(rc->heap, AccessShareLock);
		pfree(rc);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern void sift_cd_pg_col_info(Relation rel, const SiftColRel *input, int attno, void **shred, const SiftColSchema **schema, const SiftF2Rel **f, bool *json);
void sift_cd_pg_col_info(Relation rel, const SiftColRel *input, int attno, void **shred, const SiftColSchema **schema, const SiftF2Rel **f, bool *json)
{
	const SiftColRel *r = input ? input : (rel ? sift_col_rel(rel) : NULL);
	if (shred) *shred = r ? r->shred : NULL;
	if (schema) *schema = r ? r->schema : NULL;
	if (f) *f = rel ? sift_f2_rel(rel) : NULL;
	if (json) *json = r && r->json[attno];
}
extern void sift_cd_pg_scan_info(F2Scan *s, SiftCdScanInfo *out);
void sift_cd_pg_scan_info(F2Scan *s, SiftCdScanInfo *out) { *out = (SiftCdScanInfo) {.cd = s->cd, .cx = s->cx, .preds = s->preds, .npreds = s->npreds, .has_bound = s->bound != NULL, .bound_leaf = s->bound != NULL ? s->sink_leaves[s->bound_sink_leaf] : -1, .has_union_keys = s->union_keys != NULL}; }
extern void sift_cd_pg_scan_set_cd(F2Scan *s, SiftCdiScan *cd);
void sift_cd_pg_scan_set_cd(F2Scan *s, SiftCdiScan *cd) { s->cd = cd; }
extern void sift_cd_pg_stage_fields(SiftTxnStage *stage, bool set_cache, void *cache, void **cd, const void **host, uint64 *part_id);
void sift_cd_pg_stage_fields(SiftTxnStage *stage, bool set_cache, void *cache, void **cd, const void **host, uint64 *part_id)
{
	if (set_cache) stage->cd_cache = cache;
	if (cd) *cd = stage->cd_cache;
	if (host) *host = stage->host_stage;
	if (part_id) *part_id = stage->routing.entry.part_id;
}
extern SiftStatus sift_cd_pg_stage_peek_route(Relation rel, SiftTxnStage *stage, const uint8 *key, SiftErrBuf *err);
SiftStatus sift_cd_pg_stage_peek_route(Relation rel, SiftTxnStage *stage, const uint8 *key, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(void) sift_plan_cache_peek_route(rel, key, &stage->routing);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_upd_tuple_info(const SiftF2DiffEnv *env, HeapTuple oldt, HeapTuple newt, Relation *index, uint64 *tid, bool *all_keys, TransactionId *xid, CommandId *cmax, bool *sub, SiftErrBuf *err);
SiftStatus sift_cd_pg_upd_tuple_info(const SiftF2DiffEnv *env, HeapTuple oldt, HeapTuple newt, Relation *index, uint64 *tid, bool *all_keys, TransactionId *xid, CommandId *cmax, bool *sub, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*index = env->index;
		*tid = sift_f2_tid(&newt->t_self);
		*all_keys = IndexRelationGetNumberOfKeyAttributes(env->index) == IndexRelationGetNumberOfAttributes(env->index);
		*sub = GetCurrentTransactionNestLevel() > 1;
		*xid = GetCurrentTransactionId();
		*cmax = HeapTupleHeaderGetCmax(oldt->t_data);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern uint64 sift_cd_pg_top_xid(void);
uint64 sift_cd_pg_top_xid(void) { return U64FromFullTransactionId(GetTopFullTransactionIdIfAny()); }
extern SiftStatus sift_cd_pg_tmp_open(File *fd, SiftErrBuf *err);
SiftStatus sift_cd_pg_tmp_open(File *fd, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		PrepareTempTablespaces();
		*fd = OpenTemporaryFile(false);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_tmp_close(File *fd, SiftErrBuf *err);
SiftStatus sift_cd_pg_tmp_close(File *fd, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (*fd >= 0)
		{
			FileClose(*fd);
			*fd = -1;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_tmp_read(File fd, void *buf, int64 off, int64 *nread, SiftErrBuf *err);
SiftStatus sift_cd_pg_tmp_read(File fd, void *buf, int64 off, int64 *nread, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ssize_t r = FileRead(fd, buf, BLCKSZ, (off_t) off, WAIT_EVENT_BUFFILE_READ);
		if (r < 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not read validation remaps: %m")));
		*nread = (int64) r;
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_tmp_write(File fd, void *buf, int64 off, SiftErrBuf *err);
SiftStatus sift_cd_pg_tmp_write(File fd, void *buf, int64 off, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (FileWrite(fd, buf, BLCKSZ, (off_t) off, WAIT_EVENT_BUFFILE_WRITE) != BLCKSZ)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not write validation remaps: %m")));
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_l0_scan_try(Relation index, uint32 part_id, BlockNumber head, void (*page)(void *, BlockNumber, const char *), void (*after_page)(void *, BlockNumber), void *arg, SiftErrBuf *err);
SiftStatus sift_cd_pg_l0_scan_try(Relation index, uint32 part_id, BlockNumber head, void (*page)(void *, BlockNumber, const char *), void (*after_page)(void *, BlockNumber), void *arg, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SiftHrefIo io;
		SiftL0ScanVisitor v = {.page = page, .after_page = after_page, .ctx = arg};
		sift_href_io_init(&io, index, part_id);
		sift_l0_scan(&io.io, head, &v, true);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern void sift_cd_pg_validate_consts(uint64 *tuples, int *worker, Size *kb);
void sift_cd_pg_validate_consts(uint64 *tuples, int *worker, Size *kb)
{
	*tuples = (uint64) MaxHeapTuplesPerPage;
	*worker = ParallelWorkerNumber;
	*kb = (uint64) sift_limit_or(validation_tid_kb, 32);
}
extern const SiftF2Rel *sift_cd_pg_diff_env_info(const SiftF2DiffEnv *env, Relation *index, const SiftF2KeyRange **range);
const SiftF2Rel *sift_cd_pg_diff_env_info(const SiftF2DiffEnv *env, Relation *index, const SiftF2KeyRange **range)
{
	*index = env->index;
	*range = env->range;
	return env->f;
}
extern const char *sift_cd_pg_rel_name(Relation rel);
const char *sift_cd_pg_rel_name(Relation rel) { return RelationGetRelationName(rel); }
extern SiftStatus sift_cd_pg_corrupt_try(Relation rel, const char *msg, uint64 part_id, bool has_part, SiftErrBuf *err);
SiftStatus sift_cd_pg_corrupt_try(Relation rel, const char *msg, uint64 part_id, bool has_part, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (has_part)
			SIFT_CORRUPT((Relation) rel, "%s (partition %llu).", (const char *) msg, (unsigned long long) part_id);
		else
			SIFT_CORRUPT((Relation) rel, "%s", (const char *) msg);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern void sift_cd_pg_locate_gate(void);
void sift_cd_pg_locate_gate(void) { SIFT_F2_GATE(SIFT_F2_GATE_CD_LOCATE); }
extern void sift_cd_pg_moved_gate(void);
void sift_cd_pg_moved_gate(void) { SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_MOVED); }


#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_delta_remap_builds);
Datum sift_test_col_delta_remap_builds(PG_FUNCTION_ARGS)
{
	int64 m = 0, b = 0;
	Datum d[2];
	sift_rs_cd_remap_builds_take(&m, &b);
	d[0] = Int64GetDatum(m);
	d[1] = Int64GetDatum(b);
	PG_RETURN_ARRAYTYPE_P(construct_array_builtin(d, 2, INT8OID));
}
#endif

static void tbm_flush(F2TbmSink *k)
{
	tbm_add_tuples(k->tbm, k->exact, k->ne, false);
	tbm_add_tuples(k->tbm, k->maybe, k->nm, true);
	k->ne = k->nm = 0;
}

void sift_scan_pg_info(F2Scan *s, SiftScanPgInfo *out)
{
	uint32 f = ((s->sink != NULL) << 0) | ((s->part_sink != NULL) << 1) | ((s->part_dict_sink != NULL) << 2) | ((s->zone_sink != NULL) << 3) | ((s->gran_sink != NULL) << 4) | ((s->tbm != NULL) << 5) | ((s->stream != NULL) << 6) | ((s->sort != NULL) << 7) | ((s->pinwin != NULL) << 8) | ((s->row_mask != NULL) << 9) | ((s->cd != NULL) << 10) | ((s->sink_maybe) << 11) | ((s->sink_deferred) << 12) | ((s->heap_decide) << 13) | ((s->tids_unneeded) << 14) | ((s->recheck_all) << 15) | ((s->survey) << 16) | ((s->possible) << 17) | ((s->compiled) << 18) | ((s->tid_range) << 19) | (sift_f2_scan_whole_parts(s) << 20) | ((s->keys.n_in_vals > 0 || s->keys.n > 1 || s->keys.hull.has_lo || s->keys.hull.has_hi) << 21) | ((s->bound != NULL && s->bound->active) << 22) | ((s->lf.af.granules_seen > 0) << 23) | (sift_f2_frontier_ready(s) << 24);
	*out = (SiftScanPgInfo) {
		.p = {s->cx, s->part_cx, s->caller_cx, (void *) s->preds, s->psets, s->cf, s->cf_ok, (void *) s->ret_leaf, (void *) s->sink_leaves, (void *) s->sink_dict, (void *) s->skip_gens, (void *) s->part, (void *) s->pinned_plan, (void *) s->router, (void *) s->bridge, (void *) s->cands, (void *) s->bound, (void *) s->preloaded, (void *) s->zones, (void *) s->dyn_preds, s->grans, s->bscores, s->bridge_seen, s->bridge_skipped, (void *) (s->keys.hull.has_lo ? s->keys.hull.lo : NULL), (void *) (s->keys.hull.has_hi ? s->keys.hull.hi : NULL), &s->keys, &s->time, &s->keyplan, &s->lf.af, (void *) s->gran_sink, s->gran_arg},
		.n = {s->npreds, s->nret, s->nsink_leaves, s->nskip_gens, s->nzones, s->ndyn_preds, s->bound_sink_leaf},
		.tid_lo = s->tid_lo, .tid_hi = s->tid_hi, .rowwin_hi = s->rowwin.hi, .rowwin_fwd = s->rowwin.fwd, .flags = f
	};
}

void sift_scan_pg_set(F2Scan *s, int field, uintptr_t val)
{
	if (field == 0)
		s->collected = val != 0;
	else if (field == 1)
		s->tids_unneeded = val != 0;
	else if (field == 2)
		s->part = (const SiftPartDesc *) val;
	else if (field == 3)
		s->cands = (const struct SiftPointCands *) val;
	else if (field == 4)
		s->caller_cx = (MemoryContext) val;
	else if (field == 5)
		s->pinned_plan = (const struct SiftPlanSnapshot *) val;
	else if (field == 6)
		s->part_cx = (MemoryContext) val;
	else if (field == 7)
		s->ntids += (int64) val;
	else if (field == 8)
		s->compiled = val != 0;
	else if (field == 9)
		s->last_manifest_ver = (uint64) val;
}

void sift_scan_pg_misc_cb(int op, SiftScanOp *a)
{
	F2Scan *s = (F2Scan *) a->p[1];
	if (op == 0)
		sift_cache_stats_pop((SiftScanCacheStats *) a->p[16]);
	else if (op == 2)
		a->p[16] = s->grans != NULL ? (void *) sift_cache_stats_push(&s->grans->cache) : NULL;
	else if (op == 4)
	{
		IndexScanDesc scan = (IndexScanDesc) a->p[16];
		a->p[0] = scan->indexRelation;
		a->p[3] = sift_f2_rel(scan->indexRelation);
		a->p[2] = sift_col_rel(scan->indexRelation)->schema;
		a->p[14] = scan->xs_snapshot != NULL ? scan->xs_snapshot : GetActiveSnapshot();
		a->b0 = RecoveryInProgress();
		if (s->pinned_plan == NULL && scan->xs_snapshot != NULL && IsMVCCSnapshot(scan->xs_snapshot))
		{
			s->last_snap = scan->xs_snapshot;
			s->last_curcid = scan->xs_snapshot->curcid;
			s->last_cmdid = GetCurrentCommandId(false);
			s->has_rescan_snap = true;
		}
	}
	else if (op == 6)
		a->b0 = sift_f2_bridge_needs_tix(a->p[13] != NULL, s->bridge, s->tid_range);
	else if (op == 10)
		a->p[16] = s->row_mask != NULL ? (void *) s->row_mask->rows(s->row_mask->arg, s->part->part_gen, a->g) : NULL;
	else if (op == 13)
		a->k = ((PartPreds *) a->p[9])->daymask != NULL ? ((PartPreds *) a->p[9])->daymask->col : -1;
	else if (op == 14)
		f2_note_dirty_granule(s, (uint32) a->u0);
	else if (op == 15)
		s->survey_granules += a->u0;
}

SiftStatus sift_scan_pg_op_try(int op, SiftScanOp *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		F2Scan *s = (F2Scan *) a->p[1];
		if (op == 1)
		{
			if (s->tbm != NULL)
			{
				F2TbmSink *k = s->tbm;
				sift_f2_tid_set(a->b0 ? &k->maybe[k->nm++] : &k->exact[k->ne++], a->u0);
				if (k->ne == F2_TID_BATCH || k->nm == F2_TID_BATCH)
					tbm_flush(k);
			}
			else
				sift_f2_scan_sort_put(s, (const SiftColSchema *) a->p[2], a->u0, a->b0, (const ColView *) a->p[16], a->k);
		}
		else if (op == 3)
		{
			MemoryContext old = MemoryContextSwitchTo(s->cx);
			SiftConjunctInit *init = palloc(Max(s->npreds, 1) * sizeof(*init));
			s->cf = MemoryContextAllocZero(s->cx, Max(s->npreds, 1) * sizeof(SiftCfiltPred));
			s->cf_ok = MemoryContextAllocZero(s->cx, Max(s->npreds, 1));
			s->psets = sift_f2_pred_sets_new(s->cx, s->npreds);
			for (int k = 0; k < s->npreds; k++)
			{
				const SiftColDef *d = &((const SiftColSchema *) a->p[2])->cols[s->preds[k].col];
				s->cf_ok[k] = sift_cfilt_compile(&s->cf[k], d, &s->preds[k]);
				init[k] = (SiftConjunctInit) {.col = s->preds[k].col};
				sift_colop_prior(s->preds[k].op, d->store == SIFT_COLS_STR ? 1.5 : 0.8, 0.5, &init[k].pass_prior, &init[k].cpu_ns_row);
			}
			sift_lf_init(&s->lf, &sift_f2_granule_filter_ops, NULL, init, s->npreds, false);
			pfree(init);
			s->compiled = true;
			MemoryContextSwitchTo(old);
		}
		else if (op == 9)
			sift_lazy_granule_load_framed((Relation) a->p[0], (SiftLazyGranule *) a->p[10], (const int *) a->p[16], a->n, (const uint16 *) a->p[17], a->k, s->grans ? &s->grans->sparse_decodes : NULL);
		else if (op == 16)
			a->b0 = sift_pin_win_take(s->pinwin, (Relation) a->p[0], s, (const SiftColSchema *) a->p[2], (SiftF2PartPin *) a->p[4], (PartPreds *) a->p[9], a->g, (bool *) a->p[16], (const SiftPendDelIndex *) a->p[13], (Snapshot) a->p[14]);
		else if (op == 36)
		{
			pgstat_count_index_scan(((IndexScanDesc) a->p[16])->indexRelation);
			sift_count_search((IndexScanDesc) a->p[16]);
		}
		else if (op == 38)
		{
			if (s->tbm != NULL)
				tbm_flush(s->tbm);
			else if (s->stream != NULL)
				sift_f2_stream_finish(s);
			else if (s->sort != NULL)
				tuplesort_performsort(s->sort);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
