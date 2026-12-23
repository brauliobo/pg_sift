/*
 * col/f2/scope/test.c - the test-only SQL functions that read the scope summaries of an index of format major 2 (col/f2/scope/scope.h) the way a query will: the cube of every key, the
 * newest rows of a key, the state of the object.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/relation.h"
#include "access/table.h"
#include "catalog/index.h"
#include "common/md5.h"
#include "funcapi.h"
#include "storage/lmgr.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/timestamp.h"

#include "col/f2/cube/native_v3.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/scope.h"
#include "col/f2/test_int.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/cmp.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/memtrack.h"
#include "core/sql/sql.h"

PG_FUNCTION_INFO_V1(sift_test_f2_scope_keys);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_latest);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_info);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_current);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_refresh);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_refresh_cas);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_rebuild);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_digest);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_pack_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_chunks_rewritten);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_packed_read_blocks);
PG_FUNCTION_INFO_V1(sift_test_scope_meta_linear);
PG_FUNCTION_INFO_V1(sift_test_f2_scope_map_keys);

PG_FUNCTION_INFO_V1(sift_test_scope_totals);

Datum
sift_test_scope_totals(PG_FUNCTION_ARGS)
{
	Relation	base = f2t_open_col_index(fcinfo, AccessShareLock);
	Relation	summary = index_open(sift_rel_must_exist(PG_GETARG_OID(1)), AccessShareLock);
	const SiftScopeStorage storage = {.base = base,.summaries = summary};
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	SiftScopeMeta meta;

	sift_inspect_expect(RelationGetRelid(summary), "sift_scope", NULL);
	sift_horizon_vacuum_read_begin(base);
	if (!sift_scope_storage_open(&storage, 0, &meta, 0))
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("missing published scope")));
	for (uint32 i = 0; i < meta.hdr.nkeys; i++)
	{
		SiftScopeL2Root buf;
		const SiftScopeL2Root *root = sift_scope_root_at(&meta, i, &buf);
		SiftScopeCubeAcc cube;

		if (!sift_scope_key_cube(&meta, root, SIFT_SCOPE_NO_MONTH, &cube) || cube.shape.nmeas != 1 || sift_mm_any(cube.shape.float_meas))
			ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH), errmsg("expected a stored cube with one integer measure")));
		f2t_srf_put(rsi, (Datum[]) {Int64GetDatum(root->scope_key), Int64GetDatum(cube.row_count),
					 Int64GetDatum(cube.leaf[0].sum)}, (bool[3]) {false});
		sift_scube_free(&cube);
	}
	sift_scope_meta_close(&meta);
	sift_horizon_vacuum_read_end(base);
	index_close(summary, NoLock);
	index_close(base, NoLock);
	return (Datum) 0;
}

PG_FUNCTION_INFO_V1(sift_test_scope_storage);
PG_FUNCTION_INFO_V1(sift_test_scope_stale_chunk_move);

Datum
sift_test_scope_stale_chunk_move(PG_FUNCTION_ARGS)
{
	Relation	index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	const SiftManifestScopeRef *ref = sift_f2_scope_ref(sift_plan_cache_get(index, CurrentMemoryContext), 0);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift test chunk moves");
	MemoryContext old = MemoryContextSwitchTo(cx);
	const Size	bytes = MemoryContextMemAllocated(cx, true);
	bool		moved = false;
	bool		released;

	SIFT_INVARIANT(ref != NULL, "the stale chunk move test needs a published scope");
	for (int i = 0; i < 16; i++)
		moved |= sift_f2_scope_move_chunk(index, 0, UINT32_MAX, 0, InvalidBlockNumber, 0, NULL, 0, NULL, 0);
	released = MemoryContextMemAllocated(cx, true) == bytes;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	index_close(index, AccessShareLock);
	PG_RETURN_BOOL(!moved && released);
}

static void
test_storage_live(const SiftScopeStorage *storage, Relation fact, const SiftScopeOptions *options,
				  const SiftScopeMeta *meta, const SiftScopeL2Root *root, SiftScopePairMap *pairs, StringInfo out)
{
	Relation	base = storage->base;
	SiftF2Store *store = sift_f2_store_open(base);
	const SiftPlanSnapshot *plan = sift_plan_hydrated_get(base, CurrentMemoryContext);
	SiftF2ScopeCfg cfg;
	SiftF2ScopeParts *p;
	SiftScopeEntity entity;
	SiftScopeCubeAcc live;
	SiftScopeNewest newest[6];
	const SiftScopeQueryNeeds q = {.minmax = true,.month = SIFT_SCOPE_NO_MONTH};
	uint32		from_ring;
	int64		time_sum = 0,
				extra_sum = 0;

	sift_f2s_cfg_options(base, store, 0, options, &cfg, false);
	cfg.summary = storage->summaries->rd_locator;
	sift_f2s_cfg_rings_of(&cfg, store, meta);
	sift_f2s_dims_of(&cfg, store, meta);
	p = sift_f2s_parts_new(base, store, fact, &cfg, GetActiveSnapshot(), pairs, meta->hdr.nparts);
	p->pair_gen = meta->hdr.meta_epoch;
	sift_f2s_parts_meta(p, meta);
	p->fkeys = &root->scope_key;
	p->nfkeys = 1;
	p->need = (SiftScopeNeedMask) {.meas_mask = sift_mm_low_bits(cfg.shape.nmeas),.dim_mask = (1U << cfg.shape.ndims) - 1};
	if (sift_f2s_named_parts(p, plan, meta) != 0 || !sift_f2s_overlay_open(p, plan, meta))
		elog(ERROR, "scope storage test could not open the overlay");
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *slot = &p->s[i];

		slot->dirty = slot->part_gen != 0 && (slot->d.dv_blk != InvalidBlockNumber || slot->unseen);
		p->any_dirty |= slot->dirty;
	}
	entity = sift_f2s_entity(p);
	if (!sift_scope_cube_live(meta, root, &q, &entity, &live, NULL))
		elog(ERROR, "scope storage test could not read the live cube");
	for (uint32 i = 0, n = sift_scope_latest_ring(meta, root, 0, lengthof(newest), true, &entity, newest, &from_ring, NULL); i < n; i++)
		time_sum += newest[i].time / USECS_PER_DAY;
	if (cfg.nrings > 1)
		for (uint32 i = 0, n = sift_scope_latest_ring(meta, root, 1, lengthof(newest), true, &entity, newest, &from_ring, NULL); i < n; i++)
			extra_sum += newest[i].time;
	appendStringInfo(out, ",\"live_rows\":%llu,\"live_sum\":%lld,\"latest_days\":%lld,\"latest_extra\":%lld",
					 (unsigned long long) live.row_count, (long long) live.leaf[0].sum, (long long) time_sum, (long long) extra_sum);
	sift_scube_free(&live);
}

Datum
sift_test_scope_storage(PG_FUNCTION_ARGS)
{
	const Oid	base_oid = sift_rel_must_exist(PG_GETARG_OID(0));
	Relation	base = relation_open(base_oid, AccessShareLock);
	Relation	fact = base->rd_index != NULL ? table_open(IndexGetRelation(base_oid, false), ShareLock) : base;
	Relation	dest = index_open(sift_rel_must_exist(PG_GETARG_OID(1)), AccessShareLock);
	Relation	filter = index_open(sift_rel_must_exist(PG_GETARG_OID(2)), AccessShareLock);
	const SiftScopeStorage storage = {base, dest};
	const SiftScopeOptions options = {.member = 1,.time = 2,.dims = text_to_cstring(PG_GETARG_TEXT_PP(3)),
		.measures = text_to_cstring(PG_GETARG_TEXT_PP(4)),.topk = PG_GETARG_INT32(5),
		.ring_cols = text_to_cstring(PG_GETARG_TEXT_PP(6)),.predicate = RelationGetIndexPredicate(filter)};
	SiftScopeMemberKey pair = {1, 1};
	SiftScopePairMap *pairs = sift_spm_build(&pair, 1, false);
	SiftScopeMeta meta;
	SiftScopeTopKDesc rings = {0};
	SiftScopeL2Root buf;
	const SiftScopeL2Root *root;
	SiftScopeNewest ring[SIFT_SCOPE_TOPK_CAP];
	SiftScopeCubeAcc cube;
	SiftScopeGranRef *refs;
	uint64		slice_rows = 0;
	int64		slice_sum = 0;
	uint32		nrefs;
	StringInfoData out;

	sift_horizon_vacuum_read_begin(base);
	if (PG_GETARG_BOOL(7))
	{
		const SiftManifestScopeRef *existing = sift_scope_storage_ref(&storage, NULL, 0);
		const SiftManifestScopeRef expected = existing != NULL ? *existing : (SiftManifestScopeRef) {.scope_ord = 0};
		const SiftManifestRead parts = sift_manifest_read_range(base, NULL, NULL);
		SiftF2Store *store = sift_f2_store_open(base);
		SiftF2ScopeCfg cfg;
		SiftManifestScopeRef ref;

		sift_f2s_cfg_options(base, store, 0, &options, &cfg, false);
		cfg.summary = dest->rd_locator;
		cfg.owner = sift_scope_am_owner(&storage);
		ref = sift_scope_storage_build(&storage, fact, store, &cfg, &parts, pairs, GetActiveSnapshot(), NULL);

		if (!sift_scope_storage_publish(&storage, &ref, &expected))
			elog(ERROR, "scope storage test could not publish the cube");
	}
	if (!sift_scope_storage_open(&storage, 0, &meta, 0) ||
		(root = sift_scope_l2_find(&meta, 1, &buf)) == NULL ||
		!sift_scope_key_cube(&meta, root, SIFT_SCOPE_NO_MONTH, &cube))
		elog(ERROR, "scope storage test could not read the published cube");
	nrefs = sift_scope_key_refs(&meta, root, NULL);
	refs = palloc(nrefs * sizeof(*refs));
	sift_scope_key_refs(&meta, root, refs);
	for (uint32 i = 0; i < nrefs; i++)
	{
		SiftScopeCubeAcc slice;

		if (!SIFT_SCOPE_REF_SLICED(refs[i].slice_id) || !sift_scope_slice_cube(&meta, refs[i].slice_id, &slice))
			elog(ERROR, "scope storage test could not read a level-0 cube");
		slice_rows += slice.row_count;
		slice_sum += slice.leaf[0].sum;
		sift_scube_free(&slice);
	}
	if (meta.ntopk_rings > 1)
		memcpy(&rings, meta.hdr.reserved, sizeof(rings));
	initStringInfo(&out);
	appendStringInfo(&out, "{\"rows\":%llu,\"sum\":%lld,\"slice_rows\":%llu,\"slice_sum\":%lld,"
					 "\"dims\":%u,\"measures\":%u,\"map_measures\":%u,\"map_bins\":%u,\"ring_leaf\":%d,\"topk\":%u,"
					 "\"stored_topk\":%u,\"bins\":[%llu,%llu,%llu,%llu,%llu]",
					 (unsigned long long) cube.row_count, (long long) cube.leaf[0].sum,
					 (unsigned long long) slice_rows, (long long) slice_sum,
					 cube.shape.ndims, cube.shape.nmeas, meta.map_meas.n, meta.map_meas.entry[0].has_bins,
					 meta.ntopk_rings > 1 ? rings.extra_leaf[0] : -1, sift_scope_topk_get(&meta, root, ring), meta.hdr.topk,
					 (unsigned long long) cube.leaf[0].bin_n[0], (unsigned long long) cube.leaf[0].bin_n[1],
					 (unsigned long long) cube.leaf[0].bin_n[2], (unsigned long long) cube.leaf[0].bin_n[3],
					 (unsigned long long) cube.leaf[0].bin_n[4]);
	if (!PG_GETARG_BOOL(7))
		test_storage_live(&storage, fact, &options, &meta, root, pairs, &out);
	appendStringInfoChar(&out, '}');
	sift_scube_free(&cube);
	sift_scope_meta_close(&meta);
	sift_spm_free(pairs);
	sift_horizon_vacuum_read_end(base);
	if (fact != base)
		table_close(fact, NoLock);
	index_close(filter, NoLock);
	index_close(dest, NoLock);
	relation_close(base, NoLock);
	PG_RETURN_DATUM(DirectFunctionCall1(jsonb_in, CStringGetDatum(out.data)));
}

static double
measure_sum(const SiftScopeCubeAcc *c, uint32 m)
{
	return sift_mm_test(c->shape.float_meas, m) ? c->leaf[m].sum_f : (double) c->leaf[m].sum;
}

static Oid
scoped_relid(Oid relid)
{
	const SiftCatalog *cat = sift_catalog();
	const Oid	relam = sift_relid_relam(relid);

	if (relam != cat->col_am && relam != cat->tbl_am)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE),
						errmsg("\"%s\" is not a sift_col index or sift_table", get_rel_name(relid))));
	return relid;
}

static Relation
open_scoped_rel(FunctionCallInfo fcinfo)
{
	scoped_relid(sift_rel_must_exist(PG_GETARG_OID(0)));
	return f2t_open_index(fcinfo, AccessShareLock);
}

/* (index, scope, month): for every key of the summary the rows, the time bounds and the sums of the measures of its cube, month 0 for all time; the deletions a snapshot sees are taken out */
Datum
sift_test_f2_scope_keys(PG_FUNCTION_ARGS)
{
	Relation	rel = open_scoped_rel(fcinfo);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	SiftF2Scope *sc = sift_f2_scope_open(rel, PG_GETARG_INT32(1), GetActiveSnapshot(), 0);
	int32		month = PG_ARGISNULL(2) ? SIFT_SCOPE_NO_MONTH : PG_GETARG_INT32(2);
	SiftScopeQueryNeeds q = {.minmax = false,.month = month,.distinct = false};

	if (sc == NULL)
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("index \"%s\" has no summary for scope %d", RelationGetRelationName(rel), PG_GETARG_INT32(1))));
	for (uint32 i = 0; i < sc->meta.hdr.nkeys; i++)
	{
		const SiftScopeL2Root *root = sift_scope_root_at(&sc->meta, i, &(SiftScopeL2Root) {0});
		SiftScopeCubeAcc cube;
		SiftScopeDeltaStats st = {0};
		Datum		v[5];
		bool		n[5] = {0};
		Datum	   *sums;

		if (!sift_scope_cube_live(&sc->meta, root, &q, &sc->entity, &cube, &st))
			continue;
		sums = palloc(Max(cube.shape.nmeas, 1) * sizeof(Datum));
		for (uint32 m = 0; m < cube.shape.nmeas; m++)
			sums[m] = Float8GetDatum(measure_sum(&cube, m));
		v[0] = Int64GetDatum(root->scope_key);
		v[1] = Int64GetDatum((int64) cube.row_count);
		v[2] = Int64GetDatum(cube.has_time ? cube.time_min : 0);
		v[3] = Int64GetDatum(cube.has_time ? cube.time_max : 0);
		v[4] = PointerGetDatum(sift_construct_float8_array(sums, cube.shape.nmeas));
		n[2] = n[3] = !cube.has_time;
		f2t_srf_put(rsi, v, n);
		sift_scube_free(&cube);
	}
	sift_f2_scope_close(sc);
	index_close(rel, NoLock);
	return (Datum) 0;
}

