#include "postgres/pg_storage.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"

#ifdef SIFT_TESTING
#define F2R_STRESS sift_cache_stress
#define F2R_LEGACY sift_test_legacy_part_tail
#else
#define F2R_STRESS false
#define F2R_LEGACY false
#endif
#ifdef SIFT_TESTING
SiftPlanCacheStats sift_plan_cache_stats;
bool			   sift_test_legacy_part_tail = false;
extern SiftStatus  sift_f2r_sql_rs(int32 id, FunctionCallInfo fcinfo, Datum *out, bool *isnull,
								   SiftErrBuf *err);
static Datum f2r_test_sql(int32 id, FunctionCallInfo fcinfo) {
	Datum out = 0;
	bool  isnull = false;
	SIFT_RS_CALL(NULL, sift_f2r_sql_rs(id, fcinfo, &out, &isnull, &_sift_eb));
	if (isnull)
		PG_RETURN_NULL();
	return out;
}
#define F2R_T(fn, id)                                                                            \
	PG_FUNCTION_INFO_V1(fn);                                                                     \
	Datum fn(PG_FUNCTION_ARGS)                                                                   \
	{                                                                                            \
		return f2r_test_sql((id), fcinfo);                                                       \
	}
F2R_T(sift_test_f2_init_fork_hash_agrees, 2)
F2R_T(sift_test_f2_write_cells, 3)
F2R_T(sift_test_f2_track_seal_step, 4)
F2R_T(sift_test_f2_track_seal_step_at, 5)
F2R_T(sift_test_f2_track_xid, 6)
#endif

extern uint64			   sift_f2s3_cache_oldest_rs(void *ctx);
extern bool				   sift_f2s3_cache_evict_one_rs(void *ctx);
extern void				   sift_f2s3_cache_evict_all_rs(void *ctx);
extern Size				   sift_f2s3_cache_bytes_rs(void *ctx);
extern SiftStatus		   sift_f2s3_meta_validate_rs(const uint8 *page_data, bool is_derived,
													  SiftErrBuf *err);
extern void				   sift_f2s3_meta_seal_xact_cb_rs(int event);
static SiftCacheCounts	   f2s3_plan_counts;
static const SiftCacheKind f2s3_plan_kind = {
	"col_f2_part_cache",		  sift_f2s3_cache_oldest_rs, sift_f2s3_cache_evict_one_rs,
	sift_f2s3_cache_evict_all_rs, &f2s3_plan_counts,		 sift_f2s3_cache_bytes_rs
};
static void meta_validate(Relation rel, Page page, bool for_write) {
	SiftAmKind am = sift_derived_kind(rel->rd_rel->relam);
	if (!sift_am_is_derived(am))
		am = rel->rd_rel->relkind == RELKIND_INDEX ? SIFT_AM_COL : SIFT_AM_TABLE;
	(void) sift_store_open_meta(rel, page, am, sizeof(SiftColMetaPageData), for_write);
	SIFT_RS_CALL(rel, sift_f2s3_meta_validate_rs((const uint8 *) SiftPageGetData(page),
												 sift_am_is_derived(am), &_sift_eb));
}

static Buffer
lock_meta(Relation rel, int lockmode, bool recheck pg_attribute_unused())
{
	Buffer buf;
	uint32 holdoff;
	Assert(!sift_extension_any_held());
	if (lockmode == SIFT_BUF_LOCK_EXCLUSIVE)
		sift_col_meta_plan_cache_invalidate(&rel->rd_locator);
	sift_standby_recycled_attach();
	buf = sift_blk_pin(rel, SIFT_METAPAGE_BLKNO);
#ifdef SIFT_TESTING
	if (recheck)
		SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_META);
