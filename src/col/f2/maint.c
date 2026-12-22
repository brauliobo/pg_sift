/*
 * col/f2/maint.c - the SQL functions that read or drive the file of an index of format major 2 (col/am/format_ops.h, SiftColSqlFn): the space, the extents, the parts, the leaves, the
 * verification, the maintenance and the state of the workers. They read the metapage, the allocator and the manifest, never the directory of format major 1.
 */
#include "postgres.h"

#include "access/relation.h"
#include "access/xact.h"
#include "catalog/pg_am_d.h"
#include "funcapi.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "storage/lmgr.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/api/format.h"
#include "col/f2/journal.h"
#include "col/f2/compact/compact.h"
#include "col/f2/derived/derived.h"
#include "col/f2/f2.h"
#include "col/f2/choices.h"
#include "col/f2/marks.h"
#include "col/f2/stats.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/proj/proj.h"
#include "col/f2/scope/scope.h"
#include "col/f2/tier/host.h"
#include "col/granule/int.h"
#include "col/granule/part/int.h"
#include "table/f2/col_delta/col_delta.h"
#include "core/catname.h"
#include "core/check.h"
#include "core/cpu.h"
#include "core/errctx.h"
#include "core/f2/block_walk.h"
#include "core/f2/progress.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/inspect.h"
#include "core/maint/sched.h"
#include "core/f2/meta.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "core/ops.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/sql.h"
#include "core/subxact.h"
#include "core/worker.h"

/* The table before the index, as the statements do: a DROP TABLE takes them in that order. table_lock: the mode of the table */
static Relation
open_f2_under(Oid relid, LOCKMODE table_lock)
{
	Relation	index;

	sift_inspect_expect(relid, "sift_col", NULL);
	index = sift_try_open_index_under(relid, table_lock, AccessShareLock);
	if (index == NULL)
		sift_rel_missing(relid);
	sift_check_inspect(RelationGetRelid(index));
	sift_inspect_require_ready(index);
	return index;
}

static Relation
open_f2(Oid relid)
{
	return open_f2_under(relid, AccessShareLock);
}

/* Opens a sift_col index or a Format 2 sift_table for block/extent inspection. */
static Relation
open_f2_rel(Oid relid)
{
	Relation	rel;

	if (get_rel_relkind(relid) == RELKIND_INDEX && !sift_am_oid_is_derived(get_rel_relam(relid)))
		return open_f2(relid);
	sift_inspect_expect(relid, NULL, NULL);
	sift_check_inspect(relid);
	rel = try_relation_open(relid, AccessShareLock);
	if (rel == NULL)
		sift_rel_missing(relid);
	return rel;
}

/* The relation of a worker inspector, a sift_col index or a sift_table of format major 2, locked for reading: NULL while another session holds it in a lock the probe would wait for, or when it is gone */
static Relation
open_f2_worker(Oid relid)
{
	Relation	rel = NULL;

	sift_inspect_expect(relid, NULL, NULL);
	if (ConditionalLockRelationOid(relid, AccessShareLock))
	{
		if ((rel = try_relation_open(relid, NoLock)) == NULL)
			UnlockRelationOid(relid, AccessShareLock);
		else
			sift_check_inspect(RelationGetRelid(rel));
	}
	return rel;
}

typedef struct ExtentRows
{
	FunctionCallInfo fcinfo;
	ReturnSetInfo *rsi;
	BlockNumber rel_blocks;
} ExtentRows;

static void
put_extent_row(void *arg, SiftF2BlockKind kind, uint64 gen, BlockNumber start, uint32 nblocks)
{
	ExtentRows *er = arg;

	if (kind == SIFT_BLK_SLAB_FREE)
	{
		if (start >= er->rel_blocks)
			return;
		nblocks = Min(nblocks, er->rel_blocks - start);
	}
	Datum		v[5] = {
		CStringGetTextDatum(sift_f2_block_extent_name(kind)),
		Int64GetDatum((int64) gen),
		Int64GetDatum(start),
		Int64GetDatum(nblocks),
		BoolGetDatum(kind == SIFT_BLK_STRUCT_PENDING)
	};
	bool		nulls[5] = {false};

	tuplestore_putvalues(er->rsi->setResult, er->rsi->setDesc, v, nulls);
}