/* (index, scope, key, n): the times of the newest n rows of the key, newest first */
Datum
sift_test_f2_scope_latest(PG_FUNCTION_ARGS)
{
	Relation	rel = open_scoped_rel(fcinfo);
	SiftF2Scope *sc = sift_f2_scope_open(rel, PG_GETARG_INT32(1), GetActiveSnapshot(), 0);
	const SiftScopeL2Root *root;
	uint32		n = PG_GETARG_INT32(3),
				got,
				ring;
	SiftScopeNewest *out;
	Datum	   *times;
	ArrayType  *a;

	if (sc == NULL)
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("index \"%s\" has no summary for scope %d", RelationGetRelationName(rel), PG_GETARG_INT32(1))));
	root = sift_scope_l2_find(&sc->meta, PG_GETARG_INT64(2), &(SiftScopeL2Root) {0});
	out = palloc(Max(n, 1) * sizeof(SiftScopeNewest));
	got = root == NULL || !sift_f2_scope_rings(sc) ? 0 : sift_scope_latest(&sc->meta, root, n, false, &sc->entity, out, &ring);
	times = palloc(Max(got, 1) * sizeof(Datum));
	for (uint32 i = 0; i < got; i++)
		times[i] = Int64GetDatum(out[i].time);
	a = construct_array_builtin(times, got, INT8OID);
	sift_f2_scope_close(sc);
	index_close(rel, NoLock);
	PG_RETURN_ARRAYTYPE_P(a);
}

