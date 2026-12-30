#include "postgres/pg_storage.h"
#include "postgres/pg_exec_group.h"
#include "postgres/callbacks/buf.h"

static inline bool sift_col_delta_part_touches(const SiftColDeltaPartMap *map, uint64 query_attnum_bloom) { return map != NULL && (map->dirty_attnum_bloom & query_attnum_bloom) != 0; }
static inline bool sift_xid_snapshot_sees(Snapshot snap, TransactionId xid, CommandId cid, bool insert) {
	if (snap->snapshot_type == SNAPSHOT_MVCC)
		return sift_xid_mvcc_visible(sift_xid_mvcc_status(xid, snap, true), cid, snap);
	return sift_xid_nonmvcc_sees(snap, xid, insert);
}
static inline bool sift_xid_visible_cached(SiftXidCache *c, TransactionId xid, CommandId cid, bool insert) {
	if (c->is_mvcc)
		return sift_xid_mvcc_visible(sift_xid_cache_status(c, xid), cid, c->snap);
	return sift_xid_nonmvcc_sees(c->snap, xid, insert);
}

typedef struct SiftProjOptions {
	SiftDerivedOptions common;
	int			include;
} SiftProjOptions;
typedef struct StAnchorKey {
	uint64		part_id, gen;
	RelFileLocator loc;
	BlockNumber blk;
} StAnchorKey;
typedef struct StAnchorMemo {
	StAnchorKey key;
	SiftCacheLruNode node;
	SiftColDeltaAnchor anchor;
} StAnchorMemo;
typedef struct StL0Adapter {
	SiftL0GcApplyFn fn;
	void	   *ctx;
} StL0Adapter;
typedef void (*R3DsmInitFn) (void *);