#endif
	holdoff = InterruptHoldoffCount;
	sift_pg_lock_buffer(buf, lockmode);
	PG_TRY();
	{
		meta_validate(rel, BufferGetPage(buf), lockmode == SIFT_BUF_LOCK_EXCLUSIVE);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog){ 0 }, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return buf;
}
Buffer sift_col_meta_lock(Relation rel, int lockmode) { return lock_meta(rel, lockmode, false); }
static void meta_seal_xact_cb(XactEvent e, void *a pg_attribute_unused()) { sift_f2s3_meta_seal_xact_cb_rs((int) e); }
void f2r_count_hits(void) {
#ifdef SIFT_TESTING
	sift_plan_cache_stats.hits++;
#endif
}
void f2r_count_refreshes(void) {
#ifdef SIFT_TESTING
	sift_plan_cache_stats.refreshes++;
#endif
}
void f2r_count_builds(void) {
#ifdef SIFT_TESTING
	sift_plan_cache_stats.builds++;
#endif
}
void f2r_count_private_builds(void) {
#ifdef SIFT_TESTING
	sift_plan_cache_stats.private_builds++;
#endif
}
void f2r_count_partlists_read(void) {
#ifdef SIFT_TESTING
	sift_plan_cache_stats.partlists_read++;
#endif
}

void
f2r_visit_fingerprint(void)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, fingerprint_visits, count));
}

void
f2r_visit_admit_directory(void)
{
	sift_phase_visit(sift_resource_id(core_cache_snapshot, admit_directory_visits, count));
}

void
f2r_visit_load(void)
{
	sift_phase_visit(sift_resource_id(core_cache_snapshot, load_visits, count));
}

void
f2r_visit_plan_scope_map_get(void)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, plan_scope_map_get_visits, count));
}

void
f2r_visit_plan_scope_map_put(void)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, plan_scope_map_put_visits, count));
}
void f2r_count_unique_warm_fp_part(uint64 delta) {
#ifdef SIFT_TESTING
	sift_steps[SIFT_STEP_UNIQUE_WARM_FP_PART] += delta;
#endif
}
void f2r_count_scope_map_compare(uint64 delta) {
#ifdef SIFT_TESTING
	sift_steps[SIFT_STEP_SCOPE_MAP_COMPARE] += delta;
#endif
}
void f2r_read_leaf_dir(void) { sift_stat_add(SIFT_STAT_LEAF_DIR_READ, 1); }
typedef struct RootCacheEnv {
	uint32		  spc_oid;
	uint32		  db_oid;
	uint32		  rel_number;
	uint64		  inval;
	CommandId	  cid;
	MemoryContext memo_cx;
	uint64		  plan_id;
	bool		  is_unique;
	bool		  stress;
} RootCacheEnv;

SiftStatus f2r_cache_env(Relation rel, RootCacheEnv *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->spc_oid = rel->rd_locator.spcOid;
		out->db_oid = rel->rd_locator.dbOid;
		out->rel_number = rel->rd_locator.relNumber;
		out->inval = SharedInvalidMessageCounter;
		out->cid = GetCurrentCommandId(false);
		out->memo_cx = sift_col_plan_memo(&out->plan_id);
		out->is_unique = rel->rd_index && rel->rd_index->indisunique;
		out->stress = F2R_STRESS;
	); }

SiftStatus f2r_cache_init(MemoryContext *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*out = sift_cache_create_context("sift cache plan snapshots");
		sift_cache_register(&f2s3_plan_kind);
	); }

bool f2r_cache_note(bool hit) {
	bool counted = sift_cache_counted(&f2s3_plan_counts, hit);
	sift_cache_stats_note(SIFT_CACHE_CLS_PLAN, hit);
	return counted;
}
void f2r_cache_adopt_in(MemoryContext child, MemoryContext parent) { sift_cache_adopt_in(child, parent); }
void f2r_cache_delete_context(MemoryContext cx) { sift_cache_delete_context(cx); }
void f2r_cache_resync_context(MemoryContext cx) { sift_cache_resync_context(cx); }
void f2r_cache_retire_context(MemoryContext cx) { sift_cache_retire_context(cx); }
bool f2r_cache_commit(void) { return sift_cache_commit(); }
bool f2r_cache_room(Size bytes) { return sift_cache_room(bytes); }
Size f2r_scope_map_size(void) { return sizeof(SiftPlanScopeMap); }
Size f2r_cube_size(void) { return sizeof(SiftPreaggCubeDesc); }
typedef struct RootScopeMapKey {
	bool   loaded;
	uint16 ord;
	uint64 meta_gen;
} RootScopeMapKey;