/* The packed bytes of the hot and cold chunks: what the threads pack, without the header, whose stamps differ from build to build */
static uint64
chunks_packed(const SiftScopeMeta *m)
{
	const ScopeChunkReader *r = m->chunk_reader;
	uint64		n = 0;

	for (uint16 c = 0; r != NULL && c < r->hdr.nchunks; c++)
		n += (uint64) r->chunks[c].hot_len + r->chunks[c].cold_len;
	return n;
}

/* (index, scope): "keys parts granules flags rings bytes chunks_packed" of the object and the refreshes this backend has made (whole/parts/pairs) */
Datum
sift_test_f2_scope_info(PG_FUNCTION_ARGS)
{
	Relation	rel = open_scoped_rel(fcinfo);
	SiftF2Scope *sc = sift_f2_scope_open(rel, PG_GETARG_INT32(1), GetActiveSnapshot(), 0);
	text	   *t;

	if (sc == NULL)
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("index \"%s\" has no summary for scope %d", RelationGetRelationName(rel), PG_GETARG_INT32(1))));
	t = cstring_to_text(psprintf("keys=%u parts=%u granules=%llu flags=%x rings=%u bytes=%llu chunks_packed=%llu refreshes=%d/%d/%d combined=%d prebuilt=%d/%d/%d parallel=%d workers=%d fused=%d declined=%d reread_granules=%lld fused_sources=%d merge_peak_bytes=%lld sections=l0:%llu l1:%llu topk:%llu monthmap:%llu l2:%llu keydir:%llu dict:%llu route:%llu pair_ckpt_v2:%llu member_postings:%llu",
								 sc->meta.hdr.nkeys, sc->meta.hdr.nparts,
								 (unsigned long long) sc->meta.hdr.total_granules, sc->meta.hdr.flags, sc->meta.ntopk_rings, (unsigned long long) sc->meta.len,
								 (unsigned long long) chunks_packed(&sc->meta),
								 sift_f2_scope_refreshes.full, sift_f2_scope_refreshes.parts, sift_f2_scope_refreshes.dirty, sift_f2_scope_refreshes.combined,
								 sift_f2_scope_refreshes.prebuilt_flipped, sift_f2_scope_refreshes.prebuilt_patched, sift_f2_scope_refreshes.prebuilt_rebuilt,
								 sift_f2_scope_refreshes.par_built, sift_f2_scope_refreshes.par_workers,
								 sift_f2_scope_refreshes.fused, sift_f2_scope_refreshes.fused_declined,
								 (long long) sift_f2_scope_refreshes.reread_granules,
								 sift_f2_scope_refreshes.fused_sources, (long long) sift_f2_scope_refreshes.merge_peak_bytes,
								 (unsigned long long) sc->meta.l0.len, (unsigned long long) sc->meta.l1.len, (unsigned long long) sc->meta.topk.len,
								 (unsigned long long) sc->meta.monthmap.len, (unsigned long long) sc->meta.l2.len, (unsigned long long) sc->meta.keydir.len,
								 (unsigned long long) sc->meta.dict.len, (unsigned long long) sc->meta.ent_route.len,
								 (unsigned long long) sc->meta.pair_ckpt_v2.len, (unsigned long long) sc->meta.member_postings.len));
	sift_f2_scope_close(sc);
	index_close(rel, NoLock);
	PG_RETURN_TEXT_P(t);
}