extern void sift_pg_f2_stor_fast1_pg(StorageMetadata *r);
extern void sift_pg_f2_stor_fast_vis(StorageMetadata *r);
extern void sift_pg_f2_stor_fast_resown(StorageMetadata *r);
extern void sift_pg_f2_stor_fast_gpu(StorageMetadata *r);
extern void sift_pg_f2_stor_fast1_sift(StorageMetadata *r);
extern void sift_pg_f2_stor_fast2_wide(StoreLayout *r);
extern void sift_pg_f2_stor_fast2(StoreLayout *r);
extern SiftStatus sift_pg_f2_stor_op_mcxt(StorageAccess *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op1(StorageAccess *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op2(StorageAccess *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op6(ColumnProjection *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op7(ColumnProjection *r, SiftErrBuf *err);

/* ---- Callbacks, ResourceOwner descs, statics, and SQL entrypoints ---- */
static void st_pin_hold_gone(Datum res) { sift_r3_pin_hold_gone_cb(DatumGetPointer(res)); }
static void st_gbuf_hold_gone(Datum res) { sift_r3_gbuf_hold_gone_cb(DatumGetPointer(res)); }
static const ResourceOwnerDesc st_pin_hold_desc = {.name = "sift f2 part pin reference", .release_phase = RESOURCE_RELEASE_AFTER_LOCKS, .release_priority = RELEASE_PRIO_FIRST, .ReleaseResource = st_pin_hold_gone};
static const ResourceOwnerDesc st_gbuf_hold_desc = {.name = "sift f2 granule reference", .release_phase = RESOURCE_RELEASE_AFTER_LOCKS, .release_priority = RELEASE_PRIO_FIRST, .ReleaseResource = st_gbuf_hold_gone};
static MemoryContext st_pins_cx = NULL;
static const SiftCacheKind st_pin_kind = {"f2_part_pins", sift_r3_pin_cache_oldest, sift_r3_pin_cache_evict_one, sift_r3_pin_cache_evict_all};
static bool st_gbuf_xact_hooked;
static void (*st_pref_xact_fn) (void);
static void (*st_pref_subxact_fn) (void);
static SiftCacheLru st_anchors;
static const SiftCacheKind st_anchor_kind = SIFT_CACHE_LRU_KIND("manifest_anchor", &st_anchors);
static SiftCacheLru st_anchors = SIFT_CACHE_LRU("sift cache manifest anchors", StAnchorKey, StAnchorMemo, node, NULL, &st_anchor_kind);
#if PG_VERSION_NUM >= 190000
static R3DsmInitFn st_dsm_init_cb;
static void
st_dsm_init_shim(SIFT_DSM_INIT_ARGS) {
	(void) arg;
	st_dsm_init_cb(ptr);
}
#endif

extern void f2_gbuf_register_invalidation(void);
void f2_gbuf_register_invalidation(void) { sift_f2_invalidator_register(sift_r3_pin_cache_invalidate); }
static void st_gbuf_xact_cb(XactEvent ev, void *arg pg_attribute_unused()) { if (sift_xact_is_end(ev)) sift_r3_gbuf_on_xact_end(); }
static void
st_gbuf_subxact_cb(SubXactEvent ev, SubTransactionId ms, SubTransactionId ps, void *arg pg_attribute_unused())
{
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_r3_gbuf_on_subxact(ev == SUBXACT_EVENT_COMMIT_SUB, ms, ps);
}
static void st_pref_xact_cb(XactEvent ev, void *arg pg_attribute_unused()) { if (sift_xact_is_end(ev) && st_pref_xact_fn) st_pref_xact_fn(); }
static void
st_pref_subxact_cb(SubXactEvent ev, SubTransactionId m pg_attribute_unused(),
				   SubTransactionId p pg_attribute_unused(), void *arg pg_attribute_unused())
{
	if (ev == SUBXACT_EVENT_ABORT_SUB && st_pref_subxact_fn)
		st_pref_subxact_fn();
}
static void st_copy_page_img(char *img, int p pg_attribute_unused(), const BlockNumber *b pg_attribute_unused(), int n pg_attribute_unused(), void *arg) { memcpy(img, arg, BLCKSZ); }
static bool
st_same_shard(const SiftCombHdr *a, const SiftCombHdr *b)
{
	return ((const SiftL0GcSlot *) a)->h.part_id == ((const SiftL0GcSlot *) b)->h.part_id &&
		   ((const SiftL0GcSlot *) a)->h.shard_id == ((const SiftL0GcSlot *) b)->h.shard_id &&
		   RelFileLocatorEquals(((const SiftL0GcSlot *) a)->h.locator, ((const SiftL0GcSlot *) b)->h.locator);
}
static void st_apply_batch(void *ctx, SiftCombHdr *const *slots, uint32 n) { ((StL0Adapter *) ctx)->fn(((StL0Adapter *) ctx)->ctx, (SiftL0GcSlot *const *) slots, n); }
static const SiftCombOps st_l0_ops = {.same_group = st_same_shard, .apply = st_apply_batch, .max_batch = SIFT_L0_GC_MAX_BATCH};

extern bool sift_f2d_arena_try_call(SiftArena *a, SiftErr *err, void (*cb) (void *), void *arg);
extern void sift_f2d_view_fail_numeric_exc(void);
bool
sift_f2d_arena_try_call(SiftArena *a, SiftErr *err, void (*cb) (void *), void *arg) {
	SIFT_ARENA_TRY(a, err)
		cb(arg);
	SIFT_ARENA_END
}
void sift_f2d_view_fail_numeric_exc(void) { SIFT_INVARIANT(false, "a number a numeric leaf does not hold has its value as the payload of its exception"); }

PG_FUNCTION_INFO_V1(sift_approx_percentile);
PG_FUNCTION_INFO_V1(sift_approx_quantiles);
PG_FUNCTION_INFO_V1(sift_proj_handler);

#define sift_rs_approx_quantile_sql ((Datum (*)(FunctionCallInfo fcinfo, bool scalar)) sift_vtbl_f2_storage_host_pg[323])
Datum sift_approx_percentile(PG_FUNCTION_ARGS) { return sift_rs_approx_quantile_sql(fcinfo, true); }
Datum sift_approx_quantiles(PG_FUNCTION_ARGS) { return sift_rs_approx_quantile_sql(fcinfo, false); }

static const relopt_parse_elt st_proj_relopt_tab[] = {SIFT_DERIVED_RELOPTS(SiftProjOptions, common), {"include", RELOPT_TYPE_ENUM, offsetof(SiftProjOptions, include)}};
extern bytea *st_proj_options(Datum opts, bool validate);
bytea *
st_proj_options(Datum opts, bool validate) {
	static relopt_kind kind;
	static relopt_enum_elt_def inc[] = {{"auto", 0}, {"explicit", 1}, {"all", 2}, {NULL, 0}};
	if (kind == 0) {
		kind = sift_derived_register_options();
		add_enum_reloption(kind, "include", "Columns to store besides the keys", inc, 0, NULL, ShareUpdateExclusiveLock);
	}
	return sift_derived_parse_options(opts, validate, kind, sizeof(SiftProjOptions), st_proj_relopt_tab, lengthof(st_proj_relopt_tab));
}
Datum
sift_proj_handler(PG_FUNCTION_ARGS) {
	PG_RETURN_POINTER(sift_derived_routine(&sift_proj_derived_ops));
}

#ifdef SIFT_TESTING
extern const void *sift_proj_test_reloptions(const relopt_parse_elt **tab, int *n);
#define sift_rs_vac_remap_stats_take ((void (*)(uint64 *checks_out, uint64 *dv_reads_out)) sift_vtbl_f2_storage_host_pg[350])
#define sift_r3_uniq_shm_test_active ((SiftStatus (*)(int64 *out, SiftErrBuf *err)) sift_vtbl_f2_storage_host_pg[318])
#define sift_r3_uniq_shm_test_sweep ((SiftStatus (*)(int stripe, SiftErrBuf *err)) sift_vtbl_f2_storage_host_pg[319])
#define sift_rs_test_uniq_shm_fill ((int32 (*)(int32 stripe, int32 n, uint32 xid)) sift_vtbl_f2_storage_host_pg_testing[13])
#define sift_rs_test_uniq_shm_reserve_one ((bool (*)(int32 stripe, uint32 xid)) sift_vtbl_f2_storage_host_pg_testing[14])
const void *
sift_proj_test_reloptions(const relopt_parse_elt **tab, int *n) {
	*tab = st_proj_relopt_tab;
	*n = lengthof(st_proj_relopt_tab);
	return st_proj_options((Datum) 0, false);
}
PG_FUNCTION_INFO_V1(sift_test_f2_vac_remap_stats);
PG_FUNCTION_INFO_V1(sift_test_uniq_shm_active);
PG_FUNCTION_INFO_V1(sift_test_uniq_shm_fill);
PG_FUNCTION_INFO_V1(sift_test_uniq_shm_reserve_one);
PG_FUNCTION_INFO_V1(sift_test_uniq_shm_sweep);
Datum sift_test_f2_vac_remap_stats(PG_FUNCTION_ARGS) {
	uint64		c = 0, r = 0;
	sift_rs_vac_remap_stats_take(&c, &r);
	PG_RETURN_ARRAYTYPE_P(construct_array_builtin((Datum[]) {Int64GetDatum((int64) c), Int64GetDatum((int64) r)}, 2, INT8OID));
}
Datum sift_test_uniq_shm_active(PG_FUNCTION_ARGS) {
	int64		n = 0;
	SIFT_RS_CALL(NULL, sift_r3_uniq_shm_test_active(&n, &_sift_eb));
	PG_RETURN_INT64(n);
}
Datum sift_test_uniq_shm_fill(PG_FUNCTION_ARGS) { PG_RETURN_INT32(sift_rs_test_uniq_shm_fill(PG_GETARG_INT32(0), PG_GETARG_INT32(1), (TransactionId) PG_GETARG_INT64(2))); }
Datum sift_test_uniq_shm_reserve_one(PG_FUNCTION_ARGS) { PG_RETURN_BOOL(sift_rs_test_uniq_shm_reserve_one(PG_GETARG_INT32(0), GetCurrentTransactionId())); }
Datum sift_test_uniq_shm_sweep(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_r3_uniq_shm_test_sweep(PG_GETARG_INT32(0), &_sift_eb));
	PG_RETURN_VOID();
}
#endif

/* ---- Infallible fast leaf dispatchers (split for --gc-sections isolation) ---- */
void
sift_pg_f2_stor_fast1_pg(StorageMetadata *r) {
	int32		k = r->kind;
	if (k == 0)
		*r = (StorageMetadata){
			.relation = TopTransactionContext,
			.value = SharedInvalidMessageCounter, .size = TransamVariables->xactCompletionCount,
			.oid = GetCurrentCommandId(false), .block = GetCurrentSubTransactionId(), .part_id = InterruptHoldoffCount, .xid = 0,
			.kind = 0, .mode = temp_file_limit, .result_code = (int32) SIFT_RETRY_TRIES, .count = IsolationIsSerializable()};
	else if (k == 1 || k == 2)
		r->mode = k == 1 ? pglz_compress(ST_C(char, r->relation), r->mode, ST_M(char, r->name), PGLZ_strategy_always) : pglz_decompress(ST_C(char, r->relation), r->mode, ST_M(char, r->name), r->result_code, true);
	else if (k == 4)
		*r = (StorageMetadata) {.oid = ((Snapshot) r->relation)->xmin, .kind = k, .mode = (int32) ((Snapshot) r->relation)->snapshot_type, .result_code = IsMVCCSnapshot((Snapshot) r->relation)};
	else if (k == 6) {
		const struct varlena *pa = (const struct varlena *) DatumGetPointer((Datum) r->value);
		const struct varlena *pb = (const struct varlena *) DatumGetPointer((Datum) r->size);
		struct varatt_external ea, eb;
		if (!VARATT_IS_EXTERNAL(pa) && !VARATT_IS_EXTERNAL(pb))
			r->mode = VARSIZE_ANY(pa) == VARSIZE_ANY(pb) && memcmp(pa, pb, VARSIZE_ANY(pa)) == 0;
		else if (!VARATT_IS_EXTERNAL_ONDISK(pa) || !VARATT_IS_EXTERNAL_ONDISK(pb))
			r->mode = 0;
		else {
			VARATT_EXTERNAL_GET_POINTER(ea, pa);
			VARATT_EXTERNAL_GET_POINTER(eb, pb);
			r->mode = memcmp(&ea, &eb, sizeof(ea)) == 0;
		}
	}
}

void sift_pg_f2_stor_fast_vis(StorageMetadata *r) {
	r->mode =
		r->mode == 0 ? TransactionIdIsCurrentTransactionId(r->oid)
		: r->mode == 1
			? (TransactionIdIsCurrentTransactionId(r->oid) || TransactionIdIsInProgress(r->oid))
		: r->mode == 2
			? sift_xid_snapshot_sees((Snapshot) r->relation, r->oid, r->block, r->result_code != 0)
			: sift_xid_visible_cached(ST_M(SiftXidCache, r->relation), r->oid, r->block, r->result_code != 0);
}
void sift_pg_f2_stor_fast_resown(StorageMetadata *r) {
	if (r->result_code == 3) {
		sift_xact_touch();
		if (!st_gbuf_xact_hooked) {
			sift_xact_callback(st_gbuf_xact_cb, NULL);
			sift_subxact_callback(st_gbuf_subxact_cb, NULL);
			st_gbuf_xact_hooked = true;
		}
		return;
	}
	const ResourceOwnerDesc *d = r->mode ? &st_gbuf_hold_desc : &st_pin_hold_desc;
	if (r->result_code == 0) {
		ResourceOwnerEnlarge(CurrentResourceOwner);
		ResourceOwnerRemember(CurrentResourceOwner, PointerGetDatum(r->relation), d);
	}
	else if (r->result_code == 1)
		ResourceOwnerForget(CurrentResourceOwner, PointerGetDatum(r->relation), d);
	else
		ResourceOwnerEnlarge(CurrentResourceOwner);
}
void sift_pg_f2_stor_fast_gpu(StorageMetadata *r) {
	*r = (StorageMetadata) {
		.relation = NULL,
		.name = (void *) &sift_f2_gpu_ops,
		.descriptor = NULL,
		.snapshot = NULL,
		.owner = NULL,
		.anchors = (void *) &st_anchors,
		.oid = 0,
		.block = 0,
		.part_id = 0,
		.xid = (uint32) sift_shm_my_procno(),
		.kind = sift_format_version
	};
}
void sift_pg_f2_stor_fast1_sift(StorageMetadata *r) {
	int32		k = r->kind;
	if (k == 3) {
		Relation	rel = (Relation) r->relation;
		int			inc = rel->rd_options ? ((const SiftProjOptions *) rel->rd_options)->include : 0;
		if (r->name)
			*ST_M(RelFileLocator, r->name) = rel->rd_locator;
		*r = (StorageMetadata){
			.relation = rel,
			.name = (void *) RelationGetRelationName(rel),
			.descriptor = rel->rd_index ? (void *) rel->rd_index->indkey.values : NULL,
			.snapshot = rel->rd_index ? (void *) rel->rd_indcollation : NULL,
			.owner = rel->rd_index ? (void *) rel->rd_indoption : NULL,
			.oid = RelationGetNumberOfBlocks(rel),
			.block = RelationGetRelid(rel),
			.part_id = sift_f2_rel_hash(rel),
			.xid = rel->rd_rel->relam,
			.flags = rel->rd_index ? rel->rd_index->indrelid : InvalidOid,
			.kind = k,
			.mode = rel->rd_rel->relpersistence,
			.result_code = rel->rd_rel->relkind,
			.count = rel->rd_index ? rel->rd_index->indnatts : 0,
			.detail = rel->rd_index ? IndexRelationGetNumberOfKeyAttributes(rel) : 0,
			.ordinal = rel->rd_index && rel->rd_index->indisunique,
			.width = rel->rd_index && rel->rd_index->indnullsnotdistinct,
			.status = rel->rd_index ? (inc == 0 ? IndexRelationGetNumberOfAttributes(rel) ==
																	  IndexRelationGetNumberOfKeyAttributes(rel)
																: inc == 2)
													: 0
		};
	}
	else if (k == 5)
		r->mode = r->mode == 4   ? (sift_compact_fold != NULL &&
										  sift_compact_fold->folds_granule(r->relation, r->value, r->oid))
					 : r->mode == 5 ? sift_col_is_index((Relation) r->relation)
					 : r->mode == 6 ? bms_next_member(ST_C(Bitmapset, r->relation), r->result_code)
									   : bms_is_member(r->result_code, ST_C(Bitmapset, r->relation));
	else if (k == 7)
		r->oid = sift_aggk->mask_and_gran(ST_M(uint64, r->relation), ST_C(uint64, r->name), ST_C(uint64, r->descriptor), (uint16) r->oid);
	else if (k == 8) {
		TupleDesc	td = RelationGetDescr((Relation) r->relation);
		Form_pg_attribute a = r->mode >= 0 && r->mode < td->natts ? TupleDescAttr(td, r->mode) : NULL;
		*r = (StorageMetadata){
			.relation = r->relation,
			.name = a ? (void *) NameStr(a->attname) : NULL,
			.descriptor = (void *) a,
			.oid = a ? a->atttypid : InvalidOid,
			.block = a ? (uint32) a->atttypmod : 0,
			.kind = k,
			.mode = td->natts,
			.result_code = a ? a->attlen : 0,
			.count = a ? a->attbyval : 0,
			.detail = a ? a->attisdropped : 1,
			.ordinal = a ? type_is_array(a->atttypid) : 0,
			.width = a ? sift_f2_attr_has_leaf(a) : 0
		};
	}
	else if (k == 9) {
		Relation	idx = (Relation) r->relation;
		Form_pg_index ix = idx->rd_index;
		*r = (StorageMetadata){.kind = k, .mode = ix && ix->indisvalid && ix->indisready && ix->indislive &&
										  heap_attisnull(idx->rd_indextuple, Anum_pg_index_indpred, NULL) &&
										  (!ix->indcheckxmin ||
										   TransactionIdPrecedes(HeapTupleHeaderGetXmin(idx->rd_indextuple->t_data),
																 TransactionXmin)) &&
										  !sift_index_quarantined(idx), .result_code = sift_col_is_index(idx) ? sift_col_format_major(idx) : 0, .count = sift_derived_kind(idx->rd_rel->relam), .detail = sift_tbl_is_table(idx)};
	}
}

void
sift_pg_f2_stor_fast2(StoreLayout *r) {
	int32		k = r->kind;
	{
		if (k <= 2)
			k == 0 ? LWLockInitialize((LWLock *) r->store, r->mode) : k == 1 ? LWLockAcquire((LWLock *) r->store, r->mode ? LW_EXCLUSIVE : LW_SHARED) : LWLockRelease((LWLock *) r->store);
		else if (k == 3) {
#if PG_VERSION_NUM >= 190000
			R3DsmInitFn prev = st_dsm_init_cb;
			st_dsm_init_cb = (R3DsmInitFn) r->host;
			r->schema = sift_dsm_try(ST_C(char, r->store), (Size) r->value, st_dsm_init_cb ? st_dsm_init_shim : NULL);
			st_dsm_init_cb = prev;
#else
			r->schema = sift_dsm_try(ST_C(char, r->store), (Size) r->value, (R3DsmInitFn) r->host);
#endif
		}
		else if (k == 4)
			r->mode ? sift_shm_lock(&sift_part_stripes()[r->oid].lock) : sift_shm_unlock(&sift_part_stripes()[r->oid].lock);
		else if (k == 5) {
			Oid			b = r->mode == 2 ? getBaseType(r->oid) : InvalidOid;
			r->mode == 0	  ? (void) (r->result_code = sift_tranche_new(ST_C(char, r->store)))
			: r->mode == 1 ? sift_tranche_register(r->result_code, ST_C(char, r->store))
							  : (void) (r->result_code = (b == BOOLOID || b == INT2OID || b == INT4OID ||
													  b == INT8OID || b == DATEOID || b == TIMESTAMPOID ||
													  b == TIMESTAMPTZOID || b == UUIDOID || b == NUMERICOID)
														 ? 1
													 : (b == TEXTOID || b == VARCHAROID)
														 ? (int32) get_collation_isdeterministic(r->block)
														 : 0);
		}
		else if (k == 6) {
			if (r->mode == 0)
				UnlockPage((Relation) r->store, r->oid, ExclusiveLock);
			else if (r->mode == 1 || r->mode == 2)
				r->result_code = r->mode == 1
								 ? ConditionalLockPage((Relation) r->store, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock)
								 : sift_part_lock_acquire((Relation) r->store, r->value,
														  r->result_code == 0 ? SIFT_PART_COMPACT : SIFT_PART_CHANGE,
														  ExclusiveLock, r->count != 0);
			else if (r->mode == 3)
				SIFT_F2_GATE(SIFT_F2_GATE_UNIQ_ABORT);
			else if (r->mode == 4)
				SIFT_STEP(UNIQUE_BUCKET_UNLINK);
			else if (r->mode == 5 || r->mode == 6) {
#ifdef SIFT_TESTING
				r->mode == 5 ? (void) (r->result_code = sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "sift_uniq_owned") != NULL) : r->result_code == 0 ? (void) (sift_test_dv_full_loads++) : (void) (sift_test_dv_v2_neg_hits++);
#else
				r->result_code = 0;
#endif
			}
		}
		else if (k == 8) {
			int32		s = r->mode;
			if (s == 0)
				r->result_code ? (void) (sift_cf_cc_stats.node[Min(r->oid, lengthof(sift_cf_cc_stats.node) - 1)]++) : (void) (sift_cf_cc_stats.declined++);
			else if (s == 7 || s == 9 || s == 11 || s == 12 || s == 13)
				s == 7	  ? sift_spool_close(ST_M(SiftSpool, r->store))
				: s == 9  ? sift_agg_vis_free(ST_M(AggVisMap, r->store))
				: s == 11 ? sift_cache_stats_note((SiftCacheClass) r->result_code, r->count != 0)
				: s == 12 ? sift_part_desc_set_exact_mask(ST_M(SiftPartDesc, r->store), r->host, r->value,
														  r->result_code != 0)
						  : sift_lru_hold(ST_M(SiftLruHold, r->store));
			else if (s == 6 && BufferIsValid((Buffer) r->result_code))
				ReleaseBuffer((Buffer) r->result_code);
			else if (s == 8 || s == 10)
				r->value = s == 8 ? (uint64) (int64) sift_f2_delta_attnum(ST_C(SiftF2Store, r->store), r->result_code) : sift_cd_att_bit((AttrNumber) r->result_code);
		}
	}
}

void sift_pg_f2_stor_fast2_wide(StoreLayout *r) {
	int32		k = r->kind, s = r->mode;
	if (k == 7) {
#ifdef SIFT_TESTING
		if (s >= 1 && s <= 10)
			sift_phase_visit(s == 1	  ? sift_resource_id(col_agg_totals, builder_grow_visits, count)
							 : s == 2 ? sift_resource_id(col_agg_totals, part_begin_visits, count)
							 : s == 3 ? sift_resource_id(col_agg_totals, gran_has_exc_visits, count)
							 : s == 4 ? sift_resource_id(col_agg_totals, gran_sum_i64_visits, count)
							 : s == 5 ? sift_resource_id(col_agg_totals, add_granule_visits, count)
							 : s == 6 ? sift_resource_id(col_agg_totals, part_finish_visits, count)
							 : s == 7 ? sift_resource_id(col_agg_totals, totals_validate_visits, count)
							 : s == 8 ? sift_resource_id(col_agg_totals, totals_check_visits, count)
							 : s == 9 ? sift_resource_id(col_agg_totals, totals_find_visits, count)
									  : sift_resource_id(col_agg_totals, part_join_visits, count));
		else if (s >= 20 && s <= 22)
			sift_phase_visit(s == 20 ? sift_resource_id(col_granule_refresh, find_visits, count) : s == 21 ? sift_resource_id(col_granule_refresh, read_visits, count) : sift_resource_id(col_granule_refresh, serialize_visits, count));
#endif
		if (s == 30)
			sift_phase_visit(sift_resource_id(col_compact_plan, marks_overlap_visits, count));
		else if (s >= 40 && s <= 43)
			sift_phase_visit(s == 40   ? sift_resource_id(col_stage_decode, l0_batch_tids_visits, count)
							 : s == 41 ? sift_resource_id(col_stage_decode, skip_compact_row_visits, count)
							 : s == 42 ? sift_resource_id(col_stage_decode, compact_children_visits, count)
									   : sift_resource_id(col_stage_decode, l0_batch_tid_bounds_visits, count));
		else if (s == 50 || s == 51)
			sift_phase_visit(s == 50 ? sift_resource_id(col_unique_fold, refresh_refs_visits, count) : sift_resource_id(col_unique_probe, candidate_parts_visits, count));
	}
	else if (k == 8)
		s == 1	 ? sift_ios_wide_note_stream()
		: s == 2 ? sift_ios_wide_note_disk(r->value)
		: s == 3 ? sift_bulk_abort(ST_M(SiftPartBulkWriter, r->store), r->oid)
		: s == 4 ? sift_bulk_run_abort(ST_M(SiftBulkRun, r->store))
				 : (void) (r->value = (uint64) ST_C(SiftPartBulkWriter, r->store)->n);
	else {
		const SiftF2Store *st = ST_C(SiftF2Store, r->store);
		*r = s == 0 ? (StoreLayout){
			.store = (void *) st,
			.host = (void *) st->host,
			.schema = (void *) st->schema,
			.kinds = (void *) st->kinds,
			.columns = (void *) st->hints,
			.keys = (void *) st->scales,
			.parent = (void *) st->leaf_attno,
			.metadata = (void *) st->att_first,
			.oid = st->schema_hash,
			.block = st->host ? (uint32) st->host->am_kind : 0,
			.kind = k,
			.mode = st->ncols,
			.result_code = st->natts,
			.count = st->host && st->host->release_wide_ref,
			.detail = st->host && st->host->build_col_remap,
			.ordinal = st->host && st->host->build_col_map,
			.width = st->host && st->host->read_wide_blob,
			.status = st->host && st->host->needs_heap_vet
		}
					: (StoreLayout){.store = (void *) st->path_first, .host = (void *) st->key_leaf, .schema = (void *) st->parent, .kinds = (void *) &st->spec};
	}
}

/* ---- Fallible SIFT_HOST_TRY-guarded leaf dispatchers ---- */
SiftStatus
sift_pg_f2_stor_op_mcxt(StorageAccess *r, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		int32		k = r->kind;
		if (k == 0 || k == 1) {
			MemoryContext cx = k == 0 && r->relation ? r->relation : CurrentMemoryContext;
			Size size = Max((Size) r->value, 1);
			void *p = sift_pg_resize_huge(cx, k == 0 ? NULL : r->relation, size);
			if (k == 0 && r->mode && r->value)
				memset(p, 0, (Size) r->value);
			r->context = p;
		}
		else if (k == 2)
			r->result = r->mode == 0
						  ? (void *) sift_mem_allocset_create(
								r->relation ? (MemoryContext) r->relation : CurrentMemoryContext, ST_C(char, r->context))
					  : r->mode == 1
						  ? (void *) sift_mem_allocset_exact_create((MemoryContext) r->relation, ST_C(char, r->context))
					  : r->mode == 2
						  ? (void *) AllocSetContextCreateInternal((MemoryContext) r->relation, ST_C(char, r->context),
																   ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE,
																   PIN_CX_MAX_BLOCK)
					  : r->mode == 3 ? MemoryContextAllocZero((MemoryContext) r->relation, (Size) r->value)
										: (void *) GetMemoryChunkContext(r->relation);
		else if (k == 3) {
			MemoryContextCallback *cb = r->source ? ST_M(MemoryContextCallback, r->source) : MemoryContextAlloc((MemoryContext) r->relation, sizeof(*cb));
			*cb = (MemoryContextCallback) {.func = (MemoryContextCallbackFunction) r->context, .arg = r->result};
			MemoryContextRegisterResetCallback((MemoryContext) r->relation, cb);
		}
		else if (k == 4)
			MemoryContextDelete((MemoryContext) r->relation);
	}
	SIFT_HOST_CATCH();
	return st;
}

static pg_attribute_always_inline void
st_op_core(uint32 op, StorageAccess *r) {
	int32		k = r->kind;
	Relation	rel = (Relation) r->relation;
	if (op == 1) {
		if (k == 5) {
			st_pref_xact_fn = (void (*) (void)) r->relation;
			st_pref_subxact_fn = (void (*) (void)) r->context;
			sift_xact_touch();
			sift_xact_callback(st_pref_xact_cb, NULL);
			sift_subxact_callback(st_pref_subxact_cb, NULL);
		}
		else if (k == 6) {
			BlockNumber blk = r->mode == 0 ? sift_fsm_alloc_meta_page(rel) : r->oid;
			SiftXlog	x = sift_xlog_start(rel);
			memcpy(sift_xlog_register(&x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE), r->context, BLCKSZ);
			sift_xlog_done(&x);
			if (r->mode == 1)
				sift_maint_written(BLCKSZ);
			r->oid = blk;
		}
		else if (k == 7)
			r->mode == 0 && sift_vm_rmgr_active() ? sift_mf_xlog_init_page(rel, r->oid, ST_C(char, r->context)) : sift_f2_pages_write(rel, &r->oid, 1, st_copy_page_img, r->context);
		else if (k == 8) {
			for (uint32 i = 0; i < r->oid; i++)
				(void) PrefetchBuffer(rel, MAIN_FORKNUM, ST_C(BlockNumber, r->context)[i]);
		}
		else if (k == 9)
			sift_col_meta_copy_inline((Page) r->relation, (SiftPartitionEntry **) r->context, ST_M(int, r->result));
		else if (k == 10) {
			FunctionCallInfo fc = (FunctionCallInfo) r->relation;
			if (r->mode == 0) {
				r->oid = fc->args[0].isnull ? InvalidOid : DatumGetObjectId(fc->args[0].value);
				r->result_code = (fc->args[0].isnull << 0) | (fc->args[1].isnull << 1) | (fc->args[2].isnull << 2) | (fc->args[3].isnull << 3);
				r->context = fc->args[1].isnull ? NULL : text_to_cstring(DatumGetTextPP(fc->args[1].value));
				r->result = fc->args[3].isnull ? NULL : text_to_cstring(DatumGetTextPP(fc->args[3].value));
				r->value = (uint64) fc->args[2].value;
				r->rows_estimate = !fc->args[2].isnull && r->count ? DatumGetFloat8(fc->args[2].value) : 0.0;
			}
			else if (r->mode == 1) {
				ArrayType  *a = DatumGetArrayTypeP((Datum) r->value);
				r->result_code = ARR_NDIM(a) > 1 || array_contains_nulls(a);
				if (!r->result_code)
					sift_deconstruct_float8_array(a, (Datum **) &r->context, &r->count);
			}
			else if (r->mode == 2) {
				Datum	   *d = palloc(Max(r->result_code, 1) * sizeof(Datum));
				for (int i = 0; i < r->result_code; i++)
					d[i] = Float8GetDatum(ST_C(double, r->context)[i]);
				r->value = (uint64) PointerGetDatum(r->result_code == 0 ? construct_empty_array(FLOAT8OID) : sift_construct_float8_array(d, r->result_code));
			}
			else
				fc->isnull = true;
		}
	}
	else if (op == 2) {
		if (k == 0) {
			int			n = 0;
			for (OffsetNumber off = FirstOffsetNumber; off <= MaxHeapTuplesPerPage && n < r->mode; off++) {
				ItemPointerData ip;
				ItemPointerSet(&ip, r->oid, off);
				if (((IndexBulkDeleteCallback) r->relation)(&ip, r->context))
					ST_M(uint64, r->result)[n++] = sift_f2_tid(&ip);
			}
			r->result_code = n;
		}
		else if (k == 1 || k == 3 || k == 4 || k == 5)
			k == 1	 ? ((SiftSparseRecordFn) r->relation)(
						   r->context, (SiftPendDelRec){.tid = r->value, .xmax = InvalidTransactionId})
			: k == 3 ? ResetExprContext(GetPerTupleExprContext(ST_M(EState, r->relation)))
			: k == 4 ? (void) (r->oid = GetCurrentTransactionId())
					 : LockPage(rel, r->oid, ExclusiveLock);
		else if (k == 2) {
			const SiftF2DiffEnv *env = ST_C(SiftF2DiffEnv, r->relation);
			if (env->direct) {
				for (int a = 0; a < env->index->rd_index->indnatts; a++)
					ST_M(Datum, r->result)[a] = heap_getattr((HeapTuple) r->context, env->index->rd_index->indkey.values[a], RelationGetDescr(env->heap), &ST_M(bool, r->source)[a]);
				r->mode = 1;
			}
			else {
				ExprContext *ec = GetPerTupleExprContext(env->estate);
				ec->ecxt_scantuple = ExecStoreHeapTuple((HeapTuple) r->context, env->slot, false);
				if ((r->mode = (env->pred == NULL || ExecQual(env->pred, ec))))
					FormIndexDatum(env->info, env->slot, env->estate, ST_M(Datum, r->result), ST_M(bool, r->source));
			}
		}
		else if (k == 6 || k == 7 || k == 11)
			r->result = k == 6 ? (void *) sift_f2_pred_i64_set(ST_M(SiftPredSet, r->relation), ST_C(SiftColPred, r->context),
															 &r->oid)
					  : k == 7 ? (void *) sift_range_zone_read(rel, ST_C(SiftPart, r->context), &r->mode)
							   : (void *) sift_col_rel_rowcxt(sift_col_rel(rel));
		else if (k == 8) {
			StringInfo	s = r->context ? ST_M(StringInfoData, r->context) : makeStringInfo();
			r->context && r->result_code == 0 ? initStringInfo(s) : appendBinaryStringInfo(s, ST_C(char, r->relation), r->mode);
			r->result = s;
		}
		else if (k == 9) {
			SiftL0GroupCommit *gc = ST_M(SiftL0GroupCommit, r->relation);
			SiftCombArena ar = {.pool = &gc->pool, .slots = (char *) gc->slots, .stride = sizeof(SiftL0GcSlot)};
			StL0Adapter ad = {.fn = (SiftL0GcApplyFn) r->result, .ctx = r->source};
			sift_comb_submit(&ar, &sift_part_stripes()[r->oid], &st_l0_ops, &ad, ST_M(SiftCombHdr, r->context), (Size) r->value);
		}
		else if (k == 10) {
			const SiftL0PageIO *io = ST_C(SiftL0PageIO, r->relation);
			BlockNumber blk = r->oid;
			if (r->mode == 0)
				io->release(io->ctx, &blk, 1);
			else {
				const char *pg = io->read_lock(io->ctx, blk, r->mode == 1 ? SIFT_PT_PEND_DEL : SIFT_PT_L0_SLAB);
				r->mode == 1 ? (void) (r->block = SIFT_L0_PD(pg)->prev_blk) : (void) (r->value = SIFT_L0_SL(pg)->chain_rows);
				io->read_unlock(io->ctx, blk);
			}
		}
	}
}

static pg_attribute_always_inline void
st_op_gbuf_gpu_kll_proj(uint32 op, ColumnProjection *r) {
	int32		k = r->kind;
	Relation	rel = (Relation) r->relation;
	if (op == 6) {
		if (k == 0) {
			if (!st_pins_cx) {
				st_pins_cx = sift_cache_create_context("sift cache f2 table part pins");
				sift_cache_register(&st_pin_kind);
				f2_gbuf_register_invalidation();
			}
			r->relation = st_pins_cx;
		}
		else if (k == 1 || k == 5 || k == 6 || k == 7)
			k == 1	 ? ((void (*)(SiftF2GranuleBuf *, int)) r->relation)(ST_M(SiftF2GranuleBuf, r->index), r->mode)
			: k == 6 ? (void) (*ST_M(SiftColMetaPageData, r->index) = sift_col_meta_read(rel))
			: k == 7 ? (void) (*ST_M(SiftF2Rel, r->index) = sift_f2_store_rel(ST_C(SiftF2Store, r->relation)))
			: r->mode == 0 ? sift_vis_f2_begin(ST_M(SiftVisF2Guard, r->index), rel, r->value)
			: r->mode == 1 ? sift_vis_f2_part(ST_M(SiftVisF2Guard, r->index), ST_C(SiftPartitionEntry, r->predicate),
												 ST_C(SiftPartDesc, r->context))
							  : (void) (r->result_code = sift_vis_f2_current(ST_M(SiftVisF2Guard, r->index)));
		else if (k == 2) {
			Buffer		vm = (Buffer) r->mode;
			r->block = visibilitymap_get_status(rel, r->oid, &vm);
			r->mode = (int32) vm;
			r->index = BufferIsValid(vm) ? (void *) PageGetContents(BufferGetPage(vm)) : NULL;
		}
		else if (k == 3 || k == 8 || k == 9)
			r->predicate = k == 3   ? (r->mode == 0 ? (void *) sift_tbl_f2_pending_index_head(
														rel, r->value, r->oid, (Snapshot) r->index)
												  : (void *) sift_f2_pending_index_head(rel, r->value, r->oid,
																						(Snapshot) r->index, NULL))
					  : k == 8 ? (r->mode == 0 ? (void *) sift_plan_cache_get(rel, (MemoryContext) r->index)
												  : (void *) sift_plan_hydrated_get(rel, (MemoryContext) r->index))
							   : (void *) sift_f2_view_part_open(rel, ST_M(SiftF2Store, r->index),
																 ST_C(SiftPartDesc, r->predicate), r->oid);
		else if (k == 4) {
			SiftTblVis	vis;
			SiftColDeltaPartMap *cm;
			sift_tbl_f2_vis_begin(&vis, rel, (Snapshot) r->context);
			cm = sift_col_delta_load_part_map_view(rel, ST_C(SiftPartitionEntry, r->index), ST_C(SiftPartTailView, r->predicate), r->value, r->oid, &vis, r->size);
			r->mode = sift_col_delta_part_touches(cm, r->offset);
			sift_col_delta_part_map_free(cm);
		}
		return;
	}
	if (k == 0) {
		uint8		sc = 0;
		r->mode = sift_col_numeric_scale(ST_M(FormData_pg_attribute, r->relation), &sc) && sift_f2_attr_num64(ST_M(FormData_pg_attribute, r->relation), &sc);
	}
	else if (k == 1) {
		Oid			rid = r->oid;
		char		kind = get_rel_relkind(sift_rel_must_exist(rid));
		Oid			heap = kind == RELKIND_INDEX ? IndexGetRelation(rid, false) : rid;
		AttrNumber	att = get_attnum(heap, ST_C(char, r->relation));
		if (kind != RELKIND_INDEX && kind != RELKIND_RELATION && kind != RELKIND_MATVIEW)
			ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a table or an index", get_rel_name(rid))));
		if (pg_class_aclcheck(heap, GetUserId(), ACL_SELECT) != ACLCHECK_OK && (att == InvalidAttrNumber || pg_attribute_aclcheck(heap, att, GetUserId(), ACL_SELECT) != ACLCHECK_OK))
			aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(get_rel_relkind(heap)), get_rel_name(heap));
		if (att == InvalidAttrNumber)
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column \"%s\" does not exist", ST_C(char, r->relation))));
		*r = (ColumnProjection) {.oid = heap, .block = get_atttype(heap, att), .kind = k, .mode = (int32) kind, .result_code = (int32) att};
	}
	else if (k == 2) {
		int32		s = r->mode;
		if (s == 0 || s == 1 || s == 3 || s == 5 || s == 9 || s == 10) {
			if (s == 10)
				sift_rel_must_exist(r->oid);
			r->index = s == 0   ? (void *) relation_open(r->oid, AccessShareLock)
					  : s == 1 ? (void *) try_relation_open(r->oid, AccessShareLock)
					  : s == 3 ? (void *) table_open(r->oid, AccessShareLock)
					  : s == 5 ? (void *) index_open(r->oid, AccessShareLock)
					  : s == 9 ? (void *) quote_identifier(ST_C(char, r->relation))
							   : (void *) quote_qualified_identifier(
									 get_namespace_name(get_rel_namespace(r->oid)), get_rel_name(r->oid));
		}
		else if (s == 2 || s == 4 || s == 6)
			s == 2 ? relation_close(rel, AccessShareLock) : s == 4 ? table_close(rel, NoLock) : index_close(rel, AccessShareLock);
		else if (s == 7) {
			List	   *l = RelationGetIndexList(rel);
			Oid		   *arr = palloc(Max(list_length(l), 1) * sizeof(Oid));
			int			n = 0;
			foreach_oid(oid, l)
				arr[n++] = oid;
			r->index = arr;
			r->result_code = n;
		}
		else
			r->result_code = !IsolationIsSerializable() && check_enable_rls(r->oid, InvalidOid, true) != RLS_ENABLED;
	}
	else if (k == 3) {
		Oid			at = r->mode ? FLOAT8OID : FLOAT8ARRAYOID;
		Datum		ps = (Datum) r->value, d;
		bool		nl = true;
		SPI_connect();
		if (SPI_execute_with_args(ST_C(char, r->relation), 1, &at, &ps, NULL, true, 1) != SPI_OK_SELECT || SPI_processed != 1)
			elog(ERROR, "sift: the exact quantile query failed");	/* check-errors: allow */
		d = SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 1, &nl);
		if (!nl)
			r->size = (uint64) SPI_datumTransfer(d, r->mode != 0, r->mode ? (int) sizeof(float8) : -1);
		SPI_finish();
		r->result_code = !nl;
	}
	else if (k == 4)
		r->mode = ActiveSnapshotSet()
					  ? sift_preagg_index_kll(rel, r->oid, (AttrNumber) r->result_code, GetActiveSnapshot(), ST_M(SiftKll, r->index))
					  : false;
	else if (k == 5) {
		int32		s = r->mode;
		if (s == 0) {
			sift_agg_vis_init(ST_M(AggVisMap, r->relation), (MemoryContext) r->index);
			sift_agg_vis_set_sparse(ST_M(AggVisMap, r->relation), true);
		}
		else if (s == 1 || s == 5)
			s == 1 ? sift_agg_vis_fence(ST_M(AggVisMap, r->index), rel, (Snapshot) r->predicate, r->value) : (void) (SIFT_F2_GATE(SIFT_F2_GATE_KLL_VIEW), 0);
		else if (s == 3)
			r->columns = (void *) sift_cdi_snapshot_map((SiftDeltaPart) {rel, ST_C(SiftPartitionEntry, r->index), ST_C(SiftPartTailView, r->predicate), r->value, ST_M(SiftPart, r->context), ST_M(SiftXidCache, r->values), NULL});
		else
			r->result_code =
				s == 2 ? sift_agg_vis_range_all_visible(ST_M(AggVisMap, r->index), rel, ST_C(SiftPartDesc, r->predicate),
														r->value, r->size, MaxBlockNumber)
				: s == 4 ? sift_f2_deletes_heard(rel, (Relation) r->index, (Snapshot) r->predicate)
				: s == 6 ? (sift_col_rel(rel)->nleaves[r->count] == 1 ? sift_col_rel(rel)->first[r->count] : -1)
				: s == 7 ? ST_C(SiftColRel, r->index)->first[r->count]
						 : sift_vis_inserted(r->oid, FirstCommandId, (Snapshot) r->relation);
	}
	else if (k == 6) {
		int32		s = r->mode;
		if (s <= 2)
			r->result_code = s == 0 ? sift_proj_type_supported(r->oid, r->block, true) : s == 1 ? (RelationGetIndexExpressions(rel) != NIL) : sift_derived_predicate_ok(RelationGetIndexPredicate(rel), true);
		else if (s == 3 || s == 5)
			s == 3 ? (void) (*ST_M(SiftDerivedPredicate, r->predicate) = sift_derived_predicate_begin(rel, RelationGetIndexPredicate((Relation) r->index))) : sift_derived_predicate_end(ST_M(SiftDerivedPredicate, r->relation));
		else if (s == 4) {
			bool		unk = false;
			r->result_code = sift_derived_predicate_pass(ST_M(SiftDerivedPredicate, r->relation), ST_C(SiftDerivedBase, r->index), ST_C(SiftRowBuf, r->predicate), r->count, &unk);
			r->detail = unk;
		}
		else if (s == 6) {
			TypeCacheEntry *tc = lookup_type_cache(getBaseType(r->oid), TYPECACHE_HASH_EXTENDED_PROC_FINFO);
			if ((r->result_code = (tc != NULL && OidIsValid(tc->hash_extended_proc_finfo.fn_oid))))
				fmgr_info_copy(&ST_M(FmgrInfo, r->relation)[r->count], &tc->hash_extended_proc_finfo, (MemoryContext) r->index);
		}
		else
			r->value = DatumGetUInt64(
				FunctionCall2Coll(&ST_M(FmgrInfo, r->relation)[r->detail], r->block,
								  sift_col_values_datum(ST_C(SiftColDef, r->index), r->oid, (int16) r->result_code,
														r->count != 0, ST_C(SiftColValue, r->predicate),
														r->context ? (MemoryContext) r->context : CurrentMemoryContext),
								  Int64GetDatum(0)));
	}
}

