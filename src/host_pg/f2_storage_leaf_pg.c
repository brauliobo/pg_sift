/*
 * host_pg/f2_storage_leaf_pg.c - Thin SIFT_HOST_TRY-guarded PostgreSQL C-API
 * leaf primitives for Format 2 storage, gbuf, GPU, KLL, part I/O, projections,
 * pruning/tiering, and xform/L0 group-commit.
 *
 * Replaces all 11 src/host_pg/f2_storage_pg_*.c files.
 */
/* check-memory: allow-allocs leaf allocations mirror PG runtime contexts */
#include "postgres.h"
#include "utils/typcache.h"
#include "core/steps.h"
#include "access/detoast.h"
#include "access/relation.h"
#include "access/table.h"
#include "common/pg_lzcompress.h"
#include "executor/spi.h"
#include "utils/acl.h"
#include "utils/rls.h"
#include "col/compress.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/proj/key.h"
#include "col/f2/compact/wide.h"
#include "col/f2/del/delvec_v2.h"
#include "col/f2/derived/proj.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/marks.h"
#include "col/f2/preagg/cell_counts.h"
#include "col/f2/preagg/quantile.h"
#include "col/f2/pred/pred.h"
#include "col/f2/slab_view.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/store/schema.h"
#include "col/f2/tier/host.h"
#include "col/f2/tier/prefetch.h"
#include "col/f2/vac_sparse.h"
#include "col/granule/cfilt/cc.h"
#include "col/granule/part/range_zone.h"
#include "col/shred/dyn.h"
#include "core/catname.h"
#include "core/dispatch.h"
#include "core/f2/bulk_io.h"
#include "core/f2/bulk_run.h"
#include "core/f2/chain_io.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/int.h"
#include "core/quarantine/quarantine.h"
#include "core/retry.h"
#include "core/shm/dsmreg.h"
#include "core/tempfile.h"
#include "host_pg/ffi_pg.h"

#define ST_C(T, x) ((const T *) (x))
#define ST_M(T, x) ((T *) (x))
#define PIN_CX_MAX_BLOCK (16 * 1024)

extern bool sift_vm_rmgr_active(void);
extern uint64 sift_r3_pin_cache_oldest(void *ctx);
extern bool sift_r3_pin_cache_evict_one(void *ctx);
extern void sift_r3_pin_cache_evict_all(void *ctx);
extern void sift_r3_pin_cache_invalidate(uint32 hashvalue);
extern void sift_r3_gbuf_on_xact_end(void);
extern void sift_r3_gbuf_on_subxact(bool is_commit, SubTransactionId mySubid, SubTransactionId parentSubid);
extern void sift_r3_pin_hold_gone_cb(void *pin);
extern void sift_r3_gbuf_hold_gone_cb(void *gb);
extern bool sift_rs_proj_validate(Relation index, const SiftDerivedBase *base, bool creating);
extern void *sift_rs_proj_prepare(Relation heap, Relation index, const SiftDerivedBase *base, bool creating);
extern void sift_rs_proj_build_part_cb(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec, const SiftDerivedSourcePart *source, SiftDerivedBuild *build);
extern bool sift_rs_proj_merge_part_cb(Relation heap, Relation index, const SiftDerivedBase *base, const void *opaque, const SiftDerivedSourcePart *src, const SiftDerivedLedger *previous, SiftDerivedBuild *build);
extern bool sift_rs_proj_reuse_part_cb(Relation index, const SiftDerivedSourcePart *source, const SiftDerivedRecord *old);
extern void sift_rs_proj_hash_options_cb(Relation index, StringInfo spec);
extern uint64 sift_rs_proj_col_delta_bloom_cb(const void *spec);

typedef struct SiftF2StorReq {
	uint64		u64s[6];
	int64		i64s[2];
	double		f64s[2];
	void	   *p[8];
	uint32		u32s[8];
	int32		i32s[8];
} SiftF2StorReq;

typedef struct SiftProjOptions {
	SiftDerivedOptions common;
	int			include;
} SiftProjOptions;
typedef struct StWideCtx {
	Relation	rel;
	const SiftF2HostOps *host;
	SiftExtVec *v;
} StWideCtx;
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