Datum
sift_test_f2_scope_map_keys(PG_FUNCTION_ARGS)
{
	Relation	rel = open_scoped_rel(fcinfo);
	SiftF2Scope *sc = sift_f2_scope_open(rel, PG_GETARG_INT32(1), GetActiveSnapshot(), 0);
	Datum		keys[SIFT_SCOPE_MEAS_CAP];
	int			n;

	if (sc == NULL)
	{
		index_close(rel, NoLock);
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("index \"%s\" has no summary for scope %d", RelationGetRelationName(rel), PG_GETARG_INT32(1))));
	}
	n = sc->meta.map_meas.n;
	for (int i = 0; i < n; i++)
		keys[i] = CStringGetTextDatum(sc->meta.map_meas.entry[i].key);
	sift_f2_scope_close(sc);
	index_close(rel, NoLock);
	PG_RETURN_ARRAYTYPE_P(construct_array_builtin(keys, n, TEXTOID));
}

Datum
sift_test_f2_scope_current(PG_FUNCTION_ARGS)
{
	Relation	rel = open_scoped_rel(fcinfo);
	bool		current = sift_f2_scope_current(rel, PG_GETARG_INT32(1));

	index_close(rel, NoLock);
	PG_RETURN_BOOL(current);
}

/* (index): the summaries that no longer described the parts or the pairs, built again */
static int
refresh(Oid relid, bool force)
{
	Oid			heapoid = IndexGetRelation(relid, true);
	Relation	rel;
	int			n;

	/* Acquire heap lock before index lock (canonical order) so rebuild_par_ok() can launch workers safely */
	if (OidIsValid(heapoid))
		LockRelationOid(heapoid, ShareUpdateExclusiveLock);
	rel = relation_open(relid, RowExclusiveLock);
	n = force ? sift_f2_scope_refresh_stale(rel) : sift_f2_scope_refresh(rel);
	relation_close(rel, NoLock);
	return n;
}