void f2r_scope_map_key(const SiftPlanScopeMap *map, RootScopeMapKey *out) {
	out->loaded = map->loaded;
	out->ord = map->scope_ord;
	out->meta_gen = map->meta_gen;
}

#define COPY_SCOPE_LAYOUT(dst, src) \
	do { \
		(dst)->has_entity_month = (src)->has_entity_month; \
		(dst)->has_dsets = (src)->has_dsets; \
		(dst)->ndims = (src)->ndims; \
		memcpy((dst)->dims, (src)->dims, sizeof((src)->dims)); \
		(dst)->nrollups = (src)->nrollups; \
		memcpy((dst)->rollups, (src)->rollups, sizeof((src)->rollups)); \
		(dst)->has_em_day_masks = (src)->has_em_day_masks; \
		(dst)->nlist_cubes = (src)->nlist_cubes; \
		memcpy((dst)->list_cubes, (src)->list_cubes, sizeof((src)->list_cubes)); \
	} while (0)

typedef struct RootReadScopeMap {
	bool   found;
	bool   has_bins;
	uint32 schema_hash;
} RootReadScopeMap;

SiftStatus
f2r_read_scope_map(const SiftPlanScopeMap *map, int ord, uint64 meta_gen,
				   SiftScopeMapMeasures *maps, SiftF2ScopeLayout *dims, SiftScopeBaseBins *bins,
				   RootReadScopeMap *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		if (map->loaded && map->scope_ord == ord && map->meta_gen == meta_gen) {
			out->found = true;
			out->has_bins = map->has_base_bins;
			out->schema_hash = map->schema_hash;
			*maps = map->maps;
			if (bins)
				*bins = map->base_bins;
			if (dims) {
				COPY_SCOPE_LAYOUT(dims, map);
				dims->ring_cols = NULL;
				for (int q = 0; q < map->nrings; q++)
					dims->ring_cols = bms_add_member(dims->ring_cols, map->ring_cols[q]);
			}
		}
	); }

void
f2r_write_scope_map(SiftPlanScopeMap *map, int ord, uint64 meta_gen, uint32 schema_hash,
					const SiftScopeMapMeasures *maps, const SiftF2ScopeLayout *dims,
					bool has_bins, const SiftScopeBaseBins *bins)
{
	*map = (SiftPlanScopeMap){ .scope_ord = ord,
							   .loaded = true,
							   .meta_gen = meta_gen,
							   .schema_hash = schema_hash,
							   .maps = *maps,
							   .has_base_bins = has_bins };
	if (bins)
		map->base_bins = *bins;
	if (dims) {
		int k = -1;
		COPY_SCOPE_LAYOUT(map, dims);
		while (map->nrings < SIFT_SCOPE_TOPK_RINGS_CAP &&
			   (k = bms_next_member(dims->ring_cols, k)) >= 0)
			map->ring_cols[map->nrings++] = k;
	}
}

#ifdef SIFT_TESTING
typedef struct RootTestInitHash {
	Relation idx;
	uint32	 hash;
} RootTestInitHash;

SiftStatus
f2r_test_init_hash(FunctionCallInfo fcinfo, RootTestInitHash *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Buffer buf;
		out->idx = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
		buf = ReadBufferExtended(out->idx, INIT_FORKNUM, SIFT_METAPAGE_BLKNO, RBM_NORMAL, NULL);
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		out->hash = SIFT_COL_META(BufferGetPage(buf))->schema_hash;
		UnlockReleaseBuffer(buf);
	); }

#endif
#ifdef SIFT_TESTING
bool f2r_test_reset(FunctionCallInfo fcinfo) { return PG_GETARG_BOOL(0); }

#endif
#ifdef SIFT_TESTING
typedef struct RootTestTrackXid {
	Relation idx;
	Relation heap;
	Snapshot snap;
} RootTestTrackXid;

SiftStatus f2r_test_track_xid(FunctionCallInfo fcinfo, RootTestTrackXid *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->idx = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
		out->heap = table_open(out->idx->rd_index->indrelid, AccessShareLock);
		out->snap = GetActiveSnapshot();
	); }

#endif
#ifdef SIFT_TESTING
typedef struct RootTestSeal {
	Relation	idx;
	Relation	heap;
	bool		is_null;
	bool		allow_rearm;
	TimestampTz ts;
} RootTestSeal;

