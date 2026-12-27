#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg.h"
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
static Datum
f2r_test_sql(int32 id, FunctionCallInfo fcinfo)
{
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
static void
meta_validate(Relation rel, Page page, bool for_write)
{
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

Buffer
sift_col_meta_lock(Relation rel, int lockmode)
{
	return lock_meta(rel, lockmode, false);
}

static void
meta_seal_xact_cb(XactEvent e, void *a pg_attribute_unused())
{
	sift_f2s3_meta_seal_xact_cb_rs((int) e);
}

void
f2r_count_hits(void)
{
#ifdef SIFT_TESTING
	sift_plan_cache_stats.hits++;
#endif
}

void
f2r_count_refreshes(void)
{
#ifdef SIFT_TESTING
	sift_plan_cache_stats.refreshes++;
#endif
}

void
f2r_count_builds(void)
{
#ifdef SIFT_TESTING
	sift_plan_cache_stats.builds++;
#endif
}

void
f2r_count_private_builds(void)
{
#ifdef SIFT_TESTING
	sift_plan_cache_stats.private_builds++;
#endif
}

void
f2r_count_partlists_read(void)
{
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

void
f2r_count_unique_warm_fp_part(uint64 delta)
{
#ifdef SIFT_TESTING
	sift_steps[SIFT_STEP_UNIQUE_WARM_FP_PART] += delta;
#endif
}

void
f2r_count_scope_map_compare(uint64 delta)
{
#ifdef SIFT_TESTING
	sift_steps[SIFT_STEP_SCOPE_MAP_COMPARE] += delta;
#endif
}

void
f2r_read_leaf_dir(void)
{
	sift_stat_add(SIFT_STAT_LEAF_DIR_READ, 1);
}

typedef struct RootCacheEnv
{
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

SiftStatus
f2r_cache_env(Relation rel, RootCacheEnv *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->spc_oid = rel->rd_locator.spcOid;
		out->db_oid = rel->rd_locator.dbOid;
		out->rel_number = rel->rd_locator.relNumber;
		out->inval = SharedInvalidMessageCounter;
		out->cid = GetCurrentCommandId(false);
		out->memo_cx = sift_col_plan_memo(&out->plan_id);
		out->is_unique = rel->rd_index && rel->rd_index->indisunique;
		out->stress = F2R_STRESS;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_cache_init(MemoryContext *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out = sift_cache_create_context("sift cache plan snapshots");
		sift_cache_register(&f2s3_plan_kind);
	}
	SIFT_HOST_CATCH();

	return status;
}

bool
f2r_cache_note(bool hit)
{
	bool counted = sift_cache_counted(&f2s3_plan_counts, hit);
	sift_cache_stats_note(SIFT_CACHE_CLS_PLAN, hit);
	return counted;
}

void
f2r_cache_adopt_in(MemoryContext child, MemoryContext parent)
{
	sift_cache_adopt_in(child, parent);
}

void
f2r_cache_delete_context(MemoryContext cx)
{
	sift_cache_delete_context(cx);
}

void
f2r_cache_resync_context(MemoryContext cx)
{
	sift_cache_resync_context(cx);
}

void
f2r_cache_retire_context(MemoryContext cx)
{
	sift_cache_retire_context(cx);
}

bool
f2r_cache_commit(void)
{
	return sift_cache_commit();
}

bool
f2r_cache_room(Size bytes)
{
	return sift_cache_room(bytes);
}

Size
f2r_scope_map_size(void)
{
	return sizeof(SiftPlanScopeMap);
}

Size
f2r_cube_size(void)
{
	return sizeof(SiftPreaggCubeDesc);
}

typedef struct RootScopeMapKey
{
	bool   loaded;
	uint16 ord;
	uint64 meta_gen;
} RootScopeMapKey;

void
f2r_scope_map_key(const SiftPlanScopeMap *map, RootScopeMapKey *out)
{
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

typedef struct RootReadScopeMap
{
	bool   found;
	bool   has_bins;
	uint32 schema_hash;
} RootReadScopeMap;

SiftStatus
f2r_read_scope_map(const SiftPlanScopeMap *map, int ord, uint64 meta_gen,
				   SiftScopeMapMeasures *maps, SiftF2ScopeLayout *dims, SiftScopeBaseBins *bins,
				   RootReadScopeMap *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (map->loaded && map->scope_ord == ord && map->meta_gen == meta_gen)
		{
			out->found = true;
			out->has_bins = map->has_base_bins;
			out->schema_hash = map->schema_hash;
			*maps = map->maps;
			if (bins)
				*bins = map->base_bins;
			if (dims)
			{
				COPY_SCOPE_LAYOUT(dims, map);
				dims->ring_cols = NULL;
				for (int q = 0; q < map->nrings; q++)
					dims->ring_cols = bms_add_member(dims->ring_cols, map->ring_cols[q]);
			}
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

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
	if (dims)
	{
		int k = -1;
		COPY_SCOPE_LAYOUT(map, dims);
		while (map->nrings < SIFT_SCOPE_TOPK_RINGS_CAP &&
			   (k = bms_next_member(dims->ring_cols, k)) >= 0)
			map->ring_cols[map->nrings++] = k;
	}
}

#ifdef SIFT_TESTING
typedef struct RootTestInitHash
{
	Relation idx;
	uint32	 hash;
} RootTestInitHash;

SiftStatus
f2r_test_init_hash(FunctionCallInfo fcinfo, RootTestInitHash *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Buffer buf;
		out->idx = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
		buf = ReadBufferExtended(out->idx, INIT_FORKNUM, SIFT_METAPAGE_BLKNO, RBM_NORMAL, NULL);
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		out->hash = SIFT_COL_META(BufferGetPage(buf))->schema_hash;
		UnlockReleaseBuffer(buf);
	}
	SIFT_HOST_CATCH();

	return status;
}

#endif
#ifdef SIFT_TESTING
bool
f2r_test_reset(FunctionCallInfo fcinfo)
{
	return PG_GETARG_BOOL(0);
}

#endif
#ifdef SIFT_TESTING
typedef struct RootTestTrackXid
{
	Relation idx;
	Relation heap;
	Snapshot snap;
} RootTestTrackXid;

SiftStatus
f2r_test_track_xid(FunctionCallInfo fcinfo, RootTestTrackXid *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->idx = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
		out->heap = table_open(out->idx->rd_index->indrelid, AccessShareLock);
		out->snap = GetActiveSnapshot();
	}
	SIFT_HOST_CATCH();

	return status;
}

#endif
#ifdef SIFT_TESTING
typedef struct RootTestSeal
{
	Relation	idx;
	Relation	heap;
	bool		is_null;
	bool		allow_rearm;
	TimestampTz ts;
} RootTestSeal;

SiftStatus
f2r_test_seal(FunctionCallInfo fcinfo, bool absolute, RootTestSeal *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (absolute && (PG_ARGISNULL(0) || PG_ARGISNULL(1)))
			out->is_null = true;
		else
		{
			Oid ioid = sift_rel_must_exist(PG_GETARG_OID(0));
			Oid hoid = absolute ? IndexGetRelation(ioid, true) : InvalidOid;
			out->idx = index_open(ioid, AccessShareLock);
			if (OidIsValid(hoid))
				out->heap = try_table_open(hoid, AccessShareLock);
			if (absolute)
			{
				out->allow_rearm = PG_GETARG_BOOL(1);
				if (!PG_ARGISNULL(2))
					out->ts = PG_GETARG_TIMESTAMPTZ(2);
			}
			else if (PG_GETARG_INT64(1) >= 0)
				out->ts = GetCurrentTimestamp() - PG_GETARG_INT64(1) * USECS_PER_SEC;
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

#endif
SiftStatus
f2r_try_index_open(Oid oid, bool lock, Relation *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out = try_index_open(oid, lock ? AccessShareLock : NoLock);
	}
	SIFT_HOST_CATCH();

	return status;
}

void
f2r_index_close(Relation rel, bool unlock)
{
	index_close(rel, unlock ? AccessShareLock : NoLock);
}

SiftStatus
f2r_inspect_index(Oid oid, Relation *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation idx;
		sift_inspect_expect(oid, "sift_col", NULL);
		idx = sift_try_open_index(oid, AccessShareLock);
		if (!idx)
			sift_rel_missing(oid);
		sift_check_inspect(RelationGetRelid(idx));
		sift_inspect_require_ready(idx);
		*out = idx;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_seal_callback(bool unreg, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (unreg)
			UnregisterXactCallback(meta_seal_xact_cb, NULL);
		else
			RegisterXactCallback(meta_seal_xact_cb, NULL);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootSealOpen
{
	bool		  has_top_xid;
	bool		  workers_off;
	bool		  keep;
	Relation	  heap;
	Relation	  idx;
	TransactionId top_xid;
} RootSealOpen;

SiftStatus
f2r_seal_open(Oid oid, RootSealOpen *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->has_top_xid = TransactionIdIsValid(GetTopTransactionIdIfAny());
		if (out->has_top_xid)
		{
			HeapTuple tuple;
			CommandCounterIncrement();
			tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(oid));
			if (HeapTupleIsValid(tuple))
			{
				Form_pg_index index = (Form_pg_index) GETSTRUCT(tuple);
				Oid			  hoid = index->indisvalid ? index->indrelid : InvalidOid;
				ReleaseSysCache(tuple);
				out->keep = !OidIsValid(hoid);
				if (OidIsValid(hoid))
				{
					out->heap = table_open(hoid, AccessShareLock);
					out->idx = index_open(oid, AccessShareLock);
					out->workers_off = sift_maint_workers_disabled();
					out->top_xid = GetTopTransactionId();
				}
			}
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_seal_visible(Relation rel, TransactionId xmin, bool *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out = TransactionIdPrecedes(xmin, GetOldestNonRemovableTransactionId(rel));
	}
	SIFT_HOST_CATCH();

	return status;
}

void
f2r_seal_close(Relation rel, Relation idx)
{
	index_close(idx, AccessShareLock);
	table_close(rel, AccessShareLock);
}

SiftStatus
f2r_seal_snapshot(Relation rel, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		LockRelationOid(RelationGetRelid(rel), ShareRowExclusiveLock);
		PushActiveSnapshot(GetTransactionSnapshot());
	}
	SIFT_HOST_CATCH();

	return status;
}

void
f2r_pop_snapshot(void)
{
	PopActiveSnapshot();
}

Oid
f2r_rel_id(Relation rel)
{
	return RelationGetRelid(rel);
}

typedef struct RootUpgradeInfo
{
	bool   eligible;
	uint16 minor;
} RootUpgradeInfo;

SiftStatus
f2r_upgrade_info(Relation rel, RootUpgradeInfo *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (sift_format_write_ceiling >= SIFT_F2_FMT_2_4 &&
			sift_format_version >= SIFT_F2_FMT_2_4 && RelationGetNumberOfBlocks(rel) &&
			sift_meta_is_f2(rel))
		{
			out->eligible = true;
			out->minor = sift_meta_resolve_minor(rel);
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootRelLocator
{
	uint32 spc_oid;
	uint32 db_oid;
	uint32 rel_number;
	bool   temporary;
} RootRelLocator;

void
f2r_rel_locator(Relation rel, RootRelLocator *out)
{
	out->spc_oid = rel->rd_locator.spcOid;
	out->db_oid = rel->rd_locator.dbOid;
	out->rel_number = rel->rd_locator.relNumber;
	out->temporary = rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP;
}

SiftStatus
f2r_manifest_version(Relation rel, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Buffer buf = lock_meta(rel, SIFT_BUF_LOCK_SHARE, true);
		*out = SIFT_COL_META(BufferGetPage(buf))->manifest_version;
		UnlockReleaseBuffer(buf);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootTryMetaLock
{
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
		if (out->locked)
		{
			locked_buf = buf;
			meta_validate(rel, BufferGetPage(buf), write);
			out->buf = buf;
		}
		else
			ReleaseBuffer(buf);
	}
	SIFT_HOST_CATCH();
	if (status != SIFT_STATUS_OK && BufferIsValid(locked_buf))
	{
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
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (rel->rd_rel->relpersistence == RELPERSISTENCE_UNLOGGED)
		{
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
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_extend_logged(Relation rel, BlockNumber blocks, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_blk_extend_logged(rel, blocks);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef void (*BuildPages)(Page, Page, Page, const void *);
SiftStatus
f2r_write_pages(Relation rel, SMgrRelation smgr, ForkNumber fork, bool use_wal, BuildPages build,
				const void *arg, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		BulkWriteState *bulk = smgr_bulk_start_smgr(rel ? RelationGetSmgr(rel) : smgr,
													rel ? INIT_FORKNUM : fork, use_wal);
		BulkWriteBuffer buf[SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS];
		for (BlockNumber b = 0; b < lengthof(buf); b++)
		{
			buf[b] = smgr_bulk_get_buf(bulk);
			memset(buf[b]->data, 0, BLCKSZ);
		}
		build(buf[SIFT_METAPAGE_BLKNO]->data, buf[SIFT_FIRST_SLAB_BLKNO]->data,
			  buf[SIFT_FSM_BLKNO]->data, arg);
		for (BlockNumber b = 0; b < lengthof(buf); b++)
			smgr_bulk_write(bulk, b, buf[b], true);
		smgr_bulk_finish(bulk);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootNewFormat
{
	uint16 minor;
	Size   block_size;
	bool   modern;
} RootNewFormat;

SiftStatus
f2r_new_format(SiftAmKind am, RootNewFormat *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->minor =
			sift_am_is_derived(am) ? sift_format_write_ceiling : sift_new_relation_format_minor();
		out->block_size = BLCKSZ;
		out->modern = !F2R_LEGACY;
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootErrorNote
{
	uint32		sqlstate;
	TimestampTz ts;
} RootErrorNote;

void
f2r_error_note(const ErrorData *error, char *msg, Size capacity, RootErrorNote *out)
{
	char		buf[SIFT_COL_MAINT_ERR_LEN * 2];
	const char *src = error->message;
	if (error->detail && error->detail[0] &&
		snprintf(buf, sizeof(buf), "%s: %s", src, error->detail) > 0)
		src = buf;
	out->sqlstate = error->sqlerrcode;
	out->ts = GetCurrentTimestamp();
	memcpy(msg, src, pg_mbcliplen(src, strlen(src), capacity - 1));
}

typedef struct RootRefreshInfo
{
	TimestampTz ts;
	bool		recovery;
	bool		derived;
} RootRefreshInfo;

SiftStatus
f2r_refresh_info(Relation rel, RootRefreshInfo *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Oid am = rel->rd_rel->relam;
		out->ts = GetCurrentTimestamp();
		out->recovery = RecoveryInProgress();
		out->derived = am == sift_catalog()->proj_am || am == sift_catalog()->preagg_am ||
					   am == sift_catalog()->scope_am;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_clear_refresh_error(Relation rel, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (sift_maint_table())
			sift_maint_clear_job_err(sift_maint_table(), MyDatabaseId, RelationGetRelid(rel),
									 SIFT_MK_DERIVED_REFRESH);
	}
	SIFT_HOST_CATCH();

	return status;
}