Datum
sift_test_f2_scope_refresh(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT32(refresh(scoped_relid(sift_rel_must_exist(PG_GETARG_OID(0))), PG_NARGS() > 1 && PG_GETARG_BOOL(1)));
}

Datum
sift_test_f2_scope_refresh_cas(PG_FUNCTION_ARGS)
{
	Oid			relid = scoped_relid(sift_rel_must_exist(PG_GETARG_OID(0)));
	int			n;
	Datum		values[2];
	bool		nulls[2] = {false};

	sift_test_f2_scope_cas_misses = PG_GETARG_INT32(1);
	PG_TRY();
	{
		n = refresh(relid, true);
		values[0] = Int32GetDatum(n);
		values[1] = Int32GetDatum(PG_GETARG_INT32(1) - sift_test_f2_scope_cas_misses);
	}
	PG_FINALLY();
	{
		sift_test_f2_scope_cas_misses = 0;
	}
	PG_END_TRY();
	return f2t_record_result(fcinfo, values, nulls);
}

/* (index): the summaries built again as CREATE INDEX builds them (max_parallel_maintenance_workers), with its locks; the workers of the last one */
Datum
sift_test_f2_scope_rebuild(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_col_index(fcinfo, AccessExclusiveLock);
	Relation	heap = table_open(rel->rd_index->indrelid, ShareLock);

	sift_f2_scope_refreshes.par_workers = 0;
	sift_f2_scope_build(heap, rel, 0);
	table_close(heap, NoLock);
	index_close(rel, NoLock);
	PG_RETURN_INT32(sift_f2_scope_refreshes.par_workers);
}