SiftStatus f2r_test_seal(FunctionCallInfo fcinfo, bool absolute, RootTestSeal *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (absolute && (PG_ARGISNULL(0) || PG_ARGISNULL(1)))
			out->is_null = true;
		else {
			Oid ioid = sift_rel_must_exist(PG_GETARG_OID(0));
			Oid hoid = absolute ? IndexGetRelation(ioid, true) : InvalidOid;
			out->idx = index_open(ioid, AccessShareLock);
			if (OidIsValid(hoid))
				out->heap = try_table_open(hoid, AccessShareLock);
			if (absolute) {
				out->allow_rearm = PG_GETARG_BOOL(1);
				if (!PG_ARGISNULL(2))
					out->ts = PG_GETARG_TIMESTAMPTZ(2);
			}
			else if (PG_GETARG_INT64(1) >= 0)
				out->ts = GetCurrentTimestamp() - PG_GETARG_INT64(1) * USECS_PER_SEC;
		}
	); }

#endif
SiftStatus
f2r_try_index_open(Oid oid, bool lock, Relation *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out = try_index_open(oid, lock ? AccessShareLock : NoLock));
}
void f2r_index_close(Relation rel, bool unlock) { index_close(rel, unlock ? AccessShareLock : NoLock); }
SiftStatus f2r_inspect_index(Oid oid, Relation *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation idx;
		sift_inspect_expect(oid, "sift_col", NULL);
		idx = sift_try_open_index(oid, AccessShareLock);
		if (!idx)
			sift_rel_missing(oid);
		sift_check_inspect(RelationGetRelid(idx));
		sift_inspect_require_ready(idx);
		*out = idx;
	); }

SiftStatus f2r_seal_callback(bool unreg, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (unreg)
			UnregisterXactCallback(meta_seal_xact_cb, NULL);
		else
			RegisterXactCallback(meta_seal_xact_cb, NULL);
	); }

typedef struct RootSealOpen {
	bool		  has_top_xid;
	bool		  workers_off;
	bool		  keep;
	Relation	  heap;
	Relation	  idx;
	TransactionId top_xid;
} RootSealOpen;

SiftStatus f2r_seal_open(Oid oid, RootSealOpen *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->has_top_xid = TransactionIdIsValid(GetTopTransactionIdIfAny());
		if (out->has_top_xid) {
			HeapTuple tuple;
			CommandCounterIncrement();
			tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(oid));
			if (HeapTupleIsValid(tuple)) {
				Form_pg_index index = (Form_pg_index) GETSTRUCT(tuple);
				Oid			  hoid = index->indisvalid ? index->indrelid : InvalidOid;
				ReleaseSysCache(tuple);
				out->keep = !OidIsValid(hoid);
				if (OidIsValid(hoid)) {
					out->heap = table_open(hoid, AccessShareLock);
					out->idx = index_open(oid, AccessShareLock);
					out->workers_off = sift_maint_workers_disabled();
					out->top_xid = GetTopTransactionId();
				}
			}
		}
	); }

SiftStatus f2r_seal_visible(Relation rel, TransactionId xmin, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = TransactionIdPrecedes(xmin, GetOldestNonRemovableTransactionId(rel))); }
void f2r_seal_close(Relation rel, Relation idx) {
	index_close(idx, AccessShareLock);
	table_close(rel, AccessShareLock);
}

SiftStatus
f2r_seal_snapshot(Relation rel, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		LockRelationOid(RelationGetRelid(rel), ShareRowExclusiveLock);
		PushActiveSnapshot(GetTransactionSnapshot());
	); }

void f2r_pop_snapshot(void) { PopActiveSnapshot(); }
Oid f2r_rel_id(Relation rel) { return RelationGetRelid(rel); }
typedef struct RootUpgradeInfo {
	bool   eligible;
	uint16 minor;
} RootUpgradeInfo;

SiftStatus f2r_upgrade_info(Relation rel, RootUpgradeInfo *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (sift_format_write_ceiling >= SIFT_F2_FMT_2_4 &&
			sift_format_version >= SIFT_F2_FMT_2_4 && RelationGetNumberOfBlocks(rel) &&
			sift_meta_is_f2(rel))
		{
			out->eligible = true;
			out->minor = sift_meta_resolve_minor(rel);
		}
	); }