static Datum
f2_extents(FunctionCallInfo fcinfo)
{
	Relation	rel = open_f2_rel(PG_GETARG_OID(0));
	ExtentRows	er = {fcinfo, (ReturnSetInfo *) fcinfo->resultinfo, RelationGetNumberOfBlocks(rel)};
	SiftF2BlockWalk w = {
		.rel = rel,
		.emit = put_extent_row,
		.ctx = &er,
		.strict = true,
		.walk_free = false,
		.emit_pool = true,
	};

	InitMaterializedSRF(fcinfo, 0);
	(void) sift_f2_walk_blocks(&w);
	relation_close(rel, AccessShareLock);
	return (Datum) 0;
}

static Datum
f2_space(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2(PG_GETARG_OID(0));
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftF2Free st = sift_f2_inspect_free(index);
	BlockNumber nblocks = RelationGetNumberOfBlocks(index);
	BlockNumber hw = sift_fsm_effective_high_water(index, meta.high_water, nblocks);
	uint64		free_blocks = st.reusable_blocks + st.quarantine_blocks + st.struct_pending_blocks;
	Datum		v[12] = {0};
	bool		nulls[12] = {false};

	v[0] = Int64GetDatum(nblocks);
	v[1] = Int64GetDatum(hw);
	v[2] = Int64GetDatum(sift_f2_used_blocks(hw, nblocks, free_blocks));
	v[3] = Int64GetDatum(st.reusable_blocks);
	v[4] = Int64GetDatum(st.quarantine_blocks + st.struct_pending_blocks);
	v[5] = Int32GetDatum((int32) st.reusable_extents);
	v[6] = Int64GetDatum(0);
	nulls[6] = nulls[7] = nulls[8] = nulls[10] = nulls[11] = true;
	v[9] = Int64GetDatum(hw);
	index_close(index, AccessShareLock);
	return sift_result_row(fcinfo, v, nulls);
}

static Datum
f2_shrink_history(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2(PG_GETARG_OID(0));
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftShrinkBlock why = sift_fsm_shrink_block(index, meta.shrink_blocked);
	Datum		v[2] = {0};
	bool		nulls[2] = {false};

	nulls[0] = why == SIFT_SHRINK_OPEN;
	v[0] = CStringGetTextDatum(sift_shrink_block_name(why));
	nulls[1] = meta.last_shrink_at == 0;
	v[1] = TimestampTzGetDatum(meta.last_shrink_at);
	index_close(index, AccessShareLock);
	return sift_result_row(fcinfo, v, nulls);
}

typedef struct F2IndexTally
{
	int64		granules;
	int64		preagg_bytes;
	int64		preagg_units;
} F2IndexTally;

static bool
index_info_partition(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tail pg_attribute_unused(), const SiftPartDesc *pd, int np, void *arg)
{
	F2IndexTally *info = arg;

	for (int p = 0; p < np; p++)
	{
		SiftPart   *part;
		const SiftSecDirEntry *sec;
		uint32		ng;

		if (pd[p].ngranules > 0 && !(pd[p].ext_flags & SIFT_PART_EXT_PREAGG))
		{
			info->granules += pd[p].ngranules;
			continue;
		}
		part = sift_part_open_desc(rel, &pd[p], (uint32) e->part_id);
		ng = pd[p].ngranules > 0 ? pd[p].ngranules : part->hdr.ngranules;
		info->granules += ng;
		if ((pd[p].ext_flags & SIFT_PART_EXT_PREAGG) && (sec = sift_part_section(part, SEC_PREAGG)) != NULL)
		{
			info->preagg_bytes += (int64) sec->len;
			info->preagg_units += (int64) part->hdr.ngranules;
		}
	}
	return true;
}