static void
put_cube(StringInfo d, const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month)
{
	SiftScopeCubeAcc c;

	if (!sift_scope_key_cube(m, r, month, &c))
		return;
	appendBinaryStringInfo(d, (const char *) &month, sizeof(month));
	sift_scube_write(d, &c);
	sift_scube_free(&c);
}

/* The granules of each month of a key by granule index, ascending: what a read of the month map gets whatever the nodes */
static void
put_month_granules(StringInfo d, const SiftScopeMeta *m, const SiftScopeL2Root *r)
{
	uint32		nref = sift_scope_key_refs(m, r, NULL),
				nb = sift_scope_monthmap_ngranules(m, r) == 0 ? 0 : sift_scope_monthmap_nmonths(m, r),
				n = 0;
	SiftScopeGranRef *refs = palloc(sizeof(*refs) * Max(nref, 1));
	SiftScopeMonthBucket *bk = palloc(sizeof(*bk) * Max(nb, 1));
	uint32	   *ords = palloc(sizeof(uint32) * Max(nref, 1));
	uint64	   *g = palloc(sizeof(uint64) * Max((Size) nref * Max(nb, 1), 1));

	(void) sift_scope_key_refs(m, r, refs);
	nb = nb == 0 ? 0 : sift_scope_monthmap_buckets(m, r, bk, nb);
	for (uint32 i = 0; i < nb; i++)
	{
		uint32		ng = sift_scope_monthmap_bucket_granules(m, r, &bk[i], ords, nref);

		for (uint32 j = 0; j < ng; j++)
			if (ords[j] < nref)
				g[n++] = (uint64) (uint32) bk[i].month_id << 32 | refs[ords[j]].global_granule_idx;
	}
	qsort(g, n, sizeof(uint64), sift_cmp_u64);
	if (n > 1)
		appendBinaryStringInfo(d, (const char *) g, n * sizeof(uint64));
}

static void
put_section(StringInfo d, const SiftScopeSection *s)
{
	if (s->len > 0)
		sift_scope_bytes_append(d, s, 0, (uint32) s->len);
}

