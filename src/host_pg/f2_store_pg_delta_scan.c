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

static void pack_datum_raw(int kind, uint8 scale, int16 len, Datum d, MemoryContext row_cx, bool spill, SiftCell *c)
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
typedef struct CStorePgOp
{
	void *p0, *p1, *p2, *p3, *p4, *p5;
	uint64 u0, u1, u2;
	int64 i0, i1;
	double d0, d1;
	int n0, n1, n2;
	bool b0, b1, b2;
} CStorePgOp;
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

extern SiftStatus sift_store_pg_op(int op, CStorePgOp *a, SiftErrBuf *err);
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

static void store_pg_op_inner(int op, CStorePgOp *a)
{
	if (op == 0)
		a->p0 = a->n0 == 0 ? relation_open((Oid) a->u0, AccessShareLock) : a->n0 == 1 ? try_relation_open((Oid) a->u0, AccessShareLock) : a->n0 == 2 ? try_index_open((Oid) a->u0, AccessShareLock) : table_open(RelationRelationId, AccessShareLock);
	else if (op == 1)
	{
		if (a->n0 == 2)
			index_close((Relation) a->p0, NoLock);
		else if (a->n0 == 3)
			table_close((Relation) a->p0, AccessShareLock);
		else
			relation_close((Relation) a->p0, a->n0 == 0 ? NoLock : AccessShareLock);
	}
	else if (op == 2)
	{
		Relation rel = (Relation) a->p0;
		a->b0 = RecoveryInProgress();
		a->i0 = (int64) SharedInvalidMessageCounter;
		a->i1 = (int64) GetCurrentCommandId(false);
		a->p2 = ActiveSnapshotSet() ? GetActiveSnapshot() : NULL;
		if (rel != NULL)
		{
			a->u0 = RelationGetRelid(rel);
			a->u1 = (uint64) rel->rd_rel->relkind;
			a->u2 = (uint64) rel->rd_rel->relpages;
			a->b1 = RelationUsesLocalBuffers(rel);
			a->b2 = rel->rd_index != NULL;
			a->n0 = RelationGetDescr(rel)->natts;
			a->n1 = (int) rel->rd_pkindex;
			a->n2 = (int) rel->rd_replidindex;
			if (a->p1 != NULL)
				memcpy(a->p1, &rel->rd_locator, sizeof(RelFileLocator));
		}
	}
	else if (op == 3)
	{
		TupleDesc desc = RelationGetDescr((Relation) a->p0);
		for (int i = 0; i < desc->natts; i++)
		{
			Form_pg_attribute att = TupleDescAttr(desc, i);
			((CStoreAttField *) a->p1)[i] = (CStoreAttField) {.atttypid = (uint32) att->atttypid, .atttypmod = att->atttypmod, .attcollation = (uint32) att->attcollation, .attisdropped = att->attisdropped, .attgenerated = (uint8) att->attgenerated, .name = NameStr(att->attname)};
		}
		a->n0 = desc->natts;
	}
	else if (op == 4)
	{
		List *idxs = RelationGetIndexList((Relation) a->p0);
		uint32 *oids = palloc_array(uint32, Max(list_length(idxs), 1));
		int k = 0;
		foreach_oid(oid, idxs)
			oids[k++] = (uint32) oid;
		list_free(idxs);
		a->p1 = oids;
		a->n0 = k;
	}
	else if (op == 5)
	{
		Relation rel = (Relation) a->p0;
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
		a->p1 = s;
	}
	else if (op == 6)
	{
		if (a->n0 == 9)
		{
			Relation cr = table_open(RelationRelationId, AccessShareLock);
			HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) a->u0));
			if (HeapTupleIsValid(tup))
			{
				CacheInvalidateHeapTuple(cr, tup, NULL);
				ReleaseSysCache(tup);
			}
			table_close(cr, AccessShareLock);
		}
		else if (a->n0 == 10)
		{
			sift_f2_invalidator_register(sift_rs_store_invalidate);
			sift_syscache_register(ATTNUM, sift_rs_store_att_bump, (Datum) 0);
			sift_syscache_register(INDEXRELID, sift_rs_store_idx_bump, (Datum) 0);
			sift_cache_register(&store_cache_kind);
		}
	}
	else if (op == 7 && a->n0 == 4)
		a->p1 = MemoryContextAllocHuge(a->p0 != NULL ? (MemoryContext) a->p0 : CurrentMemoryContext, (Size) a->u0);
	else if (op == 8)
	{
		if (a->n0 == 0)
			pack_datum_raw(a->n1, (uint8) a->n2, (int16) a->i0, (Datum) a->u0, (MemoryContext) a->p0, a->b0, (SiftCell *) a->p1);
		else if (a->n0 == 1)
		{
			Form_pg_attribute att = a->p1 != NULL ? (Form_pg_attribute) a->p1 : TupleDescAttr(RelationGetDescr((Relation) a->p0), a->n1);
			CStoreAttrPackInfo *pi = (CStoreAttrPackInfo *) a->p2;
			*pi = (CStoreAttrPackInfo) {.atttypid = (uint32) att->atttypid, .attlen = att->attlen, .attbyval = att->attbyval, .is_bare_bytes = sift_f2_attr_bare_bytes(att)};
			pi->is_num64 = sift_f2_attr_num64(att, &pi->scale);
		}
		else if (a->n0 == 2)
		{
			void **args = (void **) a->p2;
			sift_f2_row((Relation) a->p0, ((SiftColRel *) ((SiftF2Store *) a->p1)->host_data)->f2, (MemoryContext) args[0], (const ItemPointerData *) args[1], (const Datum *) args[2], (const bool *) args[3], (SiftCell *) args[4], (SiftCell **) args[5], (uint8 *) args[6]);
		}
		else if (a->n0 == 3)
		{
			const SiftF2Store *st = (const SiftF2Store *) a->p0;
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) a->p1);
			SiftColRow row = {.ncols = st->ncols, .val = palloc0(st->ncols * sizeof(SiftColValue)), .elem = palloc0(st->ncols * sizeof(SiftColValue *))};
			SiftCell *cells = (SiftCell *) a->p4, **elem = (SiftCell **) a->p5;
			sift_col_shred_row(st->paths, (const Datum *) a->p2, (const bool *) a->p3, &row, st->path_first, (MemoryContext) a->p1);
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
	}
	else if (op == 11)
	{
		int *dst = (int *) a->p1, cnt = 0;
		for (int m = bms_next_member((const Bitmapset *) a->p0, -1); m >= 0; m = bms_next_member((const Bitmapset *) a->p0, m))
			if (m >= a->n0)
				a->b0 = true;
			else if (dst != NULL)
				dst[cnt++] = m;
			else
				cnt++;
		a->n1 = cnt;
	}
	else if (op == 12)
	{
		int k = 0;
		a->n1 = list_length((const List *) a->p0);
		if (a->p1 != NULL)
			foreach_node(String, s, (const List *) a->p0)
				if (k < a->n0)
					((const char **) a->p1)[k++] = strVal(s);
	}
	else if (op == 13)
	{
		if (a->n0 == 6)
		{
			Snapshot sn = ActiveSnapshotSet() ? GetActiveSnapshot() : NULL;
			if (sn != NULL && sn->xcnt == 0 && sn->subxcnt == 0 && sn->snapshot_type == SNAPSHOT_MVCC)
			{
				a->b0 = true;
				a->u0 = sn->xmin;
				a->u1 = sn->xmax;
				a->u2 = sn->curcid;
			}
		}
		else if (a->n0 == 7)
		{
			SiftTblVis vis = {.snap = SnapshotAny};
			a->u2 = sift_col_delta_part_att_bloom((Relation) a->p0, (const SiftPartitionEntry *) a->p1, (const SiftPartTailView *) a->p2, (const SiftPartDesc *) a->p3, &vis, a->u0, a->u1);
		}
		else if (a->n0 == 8)
			a->b0 = ((Snapshot) a->p0)->snapshot_type == SNAPSHOT_MVCC;
	}
	else if (op == 20 && a->n0 == 1)
	{
		int n = 0;
		a->b0 = true;
		foreach_ptr(Expr, clause, (List *) a->p0)
		{
			List *vars = pull_var_clause((Node *) clause, 0);
			int attno = 0;
			if (vars == NIL || n >= a->n1)
			{
				a->b0 = false;
				break;
			}
			foreach_node(Var, v, vars)
				if (attno == 0)
					attno = v->varattno;
				else if (attno != v->varattno)
					a->b0 = false;
			if (!a->b0)
				break;
			((CQualInfo *) a->p1)[n++] = (CQualInfo) {.attno = (int16) attno, .is_nulltest = IsA(clause, NullTest), .argisrow = IsA(clause, NullTest) && ((const NullTest *) clause)->argisrow, .vartype = (uint32) linitial_node(Var, vars)->vartype};
		}
		a->n2 = n;
	}
	else if (op == 20 && a->n0 == 3)
	{
		Relation rel = (Relation) a->p0;
		a->n2 = rel->rd_index != NULL ? -1 : a->n1;
		if (rel->rd_index != NULL)
			for (int i = 0; i < rel->rd_index->indnatts; i++)
				if (rel->rd_index->indkey.values[i] == a->n1)
				{
					a->n2 = i + 1;
					break;
				}
	}
	else if (op == 21)
	{
		if (a->n0 == 6)
		{
			Relation hrel = relation_open(((Relation) a->p0)->rd_index->indrelid, AccessShareLock);
			a->d0 = hrel->rd_rel->relpages > 0 ? Min(1.0, (double) hrel->rd_rel->relallvisible / hrel->rd_rel->relpages) : 0.0;
			relation_close(hrel, AccessShareLock);
		}
		else if (a->n0 == 11)
			a->u0 = (uint64) RelationGetNumberOfBlocks((Relation) a->p0);
		else if (a->n0 == 15)
			a->u0 = (uint64) ((Relation) a->p0)->rd_index->indrelid;
	}
	else if (op == 22)
	{
		if (a->n0 == 0)
			a->b0 = sift_f2_scoped((Relation) a->p0) && (((Relation) a->p0)->rd_rel->relkind != RELKIND_INDEX || (sift_col_rel((Relation) a->p0)->track && !sift_col_rel((Relation) a->p0)->stale));
		else if (a->n0 == 3)
		{
			const SiftF2Store *s = (const SiftF2Store *) a->p1;
			ColKeys ck = {.defs = s->schema->cols, .ndefs = s->schema->ncols, .first = s->att_first, .idesc = RelationGetDescr((Relation) a->p0)};
			const ScanKeyData *quals = (const ScanKeyData *) a->p2;
			int nw = 0;
			a->b0 = true;
			for (int i = 0; i < a->n2; i++)
			{
				SiftColPred pred;
				bool use;
				int64 lo, hi;
				if (quals[i].sk_attno != a->n1 || (quals[i].sk_flags & SK_ROW_HEADER))
					continue;
				if (!sift_col_key_preds(&quals[i], 1, &ck, &pred) || !sift_f2_time_window_leaf((int) a->u0, &pred, 1, &use, &lo, &hi))
				{
					a->b0 = false;
					break;
				}
				if (use)
				{
					((int64 *) a->p3)[nw] = lo;
					((int64 *) a->p4)[nw++] = hi;
				}
			}
			a->u1 = (uint64) nw;
		}
		else if (a->n0 == 19)
		{
			Relation owner = (Relation) a->p0;
			const SiftScopeSpec *spec = sift_scope_specs(owner)->s[a->n1];
			a->b0 = spec->joined != NULL;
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
				a->d0 = vals[0];
				a->d1 = vals[1];
				a->i0 = (int64) vals[2];
			}
		}
	}
	else if (op == 30 && a->n0 == 6)
		pgstat_count_index_scan((Relation) a->p0);
	else if (op == 31)
	{
		if (a->n0 == 19)
			a->p0 = lappend((List *) a->p0, a->p1);
		else if (a->n0 == 21)
			list_sort((List *) a->p0, part_rank_cmp);
		else if (a->n0 == 30)
		{
			int k = 0;
			a->n1 = list_length((List *) a->p0);
			if (a->p1 != NULL)
				foreach_ptr(void, el, (List *) a->p0)
					((void **) a->p1)[k++] = el;
		}
	}
	else if (op == 32 && a->n0 == 31)
	{
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr((Relation) a->p1), a->n1 - 1);
		a->p4 = DatumGetPointer(((const SiftF2Store *) a->p0)->host->read_wide_blob((Relation) a->p1, (const char *) a->p2, (uint32) a->u0, att->atttypid, att->attlen, (MemoryContext) a->p3));
		a->u1 = VARSIZE_ANY(a->p4);
	}
	else if (op == 32 && a->n0 == 32)
	{
		a->p2 = DatumGetPointer(a->b0 ? sift_f2_num64_exception_datum((const char *) a->p0, (uint32) a->u0, (MemoryContext) a->p1) : sift_f2_num64_datum(a->i0, (uint8) a->n1));
		a->u1 = a->b0 ? a->u0 : VARSIZE_ANY(a->p2);
	}
	else if (op == 41)
	{
		Relation rel = (Relation) a->p0;
		if (a->p1 != NULL)
			*(RelFileLocator *) a->p1 = rel->rd_locator;
		a->p2 = (void *) RelationGetRelationName(rel);
		a->b0 = rel->rd_rel->relkind == RELKIND_INDEX;
		a->b1 = rel->rd_index != NULL && rel->rd_index->indisunique;
		a->b2 = RecoveryInProgress();
		a->n0 = rel->rd_index != NULL ? IndexRelationGetNumberOfKeyAttributes(rel) : 0;
		a->n1 = rel->rd_index != NULL ? IndexRelationGetNumberOfAttributes(rel) : 0;
		a->u0 = sift_f2_rel_hash(rel);
	}
	else if (op == 42)
	{
		uint32 xid = (uint32) a->u0;
		a->b0 = TransactionIdIsCurrentTransactionId(xid);
		a->b1 = !a->b0 && TransactionIdIsInProgress(xid);
		a->b2 = !a->b0 && !a->b1 && TransactionIdDidCommit(xid);
		a->u1 = a->b1 ? SubTransGetTopmostTransaction(xid) : xid;
		a->n0 = MaxBackends + max_prepared_xacts;
	}
	else if (op == 44)
	{
		SiftCdRestoreCtx *rc = palloc0(sizeof(*rc));
		rc->index = (Relation) a->p0;
		rc->f = sift_f2_rel(rc->index);
		rc->heap = table_open(rc->index->rd_index->indrelid, AccessShareLock);
		rc->info = BuildIndexInfo(rc->index);
		rc->estate = CreateExecutorState();
		rc->econtext = GetPerTupleExprContext(rc->estate);
		rc->slot = table_slot_create(rc->heap, NULL);
		rc->cells = palloc(sizeof(SiftCell) * Max(rc->f->ncols, 1));
		rc->econtext->ecxt_scantuple = rc->slot;
		a->p1 = rc;
	}
	else if (op == 45)
	{
		SiftCdRestoreCtx *rc = (SiftCdRestoreCtx *) a->p0;
		ItemPointerData new_ip, old_ip;
		Datum values[INDEX_MAX_KEYS];
		bool isnull[INDEX_MAX_KEYS];
		uint8 old_key[SIFT_BOUND_BYTES];
		SiftStageBy by = *(const SiftStageBy *) a->p2;
		sift_tbl_tid_unpack(&new_ip, a->u0);
		SIFT_INVARIANT(table_tuple_fetch_row_version(rc->heap, &new_ip, SnapshotAny, rc->slot), "the new version of a row the transaction updated is in the heap of \"%s\"", RelationGetRelationName(rc->index));
		FormIndexDatum(rc->info, rc->slot, rc->estate, values, isnull);
		sift_f2_stage_row(rc->index, values, isnull, &new_ip, by);
		if (a->b0)
		{
			sift_tbl_tid_unpack(&old_ip, a->u1);
			sift_f2_key_of(sift_col_rel(rc->index), rc->f, rc->cells, &old_ip, values, isnull, old_key);
			sift_stage_delete((SiftTxnStage *) a->p1, old_key, a->u1, by);
		}
		ExecClearTuple(rc->slot);
		ResetExprContext(rc->econtext);
	}
	else if (op == 46)
	{
		SiftCdRestoreCtx *rc = (SiftCdRestoreCtx *) a->p0;
		pfree(rc->cells);
		ExecDropSingleTupleTableSlot(rc->slot);
		FreeExecutorState(rc->estate);
		table_close(rc->heap, AccessShareLock);
		pfree(rc);
	}
	else if (op == 48)
	{
		const SiftColRel *r = a->p1 != NULL ? (const SiftColRel *) a->p1 : (a->p0 != NULL ? sift_col_rel((Relation) a->p0) : NULL);
		if (r != NULL)
		{
			a->p2 = r->shred;
			a->p3 = (void *) r->schema;
			a->b0 = r->json[a->n0];
		}
		if (a->p0 != NULL)
			a->p4 = (void *) sift_f2_rel((Relation) a->p0);
	}
	else if (op == 49)
	{
		F2Scan *s = (F2Scan *) a->p0;
		*(SiftCdScanInfo *) a->p1 = (SiftCdScanInfo) {.cd = s->cd, .cx = s->cx, .preds = s->preds, .npreds = s->npreds, .has_bound = s->bound != NULL, .bound_leaf = s->bound != NULL ? s->sink_leaves[s->bound_sink_leaf] : -1, .has_union_keys = s->union_keys != NULL};
	}
	else if (op == 50)
		((F2Scan *) a->p0)->cd = (SiftCdiScan *) a->p1;
	else if (op == 51)
	{
		SiftTxnStage *st_arg = (SiftTxnStage *) a->p0;
		if (a->b0)
			st_arg->cd_cache = a->p1;
		a->p2 = st_arg->cd_cache;
		a->p3 = (void *) st_arg->host_stage;
		a->u0 = st_arg->routing.entry.part_id;
	}
	else if (op == 52)
		(void) sift_plan_cache_peek_route((Relation) a->p0, (const uint8 *) a->p2, &((SiftTxnStage *) a->p1)->routing);
	else if (op == 53)
	{
		const SiftF2DiffEnv *env = (const SiftF2DiffEnv *) a->p0;
		a->p3 = env->index;
		a->u0 = sift_f2_tid(&((HeapTuple) a->p2)->t_self);
		a->b0 = IndexRelationGetNumberOfKeyAttributes(env->index) == IndexRelationGetNumberOfAttributes(env->index);
		a->b1 = GetCurrentTransactionNestLevel() > 1;
		a->u1 = (uint64) GetCurrentTransactionId() | ((uint64) HeapTupleHeaderGetCmax(((HeapTuple) a->p1)->t_data) << 32);
	}
	else if (op == 54)
		a->u0 = U64FromFullTransactionId(GetTopFullTransactionIdIfAny());
	else if (op == 55)
	{
		int *fd = (int *) a->p0;
		if (a->n0 == 0)
		{
			PrepareTempTablespaces();
			*fd = (int) OpenTemporaryFile(false);
		}
		else if (a->n0 == 1)
		{
			ssize_t r = FileRead((File) *fd, a->p1, BLCKSZ, (off_t) a->i0, WAIT_EVENT_BUFFILE_READ);
			if (r < 0)
				ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not read validation remaps: %m")));
			a->i0 = (int64) r;
		}
		else if (a->n0 == 2 && FileWrite((File) *fd, a->p1, BLCKSZ, (off_t) a->i0, WAIT_EVENT_BUFFILE_WRITE) != BLCKSZ)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not write validation remaps: %m")));
		else if (a->n0 > 2 && *fd >= 0)
		{
			FileClose((File) *fd);
			*fd = -1;
		}
	}
	else if (op == 56)
	{
		SiftHrefIo io;
		SiftL0ScanVisitor v = {.page = (void (*) (void *, BlockNumber, const char *)) a->p1, .after_page = (void (*) (void *, BlockNumber)) a->p2, .ctx = a->p3};
		sift_href_io_init(&io, (Relation) a->p0, (uint32) a->u0);
		sift_l0_scan(&io.io, (BlockNumber) a->u1, &v, true);
	}
	else if (op == 57)
	{
		a->u0 = (uint64) MaxHeapTuplesPerPage;
		a->n0 = ParallelWorkerNumber;
		a->u1 = (uint64) sift_limit_or(validation_tid_kb, 32);
	}
	else if (op == 58)
	{
		a->p1 = ((const SiftF2DiffEnv *) a->p0)->index;
		a->p2 = (void *) ((const SiftF2DiffEnv *) a->p0)->range;
		a->p3 = (void *) ((const SiftF2DiffEnv *) a->p0)->f;
	}
	else if (op == 59)
	{
		if (a->n0 == 1)
			SIFT_F2_GATE(SIFT_F2_GATE_CD_LOCATE);
		else if (a->n0 == 2)
			SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_MOVED);
	}
	else if (op == 60)
	{
		if (a->b0)
			SIFT_CORRUPT((Relation) a->p0, "%s (partition %llu).", (const char *) a->p1, (unsigned long long) a->u0);
		else
			SIFT_CORRUPT((Relation) a->p0, "%s", (const char *) a->p1);
	}
}

SiftStatus sift_store_pg_op(int op, CStorePgOp *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		store_pg_op_inner(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}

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