static Datum
f2_index_info(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2(PG_GETARG_OID(0));
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftF2Free st = sift_f2_inspect_free(index);
	F2IndexTally	info = {0};
	SiftF2Counts count = sift_f2_inspect_partitions(index, true, index_info_partition, &info);
	Datum		v[16] = {0};
	bool		nulls[16] = {false};

	v[0] = Int64GetDatum(RelationGetNumberOfBlocks(index));
	v[1] = Int64GetDatum(meta.high_water);
	v[2] = Int64GetDatum(st.reusable_blocks + st.quarantine_blocks + st.struct_pending_blocks);
	v[3] = Int64GetDatum(st.reusable_blocks);
	v[4] = Int64GetDatum(st.reusable_extents);
	v[5] = Int32GetDatum((int32) count.parts);
	nulls[6] = true;
	v[7] = Int64GetDatum((int64) (meta.total_rows - meta.total_dead));
	v[8] = Int64GetDatum((int64) meta.total_bytes);
	v[9] = Int64GetDatum(info.granules);
	v[10] = Int32GetDatum((int32) count.slabs);
	v[11] = Int32GetDatum(sift_col_rel(index)->schema->ncols);
	nulls[12] = true;
	v[13] = CStringGetTextDatum(sift_simd_level_name(sift_cpu.active));
	v[14] = Int64GetDatum(info.preagg_bytes);
	v[15] = Int64GetDatum(info.preagg_units);
	index_close(index, AccessShareLock);
	return sift_result_row(fcinfo, v, nulls);
}

static Datum
f2_segments(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2(PG_GETARG_OID(0));
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftManifestRead mr = sift_manifest_read_range(index, NULL, NULL);

	InitMaterializedSRF(fcinfo, 0);
	for (int i = 0; i < mr.n; i++)
	{
		int			np;
		SiftPartDesc *pd = sift_manifest_read_parts(index, &mr.entries[i], &np);

		for (int p = 0; p < np; p++)
		{
			SiftPart   *part = sift_part_open_desc(index, &pd[p], (uint32) mr.entries[i].part_id);
			int			n;
			Datum		v[12] = {0};
			bool		nulls[12] = {false};

			(void) sift_part_blocks(part, &n);
			v[0] = Int64GetDatum((int64) pd[p].part_gen);
			v[1] = CStringGetTextDatum("immutable");
			v[2] = Int64GetDatum((int64) pd[p].nrows);
			v[3] = Int64GetDatum((int64) pd[p].nbytes);
			nulls[4] = nulls[5] = true;
			v[6] = Int32GetDatum((int32) part->hdr.ngranules);
			v[7] = BoolGetDatum(pd[p].ndead > 0);
			v[8] = Int64GetDatum((int64) pd[p].ndead);
			v[9] = Int32GetDatum(n);
			v[10] = Int32GetDatum(SIFT_FORMAT2_MAJOR);
			v[11] = Int64GetDatum(0);
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
		}
		if (sift_part_l0_head(index, &mr.entries[i]) != InvalidBlockNumber)
		{
			Datum		v[12] = {0};
			bool		nulls[12] = {false};

			v[0] = Int64GetDatum(0);
			v[1] = CStringGetTextDatum("buffer");
			nulls[2] = nulls[3] = nulls[4] = nulls[5] = nulls[6] = nulls[8] = nulls[11] = true;
			v[7] = BoolGetDatum(true);
			v[9] = Int32GetDatum(1);
			v[10] = Int32GetDatum(SIFT_FORMAT2_MAJOR);
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
		}
	}
	index_close(index, AccessShareLock);
	return (Datum) 0;
}

/* What each leaf holds: its chunks by the way they are coded, and the bytes of them and its dictionaries */
typedef struct LeafCensus
{
	int64		nconst,
				nfor,
				npack,
				ncodec,
				ninline,
				bytes,
				dict_bytes;
} LeafCensus;

static void
census_chunk(LeafCensus *lc, const SiftChunkRef *ref)
{
	int64	   *count[] = {&lc->nconst, &lc->nfor, &lc->npack, &lc->ninline, &lc->ncodec};

	lc->bytes += ref->len;
	(*count[sift_f2_codec_class(ref)])++;
}