typedef struct RootRelLocator {
	uint32 spc_oid;
	uint32 db_oid;
	uint32 rel_number;
	bool   temporary;
} RootRelLocator;

void f2r_rel_locator(Relation rel, RootRelLocator *out) {
	out->spc_oid = rel->rd_locator.spcOid;
	out->db_oid = rel->rd_locator.dbOid;
	out->rel_number = rel->rd_locator.relNumber;
	out->temporary = rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP;
}
SiftStatus f2r_manifest_version(Relation rel, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Buffer buf = lock_meta(rel, SIFT_BUF_LOCK_SHARE, true);
		*out = SIFT_COL_META(BufferGetPage(buf))->manifest_version;
		UnlockReleaseBuffer(buf);
	); }

typedef struct RootTryMetaLock {
	bool   locked;
	Buffer buf;
} RootTryMetaLock;

SiftStatus
f2r_try_meta_lock(Relation rel, bool write, RootTryMetaLock *out, SiftErrBuf *err)
{
	Buffer volatile locked_buf = InvalidBuffer;
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Buffer buf;
		if (!write)
			sift_standby_recycled_attach();
		buf = ReadBuffer(rel, SIFT_METAPAGE_BLKNO);
		out->locked = write ? ConditionalLockBuffer(buf) : sift_blk_share_now(buf);
		if (out->locked) {
			locked_buf = buf;
			meta_validate(rel, BufferGetPage(buf), write);
			out->buf = buf;
		}
		else
			ReleaseBuffer(buf);
	}
	SIFT_HOST_CATCH();
	if (status != SIFT_STATUS_OK && BufferIsValid(locked_buf)) {
		out->locked = false;
		if (!BufferIsLocal(locked_buf))
			HOLD_INTERRUPTS();
		UnlockReleaseBuffer(locked_buf);
	}

	return status;
}

SiftStatus
f2r_seal_init(Relation rel, uint32 hash, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		if (rel->rd_rel->relpersistence == RELPERSISTENCE_UNLOGGED) {
			Buffer ib =
				ReadBufferExtended(rel, INIT_FORKNUM, SIFT_METAPAGE_BLKNO, RBM_NORMAL, NULL);
			Page page;
			LockBuffer(ib, BUFFER_LOCK_EXCLUSIVE);
			page = BufferGetPage(ib);
			START_CRIT_SECTION();
			SIFT_COL_META(page)->schema_hash = hash;
			sift_meta_seal(page, SIFT_COL_META(page)->common.struct_size);
			MarkBufferDirty(ib);
			log_newpage_buffer(ib, true);
			END_CRIT_SECTION();
			UnlockReleaseBuffer(ib);
		}
	); }

SiftStatus f2r_extend_logged(Relation rel, BlockNumber blocks, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_blk_extend_logged(rel, blocks)); }

typedef void (*BuildPages)(Page, Page, Page, const void *);
SiftStatus
f2r_write_pages(Relation rel, SMgrRelation smgr, ForkNumber fork, bool use_wal, BuildPages build,
				const void *arg, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		BulkWriteState *bulk = smgr_bulk_start_smgr(rel ? RelationGetSmgr(rel) : smgr,
													rel ? INIT_FORKNUM : fork, use_wal);
		BulkWriteBuffer buf[SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS];
		for (BlockNumber b = 0; b < lengthof(buf); b++) {
			buf[b] = smgr_bulk_get_buf(bulk);
			memset(buf[b]->data, 0, BLCKSZ);
		}
		build(buf[SIFT_METAPAGE_BLKNO]->data, buf[SIFT_FIRST_SLAB_BLKNO]->data,
			  buf[SIFT_FSM_BLKNO]->data, arg);
		for (BlockNumber b = 0; b < lengthof(buf); b++)
			smgr_bulk_write(bulk, b, buf[b], true);
		smgr_bulk_finish(bulk);
	); }

typedef struct RootNewFormat {
	uint16 minor;
	Size   block_size;
	bool   modern;
} RootNewFormat;