static void
put_key_digest(StringInfo d, const SiftScopeMeta *m, uint32 k)
{
	const SiftScopeL2Root *r = sift_scope_root_at(m, k, &(SiftScopeL2Root) {0});
	SiftScopeCubeAcc c;
	int32	   *v3_months = NULL;
	const uint32 nm = (r->flags & SIFT_L2_PART_LOCAL) != 0 ? sift_v3_key_months(m, k, &v3_months) : r->nmonths;

	appendStringInfo(d, "%lld %llu %lld %lld %u %x|", (long long) r->scope_key, (unsigned long long) r->row_count, (long long) r->time_min, (long long) r->time_max,
					 nm, r->flags & ~(SIFT_L2_SINGLE_L1 | SIFT_L2_HAS_MONTHMAP | SIFT_L2_PART_LOCAL | SIFT_L2_HAS_MONTHS | SIFT_L2_REL_OFF | SIFT_L2_CELL_REL));
	put_cube(d, m, r, SIFT_SCOPE_NO_MONTH);
	for (uint32 i = 0; i < nm; i++)
	{
		int32		mid;

		if (v3_months != NULL)
			mid = v3_months[i];
		else
		{
			SiftScopeMonthCell cell;

			sift_scope_bytes_read(&m->l2, sift_scope_l2_month_dir_off(r) + (Size) i * sizeof(cell), sizeof(cell), &cell);
			mid = cell.month_id;
		}
		put_cube(d, m, r, mid);
		if (sift_scope_key_year_cube(m, k, sift_scope_year_of(mid), true, &c))
		{
			sift_scube_write(d, &c);
			sift_scube_free(&c);
		}
	}
	if (v3_months != NULL)
		pfree(v3_months);
	if (m->hdr.time_leaf >= 0)
	{
		if (sift_scope_key_dayrange_cube(m, k, PG_INT32_MIN / 2, PG_INT32_MAX / 2, &c))
		{
			sift_scube_write(d, &c);
			sift_scube_free(&c);
		}
		else if ((r->flags & SIFT_L2_PART_LOCAL) != 0 && sift_scope_key_cube(m, r, SIFT_SCOPE_NO_MONTH, &c))
		{
			sift_scube_free_tables(&c);
			c.shape.ndims = 0;
			c.shape.nrollups = 0;
			c.shape.ndsets = 0;
			c.shape.dim_bins = false;
			sift_scube_write(d, &c);
			sift_scube_free(&c);
		}
	}
	for (uint32 ring = 0; ring < m->ntopk_rings; ring++)
	{
		SiftScopeNewest e[SIFT_SCOPE_TOPK_CAP];
		uint32		n = sift_scope_ring_present(m, r, ring) ? sift_scope_topk_get_ring(m, r, ring, e) : 0;

		appendStringInfo(d, "r%u:%u:%d:%llx|", ring, n, n > 0 && sift_scope_ring_partial(r, ring), (unsigned long long) sift_scope_ring_excl_mask(m, r, ring));
		appendBinaryStringInfo(d, (const char *) e, n * sizeof(*e));
	}
	put_month_granules(d, m, r);
}

/* (index, scope): the md5 of what a read gets of the summary: per key its rows, time, cubes of all time, of each month and year and of its days, rings, and the granules of each month; the route, the pairs and the per-entity months. Two builds of one index over the same parts give the same digest however their nodes and slices lie */
Datum
sift_test_f2_scope_digest(PG_FUNCTION_ARGS)
{
	Relation	rel = open_scoped_rel(fcinfo);
	SiftF2Scope *sc = sift_f2_scope_open(rel, PG_GETARG_INT32(1), GetActiveSnapshot(), 0);
	const SiftScopeMeta *m;
	StringInfoData d;
	char		hex[33];
	const char *err;
	uint32		flags;

	if (sc == NULL || !sift_f2_scope_rings(sc))
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("index \"%s\" has no summary for scope %d", RelationGetRelationName(rel), PG_GETARG_INT32(1))));
	m = &sc->meta;
	initStringInfo(&d);
	flags = m->hdr.flags & ~(SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64 | SIFT_SMETA_LIST_CUBE);
	appendStringInfo(&d, "%u %x %llu %u %u|", m->hdr.nkeys, flags, (unsigned long long) m->hdr.total_granules, m->hdr.nparts, m->ntopk_rings);
	for (uint32 k = 0; k < m->hdr.nkeys; k++)
		put_key_digest(&d, m, k);
	put_section(&d, &m->ent_route);
	put_section(&d, &m->member_keys);
	put_section(&d, &m->pair_ckpt_v2);
	put_section(&d, &m->entity_month);
	if (!pg_md5_hash(d.data, d.len, hex, &err))
		elog(ERROR, "could not compute the digest of the summary: %s", err);
	sift_f2_scope_close(sc);
	index_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(hex));
}