typedef struct LeafVisit
{
	LeafCensus *lc;
	int			ncols;
} LeafVisit;

static void
census_ref(int col, const SiftChunkRef *ref, void *arg)
{
	const LeafVisit *v = arg;

	if (col < v->ncols)
		census_chunk(&v->lc[col], ref);
}

/* For a part without SEC_COL_STATS: the chunk refs of the granule headers, never the chunk bodies; col is the column of the chunk (the _tid chunk is skipped) */
void
sift_f2_part_chunk_refs(Relation index, const SiftPart *part, void (*fn) (int col, const SiftChunkRef *ref, void *arg), void *arg)
{
	const uint32 ng = part->hdr.ngranules;
	const uint32 nchunks = part->hdr.ncols + 1;
	const uint32 hdrlen = offsetof(SiftGranuleHeader, chunks) + nchunks * sizeof(SiftChunkRef);
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	SiftGranuleDesc *dir;
	SiftByteRange *ranges;
	char	   *buf;

	if (ng == 0)
		return;
	dir = sift_part_granule_dir(index, part);
	ranges = palloc(ng * sizeof(SiftByteRange));
	/* check-memory: allow one batch of granule headers (no chunk payloads) */
	buf = palloc((Size) ng * hdrlen);
	for (uint32 g = 0; g < ng; g++)
	{
		if (gs == NULL || dir[g].data_off + hdrlen > gs->len || hdrlen > dir[g].data_len)
			SIFT_SEG_CORRUPT(index, part->hdr.part_gen, "Granule %u of the part is outside its section.", g);
		ranges[g] = (SiftByteRange) {.off = gs->off + dir[g].data_off,.len = hdrlen,.dst_off = g * hdrlen};
	}
	sift_part_read_ranges(index, part, ranges, (int) ng, buf, SIFT_IOS_SELECTIVE);
	for (uint32 g = 0; g < ng; g++)
	{
		const SiftGranuleHeader *hdr = (const SiftGranuleHeader *) (buf + (Size) g * hdrlen);

		if (hdr->magic != SIFT_GRANULE_MAGIC || hdr->nchunks != nchunks)
			SIFT_SEG_CORRUPT(index, part->hdr.part_gen, "Granule %u of the part does not start with its header.", g);
		for (int c = 0; c < (int) hdr->nchunks - 1; c++)
			fn(c, &hdr->chunks[c + 1], arg);
	}
	pfree(ranges);
	pfree(buf);
	pfree(dir);
}