SiftStatus f2r_new_format(SiftAmKind am, RootNewFormat *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->minor =
			sift_am_is_derived(am) ? sift_format_write_ceiling : sift_new_relation_format_minor();
		out->block_size = BLCKSZ;
		out->modern = !F2R_LEGACY;
	); }

typedef struct RootErrorNote {
	uint32		sqlstate;
	TimestampTz ts;
} RootErrorNote;

void f2r_error_note(const ErrorData *error, char *msg, Size capacity, RootErrorNote *out) {
	char		buf[SIFT_COL_MAINT_ERR_LEN * 2];
	const char *src = error->message;
	if (error->detail && error->detail[0] &&
		snprintf(buf, sizeof(buf), "%s: %s", src, error->detail) > 0)
		src = buf;
	out->sqlstate = error->sqlerrcode;
	out->ts = GetCurrentTimestamp();
	memcpy(msg, src, pg_mbcliplen(src, strlen(src), capacity - 1));
}
typedef struct RootRefreshInfo {
	TimestampTz ts;
	bool		recovery;
	bool		derived;
} RootRefreshInfo;

SiftStatus f2r_refresh_info(Relation rel, RootRefreshInfo *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid am = rel->rd_rel->relam;
		out->ts = GetCurrentTimestamp();
		out->recovery = RecoveryInProgress();
		out->derived = am == sift_catalog()->proj_am || am == sift_catalog()->preagg_am ||
					   am == sift_catalog()->scope_am;
	); }

SiftStatus f2r_clear_refresh_error(Relation rel, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (sift_maint_table())
			sift_maint_clear_job_err(sift_maint_table(), MyDatabaseId, RelationGetRelid(rel),
									 SIFT_MK_DERIVED_REFRESH);
	); }

typedef struct SiftPinPart {
	SiftF2PartPin *pin;
	SiftF2PinSlot *pin_slot;
	PartPreds pp;
	const SiftColPred *preds;
	int npreds;
	const SiftColSchema *schema;
	bool tids_unneeded;
	const void *host;
} SiftPinPart;

static void pin_replay_one(Relation rel, Snapshot snap, F2Scan *s, SiftPinReplay replay, void *rarg, const SiftPinPart *pt, uint32 g, const SiftPinReplayGranule *preloaded) {
	const SiftPartDesc *part;
	bool tu;
	struct SiftPinWin *taken;
	if (pt->host)
		return replay(rarg, pt->host, pt->pin, g);
	part = s->part;
	tu = s->tids_unneeded;
	taken = s->pinwin;
	s->pinwin = NULL;
	s->preloaded = preloaded;
	s->part = &pt->pin->desc;
	s->tids_unneeded = pt->tids_unneeded;
	PG_TRY();
	{
		if (s->part_sink)
			sift_f2_call_part_sink(s, s->part, false, &s->tids_unneeded);
		scan_span(rel, s, pt->schema, pt->pin, &pt->pp, g, g + 1, NULL, snap);
	}
	PG_FINALLY();
	{
		s->pinwin = taken;
		s->preloaded = NULL;
		s->part = part;
		s->tids_unneeded = tu;
	}
	PG_END_TRY();
}

SiftStatus
sift_f2s3_pin_win_init_cx_try(void *w_ptr, MemoryContextCallbackFunction drop_cb,
							  MemoryContext *cx_out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift pin window");
		MemoryContextCallback *cb = MemoryContextAllocZero(cx, sizeof(*cb));
#ifdef SIFT_TESTING
		sift_cfilt_shm_ensure();
#endif
		cb->func = drop_cb;
		cb->arg = w_ptr;
		MemoryContextRegisterResetCallback(cx, cb);
		*cx_out = cx;
	); }

void sift_f2s3_pin_win_release_part(SiftPinPart *c_part) {
	SiftF2PartPin *pin = c_part->pin_slot->pin;
	if (pin) {
		sift_f2_pin_slot_detach(c_part->pin_slot);
		pin->ext_holds--;
		sift_f2_pin_release(pin);
	}
}
SiftStatus sift_f2s3_pin_win_memo_new_try(SiftArena *arena, SiftStrMemo **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_arena_alloc0(arena, sizeof(SiftStrMemo), SIFT_ARENA_ALIGN)); }