extern void sift_pg_f2_stor_fast1_pg(SiftF2StorReq *r);
extern void sift_pg_f2_stor_fast_vis(SiftF2StorReq *r);
extern void sift_pg_f2_stor_fast_resown(SiftF2StorReq *r);
extern void sift_pg_f2_stor_fast_gpu(SiftF2StorReq *r);
extern void sift_pg_f2_stor_fast1_sift(SiftF2StorReq *r);
extern void sift_pg_f2_stor_fast2_wide(SiftF2StorReq *r);
extern void sift_pg_f2_stor_fast2(SiftF2StorReq *r);
extern SiftStatus sift_pg_f2_stor_op_mcxt(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op1(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op2(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op3_io(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op3(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op4(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op5(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op6(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op7(SiftF2StorReq *r, SiftErrBuf *err);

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
static void st_gbuf_subxact_cb(SubXactEvent ev, SubTransactionId ms, SubTransactionId ps, void *arg pg_attribute_unused()) { if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB) sift_r3_gbuf_on_subxact(ev == SUBXACT_EVENT_COMMIT_SUB, ms, ps); }
static void st_pref_xact_cb(XactEvent ev, void *arg pg_attribute_unused()) { if (sift_xact_is_end(ev) && st_pref_xact_fn) st_pref_xact_fn(); }
static void st_pref_subxact_cb(SubXactEvent ev, SubTransactionId m pg_attribute_unused(), SubTransactionId p pg_attribute_unused(), void *arg pg_attribute_unused()) { if (ev == SUBXACT_EVENT_ABORT_SUB && st_pref_subxact_fn) st_pref_subxact_fn(); }
static void st_copy_page_img(char *img, int p pg_attribute_unused(), const BlockNumber *b pg_attribute_unused(), int n pg_attribute_unused(), void *arg) { memcpy(img, arg, BLCKSZ); }
static void st_drop_row_cb(const SiftRowBuf *rb, int col, int row, void *arg) { if (rb->xpay && rb->xpay[col] && rb->xpay[col][row]) ((StWideCtx *) arg)->host->release_wide_ref(((StWideCtx *) arg)->rel, rb->xpay[col][row], rb->xplen[col][row], ((StWideCtx *) arg)->v); }
static bool
st_drop_cols_cb(const SiftGranuleView *v pg_attribute_unused(), int col pg_attribute_unused(), uint16 row pg_attribute_unused(), const char *ref, uint32 len, void *arg) {
	((StWideCtx *) arg)->host->release_wide_ref(((StWideCtx *) arg)->rel, ref, len, ((StWideCtx *) arg)->v);
	return false;
}
static bool st_same_shard(const SiftCombHdr *a, const SiftCombHdr *b) { return ((const SiftL0GcSlot *) a)->h.part_id == ((const SiftL0GcSlot *) b)->h.part_id && ((const SiftL0GcSlot *) a)->h.shard_id == ((const SiftL0GcSlot *) b)->h.shard_id && RelFileLocatorEquals(((const SiftL0GcSlot *) a)->h.locator, ((const SiftL0GcSlot *) b)->h.locator); }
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

extern Datum sift_rs_approx_quantile_sql(FunctionCallInfo fcinfo, bool scalar);
Datum sift_approx_percentile(PG_FUNCTION_ARGS) { return sift_rs_approx_quantile_sql(fcinfo, true); }
Datum sift_approx_quantiles(PG_FUNCTION_ARGS) { return sift_rs_approx_quantile_sql(fcinfo, false); }

static const relopt_parse_elt st_proj_relopt_tab[] = {SIFT_DERIVED_RELOPTS(SiftProjOptions, common), {"include", RELOPT_TYPE_ENUM, offsetof(SiftProjOptions, include)}};
static bytea *
st_proj_options(Datum opts, bool validate) {
	static relopt_kind kind;
	static relopt_enum_elt_def inc[] = {{"auto", 0}, {"explicit", 1}, {"all", 2}, {NULL, 0}};
	if (kind == 0) {
		kind = sift_derived_register_options();
		add_enum_reloption(kind, "include", "Columns to store besides the keys", inc, 0, NULL, ShareUpdateExclusiveLock);
	}
	return sift_derived_parse_options(opts, validate, kind, sizeof(SiftProjOptions), st_proj_relopt_tab, lengthof(st_proj_relopt_tab));
}
const SiftDerivedOps sift_proj_derived_ops = {.kind = SIFT_AM_PROJ, .options = st_proj_options, .ordered = true, .include = true, .parallel = true, .validate = sift_rs_proj_validate, .prepare = sift_rs_proj_prepare, .build_part = sift_rs_proj_build_part_cb, .merge_part = sift_rs_proj_merge_part_cb, .reuse_part = sift_rs_proj_reuse_part_cb, .hash_options = sift_rs_proj_hash_options_cb, .col_delta_bloom = sift_rs_proj_col_delta_bloom_cb, .relocate_tail = sift_derived_move_idle_tail};
Datum
sift_proj_handler(PG_FUNCTION_ARGS) {
	PG_RETURN_POINTER(sift_derived_routine(&sift_proj_derived_ops));
}

#ifdef SIFT_TESTING
extern const void *sift_proj_test_reloptions(const relopt_parse_elt **tab, int *n);
extern void sift_rs_vac_remap_stats_take(uint64 *checks_out, uint64 *dv_reads_out);
extern SiftStatus sift_r3_uniq_shm_test_active(int64 *out, SiftErrBuf *err);
extern SiftStatus sift_r3_uniq_shm_test_sweep(int stripe, SiftErrBuf *err);
extern int32 sift_rs_test_uniq_shm_fill(int32 stripe, int32 n, uint32 xid);
extern bool sift_rs_test_uniq_shm_reserve_one(int32 stripe, uint32 xid);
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
sift_pg_f2_stor_fast1_pg(SiftF2StorReq *r) {
	int32		k = r->i32s[0];
	if (k == 0)
		*r = (SiftF2StorReq) {.p = {TopTransactionContext}, .u64s = {SharedInvalidMessageCounter, TransamVariables->xactCompletionCount}, .u32s = {GetCurrentCommandId(false), GetCurrentSubTransactionId(), InterruptHoldoffCount, 0}, .i32s = {0, temp_file_limit, (int32) SIFT_RETRY_TRIES, IsolationIsSerializable()}};
	else if (k == 1 || k == 2)
		r->i32s[1] = k == 1 ? pglz_compress(ST_C(char, r->p[0]), r->i32s[1], ST_M(char, r->p[1]), PGLZ_strategy_always) : pglz_decompress(ST_C(char, r->p[0]), r->i32s[1], ST_M(char, r->p[1]), r->i32s[2], true);
	else if (k == 4)
		*r = (SiftF2StorReq) {.u32s = {((Snapshot) r->p[0])->xmin}, .i32s = {k, (int32) ((Snapshot) r->p[0])->snapshot_type, IsMVCCSnapshot((Snapshot) r->p[0])}};
	else if (k == 6) {
		const struct varlena *pa = (const struct varlena *) DatumGetPointer((Datum) r->u64s[0]);
		const struct varlena *pb = (const struct varlena *) DatumGetPointer((Datum) r->u64s[1]);
		struct varatt_external ea, eb;
		if (!VARATT_IS_EXTERNAL(pa) && !VARATT_IS_EXTERNAL(pb))
			r->i32s[1] = VARSIZE_ANY(pa) == VARSIZE_ANY(pb) && memcmp(pa, pb, VARSIZE_ANY(pa)) == 0;
		else if (!VARATT_IS_EXTERNAL_ONDISK(pa) || !VARATT_IS_EXTERNAL_ONDISK(pb))
			r->i32s[1] = 0;
		else {
			VARATT_EXTERNAL_GET_POINTER(ea, pa);
			VARATT_EXTERNAL_GET_POINTER(eb, pb);
			r->i32s[1] = memcmp(&ea, &eb, sizeof(ea)) == 0;
		}
	}
}

void sift_pg_f2_stor_fast_vis(SiftF2StorReq *r) {
	r->i32s[1] = r->i32s[1] == 0 ? TransactionIdIsCurrentTransactionId(r->u32s[0]) : r->i32s[1] == 1 ? (TransactionIdIsCurrentTransactionId(r->u32s[0]) || TransactionIdIsInProgress(r->u32s[0])) : r->i32s[1] == 2 ? sift_xid_snapshot_sees((Snapshot) r->p[0], r->u32s[0], r->u32s[1], r->i32s[2] != 0) : sift_xid_visible_cached(ST_M(SiftXidCache, r->p[0]), r->u32s[0], r->u32s[1], r->i32s[2] != 0);
}
void sift_pg_f2_stor_fast_resown(SiftF2StorReq *r) {
	if (r->i32s[2] == 3) {
		sift_xact_touch();
		if (!st_gbuf_xact_hooked) {
			sift_xact_callback(st_gbuf_xact_cb, NULL);
			sift_subxact_callback(st_gbuf_subxact_cb, NULL);
			st_gbuf_xact_hooked = true;
		}
		return;
	}
	const ResourceOwnerDesc *d = r->i32s[1] ? &st_gbuf_hold_desc : &st_pin_hold_desc;
	if (r->i32s[2] == 0) {
		ResourceOwnerEnlarge(CurrentResourceOwner);
		ResourceOwnerRemember(CurrentResourceOwner, PointerGetDatum(r->p[0]), d);
	}
	else if (r->i32s[2] == 1)
		ResourceOwnerForget(CurrentResourceOwner, PointerGetDatum(r->p[0]), d);
	else
		ResourceOwnerEnlarge(CurrentResourceOwner);
}
void sift_pg_f2_stor_fast_gpu(SiftF2StorReq *r) {
	*r = (SiftF2StorReq) {.p = {NULL, (void *) &sift_f2_gpu_ops, NULL, NULL, NULL, (void *) &st_anchors}, .u32s = {0, 0, 0, (uint32) sift_shm_my_procno()}, .i32s = {sift_format_version}};
}
void sift_pg_f2_stor_fast1_sift(SiftF2StorReq *r) {
	int32		k = r->i32s[0];
	if (k == 3) {
		Relation	rel = (Relation) r->p[0];
		int			inc = rel->rd_options ? ((const SiftProjOptions *) rel->rd_options)->include : 0;
		if (r->p[1])
			*ST_M(RelFileLocator, r->p[1]) = rel->rd_locator;
		*r = (SiftF2StorReq) {.p = {rel, (void *) RelationGetRelationName(rel), rel->rd_index ? (void *) rel->rd_index->indkey.values : NULL, rel->rd_index ? (void *) rel->rd_indcollation : NULL, rel->rd_index ? (void *) rel->rd_indoption : NULL}, .u32s = {RelationGetNumberOfBlocks(rel), RelationGetRelid(rel), sift_f2_rel_hash(rel), rel->rd_rel->relam, rel->rd_index ? rel->rd_index->indrelid : InvalidOid}, .i32s = {k, rel->rd_rel->relpersistence, rel->rd_rel->relkind, rel->rd_index ? rel->rd_index->indnatts : 0, rel->rd_index ? IndexRelationGetNumberOfKeyAttributes(rel) : 0, rel->rd_index && rel->rd_index->indisunique, rel->rd_index && rel->rd_index->indnullsnotdistinct, rel->rd_index ? (inc == 0 ? IndexRelationGetNumberOfAttributes(rel) == IndexRelationGetNumberOfKeyAttributes(rel) : inc == 2) : 0}};
	}
	else if (k == 5)
		r->i32s[1] = r->i32s[1] == 4 ? (sift_compact_fold != NULL && sift_compact_fold->folds_granule(r->p[0], r->u64s[0], r->u32s[0])) : r->i32s[1] == 5 ? sift_col_is_index((Relation) r->p[0]) : r->i32s[1] == 6 ? bms_next_member(ST_C(Bitmapset, r->p[0]), r->i32s[2]) : bms_is_member(r->i32s[2], ST_C(Bitmapset, r->p[0]));
	else if (k == 7)
		r->u32s[0] = sift_aggk->mask_and_gran(ST_M(uint64, r->p[0]), ST_C(uint64, r->p[1]), ST_C(uint64, r->p[2]), (uint16) r->u32s[0]);
	else if (k == 8) {
		TupleDesc	td = RelationGetDescr((Relation) r->p[0]);
		Form_pg_attribute a = r->i32s[1] >= 0 && r->i32s[1] < td->natts ? TupleDescAttr(td, r->i32s[1]) : NULL;
		*r = (SiftF2StorReq) {.p = {r->p[0], a ? (void *) NameStr(a->attname) : NULL, (void *) a}, .u32s = {a ? a->atttypid : InvalidOid, a ? (uint32) a->atttypmod : 0}, .i32s = {k, td->natts, a ? a->attlen : 0, a ? a->attbyval : 0, a ? a->attisdropped : 1, a ? type_is_array(a->atttypid) : 0, a ? sift_f2_attr_has_leaf(a) : 0}};
	}
	else if (k == 9) {
		Relation	idx = (Relation) r->p[0];
		Form_pg_index ix = idx->rd_index;
		*r = (SiftF2StorReq) {.i32s = {k, ix && ix->indisvalid && ix->indisready && ix->indislive && heap_attisnull(idx->rd_indextuple, Anum_pg_index_indpred, NULL) && (!ix->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(idx->rd_indextuple->t_data), TransactionXmin)) && !sift_index_quarantined(idx), sift_col_is_index(idx) ? sift_col_format_major(idx) : 0, sift_derived_kind(idx->rd_rel->relam), sift_tbl_is_table(idx)}};
	}
}

void
sift_pg_f2_stor_fast2(SiftF2StorReq *r) {
	int32		k = r->i32s[0];
	{
		if (k <= 2)
			k == 0 ? LWLockInitialize((LWLock *) r->p[0], r->i32s[1]) : k == 1 ? LWLockAcquire((LWLock *) r->p[0], r->i32s[1] ? LW_EXCLUSIVE : LW_SHARED) : LWLockRelease((LWLock *) r->p[0]);
		else if (k == 3) {
#if PG_VERSION_NUM >= 190000
			R3DsmInitFn prev = st_dsm_init_cb;
			st_dsm_init_cb = (R3DsmInitFn) r->p[1];
			r->p[2] = sift_dsm_try(ST_C(char, r->p[0]), (Size) r->u64s[0], st_dsm_init_cb ? st_dsm_init_shim : NULL);
			st_dsm_init_cb = prev;
#else
			r->p[2] = sift_dsm_try(ST_C(char, r->p[0]), (Size) r->u64s[0], (R3DsmInitFn) r->p[1]);
#endif
		}
		else if (k == 4)
			r->i32s[1] ? sift_shm_lock(&sift_part_stripes()[r->u32s[0]].lock) : sift_shm_unlock(&sift_part_stripes()[r->u32s[0]].lock);
		else if (k == 5) {
			Oid			b = r->i32s[1] == 2 ? getBaseType(r->u32s[0]) : InvalidOid;
			r->i32s[1] == 0 ? (void) (r->i32s[2] = sift_tranche_new(ST_C(char, r->p[0]))) : r->i32s[1] == 1 ? sift_tranche_register(r->i32s[2], ST_C(char, r->p[0])) : (void) (r->i32s[2] = (b == BOOLOID || b == INT2OID || b == INT4OID || b == INT8OID || b == DATEOID || b == TIMESTAMPOID || b == TIMESTAMPTZOID || b == UUIDOID || b == NUMERICOID) ? 1 : (b == TEXTOID || b == VARCHAROID) ? (int32) get_collation_isdeterministic(r->u32s[1]) : 0);
		}
		else if (k == 6) {
			if (r->i32s[1] == 0)
				UnlockPage((Relation) r->p[0], r->u32s[0], ExclusiveLock);
			else if (r->i32s[1] == 1 || r->i32s[1] == 2)
				r->i32s[2] = r->i32s[1] == 1 ? ConditionalLockPage((Relation) r->p[0], SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock) : sift_part_lock_acquire((Relation) r->p[0], r->u64s[0], r->i32s[2] == 0 ? SIFT_PART_COMPACT : SIFT_PART_CHANGE, ExclusiveLock, r->i32s[3] != 0);
			else if (r->i32s[1] == 3)
				SIFT_F2_GATE(SIFT_F2_GATE_UNIQ_ABORT);
			else if (r->i32s[1] == 4)
				SIFT_STEP(UNIQUE_BUCKET_UNLINK);
			else if (r->i32s[1] == 5 || r->i32s[1] == 6) {
#ifdef SIFT_TESTING
				r->i32s[1] == 5 ? (void) (r->i32s[2] = sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "sift_uniq_owned") != NULL) : r->i32s[2] == 0 ? (void) (sift_test_dv_full_loads++) : (void) (sift_test_dv_v2_neg_hits++);
#else
				r->i32s[2] = 0;
#endif
			}
		}
		else if (k == 8) {
			int32		s = r->i32s[1];
			if (s == 0)
				r->i32s[2] ? (void) (sift_cf_cc_stats.node[Min(r->u32s[0], lengthof(sift_cf_cc_stats.node) - 1)]++) : (void) (sift_cf_cc_stats.declined++);
			else if (s == 7 || s == 9 || s == 11 || s == 12 || s == 13)
				s == 7 ? sift_spool_close(ST_M(SiftSpool, r->p[0])) : s == 9 ? sift_agg_vis_free(ST_M(AggVisMap, r->p[0])) : s == 11 ? sift_cache_stats_note((SiftCacheClass) r->i32s[2], r->i32s[3] != 0) : s == 12 ? sift_part_desc_set_exact_mask(ST_M(SiftPartDesc, r->p[0]), r->p[1], r->u64s[0], r->i32s[2] != 0) : sift_lru_hold(ST_M(SiftLruHold, r->p[0]));
			else if (s == 6 && BufferIsValid((Buffer) r->i32s[2]))
				ReleaseBuffer((Buffer) r->i32s[2]);
			else if (s == 8 || s == 10)
				r->u64s[0] = s == 8 ? (uint64) (int64) sift_f2_delta_attnum(ST_C(SiftF2Store, r->p[0]), r->i32s[2]) : sift_cd_att_bit((AttrNumber) r->i32s[2]);
		}
	}
}

void sift_pg_f2_stor_fast2_wide(SiftF2StorReq *r) {
	int32		k = r->i32s[0], s = r->i32s[1];
	if (k == 7) {
#ifdef SIFT_TESTING
		if (s >= 1 && s <= 10)
			sift_phase_visit(s == 1 ? sift_resource_id(col_agg_totals, builder_grow_visits, count) : s == 2 ? sift_resource_id(col_agg_totals, part_begin_visits, count) : s == 3 ? sift_resource_id(col_agg_totals, gran_has_exc_visits, count) : s == 4 ? sift_resource_id(col_agg_totals, gran_sum_i64_visits, count) : s == 5 ? sift_resource_id(col_agg_totals, add_granule_visits, count) : s == 6 ? sift_resource_id(col_agg_totals, part_finish_visits, count) : s == 7 ? sift_resource_id(col_agg_totals, totals_validate_visits, count) : s == 8 ? sift_resource_id(col_agg_totals, totals_check_visits, count) : s == 9 ? sift_resource_id(col_agg_totals, totals_find_visits, count) : sift_resource_id(col_agg_totals, part_join_visits, count));
		else if (s >= 20 && s <= 22)
			sift_phase_visit(s == 20 ? sift_resource_id(col_granule_refresh, find_visits, count) : s == 21 ? sift_resource_id(col_granule_refresh, read_visits, count) : sift_resource_id(col_granule_refresh, serialize_visits, count));
#endif
		if (s == 30)
			sift_phase_visit(sift_resource_id(col_compact_plan, marks_overlap_visits, count));
		else if (s >= 40 && s <= 43)
			sift_phase_visit(s == 40 ? sift_resource_id(col_stage_decode, l0_batch_tids_visits, count) : s == 41 ? sift_resource_id(col_stage_decode, skip_compact_row_visits, count) : s == 42 ? sift_resource_id(col_stage_decode, compact_children_visits, count) : sift_resource_id(col_stage_decode, l0_batch_tid_bounds_visits, count));
		else if (s == 50 || s == 51)
			sift_phase_visit(s == 50 ? sift_resource_id(col_unique_fold, refresh_refs_visits, count) : sift_resource_id(col_unique_probe, candidate_parts_visits, count));
	}
	else if (k == 8)
		s == 1 ? sift_ios_wide_note_stream() : s == 2 ? sift_ios_wide_note_disk(r->u64s[0]) : s == 3 ? sift_bulk_abort(ST_M(SiftPartBulkWriter, r->p[0]), r->u32s[0]) : s == 4 ? sift_bulk_run_abort(ST_M(SiftBulkRun, r->p[0])) : (void) (r->u64s[0] = (uint64) ST_C(SiftPartBulkWriter, r->p[0])->n);
	else {
		const SiftF2Store *st = ST_C(SiftF2Store, r->p[0]);
		*r = s == 0 ? (SiftF2StorReq) {.p = {(void *) st, (void *) st->host, (void *) st->schema, (void *) st->kinds, (void *) st->hints, (void *) st->scales, (void *) st->leaf_attno, (void *) st->att_first}, .u32s = {st->schema_hash, st->host ? (uint32) st->host->am_kind : 0}, .i32s = {k, st->ncols, st->natts, st->host && st->host->release_wide_ref, st->host && st->host->build_col_remap, st->host && st->host->build_col_map, st->host && st->host->read_wide_blob, st->host && st->host->needs_heap_vet}} : (SiftF2StorReq) {.p = {(void *) st->path_first, (void *) st->key_leaf, (void *) st->parent, (void *) &st->spec}};
	}
}

/* ---- Fallible SIFT_HOST_TRY-guarded leaf dispatchers ---- */
SiftStatus
sift_pg_f2_stor_op_mcxt(SiftF2StorReq *r, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		int32		k = r->i32s[0];
		if (k == 0 || k == 1) {
			void	   *p = k == 0 ? MemoryContextAllocHuge(r->p[0] ? (MemoryContext) r->p[0] : CurrentMemoryContext, r->u64s[0] ? (Size) r->u64s[0] : 1) : repalloc_huge(r->p[0], r->u64s[0] ? (Size) r->u64s[0] : 1);
			if (k == 0 && r->i32s[1] && r->u64s[0])
				memset(p, 0, (Size) r->u64s[0]);
			r->p[1] = p;
		}
		else if (k == 2)
			r->p[2] = r->i32s[1] == 0 ? (void *) sift_mem_allocset_create(r->p[0] ? (MemoryContext) r->p[0] : CurrentMemoryContext, ST_C(char, r->p[1])) : r->i32s[1] == 1 ? (void *) sift_mem_allocset_exact_create((MemoryContext) r->p[0], ST_C(char, r->p[1])) : r->i32s[1] == 2 ? (void *) AllocSetContextCreateInternal((MemoryContext) r->p[0], ST_C(char, r->p[1]), ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, PIN_CX_MAX_BLOCK) : r->i32s[1] == 3 ? MemoryContextAllocZero((MemoryContext) r->p[0], (Size) r->u64s[0]) : (void *) GetMemoryChunkContext(r->p[0]);
		else if (k == 3) {
			MemoryContextCallback *cb = r->p[3] ? ST_M(MemoryContextCallback, r->p[3]) : MemoryContextAlloc((MemoryContext) r->p[0], sizeof(*cb));
			*cb = (MemoryContextCallback) {.func = (MemoryContextCallbackFunction) r->p[1], .arg = r->p[2]};
			MemoryContextRegisterResetCallback((MemoryContext) r->p[0], cb);
		}
		else if (k == 4)
			MemoryContextDelete((MemoryContext) r->p[0]);
	}
	SIFT_HOST_CATCH();
	return st;
}

static pg_attribute_always_inline void
st_op_core(uint32 op, SiftF2StorReq *r) {
	int32		k = r->i32s[0];
	Relation	rel = (Relation) r->p[0];
	if (op == 1) {
		if (k == 5) {
			st_pref_xact_fn = (void (*) (void)) r->p[0];
			st_pref_subxact_fn = (void (*) (void)) r->p[1];
			sift_xact_touch();
			sift_xact_callback(st_pref_xact_cb, NULL);
			sift_subxact_callback(st_pref_subxact_cb, NULL);
		}
		else if (k == 6) {
			BlockNumber blk = r->i32s[1] == 0 ? sift_fsm_alloc_meta_page(rel) : r->u32s[0];
			SiftXlog	x = sift_xlog_start(rel);
			memcpy(sift_xlog_register(&x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE), r->p[1], BLCKSZ);
			sift_xlog_done(&x);
			if (r->i32s[1] == 1)
				sift_maint_written(BLCKSZ);
			r->u32s[0] = blk;
		}
		else if (k == 7)
			r->i32s[1] == 0 && sift_vm_rmgr_active() ? sift_mf_xlog_init_page(rel, r->u32s[0], ST_C(char, r->p[1])) : sift_f2_pages_write(rel, &r->u32s[0], 1, st_copy_page_img, r->p[1]);
		else if (k == 8) {
			for (uint32 i = 0; i < r->u32s[0]; i++)
				(void) PrefetchBuffer(rel, MAIN_FORKNUM, ST_C(BlockNumber, r->p[1])[i]);
		}
		else if (k == 9)
			sift_col_meta_copy_inline((Page) r->p[0], (SiftPartitionEntry **) r->p[1], ST_M(int, r->p[2]));
		else if (k == 10) {
			FunctionCallInfo fc = (FunctionCallInfo) r->p[0];
			if (r->i32s[1] == 0) {
				r->u32s[0] = fc->args[0].isnull ? InvalidOid : DatumGetObjectId(fc->args[0].value);
				r->i32s[2] = (fc->args[0].isnull << 0) | (fc->args[1].isnull << 1) | (fc->args[2].isnull << 2) | (fc->args[3].isnull << 3);
				r->p[1] = fc->args[1].isnull ? NULL : text_to_cstring(DatumGetTextPP(fc->args[1].value));
				r->p[2] = fc->args[3].isnull ? NULL : text_to_cstring(DatumGetTextPP(fc->args[3].value));
				r->u64s[0] = (uint64) fc->args[2].value;
				r->f64s[0] = !fc->args[2].isnull && r->i32s[3] ? DatumGetFloat8(fc->args[2].value) : 0.0;
			}
			else if (r->i32s[1] == 1) {
				ArrayType  *a = DatumGetArrayTypeP((Datum) r->u64s[0]);
				r->i32s[2] = ARR_NDIM(a) > 1 || array_contains_nulls(a);
				if (!r->i32s[2])
					sift_deconstruct_float8_array(a, (Datum **) &r->p[1], &r->i32s[3]);
			}
			else if (r->i32s[1] == 2) {
				Datum	   *d = palloc(Max(r->i32s[2], 1) * sizeof(Datum));
				for (int i = 0; i < r->i32s[2]; i++)
					d[i] = Float8GetDatum(ST_C(double, r->p[1])[i]);
				r->u64s[0] = (uint64) PointerGetDatum(r->i32s[2] == 0 ? construct_empty_array(FLOAT8OID) : sift_construct_float8_array(d, r->i32s[2]));
			}
			else
				fc->isnull = true;
		}
	}
	else if (op == 2) {
		if (k == 0) {
			int			n = 0;
			for (OffsetNumber off = FirstOffsetNumber; off <= MaxHeapTuplesPerPage && n < r->i32s[1]; off++) {
				ItemPointerData ip;
				ItemPointerSet(&ip, r->u32s[0], off);
				if (((IndexBulkDeleteCallback) r->p[0])(&ip, r->p[1]))
					ST_M(uint64, r->p[2])[n++] = sift_f2_tid(&ip);
			}
			r->i32s[2] = n;
		}
		else if (k == 1 || k == 3 || k == 4 || k == 5)
			k == 1 ? ((SiftSparseRecordFn) r->p[0])(r->p[1], (SiftPendDelRec) {.tid = r->u64s[0], .xmax = InvalidTransactionId}) : k == 3 ? ResetExprContext(GetPerTupleExprContext(ST_M(EState, r->p[0]))) : k == 4 ? (void) (r->u32s[0] = GetCurrentTransactionId()) : LockPage(rel, r->u32s[0], ExclusiveLock);
		else if (k == 2) {
			const SiftF2DiffEnv *env = ST_C(SiftF2DiffEnv, r->p[0]);
			if (env->direct) {
				for (int a = 0; a < env->index->rd_index->indnatts; a++)
					ST_M(Datum, r->p[2])[a] = heap_getattr((HeapTuple) r->p[1], env->index->rd_index->indkey.values[a], RelationGetDescr(env->heap), &ST_M(bool, r->p[3])[a]);
				r->i32s[1] = 1;
			}
			else {
				ExprContext *ec = GetPerTupleExprContext(env->estate);
				ec->ecxt_scantuple = ExecStoreHeapTuple((HeapTuple) r->p[1], env->slot, false);
				if ((r->i32s[1] = (env->pred == NULL || ExecQual(env->pred, ec))))
					FormIndexDatum(env->info, env->slot, env->estate, ST_M(Datum, r->p[2]), ST_M(bool, r->p[3]));
			}
		}
		else if (k == 6 || k == 7 || k == 11)
			r->p[2] = k == 6 ? (void *) sift_f2_pred_i64_set(ST_M(SiftPredSet, r->p[0]), ST_C(SiftColPred, r->p[1]), &r->u32s[0]) : k == 7 ? (void *) sift_range_zone_read(rel, ST_C(SiftPart, r->p[1]), &r->i32s[1]) : (void *) sift_col_rel_rowcxt(sift_col_rel(rel));
		else if (k == 8) {
			StringInfo	s = r->p[1] ? ST_M(StringInfoData, r->p[1]) : makeStringInfo();
			r->p[1] && r->i32s[2] == 0 ? initStringInfo(s) : appendBinaryStringInfo(s, ST_C(char, r->p[0]), r->i32s[1]);
			r->p[2] = s;
		}
		else if (k == 9) {
			SiftL0GroupCommit *gc = ST_M(SiftL0GroupCommit, r->p[0]);
			SiftCombArena ar = {.pool = &gc->pool, .slots = (char *) gc->slots, .stride = sizeof(SiftL0GcSlot)};
			StL0Adapter ad = {.fn = (SiftL0GcApplyFn) r->p[2], .ctx = r->p[3]};
			sift_comb_submit(&ar, &sift_part_stripes()[r->u32s[0]], &st_l0_ops, &ad, ST_M(SiftCombHdr, r->p[1]), (Size) r->u64s[0]);
		}
		else if (k == 10) {
			const SiftL0PageIO *io = ST_C(SiftL0PageIO, r->p[0]);
			BlockNumber blk = r->u32s[0];
			if (r->i32s[1] == 0)
				io->release(io->ctx, &blk, 1);
			else {
				const char *pg = io->read_lock(io->ctx, blk, r->i32s[1] == 1 ? SIFT_PT_PEND_DEL : SIFT_PT_L0_SLAB);
				r->i32s[1] == 1 ? (void) (r->u32s[1] = SIFT_L0_PD(pg)->prev_blk) : (void) (r->u64s[0] = SIFT_L0_SL(pg)->chain_rows);
				io->read_unlock(io->ctx, blk);
			}
		}
	}
}

static pg_attribute_always_inline void
st_op_part_tier(uint32 op, SiftF2StorReq *r) {
	int32		k = r->i32s[0];
	Relation	rel = (Relation) r->p[0];
	if (op == 3) {
		if (k == 0 || k == 1) {
			const SiftF2HostOps *host = ST_C(SiftF2Store, r->p[4])->host;
			if (host && host->release_wide_ref) {
				StWideCtx	ctx = {.rel = rel, .host = host, .v = ST_M(SiftExtVec, r->p[2])};
				k == 0 ? sift_rowbuf_visit_top_tag(ST_C(SiftRowBuf, r->p[1]), SIFT_COLTAG_WIDE_BLOB, r->i32s[1], r->i32s[1] + 1, st_drop_row_cb, &ctx) : (void) sift_granule_visit_wide(ST_C(SiftGranuleView, r->p[1]), 0, r->i32s[1], ST_C(bool, r->p[3]), r->i32s[2], r->i32s[3], st_drop_cols_cb, &ctx);
			}
		}
		else if (k >= 2 && k <= 5)
			r->u64s[0] = k == 2 ? (uint64) (uintptr_t) ST_C(SiftF2Store, r->p[1])->host->build_col_remap(ST_C(SiftF2Store, r->p[1]), rel, ST_C(SiftPart, r->p[2]), CurrentMemoryContext) : k == 3 ? (uint64) (uintptr_t) ST_C(SiftF2Store, r->p[1])->host->build_col_map(ST_C(SiftF2Store, r->p[1]), rel, ST_C(SiftPart, r->p[2]), (MemoryContext) r->p[4]) : k == 4 ? (uint64) ST_C(SiftF2Store, r->p[1])->host->read_wide_blob(rel, ST_C(char, r->p[2]), r->u32s[0], JSONBOID, -1, (MemoryContext) r->p[3]) : (uint64) ST_C(SiftF2Store, r->p[1])->host->needs_heap_vet(ST_C(SiftF2Store, r->p[1]), ST_C(SiftColMetaPageData, r->p[2]));
		else if (k == 6 || k == 7)
			k == 6 ? sift_derived_request_for_base(rel) : sift_manifest_merge(rel, r->u64s[0], ST_C(uint8, r->p[1]), r->u64s[1], ST_C(uint8, r->p[2]));
	}
	else if (op == 30) {
		if (k == 10 || k == 12)
			k == 10 ? sift_ios_exec_slices(rel, ST_C(SiftBlockReq, r->p[1]), r->u32s[0], ST_C(SiftCopySlice, r->p[2]), ST_M(char, r->p[3]), SIFT_PT_DATA, r->u64s[0], r->u32s[1], (SiftIoMode) r->i32s[1]) : sift_colz_require(r->i32s[1], "wide block");
		else if (k == 8) {
			Buffer		buf = sift_blk_read(rel, r->u32s[0], SIFT_BUF_LOCK_SHARE);
			sift_page_expect(rel, BufferGetPage(buf), r->u32s[0], SIFT_PT_DATA, r->u64s[0], r->u32s[1]);
			memcpy(r->p[1], SiftPageGetData(BufferGetPage(buf)), SIFT_PAGE_PAYLOAD);
			UnlockReleaseBuffer(buf);
		}
		else if (k == 9) {
			const SiftPart *part = ST_C(SiftPart, r->p[1]);
			if (r->i32s[1] == 0)
				sift_ios_begin_range(ST_M(SiftExtentReadStream, r->p[2]), rel, part->extents, part->pagestart, part->hdr.total_extents, r->u64s[0], r->u64s[1], SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, part->io_mode);
			else if (r->i32s[1] == 1) {
				Buffer		buf = sift_ios_next(ST_M(SiftExtentReadStream, r->p[2]), NULL);
				r->i32s[2] = BufferIsValid(buf);
				if (r->i32s[2]) {
					memcpy(r->p[3], SiftPageGetData(BufferGetPage(buf)), SIFT_PAGE_PAYLOAD);
					r->u32s[0] = BufferGetBlockNumber(buf);
					UnlockReleaseBuffer(buf);
				}
			}
			else
				sift_ios_end(ST_M(SiftExtentReadStream, r->p[2]));
		}
		else if (k == 11)
			sift_ios_wide_read_block(&(SiftBlockCacheKey) {.locator = rel->rd_locator, .header_blk = r->u32s[0], .part_id = r->u32s[1], .part_gen = r->u64s[0], .stream_id = r->u32s[2], .block_idx = r->u32s[3], .cacheable = r->i32s[1] != 0, .cache_put = r->i32s[2] != 0}, r->u32s[4], r->u32s[5], ST_M(char, r->p[1]), (uint32 (*) (void *, char *, uint32)) r->p[2], r->p[3]);
	}
	else if (op == 4) {
		if (k == 0)
			SIFT_POINT(ST_C(char, r->p[0]));
		else if (k == 1 || k == 3 || k == 8 || k == 10 || k == 14)
			k == 1 ? ((void (*) (void *, uint64, uint64, char *)) r->p[0])(r->p[1], r->u64s[0], r->u64s[1], ST_M(char, r->p[2])) : k == 3 ? sift_preagg_cell_counts_build_sec((uint16) r->u32s[0], ST_M(SiftSecInput, r->p[0]), ST_M(int, r->p[1])) : k == 8 ? sift_bulk_run_write(ST_M(SiftBulkRun, r->p[0]), r->u32s[0], (Page) r->p[1]) : k == 10 ? sift_page_expect(rel, (Page) r->p[1], r->u32s[0], (uint16) r->u32s[1], r->u64s[0], r->u32s[2]) : r->i32s[1] == 0 ? (void) (r->p[0] = sift_spool_budget(r->u64s[0])) : r->i32s[1] == 1 ? sift_spool_write(ST_M(SiftSpool, r->p[0]), r->p[1], (Size) r->u64s[0]) : r->i32s[1] == 2 ? sift_spool_read(ST_M(SiftSpool, r->p[0]), r->p[1], (Size) r->u64s[0]) : r->i32s[1] == 3 ? sift_spool_rewind(ST_M(SiftSpool, r->p[0])) : sift_buffile_close((BufFile *volatile *) r->p[0]);
		else if (k == 2 || k == 4 || k == 5)
			r->i32s[1] = k == 2 ? (ST_C(SiftPartAdmission, r->p[1])->before_write ? ST_C(SiftPartAdmission, r->p[1])->before_write(rel, r->u64s[0], ST_C(SiftPartAdmission, r->p[1])->arg) : sift_maint_step_can_write_since(sift_f2_step_budget(), r->u64s[0], true, ST_C(SiftPartAdmission, r->p[1])->started)) : k == 4 ? sift_bulk_run_eligible(rel) : sift_fsm_try_bulk_extent(rel, r->u32s[0], ST_M(SiftExtent, r->p[1]));
		else if (k == 6) {
			SiftPartBulkWriter *w = palloc(sizeof(*w));
			SiftBulkRun *run = r->i32s[2] ? sift_bulk_run_start_fresh(rel, ST_C(SiftExtent, r->p[1]), r->i32s[1]) : r->i32s[3] ? sift_bulk_run_begin(rel, ST_C(SiftExtent, r->p[1]), r->i32s[1]) : NULL;
			if (!run)
				sift_bulk_extend(rel, ST_C(SiftExtent, r->p[1]), r->i32s[1]);
			sift_bulk_begin(w, rel);
			r->p[2] = w;
			r->p[3] = run;
		}
		else if (k == 7) {
			r->i32s[1] = r->p[1] && sift_bulk_run_fresh(ST_M(SiftBulkRun, r->p[1]), r->u32s[0]);
			r->p[2] = (char *) (r->i32s[1] ? sift_bulk_run_page(ST_M(SiftBulkRun, r->p[1])) : sift_bulk_page(ST_M(SiftPartBulkWriter, r->p[0]), r->u32s[0]));
		}
		else if (k == 9) {
			sift_bulk_end(ST_M(SiftPartBulkWriter, r->p[0]));
			if (r->p[1])
				sift_bulk_run_end(ST_M(SiftBulkRun, r->p[1]));
		}
		else if (k == 11) {
			off_t		o = 0;
			BufFileTell((BufFile *) r->p[0], &r->i32s[1], &o);
			BufFileWrite((BufFile *) r->p[0], r->p[1], (Size) r->u64s[0]);
			r->i64s[0] = (int64) o;
		}
		else if (k == 12) {
			int32		s = r->i32s[1];
			if (s == 0 || s == 1 || s == 2)
				r->p[1] = s == 0 ? (void *) DatumGetJsonbP(PointerGetDatum(r->p[0])) : s == 1 ? (void *) sift_dyn_deserialize(r->p[0], r->u64s[0]) : (void *) sift_dyn_builder_create(ST_C(SiftDynConfig, r->p[0]));
			else if (s == 3)
				sift_dyn_builder_free(ST_M(SiftDynBuilder, r->p[0]));
			else if (s == 4) {
				MemoryContext cur = CurrentMemoryContext;
				SiftDynPart *dp = sift_dyn_builder_finish(ST_M(SiftDynBuilder, r->p[0]));
				MemoryContextSwitchTo((MemoryContext) r->p[1]);
				r->p[2] = r->i32s[2] ? sift_dyn_serialize_zones(dp, &r->u64s[0]) : sift_dyn_serialize(dp, &r->u64s[0]);
				MemoryContextSwitchTo(cur);
				sift_dyn_part_free(dp);
			}
			else
				sift_dyn_builder_add_jsonb(ST_M(SiftDynBuilder, r->p[0]), ST_M(Jsonb, r->p[1]));
		}
		else if (k == 13) {
			Jsonb	   *jb = ST_M(Jsonb, r->p[1]);
			JsonbValue	v;
			JsonbExtractScalar(&jb->root, &v) ? sift_dyn_builder_put_jbv(ST_M(SiftDynBuilder, r->p[0]), ST_C(char, r->p[2]), r->u32s[0], &v) : sift_dyn_builder_put_raw_json(ST_M(SiftDynBuilder, r->p[0]), ST_C(char, r->p[2]), r->u32s[0], JsonContainerIsArray(&jb->root) ? SIFT_DYN_ARRAY : SIFT_DYN_OBJECT, (const char *) &jb->root, VARSIZE_ANY_EXHDR(jb));
		}
	}
	else if (op == 5) {
		SiftTierPolicy pol;
		SiftTierErr terr = {0};
		char		key[160];
		if (k == 0)
			r->p[1] = (void *) sift_tier_refs(rel, &r->i32s[1]);
		else if (k == 1) {
			sift_tier_policy_by_id(rel, ST_C(SiftTierPartRef, r->p[1])->policy_id, &pol);
			sift_tier_ref_key(key, sizeof(key), pol.scope_id, ST_C(SiftTierPartRef, r->p[1]));
			r->i32s[1] = (int32) sift_tier_check_object(sift_tier_backend(&pol), key, ST_C(SiftTierPartRef, r->p[1]), &terr);
			strlcpy(ST_M(char, r->p[2]), terr.msg, (Size) r->u64s[0]);
		}
		else if (k == 2) {
			strlcpy(terr.msg, ST_C(char, r->p[0]), sizeof(terr.msg));
			sift_tier_raise((SiftTierStatus) r->i32s[1], &terr, ST_C(char, r->p[1]));
		}
		else if (k == 3) {
			SiftTierPartRef ref;
			SiftTierRemote *rem = NULL;
			SiftTierStatus tst;
			if (!sift_tier_ref_find(rel, r->u64s[0], &ref))
				SIFT_DAMAGE_DATA(rel, errmsg("sift index \"%s\": part %llu is in object storage and the tier directory has no ref for it", RelationGetRelationName(rel), (unsigned long long) r->u64s[0]));
			sift_tier_policy_by_id(rel, ref.policy_id, &pol);
			sift_tier_ref_key(key, sizeof(key), pol.scope_id, &ref);
			if ((tst = sift_tier_remote_open(&(SiftTierVia) {.be = sift_tier_backend(&pol), .cache = sift_tier_cache(&pol)}, key, &ref, &rem, &terr)) != SIFT_TIER_OK)
				sift_tier_raise(tst, &terr, "cannot open a part in object storage");
			*r = (SiftF2StorReq) {.p = {rel, (void *) rem->image, rem}, .u32s = {rem->hdr.header_len, rem->ref.part_id}};
		}
		else if (k == 4 || k == 5) {
			sift_tier_policy_by_id(rel, k == 4 ? ST_M(SiftTierRemote, r->p[1])->ref.policy_id : r->u32s[0], &pol);
			{
				SiftTierVia via = {.be = sift_tier_backend(&pol), .cache = sift_tier_cache(&pol)};
				if (k == 4) {
					SiftTierStatus tst = r->i32s[1] == 0 ? (r->p[2] = sift_tier_pf_open(&via, ST_M(SiftTierRemote, r->p[1])), SIFT_TIER_OK) : r->i32s[1] == 2 ? sift_tier_remote_read_ranges(&via, ST_M(SiftTierRemote, r->p[1]), ST_C(SiftByteRange, r->p[2]), r->i32s[2], ST_M(char, r->p[3]), &terr) : sift_tier_remote_read(&via, ST_M(SiftTierRemote, r->p[1]), r->u64s[0], r->u64s[1], r->p[2], &terr);
					if (tst != SIFT_TIER_OK)
						sift_tier_raise(tst, &terr, r->i32s[1] == 2 ? "cannot read ranges of a part in object storage" : "cannot read a part in object storage");
				}
				else if (via.be->ops->get_batch) {
					char		names[SIFT_TIER_FETCH_BATCH][160];
					const char *keys[SIFT_TIER_FETCH_BATCH];
					SiftTierStatus tst;
					for (int i = 0; i < r->i32s[1]; i++)
						sift_tier_ref_key(names[i], sizeof(names[i]), pol.scope_id, &ST_C(SiftTierPartRef, r->p[1])[i]);
					for (int i = 0; i < r->i32s[1]; i++)
						keys[i] = names[i];
					if ((tst = sift_tier_cache_prime(via.cache, via.be, keys, ST_C(SiftTierPartRef, r->p[1]), r->i32s[1], &terr)) != SIFT_TIER_OK)
						sift_tier_raise(tst, &terr, "cannot open parts in object storage");
				}
			}
		}
	}
}

static pg_attribute_always_inline void
st_op_gbuf_gpu_kll_proj(uint32 op, SiftF2StorReq *r) {
	int32		k = r->i32s[0];
	Relation	rel = (Relation) r->p[0];
	if (op == 6) {
		if (k == 0) {
			if (!st_pins_cx) {
				st_pins_cx = sift_cache_create_context("sift cache f2 table part pins");
				sift_cache_register(&st_pin_kind);
				f2_gbuf_register_invalidation();
			}
			r->p[0] = st_pins_cx;
		}
		else if (k == 1 || k == 5 || k == 6 || k == 7)
			k == 1 ? ((void (*) (SiftF2GranuleBuf *, int)) r->p[0])(ST_M(SiftF2GranuleBuf, r->p[1]), r->i32s[1]) : k == 6 ? (void) (*ST_M(SiftColMetaPageData, r->p[1]) = sift_col_meta_read(rel)) : k == 7 ? (void) (*ST_M(SiftF2Rel, r->p[1]) = sift_f2_store_rel(ST_C(SiftF2Store, r->p[0]))) : r->i32s[1] == 0 ? sift_vis_f2_begin(ST_M(SiftVisF2Guard, r->p[1]), rel, r->u64s[0]) : r->i32s[1] == 1 ? sift_vis_f2_part(ST_M(SiftVisF2Guard, r->p[1]), ST_C(SiftPartitionEntry, r->p[2]), ST_C(SiftPartDesc, r->p[3])) : (void) (r->i32s[2] = sift_vis_f2_current(ST_M(SiftVisF2Guard, r->p[1])));
		else if (k == 2) {
			Buffer		vm = (Buffer) r->i32s[1];
			r->u32s[1] = visibilitymap_get_status(rel, r->u32s[0], &vm);
			r->i32s[1] = (int32) vm;
			r->p[1] = BufferIsValid(vm) ? (void *) PageGetContents(BufferGetPage(vm)) : NULL;
		}
		else if (k == 3 || k == 8 || k == 9)
			r->p[2] = k == 3 ? (r->i32s[1] == 0 ? (void *) sift_tbl_f2_pending_index_head(rel, r->u64s[0], r->u32s[0], (Snapshot) r->p[1]) : (void *) sift_f2_pending_index_head(rel, r->u64s[0], r->u32s[0], (Snapshot) r->p[1], NULL)) : k == 8 ? (r->i32s[1] == 0 ? (void *) sift_plan_cache_get(rel, (MemoryContext) r->p[1]) : (void *) sift_plan_hydrated_get(rel, (MemoryContext) r->p[1])) : (void *) sift_f2_view_part_open(rel, ST_M(SiftF2Store, r->p[1]), ST_C(SiftPartDesc, r->p[2]), r->u32s[0]);
		else if (k == 4) {
			SiftTblVis	vis;
			SiftColDeltaPartMap *cm;
			sift_tbl_f2_vis_begin(&vis, rel, (Snapshot) r->p[3]);
			cm = sift_col_delta_load_part_map_view(rel, ST_C(SiftPartitionEntry, r->p[1]), ST_C(SiftPartTailView, r->p[2]), r->u64s[0], r->u32s[0], &vis, r->u64s[1]);
			r->i32s[1] = sift_col_delta_part_touches(cm, r->u64s[2]);
			sift_col_delta_part_map_free(cm);
		}
		return;
	}
	if (k == 0) {
		uint8		sc = 0;
		r->i32s[1] = sift_col_numeric_scale(ST_M(FormData_pg_attribute, r->p[0]), &sc) && sift_f2_attr_num64(ST_M(FormData_pg_attribute, r->p[0]), &sc);
	}
	else if (k == 1) {
		Oid			rid = r->u32s[0];
		char		kind = get_rel_relkind(sift_rel_must_exist(rid));
		Oid			heap = kind == RELKIND_INDEX ? IndexGetRelation(rid, false) : rid;
		AttrNumber	att = get_attnum(heap, ST_C(char, r->p[0]));
		if (kind != RELKIND_INDEX && kind != RELKIND_RELATION && kind != RELKIND_MATVIEW)
			ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a table or an index", get_rel_name(rid))));
		if (pg_class_aclcheck(heap, GetUserId(), ACL_SELECT) != ACLCHECK_OK && (att == InvalidAttrNumber || pg_attribute_aclcheck(heap, att, GetUserId(), ACL_SELECT) != ACLCHECK_OK))
			aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(get_rel_relkind(heap)), get_rel_name(heap));
		if (att == InvalidAttrNumber)
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column \"%s\" does not exist", ST_C(char, r->p[0]))));
		*r = (SiftF2StorReq) {.u32s = {heap, get_atttype(heap, att)}, .i32s = {k, (int32) kind, (int32) att}};
	}
	else if (k == 2) {
		int32		s = r->i32s[1];
		if (s == 0 || s == 1 || s == 3 || s == 5 || s == 9 || s == 10) {
			if (s == 10)
				sift_rel_must_exist(r->u32s[0]);
			r->p[1] = s == 0 ? (void *) relation_open(r->u32s[0], AccessShareLock) : s == 1 ? (void *) try_relation_open(r->u32s[0], AccessShareLock) : s == 3 ? (void *) table_open(r->u32s[0], AccessShareLock) : s == 5 ? (void *) index_open(r->u32s[0], AccessShareLock) : s == 9 ? (void *) quote_identifier(ST_C(char, r->p[0])) : (void *) quote_qualified_identifier(get_namespace_name(get_rel_namespace(r->u32s[0])), get_rel_name(r->u32s[0]));
		}
		else if (s == 2 || s == 4 || s == 6)
			s == 2 ? relation_close(rel, AccessShareLock) : s == 4 ? table_close(rel, NoLock) : index_close(rel, AccessShareLock);
		else if (s == 7) {
			List	   *l = RelationGetIndexList(rel);
			Oid		   *arr = palloc(Max(list_length(l), 1) * sizeof(Oid));
			int			n = 0;
			foreach_oid(oid, l)
				arr[n++] = oid;
			r->p[1] = arr;
			r->i32s[2] = n;
		}
		else
			r->i32s[2] = !IsolationIsSerializable() && check_enable_rls(r->u32s[0], InvalidOid, true) != RLS_ENABLED;
	}
	else if (k == 3) {
		Oid			at = r->i32s[1] ? FLOAT8OID : FLOAT8ARRAYOID;
		Datum		ps = (Datum) r->u64s[0], d;
		bool		nl = true;
		SPI_connect();
		if (SPI_execute_with_args(ST_C(char, r->p[0]), 1, &at, &ps, NULL, true, 1) != SPI_OK_SELECT || SPI_processed != 1)
			elog(ERROR, "sift: the exact quantile query failed");	/* check-errors: allow */
		d = SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 1, &nl);
		if (!nl)
			r->u64s[1] = (uint64) SPI_datumTransfer(d, r->i32s[1] != 0, r->i32s[1] ? (int) sizeof(float8) : -1);
		SPI_finish();
		r->i32s[2] = !nl;
	}
	else if (k == 4)
		r->i32s[1] = sift_preagg_index_kll(rel, r->u32s[0], (AttrNumber) r->i32s[2], GetActiveSnapshot(), ST_M(SiftKll, r->p[1]));
	else if (k == 5) {
		int32		s = r->i32s[1];
		if (s == 0) {
			sift_agg_vis_init(ST_M(AggVisMap, r->p[0]), (MemoryContext) r->p[1]);
			sift_agg_vis_set_sparse(ST_M(AggVisMap, r->p[0]), true);
		}
		else if (s == 1 || s == 5)
			s == 1 ? sift_agg_vis_fence(ST_M(AggVisMap, r->p[1]), rel, (Snapshot) r->p[2], r->u64s[0]) : (void) (SIFT_F2_GATE(SIFT_F2_GATE_KLL_VIEW), 0);
		else if (s == 3)
			r->p[5] = (void *) sift_cdi_snapshot_map((SiftDeltaPart) {rel, ST_C(SiftPartitionEntry, r->p[1]), ST_C(SiftPartTailView, r->p[2]), r->u64s[0], ST_M(SiftPart, r->p[3]), ST_M(SiftXidCache, r->p[4]), NULL});
		else
			r->i32s[2] = s == 2 ? sift_agg_vis_range_all_visible(ST_M(AggVisMap, r->p[1]), rel, ST_C(SiftPartDesc, r->p[2]), r->u64s[0], r->u64s[1], MaxBlockNumber) : s == 4 ? sift_f2_deletes_heard(rel, (Relation) r->p[1], (Snapshot) r->p[2]) : s == 6 ? (sift_col_rel(rel)->nleaves[r->i32s[3]] == 1 ? sift_col_rel(rel)->first[r->i32s[3]] : -1) : s == 7 ? ST_C(SiftColRel, r->p[1])->first[r->i32s[3]] : sift_vis_inserted(r->u32s[0], FirstCommandId, (Snapshot) r->p[0]);
	}
	else if (k == 6) {
		int32		s = r->i32s[1];
		if (s <= 2)
			r->i32s[2] = s == 0 ? sift_proj_type_supported(r->u32s[0], r->u32s[1], true) : s == 1 ? (RelationGetIndexExpressions(rel) != NIL) : sift_derived_predicate_ok(RelationGetIndexPredicate(rel), true);
		else if (s == 3 || s == 5)
			s == 3 ? (void) (*ST_M(SiftDerivedPredicate, r->p[2]) = sift_derived_predicate_begin(rel, RelationGetIndexPredicate((Relation) r->p[1]))) : sift_derived_predicate_end(ST_M(SiftDerivedPredicate, r->p[0]));
		else if (s == 4) {
			bool		unk = false;
			r->i32s[2] = sift_derived_predicate_pass(ST_M(SiftDerivedPredicate, r->p[0]), ST_C(SiftDerivedBase, r->p[1]), ST_C(SiftRowBuf, r->p[2]), r->i32s[3], &unk);
			r->i32s[4] = unk;
		}
		else if (s == 6) {
			TypeCacheEntry *tc = lookup_type_cache(getBaseType(r->u32s[0]), TYPECACHE_HASH_EXTENDED_PROC_FINFO);
			if ((r->i32s[2] = (tc != NULL && OidIsValid(tc->hash_extended_proc_finfo.fn_oid))))
				fmgr_info_copy(&ST_M(FmgrInfo, r->p[0])[r->i32s[3]], &tc->hash_extended_proc_finfo, (MemoryContext) r->p[1]);
		}
		else
			r->u64s[0] = DatumGetUInt64(FunctionCall2Coll(&ST_M(FmgrInfo, r->p[0])[r->i32s[4]], r->u32s[1], sift_col_values_datum(ST_C(SiftColDef, r->p[1]), r->u32s[0], (int16) r->i32s[2], r->i32s[3] != 0, ST_C(SiftColValue, r->p[2]), r->p[3] ? (MemoryContext) r->p[3] : CurrentMemoryContext), Int64GetDatum(0)));
	}
}

#define ST_OP_WRAP(fn, call) \
SiftStatus fn(SiftF2StorReq *r, SiftErrBuf *err) { \
	SiftStatus st; \
	SIFT_HOST_TRY(err, st) { call; } \
	SIFT_HOST_CATCH(); \
	return st; \
}
ST_OP_WRAP(sift_pg_f2_stor_op1, st_op_core(1, r))
ST_OP_WRAP(sift_pg_f2_stor_op2, st_op_core(2, r))
ST_OP_WRAP(sift_pg_f2_stor_op3_io, st_op_part_tier(30, r))
ST_OP_WRAP(sift_pg_f2_stor_op3, st_op_part_tier(3, r))
ST_OP_WRAP(sift_pg_f2_stor_op4, st_op_part_tier(4, r))
ST_OP_WRAP(sift_pg_f2_stor_op5, st_op_part_tier(5, r))
ST_OP_WRAP(sift_pg_f2_stor_op6, st_op_gbuf_gpu_kll_proj(6, r))
ST_OP_WRAP(sift_pg_f2_stor_op7, st_op_gbuf_gpu_kll_proj(7, r))