static Datum
f2_leaves(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2(PG_GETARG_OID(0));
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	const SiftColSchema *schema = sift_col_rel(index)->schema;
	LeafCensus *lc = palloc0(Max(schema->ncols, 1) * sizeof(LeafCensus));
	SiftManifestRead mr = sift_manifest_read_range(index, NULL, NULL);
	MemoryContext part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift leaves part");

	InitMaterializedSRF(fcinfo, 0);
	for (int i = 0; i < mr.n; i++)
	{
		int			np;
		SiftPartDesc *pd = sift_manifest_read_parts(index, &mr.entries[i], &np);

		for (int p = 0; p < np; p++)
		{
			MemoryContext old = MemoryContextSwitchTo(part_cx);
			SiftPart   *part = sift_part_open_desc(index, &pd[p], (uint32) mr.entries[i].part_id);
			const SiftPartDicts *ds = sift_part_dicts(index, part);
			SiftColStats cs;

			for (int k = 0; ds != NULL && k < ds->n; k++)
				if (ds->dir[k].col < schema->ncols)
					lc[ds->dir[k].col].dict_bytes += (int64) ds->dir[k].len;
			if (sift_part_col_stats(index, part, &cs))
			{
				for (int c = 0; c < Min((int) part->hdr.ncols, schema->ncols); c++)
				{
					SiftPartColStat st = sift_col_stats_get(&cs, c);

					lc[c].nconst += st.chunks[SIFT_F2_CODEC_CONST];
					lc[c].nfor += st.chunks[SIFT_F2_CODEC_DELTA];
					lc[c].npack += st.chunks[SIFT_F2_CODEC_PACKED];
					lc[c].ninline += st.chunks[SIFT_F2_CODEC_INLINE];
					lc[c].ncodec += st.chunks[SIFT_F2_CODEC_CODED];
					lc[c].bytes += (int64) st.total_bytes;
				}
			}
			else
			{
				LeafVisit	v = {lc, schema->ncols};

				sift_f2_part_chunk_refs(index, part, census_ref, &v);
			}
			MemoryContextSwitchTo(old);
			MemoryContextReset(part_cx);
		}
	}
	MemoryContextDelete(part_cx);
	for (int c = 0; c < schema->ncols; c++)
	{
		const SiftColDef *d = &schema->cols[c];
		Datum		v[11] = {Int32GetDatum(c), CStringGetTextDatum(sift_col_leaf_path(index->rd_att, d)), CStringGetTextDatum(d->kind == SIFT_COLK_SCALAR ? "scalar" : "group"),
		CStringGetTextDatum(sift_col_leaf_type(index->rd_att, d)), Int64GetDatum(lc[c].nconst), Int64GetDatum(lc[c].nfor), Int64GetDatum(lc[c].npack), Int64GetDatum(lc[c].ncodec),
		Int64GetDatum(lc[c].ninline), Int64GetDatum(lc[c].bytes), Int64GetDatum(lc[c].dict_bytes)};
		bool		nulls[11] = {false};

		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	index_close(index, AccessShareLock);
	return (Datum) 0;
}

static void
check_manifest(void *arg)
{
	(void) sift_manifest_check(arg);
}

static void
check_col_delta(void *arg)
{
	SiftManifestRead mr = sift_manifest_read_range(arg, NULL, NULL);

	for (int i = 0; i < mr.n; i++)
		sift_col_delta_check(arg, &mr.entries[i]);
}

static Datum
f2_verify(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2(PG_GETARG_OID(0));
	SiftErrCtx	ctx;

	sift_errctx_push_diagnostic(&ctx, RelationGetRelid(index));
	sift_check_maintain(RelationGetRelid(index));
	(void) sift_fsm_check(index);
	check_manifest(index);
	check_col_delta(index);
	sift_tier_check_remote(index);
	sift_f2_check_blocks(index);
	ereport(NOTICE, (errmsg("sift_col index \"%s\": %s", RelationGetRelationName(index), sift_f2_check_keys(index))));
	sift_f2_journal_check(index);
	if (PG_GETARG_BOOL(1))
		sift_f2_check_heap(index);
	sift_errctx_pop(&ctx);
	index_close(index, AccessShareLock);
	PG_RETURN_VOID();
}

static void
check_fsm(void *arg)
{
	(void) sift_fsm_check(arg);
}

static void
check_remote(void *arg)
{
	sift_tier_check_remote(arg);
}

static void
check_blocks(void *arg)
{
	sift_f2_check_blocks(arg);
}

static void
check_keys(void *arg)
{
	(void) sift_f2_check_keys(arg);
}

static void
check_heap(void *arg)
{
	sift_f2_check_heap(arg);
}

void
sift_f2_check_relation(SiftCheck *ck, Relation rel)
{
	if (sift_check_step(ck, SIFT_CHECK_WHOLE, check_fsm, rel) && sift_check_step(ck, SIFT_CHECK_WHOLE, check_manifest, rel) &&
		sift_check_step(ck, SIFT_CHECK_WHOLE, check_col_delta, rel) && sift_check_step(ck, SIFT_CHECK_WHOLE, check_remote, rel) &&
		sift_check_step(ck, SIFT_CHECK_WHOLE, check_blocks, rel))
		(void) sift_check_step(ck, SIFT_CHECK_WHOLE, check_keys, rel);
}

static void
check_journal(void *arg)
{
	sift_f2_journal_check(arg);
}

void
sift_f2_check(SiftCheck *ck, Oid indexoid, bool heapallindexed)
{
	Relation	index = open_f2(indexoid);
	SiftErrCtx	ctx;

	sift_check_maintain(RelationGetRelid(index));
	sift_errctx_push_diagnostic(&ctx, indexoid);
	sift_f2_check_relation(ck, index);
	(void) sift_check_step(ck, SIFT_CHECK_WHOLE, check_journal, index);
	if (heapallindexed)
		(void) sift_check_step(ck, SIFT_CHECK_WHOLE, check_heap, index);
	sift_errctx_pop(&ctx);
	index_close(index, AccessShareLock);
}

/* The steps a VACUUM takes on the index (the slab, the compaction, the summaries, the end of the file), without the heap's; the caller holds the table as a VACUUM does (open_f2_under) */
static void
sift_f2_maintain(Relation index)
{
	IndexVacuumInfo info = {.index = index};
	SiftF2Trace tr;

	Assert(CheckRelationOidLockedByMe(index->rd_index->indrelid, ShareUpdateExclusiveLock, true));
	sift_f2_trace_begin(&tr, index, SIFT_JOB_NONE, true);
	(void) sift_f2_vacuum_run(&info, NULL, SIFT_F2_VACUUM_FULL);
	sift_f2_say_maintain(&tr);
}

static Datum
f2_maintain(FunctionCallInfo fcinfo)
{
	Relation	index;

	PreventCommandIfReadOnly("sift.col_maintain()");
	PreventCommandDuringRecovery("sift.col_maintain()");
	index = open_f2_under(PG_GETARG_OID(0), ShareUpdateExclusiveLock);
	sift_check_maintain(RelationGetRelid(index));
	sift_f2_maintain(index);
	index_close(index, AccessShareLock);
	PG_RETURN_BOOL(true);
}

static Datum
f2_maintenance_due(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2(PG_GETARG_OID(0));
	SiftF2Rel  *f = sift_f2_rel(index);
	SiftManifestRead mr = sift_manifest_read_range(index, NULL, NULL);
	uint64		target = sift_compact_pressure_target(mr.entries, mr.n);
	int			groups = 0;

	for (int i = 0; i < mr.n; i++)
	{
		int			np,
					n;
		SiftCompactChain chain = {.policy = sift_f2_compact_policy(index),.l0_crowded = mr.entries[i].part_id == target,.rel = index,.part_id = mr.entries[i].part_id};
		SiftPartDesc *pd = sift_manifest_read_parts(index, &mr.entries[i], &np);
		SiftCompactCut cut = sift_f2_rel_cut(f);

		(void) sift_compact_plan_chained_cut(pd, np, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1), &cut, &chain, &n);
		groups += n;
	}
	index_close(index, AccessShareLock);
	if (groups == 0)
		PG_RETURN_NULL();
	PG_RETURN_TEXT_P(cstring_to_text(psprintf("%d groups of parts to compact", groups)));
}