SiftStatus
sift_f2s3_pin_win_attach_part_try(MemoryContext cx, const SiftColSchema *schema, SiftF2PartPin *pin,
								  const PartPreds *pp, const SiftColPred *preds, int npreds,
								  bool tids_unneeded, const void *host, SiftPinPart **c_part_out,
								  uint64 *part_gen_out, const SiftCfiltPred **pp_cf_out,
								  SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftPinPart *p = MemoryContextAllocZero(cx, sizeof(*p));
		p->pin = pin;
		p->pin_slot = MemoryContextAlloc(cx, sizeof(SiftF2PinSlot));
		sift_f2_pin_slot_attach(pin, p->pin_slot, NULL);
		pin->refcnt++;
		pin->ext_holds++;
		p->pp = *pp;
		p->pp.cd_map = NULL;
		p->preds = preds;
		p->npreds = npreds;
		p->schema = schema;
		p->tids_unneeded = tids_unneeded;
		p->host = host;
		*c_part_out = p;
		*part_gen_out = pin->part_gen;
		*pp_cf_out = pp->cf;
	); }

void
f2e_pin_eligible(const SiftColSchema *schema, const PartPreds *pp, uint32 granule, const bool *want,
				 int ncols, bool *eligible)
{
	*eligible = true;
	for (int k = 0; k < ncols; k++) {
		const SiftColDef *col = &schema->cols[k];
		if (want[k] &&
			(sift_f2_exc_has(pp->exc, pp->nexc, granule, k) ||
			 (col->path[0] && (!sift_col_def_has_kinds(col) || sift_col_def_is_wide(col)))))
		{
			*eligible = false;
			break;
		}
	}
}

SiftStatus
sift_f2s3_pin_win_take_check_try(F2Scan *s, SiftF2PartPin *pin, const PartPreds *pp, uint32 g,
								 const bool *decided, const SiftPendDelIndex *px,
								 SiftPinPartOk part_ok, void *part_arg, bool *ok_out,
								 const SiftColPred **preds_out, int *npreds_out,
								 bool *tids_unneeded_out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		bool ok = !px && !s->cands && !s->bridge && s->sink && !s->sink_maybe && !s->heap_decide &&
				  !s->survey && !sift_cdi_map_granule(pp->cd_map, g) &&
				  !(pp->sub_km && pp->sub_km->has_sub && (pp->sub_plan || pp->sub_time_use)) &&
				  part_ok(part_arg, &pin->desc);
		for (int k = 0; ok && k < s->npreds; k++)
			if (!decided[k] &&
				(!s->cf_ok[k] || (s->preds[k].op != SIFT_COLOP_KEY_EXISTS &&
								  sift_f2_exc_has(pp->exc, pp->nexc, g, s->preds[k].col))))
				ok = false;
		*ok_out = ok;
		*preds_out = s->preds;
		*npreds_out = s->npreds;
		*tids_unneeded_out = s->tids_unneeded;
	); }

SiftStatus
sift_f2s3_pin_win_table_preds_try(MemoryContext cx, const SiftColSchema *schema,
								  const SiftColPred *preds, int npreds, SiftCfiltPred **tcf_out,
								  bool **tcf_ok_out, bool *ok_out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftCfiltPred *compiled = MemoryContextAlloc(cx, Max(npreds, 1) * sizeof(*compiled));
		bool *valid = MemoryContextAllocZero(cx, Max(npreds, 1) * sizeof(bool));
		bool ok = true;
		for (int k = 0; ok && k < npreds; k++) {
			valid[k] = sift_cfilt_compile(&compiled[k], &schema->cols[preds[k].col], &preds[k]);
			ok = valid[k];
		}
		*tcf_out = compiled;
		*tcf_ok_out = valid;
		*ok_out = ok;
	); }