ST_OP_WRAP(sift_pg_f2_stor_op1, StorageAccess, st_op_core(1, r))
ST_OP_WRAP(sift_pg_f2_stor_op2, StorageAccess, st_op_core(2, r))
ST_OP_WRAP(sift_pg_f2_stor_op6, ColumnProjection, st_op_gbuf_gpu_kll_proj(6, r))
ST_OP_WRAP(sift_pg_f2_stor_op7, ColumnProjection, st_op_gbuf_gpu_kll_proj(7, r))


extern SiftStatus sift_pg_f2_stor_op3_io(PartitionTier *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op3(PartitionTier *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op4(PartitionTier *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op5(PartitionTier *r, SiftErrBuf *err);
typedef struct StWideCtx {
	Relation	rel;
	const SiftF2HostOps *host;
	SiftExtVec *v;
} StWideCtx;
static void
st_drop_row_cb(const SiftRowBuf *rb, int col, int row, void *arg)
{
	if (rb->xpay && rb->xpay[col] && rb->xpay[col][row])
		((StWideCtx *) arg)
			->host->release_wide_ref(((StWideCtx *) arg)->rel, rb->xpay[col][row], rb->xplen[col][row],
									 ((StWideCtx *) arg)->v);
}
static bool
st_drop_cols_cb(const SiftGranuleView *v pg_attribute_unused(), int col pg_attribute_unused(), uint16 row pg_attribute_unused(), const char *ref, uint32 len, void *arg) {
	((StWideCtx *) arg)->host->release_wide_ref(((StWideCtx *) arg)->rel, ref, len, ((StWideCtx *) arg)->v);
	return false;
}
static pg_attribute_always_inline void
st_op_part_tier(uint32 op, PartitionTier *r) {
	int32		k = r->kind;
	Relation	rel = (Relation) r->relation;
	if (op == 3) {
		if (k == 0 || k == 1) {
			const SiftF2HostOps *host = ST_C(SiftF2Store, r->target)->host;
			if (host && host->release_wide_ref) {
				StWideCtx	ctx = {.rel = rel, .host = host, .v = ST_M(SiftExtVec, r->data)};
				k == 0 ? sift_rowbuf_visit_top_tag(ST_C(SiftRowBuf, r->partition), SIFT_COLTAG_WIDE_BLOB, r->mode,
												   r->mode + 1, st_drop_row_cb, &ctx)
					   : (void) sift_granule_visit_wide(ST_C(SiftGranuleView, r->partition), 0, r->mode,
														ST_C(bool, r->source), r->result_code, r->count,
														st_drop_cols_cb, &ctx);
			}
		}
		else if (k >= 2 && k <= 5)
			r->value = k == 2	  ? (uint64) (uintptr_t) ST_C(SiftF2Store, r->partition)
										->host->build_col_remap(ST_C(SiftF2Store, r->partition), rel,
																ST_C(SiftPart, r->data), CurrentMemoryContext)
						 : k == 3 ? (uint64) (uintptr_t) ST_C(SiftF2Store, r->partition)
										->host->build_col_map(ST_C(SiftF2Store, r->partition), rel,
															  ST_C(SiftPart, r->data), (MemoryContext) r->target)
						 : k == 4 ? (uint64) ST_C(SiftF2Store, r->partition)
										->host->read_wide_blob(rel, ST_C(char, r->data), r->oid, JSONBOID, -1,
															   (MemoryContext) r->source)
								  : (uint64) ST_C(SiftF2Store, r->partition)
										->host->needs_heap_vet(ST_C(SiftF2Store, r->partition),
															   ST_C(SiftColMetaPageData, r->data));
		else if (k == 6 || k == 7)
			k == 6 ? sift_derived_request_for_base(rel) : sift_manifest_merge(rel, r->value, ST_C(uint8, r->partition), r->size, ST_C(uint8, r->data));
	}
	else if (op == 30) {
		if (k == 10 || k == 12)
			k == 10 ? sift_ios_exec_slices(rel, ST_C(SiftBlockReq, r->partition), r->oid, ST_C(SiftCopySlice, r->data), ST_M(char, r->source), SIFT_PT_DATA, r->value, r->block, (SiftIoMode) r->mode) : sift_colz_require(r->mode, "wide block");
		else if (k == 8) {
			Buffer		buf = sift_blk_read(rel, r->oid, SIFT_BUF_LOCK_SHARE);
			sift_page_expect(rel, BufferGetPage(buf), r->oid, SIFT_PT_DATA, r->value, r->block);
			memcpy(r->partition, SiftPageGetData(BufferGetPage(buf)), SIFT_PAGE_PAYLOAD);
			UnlockReleaseBuffer(buf);
		}
		else if (k == 9) {
			const SiftPart *part = ST_C(SiftPart, r->partition);
			if (r->mode == 0)
				sift_ios_begin_range(ST_M(SiftExtentReadStream, r->data), rel, part->extents, part->pagestart, part->hdr.total_extents, r->value, r->size, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, part->io_mode);
			else if (r->mode == 1) {
				Buffer		buf = sift_ios_next(ST_M(SiftExtentReadStream, r->data), NULL);
				r->result_code = BufferIsValid(buf);
				if (r->result_code) {
					memcpy(r->source, SiftPageGetData(BufferGetPage(buf)), SIFT_PAGE_PAYLOAD);
					r->oid = BufferGetBlockNumber(buf);
					UnlockReleaseBuffer(buf);
				}
			}
			else
				sift_ios_end(ST_M(SiftExtentReadStream, r->data));
		}
		else if (k == 11)
			sift_ios_wide_read_block(&(SiftBlockCacheKey){.locator = rel->rd_locator,
														  .header_blk = r->oid,
														  .part_id = r->block,
														  .part_gen = r->value,
														  .stream_id = r->part_id,
														  .block_idx = r->xid,
														  .cacheable = r->mode != 0,
														  .cache_put = r->result_code != 0},
									 r->flags, r->length, ST_M(char, r->partition),
									 (uint32 (*)(void *, char *, uint32)) r->data, r->source);
	}
	else if (op == 4) {
		if (k == 0)
			SIFT_POINT(ST_C(char, r->relation));
		else if (k == 1 || k == 3 || k == 8 || k == 10 || k == 14)
			k == 1	 ? ((void (*)(void *, uint64, uint64, char *)) r->relation)(r->partition, r->value, r->size,
																			ST_M(char, r->data))
			: k == 3 ? sift_preagg_cell_counts_build_sec((uint16) r->oid, ST_M(SiftSecInput, r->relation),
														 ST_M(int, r->partition))
			: k == 8 ? sift_bulk_run_write(ST_M(SiftBulkRun, r->relation), r->oid, (Page) r->partition)
			: k == 10
				? sift_page_expect(rel, (Page) r->partition, r->oid, (uint16) r->block, r->value, r->part_id)
			: r->mode == 0 ? (void) (r->relation = sift_spool_budget(r->value))
			: r->mode == 1 ? sift_spool_write(ST_M(SiftSpool, r->relation), r->partition, (Size) r->value)
			: r->mode == 2 ? sift_spool_read(ST_M(SiftSpool, r->relation), r->partition, (Size) r->value)
			: r->mode == 3 ? sift_spool_rewind(ST_M(SiftSpool, r->relation))
							  : sift_buffile_close((BufFile *volatile *) r->relation);
		else if (k == 2 || k == 4 || k == 5)
			r->mode = k == 2 ? (ST_C(SiftPartAdmission, r->partition)->before_write
									   ? ST_C(SiftPartAdmission, r->partition)
											 ->before_write(rel, r->value, ST_C(SiftPartAdmission, r->partition)->arg)
									   : sift_maint_step_can_write_since(sift_f2_step_budget(), r->value, true,
																		 ST_C(SiftPartAdmission, r->partition)->started))
						 : k == 4 ? sift_bulk_run_eligible(rel)
								  : sift_fsm_try_bulk_extent(rel, r->oid, ST_M(SiftExtent, r->partition));
		else if (k == 6) {
			SiftPartBulkWriter *w = palloc(sizeof(*w));
			SiftBulkRun *run = r->result_code ? sift_bulk_run_start_fresh(rel, ST_C(SiftExtent, r->partition), r->mode) : r->count ? sift_bulk_run_begin(rel, ST_C(SiftExtent, r->partition), r->mode) : NULL;
			if (!run)
				sift_bulk_extend(rel, ST_C(SiftExtent, r->partition), r->mode);
			sift_bulk_begin(w, rel);
			r->data = w;
			r->source = run;
		}
		else if (k == 7) {
			r->mode = r->partition && sift_bulk_run_fresh(ST_M(SiftBulkRun, r->partition), r->oid);
			r->data = (char *) (r->mode ? sift_bulk_run_page(ST_M(SiftBulkRun, r->partition)) : sift_bulk_page(ST_M(SiftPartBulkWriter, r->relation), r->oid));
		}
		else if (k == 9) {
			sift_bulk_end(ST_M(SiftPartBulkWriter, r->relation));
			if (r->partition)
				sift_bulk_run_end(ST_M(SiftBulkRun, r->partition));
		}
		else if (k == 11) {
			off_t		o = 0;
			BufFileTell((BufFile *) r->relation, &r->mode, &o);
			BufFileWrite((BufFile *) r->relation, r->partition, (Size) r->value);
			r->position = (int64) o;
		}
		else if (k == 12) {
			int32		s = r->mode;
			if (s == 0 || s == 1 || s == 2)
				r->partition = s == 0 ? (void *) DatumGetJsonbP(PointerGetDatum(r->relation)) : s == 1 ? (void *) sift_dyn_deserialize(r->relation, r->value) : (void *) sift_dyn_builder_create(ST_C(SiftDynConfig, r->relation));
			else if (s == 3)
				sift_dyn_builder_free(ST_M(SiftDynBuilder, r->relation));
			else if (s == 4) {
				MemoryContext cur = CurrentMemoryContext;
				SiftDynPart *dp = sift_dyn_builder_finish(ST_M(SiftDynBuilder, r->relation));
				MemoryContextSwitchTo((MemoryContext) r->partition);
				r->data = r->result_code ? sift_dyn_serialize_zones(dp, &r->value) : sift_dyn_serialize(dp, &r->value);
				MemoryContextSwitchTo(cur);
				sift_dyn_part_free(dp);
			}
			else
				sift_dyn_builder_add_jsonb(ST_M(SiftDynBuilder, r->relation), ST_M(Jsonb, r->partition));
		}
		else if (k == 13) {
			Jsonb	   *jb = ST_M(Jsonb, r->partition);
			JsonbValue	v;
			JsonbExtractScalar(&jb->root, &v)
				? sift_dyn_builder_put_jbv(ST_M(SiftDynBuilder, r->relation), ST_C(char, r->data), r->oid, &v)
				: sift_dyn_builder_put_raw_json(ST_M(SiftDynBuilder, r->relation), ST_C(char, r->data), r->oid,
												JsonContainerIsArray(&jb->root) ? SIFT_DYN_ARRAY : SIFT_DYN_OBJECT,
												(const char *) &jb->root, VARSIZE_ANY_EXHDR(jb));
		}
	}
	else if (op == 5) {
		SiftTierPolicy pol;
		SiftTierErr terr = {0};
		char		key[160];
		if (k == 0)
			r->partition = (void *) sift_tier_refs(rel, &r->mode);
		else if (k == 1) {
			sift_tier_policy_by_id(rel, ST_C(SiftTierPartRef, r->partition)->policy_id, &pol);
			sift_tier_ref_key(key, sizeof(key), pol.scope_id, ST_C(SiftTierPartRef, r->partition));
			r->mode = (int32) sift_tier_check_object(sift_tier_backend(&pol), key, ST_C(SiftTierPartRef, r->partition), &terr);
			strlcpy(ST_M(char, r->data), terr.msg, (Size) r->value);
		}
		else if (k == 2) {
			strlcpy(terr.msg, ST_C(char, r->relation), sizeof(terr.msg));
			sift_tier_raise((SiftTierStatus) r->mode, &terr, ST_C(char, r->partition));
		}
		else if (k == 3) {
			SiftTierPartRef ref;
			SiftTierRemote *rem = NULL;
			SiftTierStatus tst;
			if (!sift_tier_ref_find(rel, r->value, &ref))
				SIFT_DAMAGE_DATA(rel, errmsg("sift index \"%s\": part %llu is in object storage and the tier directory has no ref for it", RelationGetRelationName(rel), (unsigned long long) r->value));
			sift_tier_policy_by_id(rel, ref.policy_id, &pol);
			sift_tier_ref_key(key, sizeof(key), pol.scope_id, &ref);
			if ((tst = sift_tier_remote_open(&(SiftTierVia) {.be = sift_tier_backend(&pol), .cache = sift_tier_cache(&pol)}, key, &ref, &rem, &terr)) != SIFT_TIER_OK)
				sift_tier_raise(tst, &terr, "cannot open a part in object storage");
			*r = (PartitionTier) {.relation = rel, .partition = (void *) rem->image, .data = rem, .oid = rem->hdr.header_len, .block = rem->ref.part_id};
		}
		else if (k == 4 || k == 5) {
			sift_tier_policy_by_id(rel, k == 4 ? ST_M(SiftTierRemote, r->partition)->ref.policy_id : r->oid, &pol);
			{
				SiftTierVia via = {.be = sift_tier_backend(&pol), .cache = sift_tier_cache(&pol)};
				if (k == 4) {
					SiftTierStatus tst =
						r->mode == 0
							? (r->data = sift_tier_pf_open(&via, ST_M(SiftTierRemote, r->partition)), SIFT_TIER_OK)
						: r->mode == 2 ? sift_tier_remote_read_ranges(&via, ST_M(SiftTierRemote, r->partition),
																		 ST_C(SiftByteRange, r->data), r->result_code,
																		 ST_M(char, r->source), &terr)
										  : sift_tier_remote_read(&via, ST_M(SiftTierRemote, r->partition), r->value,
																  r->size, r->data, &terr);
					if (tst != SIFT_TIER_OK)
						sift_tier_raise(tst, &terr, r->mode == 2 ? "cannot read ranges of a part in object storage" : "cannot read a part in object storage");
				}
				else if (via.be->ops->get_batch) {
					char		names[SIFT_TIER_FETCH_BATCH][160];
					const char *keys[SIFT_TIER_FETCH_BATCH];
					SiftTierStatus tst;
					for (int i = 0; i < r->mode; i++)
						sift_tier_ref_key(names[i], sizeof(names[i]), pol.scope_id, &ST_C(SiftTierPartRef, r->partition)[i]);
					for (int i = 0; i < r->mode; i++)
						keys[i] = names[i];
					if ((tst = sift_tier_cache_prime(via.cache, via.be, keys, ST_C(SiftTierPartRef, r->partition), r->mode, &terr)) != SIFT_TIER_OK)
						sift_tier_raise(tst, &terr, "cannot open parts in object storage");
				}
			}
		}
	}
}


ST_OP_WRAP(sift_pg_f2_stor_op3_io, PartitionTier, st_op_part_tier(30, r))
ST_OP_WRAP(sift_pg_f2_stor_op3, PartitionTier, st_op_part_tier(3, r))
ST_OP_WRAP(sift_pg_f2_stor_op4, PartitionTier, st_op_part_tier(4, r))
ST_OP_WRAP(sift_pg_f2_stor_op5, PartitionTier, st_op_part_tier(5, r))