static Datum
f2_maintenance_status(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2(PG_GETARG_OID(0));
	Oid			heapoid = index->rd_index->indrelid;
	SiftColMetaPageData meta = sift_col_meta_read(index);
	const PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(heapoid);
	Datum		v[7] = {0};
	Datum		blocked[6];
	bool		nulls[7] = {false};
	int			nblocked = sift_maint_collect_blockers(index, blocked);
	v[0] = ObjectIdGetDatum(heapoid);
	nulls[1] = nulls[2] = nulls[3] = tab == NULL;
	if (tab != NULL)
	{
		v[1] = TimestampTzGetDatum(Max(tab->last_vacuum_time, tab->last_autovacuum_time));
		nulls[1] = tab->last_vacuum_time == 0 && tab->last_autovacuum_time == 0;
		v[2] = Int64GetDatum(Max(tab->dead_tuples, 0) + Max(tab->ins_since_vacuum, 0));
		v[3] = Int64GetDatum(autovacuum_vac_thresh + (int64) (autovacuum_vac_scale * Max(tab->live_tuples, 0)));
	}
	nulls[4] = true;
	nulls[5] = meta.maint_requested_at == 0;
	v[5] = TimestampTzGetDatum(meta.maint_requested_at);
	v[6] = PointerGetDatum(construct_array(blocked, nblocked, TEXTOID, -1, false, TYPALIGN_INT));
	index_close(index, AccessShareLock);
	return sift_result_row(fcinfo, v, nulls);
}