SiftStatus
f2e_pin_predicates(MemoryContext cx, Relation rel, const SiftColSchema *schema,
				   const SiftF2PartPin *pin, const SiftColPred *preds, SiftCfiltPred *filters,
				   const bool *valid, PartPreds *pp, const SiftVariantExcSummary *exceptions,
				   int count, int nexc, bool reuse, bool *ready, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		memset(pp, 0, sizeof(*pp));
		*ready = !pin->col_map;
		if (*ready) {
			pp->exc = exceptions;
			pp->nexc = nexc;
			if (reuse)
				pp->cf = filters;
			else if (count > 0) {
				MemoryContext old = MemoryContextSwitchTo(cx);
				pp->cf =
					memcpy(palloc(count * sizeof(*filters)), filters, count * sizeof(*filters));
				sift_f2_part_cfilt(rel, pin->part, schema, pp->exc, nexc, preds, count, valid,
								   pp->cf);
				MemoryContextSwitchTo(old);
			}
		}
	); }

SiftStatus
f2e_pin_reserve(MemoryContext cx, const SiftPinPart *part, const bool *decided, bool *want,
				SiftPinSlot *slot, Size capacity, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		for (int k = 0; k < part->npreds; k++)
			if (!decided || !decided[k])
				want[part->preds[k].col] = true;
		if (capacity > slot->slab_cap) {
			void *slab = MemoryContextAllocAligned(cx, capacity, SIFT_ARENA_ALIGN, MCXT_ALLOC_HUGE);
			if (slot->slab)
				pfree(slot->slab);
			slot->slab = slab;
			slot->slab_cap = capacity;
		}
	); }

SiftStatus f2e_pin_dicts(SiftGranuleView *view, const bool *want, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_granule_prepare_dicts(view, want)); }
SiftStatus sift_f2s3_pin_win_replay_try(Relation rel, Snapshot snap, F2Scan *scan, SiftPinReplay replay, void *replay_arg, const SiftPinPart *c_part, uint32 g, const SiftPinReplayGranule *preloaded, SiftErrBuf *err) {
	SIFT_LEAF_TRY(pin_replay_one(rel, snap, scan, replay, replay_arg, c_part, g, preloaded));
}

SiftStatus
sift_f2s3_pin_win_drain_batch_try(Relation rel, Snapshot snap, F2Scan *scan, SiftPinReplay replay,
								  void *replay_arg, const SiftPinPart *c_part, const uint32 *gids,
								  const bool *const *decideds, int n, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftLazyGranule batch[SIFT_GRANULE_READ_BATCH];
		CHECK_FOR_INTERRUPTS();
		sift_lazy_granule_open_batch(rel, c_part->pin->part, c_part->pin->gdir, gids, n, batch);
		for (int j = 0; j < n; j++) {
			SiftPinReplayGranule pr = {&batch[j], decideds[j]};
			load_rest(rel, scan, c_part->schema, &batch[j], pr.decided, !c_part->tids_unneeded);
			pin_replay_one(rel, snap, scan, replay, replay_arg, c_part, gids[j], &pr);
		}
	); }

bool
sift_f2s3_pin_win_json_has_kinds(const SiftColDef *defs, const int *leaves, int nleaves)
{
	for (int i = 0; i < nleaves; i++)
		if (sift_col_def_has_kinds(&defs[leaves[i]]))
			return true;
	return false;
}
MemoryContext sift_f2s3_pin_win_scan_cx_swap(F2Scan *scan, MemoryContext new_cx) {
	MemoryContext old = scan->caller_cx;
	scan->caller_cx = new_cx;
	return old;
}
void sift_f2s3_pin_slot_part_preds(const SiftPinPart *c_part, int *npreds_out, const SiftCfiltPred **cf_out, Size *cf_stride_out) {
	*npreds_out = c_part->npreds;
	*cf_out = c_part->pp.cf;
	*cf_stride_out = sizeof(SiftCfiltPred);
}
void sift_f2s3_pin_slot_err_serial(SiftErr *err, int k) { sift_err_fill(err, SIFT_ERR_SERIAL, k, 0, "a predicate the stored chunk cannot test"); }

bool
sift_f2s3_pin_slot_decode_view_a(const SiftPinPart *c_part, const SiftGranuleView *view,
								 uint32 nrows_gran, SiftArena *arena, SiftErr *err,
								 const SiftStrMemo *memo, int leaf, bool codes, const uint16 *rows,
								 int nrows, ColView *out)
{
	return sift_f2_decode_view_a(arena, err, memo, &c_part->schema->cols[leaf], view, leaf,
								 (uint16) nrows_gran, codes, rows, nrows, out);
}