/* (reset): chunk reuse counts from the last ctree pack and total bytes decompressed by chunk_tree readers since the last reset */
Datum
sift_test_f2_scope_pack_stats(PG_FUNCTION_ARGS)
{
	TupleDesc	desc;
	Datum		v[19];
	bool		nulls[lengthof(v)] = {false};
	HeapTuple	tup;

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	v[0] = Int64GetDatum(sift_f2_scope_chunk_stats.last_reused_chunks);
	v[1] = Int64GetDatum(sift_f2_scope_chunk_stats.last_total_chunks);
	v[2] = Int64GetDatum(sift_f2_scope_chunk_stats.decompressed_bytes);
	v[3] = Int64GetDatum(sift_f2_scope_chunk_stats.extent_writes);
	v[4] = Int64GetDatum(sift_f2_scope_chunk_stats.extent_reuses);
	v[5] = Int64GetDatum(sift_f2_scope_chunk_stats.reused_bytes_written);
	v[6] = Int64GetDatum(sift_f2_scope_chunk_stats.extent_payload_written);
	v[7] = Int64GetDatum(sift_f2_scope_chunk_stats.reused_hot_hits);
	v[8] = Int64GetDatum(sift_f2_scope_chunk_stats.reused_hot_misses);
	v[9] = Int64GetDatum(sift_f2_scope_chunk_stats.extent_bytes_written);
	v[10] = Int64GetDatum(sift_f2_scope_chunk_stats.reused_decompressed_bytes);
	v[11] = Int64GetDatum(sift_f2_scope_chunk_stats.root_payload_written);
	v[12] = Int64GetDatum(sift_f2_scope_chunk_stats.hot_packed_bytes);
	v[13] = Int64GetDatum(sift_f2_scope_chunk_stats.cold_packed_bytes);
	v[14] = Int64GetDatum(sift_f2_scope_chunk_stats.header_packed_bytes);
	v[15] = Int64GetDatum(sift_f2_scope_chunk_stats.route_packed_bytes);
	v[16] = Int64GetDatum(sift_f2_scope_chunk_stats.entity_month_packed_bytes);
	v[17] = Int64GetDatum(sift_f2_scope_chunk_stats.dict_packed_bytes);
	v[18] = Int64GetDatum(sift_f2_scope_chunk_stats.monthmap_packed_bytes);
	tup = heap_form_tuple(desc, v, nulls);
	if (PG_GETARG_BOOL(0))
		sift_f2_scope_chunk_stats = (SiftScopeChunkStats) {0};
	PG_RETURN_DATUM(HeapTupleGetDatum(tup));
}

Datum
sift_test_f2_scope_chunks_rewritten(PG_FUNCTION_ARGS)
{
	int64		n = sift_f2_scope_chunk_stats.scope_chunks_rewritten;

	if (PG_GETARG_BOOL(0))
		sift_f2_scope_chunk_stats.scope_chunks_rewritten = 0;
	PG_RETURN_INT64(n);
}

Datum
sift_test_f2_scope_packed_read_blocks(PG_FUNCTION_ARGS)
{
	int64		n = sift_f2_scope_chunk_stats.packed_read_blocks;

	if (PG_GETARG_BOOL(0))
		sift_f2_scope_chunk_stats.packed_read_blocks = 0;
	PG_RETURN_INT64(n);
}

Datum
sift_test_scope_meta_linear(PG_FUNCTION_ARGS)
{
	const int	nparts = PG_GETARG_INT32(0);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift test scope meta linear");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftPlanSnapshot plan = {0};
	SiftF2ScopeParts parts = {0};
	uint64	   *gens;
	int64		steps;
	bool		ok = true;
	Datum		v[2];
	bool		nulls[2] = {false};

	if (nparts <= 0 || nparts > 65536)
		elog(ERROR, "nparts out of range: %d", nparts);
	plan.npartitions = nparts;
	plan.partitions = palloc0((Size) nparts * sizeof(SiftPartitionEntry));
	plan.tails = palloc0((Size) nparts * sizeof(SiftPartTailView));
	parts.s = palloc0((Size) nparts * sizeof(SiftF2ScopeSlot));
	parts.n = nparts;
	parts.cap = nparts;
	parts.snap = GetActiveSnapshot();
	gens = palloc((Size) nparts * sizeof(uint64));
	for (int i = 0; i < nparts; i++)
	{
		const uint64 pid = (uint64) (i + 1) * 7;

		plan.partitions[i].part_id = pid;
		plan.tails[i].pd_head = (i & 1) ? (BlockNumber) (i + 10) : InvalidBlockNumber;
		parts.s[i].part_id = pid;
		parts.s[i].part_gen = (uint64) (i + 100);
		parts.s[i].d.part_gen = (uint64) (i + 100);
		gens[i] = (uint64) (i + 100);
	}
	sift_f2s_meta_probe_steps = 0;
	sift_f2s_stored_visibility(&parts, &plan);
	sift_f2s_bridge_mark_replacements(&parts, cx, gens, (uint32) nparts);
	for (int i = 0; i < nparts && ok; i++)
	{
		SiftPartDesc d = {.part_gen = gens[i] + 1000000};

		if (parts.s[i].partition != i || parts.s[i].px_lazy != ((i & 1) != 0))
			ok = false;
		if (!sift_f2s_bridge_is_replacement(&parts, gens[i]) ||
			sift_f2s_bridge_is_replacement(&parts, gens[i] + 2000000))
			ok = false;
		sift_f2s_bridge_mark_unnamed(&parts, cx, &d, plan.partitions[i].part_id, NULL);
	}
	steps = sift_f2s_meta_probe_steps;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	v[0] = Int64GetDatum(steps);
	v[1] = BoolGetDatum(ok);
	return sift_result_row(fcinfo, v, nulls);
}

#endif							/* SIFT_TESTING */