static Datum
f2_tracking(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2(PG_GETARG_OID(0));
	bool		triggers,
				heard;
	Datum		v[4];
	bool		nulls[4] = {false};

	SIFT_COL_OPEN_GATE();
	sift_f2_track_state(index, &triggers, &heard);
	v[0] = BoolGetDatum(sift_col_track_on(index));
	v[1] = BoolGetDatum(triggers);
	v[2] = v[3] = BoolGetDatum(heard);

	index_close(index, AccessShareLock);
	return sift_result_row(fcinfo, v, nulls);
}

typedef struct DerivedWorkerPartsCtx
{
	Relation	index;
	SiftF2Counts count;
} DerivedWorkerPartsCtx;

static void
derived_worker_parts_cb(void *arg)
{
	DerivedWorkerPartsCtx *ctx = arg;
	bool		guard = sift_horizon_read_guard(ctx->index);
	SiftColMetaPageData meta = sift_col_meta_read(ctx->index);
	SiftDerivedLedger ledger;

	sift_derived_ledger_read(ctx->index, &meta, &ledger, false);
	sift_horizon_read_unguard(ctx->index, guard);
	for (int i = 0; i < ledger.n; i++)
		ctx->count.parts += ledger.records[i].link.derived_gen != 0;
}

/*
 * An index of format major 2 has no directory of segments to seal or promote: what waits is its slabs. Whether a step runs and the earliest retry are the queue's; the failures in a row, when
 * the last one was, its SQLSTATE and message are the metapage's, the SQLSTATE of the queue standing in for a failure the metapage could not note
 */
static Datum
f2_worker_state(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2_worker(PG_GETARG_OID(0));
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintRelState q = {0};
	SiftColMetaPageData meta;
	SiftF2Counts count = {0};
	uint32		sqlstate;
	uint32		ledger_errcode = 0;
	char		ledger_errmsg[SIFT_COL_MAINT_ERR_LEN] = {0};
	const char *errmsg;
	Datum		v[8] = {0};
	bool		nulls[8] = {false};

	if (index == NULL)
		PG_RETURN_NULL();
	if (m != NULL)
		q = sift_maint_rel_state(m, MyDatabaseId, RelationGetRelid(index));
	meta = sift_col_meta_read(index);
	if (sift_am_is_derived(meta.common.am_kind))
	{
		DerivedWorkerPartsCtx ctx = {.index = index};
		ErrorData  *e = sift_run_in_subxact(derived_worker_parts_cb, &ctx, NULL, NULL, 0);

		if (e != NULL)
		{
			(void) sift_damage_caught(e);
			ledger_errcode = (uint32) e->sqlerrcode;
			if (e->detail != NULL && e->detail[0] != '\0')
				snprintf(ledger_errmsg, sizeof(ledger_errmsg), "%s: %s", e->message, e->detail);
			else if (e->message != NULL)
				snprintf(ledger_errmsg, sizeof(ledger_errmsg), "%s", e->message);
			FreeErrorData(e);
		}
		else
			count = ctx.count;
	}
	else
		count = sift_f2_inspect_partitions(index, true, NULL, NULL);
	sqlstate = meta.failures_consec > 0 ? meta.maint_errcode :
		q.last_sqlstate != 0 ? q.last_sqlstate : ledger_errcode;
	errmsg = (meta.failures_consec > 0 && meta.maint_errmsg[0] != '\0') ? meta.maint_errmsg :
		q.err_detail[0] != '\0' ? q.err_detail : ledger_errmsg;
	v[0] = Int32GetDatum((int32) count.parts);
	v[1] = Int32GetDatum((int32) count.slabs);
	v[2] = BoolGetDatum(q.running || sift_f2_maintenance_busy(index));
	v[3] = Int32GetDatum((int32) meta.failures_consec);
	nulls[4] = meta.failures_consec == 0 || meta.maint_failed_at == 0;
	v[4] = TimestampTzGetDatum(meta.maint_failed_at);
	nulls[5] = q.next_retry == 0 || q.last_skip == SIFT_SKIP_NONE;
	v[5] = TimestampTzGetDatum(q.next_retry);
	nulls[6] = sqlstate == 0;
	v[6] = CStringGetTextDatum(unpack_sql_state((int) sqlstate));
	nulls[7] = errmsg[0] == '\0';
	v[7] = CStringGetTextDatum(errmsg);
	relation_close(index, AccessShareLock);
	return sift_result_row(fcinfo, v, nulls);
}

/* sift.col_refresh: an index of format major 2 keeps no pre-aggregate sidecar of a segment that its options could make stale, so there is nothing to rewrite */
static Datum
f2_refresh(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2(PG_GETARG_OID(0));
	Datum		v[2] = {Int32GetDatum(0), Int32GetDatum(0)};
	bool		nulls[2] = {false};

	sift_check_maintain(RelationGetRelid(index));
	index_close(index, AccessShareLock);
	return sift_result_row(fcinfo, v, nulls);
}

/* The last background step that ended well and the failures noted since the build, from the metapage */
static Datum
sift_f2_worker_history(FunctionCallInfo fcinfo)
{
	Relation	index = open_f2_worker(PG_GETARG_OID(0));
	SiftColMetaPageData meta;
	Datum		v[4] = {0};
	bool		nulls[4] = {false};
	const char *job;

	if (index == NULL)
		PG_RETURN_NULL();
	meta = sift_col_meta_read(index);
	job = sift_job_name(meta.maint_ok_job);

	nulls[0] = nulls[1] = nulls[2] = meta.maint_ok_at == 0;
	if (!nulls[0])
	{
		v[0] = TimestampTzGetDatum(meta.maint_ok_at);
		v[1] = CStringGetTextDatum(job ? job : "");
		v[2] = Int64GetDatum(meta.maint_ok_ms);
	}
	v[3] = Int64GetDatum(meta.failures_total);
	relation_close(index, AccessShareLock);
	return sift_result_row(fcinfo, v, nulls);
}

Datum
sift_col_v2_sql(SiftColSqlFn fn, FunctionCallInfo fcinfo)
{
	switch (fn)
	{
		case SIFT_SQL_SPACE:
			return f2_space(fcinfo);
		case SIFT_SQL_EXTENTS:
			return f2_extents(fcinfo);
		case SIFT_SQL_SHRINK_HISTORY:
			return f2_shrink_history(fcinfo);
		case SIFT_SQL_INDEX_INFO:
			return f2_index_info(fcinfo);
		case SIFT_SQL_SEGMENTS:
			return f2_segments(fcinfo);
		case SIFT_SQL_LEAVES:
			return f2_leaves(fcinfo);
		case SIFT_SQL_SECTIONS:
			return sift_f2_sections(fcinfo);
		case SIFT_SQL_VERIFY:
			return f2_verify(fcinfo);
		case SIFT_SQL_MAINTAIN:
			return f2_maintain(fcinfo);
		case SIFT_SQL_MAINTENANCE_DUE:
			return f2_maintenance_due(fcinfo);
		case SIFT_SQL_MAINTENANCE_STATUS:
			return f2_maintenance_status(fcinfo);
		case SIFT_SQL_TRACKING:
			return f2_tracking(fcinfo);
		case SIFT_SQL_WORKER_STATE:
			return f2_worker_state(fcinfo);
		case SIFT_SQL_WORKER_HISTORY:
			return sift_f2_worker_history(fcinfo);
		case SIFT_SQL_REFRESH:
			return f2_refresh(fcinfo);
		case SIFT_SQL_CLUSTERING:
			return sift_f2_col_clustering(fcinfo);
	}
	pg_unreachable();
}
