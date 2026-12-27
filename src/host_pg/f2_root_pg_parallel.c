#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg_storage.h"

SiftStatus
f2e_stream_begin(MemoryContext caller, MemoryContext *stream, MemoryContext *part, bool *recovery,
				 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*stream = AllocSetContextCreate(caller, "sift plan stream", ALLOCSET_SMALL_SIZES);
		*part = AllocSetContextCreate(*stream, "sift plan part", ALLOCSET_SMALL_SIZES);
		*recovery = RecoveryInProgress();
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_stream_emit(SiftPlanEmit emit, void *arg, const SiftParPlan *plan, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		emit(arg, plan);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_stream_match(SiftPlanPartMatch match, const SiftPartitionEntry *entry, void *arg, bool *matched,
				 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*matched = match(entry, arg);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_stream_visit(SiftPlanVisit visit, void *arg, SiftPlanStream *stream,
				 const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version,
				 const SiftPartDesc *desc, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		visit(arg, stream, entry, tail, version, desc);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_stream_delta(Relation rel, const SiftPartTailView *tail, uint32 part_id, uint64 version,
				 char **data, uint32 *length, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftPartTailView tv = *tail;
		SiftColDeltaDiskReader dr = {.rel = rel, .part_id = part_id, .snap_manifest_ver = version};
		SiftColDeltaPageReader rdr = sift_col_delta_disk_reader(&dr);
		BlockNumber *dblks = NULL;
		int ndir = 0;
		if (!sift_cddir_chain_entries_cov(&tv.col_delta, &rdr, &tv.cd_entries, &tv.cd_cov,
										  &tv.ncd_cov, &tv.cd_cov_complete, &dblks, &ndir) &&
			tv.cd_entries)
		{
			StringInfoData cb;
			tv.ncd_entries = tv.col_delta.npages;
			initStringInfo(&cb);
			sift_par_cdview_append(&cb, &tv);
			if (cb.len > 0)
			{
				*data = cb.data;
				*length = cb.len;
			}
			else
				pfree(cb.data);
		}
		if (dblks)
			pfree(dblks);
		if (tv.cd_entries)
			pfree(tv.cd_entries);
		if (tv.cd_cov)
			pfree(tv.cd_cov);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_stream_note(const SiftPartTailView *tail, bool matched)
{
	sift_phase_visit(sift_resource_id(col_scan_schedule, stream_partition_visits, count));
#ifdef SIFT_TESTING
	if (matched)
		sift_f2_note_plan_tail_hydration(tail);
#endif
}

typedef struct PreparedScan
{
	Relation irel;
	Snapshot snap;
	F2Scan *scan_s;
	SiftF2Rel *f;
	const struct SiftScopeRouter *router;
	SiftF2KeySet *keys;
	SiftF2TimeWin *time;
	bool possible;
	bool union_keys;
	bool survey;
	bool recovery;
	int npreds;
	uint64 heard_xmin;
} PreparedScan;

SiftStatus
f2e_parallel_prepare(IndexScanDesc scan, PreparedScan *prepared, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		F2Scan *s = scan->opaque;
		Relation rel = scan->indexRelation;
		Snapshot snap = scan->xs_snapshot ? scan->xs_snapshot : GetActiveSnapshot();
		if (!s->prepared)
			sift_f2_scan_prepare(scan, s);
		if (s->possible && !s->compiled)
			compile_preds(s, sift_col_rel(rel)->schema);
		prepared->irel = rel;
		prepared->snap = snap;
		prepared->scan_s = s;
		prepared->f = sift_f2_rel(rel);
		prepared->router = s->router;
		prepared->keys = &s->keys;
		prepared->time = &s->time;
		prepared->possible = s->possible;
		prepared->union_keys = s->union_keys != NULL;
		prepared->survey = s->survey;
		prepared->recovery = RecoveryInProgress();
		prepared->npreds = s->npreds;
		prepared->heard_xmin = sift_f2_deletes_heard(rel, scan->heapRelation, snap)
								   ? U64FromFullTransactionId(sift_vis_snap_xmin(snap))
								   : 0;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_parallel_spans(Relation rel, F2Scan *scan, const SiftF2Rel *metadata, const SiftPartDesc *desc,
				   uint32 part_id, int *count, uint32 **items, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftF2Spans sp;
		*count = sift_f2_granule_spans(rel, sift_part_open_desc(rel, desc, part_id), metadata,
									   &scan->keys, &scan->keyplan, &sp, CurrentMemoryContext);
		if (*count > 0)
		{
			Size size = *count * sizeof(sp.items[0]);
			*items = memcpy(palloc(size), sp.items, size);
		}
		sift_f2_spans_release(&sp);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_parallel_units(Relation rel, F2Scan *scan, Snapshot snapshot, const uint64 *staged, int n,
				   F2UnitFn collect, void *arg, uint64 magic, StringInfo *shared, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const SiftPlanSnapshot *plan = sift_f2_scan_plan_get(rel, scan);
		StringInfo sh = makeStringInfo();
		uint64 hdr[2] = {magic, (uint64) n};
		sift_plan_ensure_hydrated(rel, &plan, scan->cx);
		appendBinaryStringInfo(sh, (const char *) hdr, sizeof(hdr));
		if (n > 0)
			appendBinaryStringInfo(sh, (const char *) staged, n * sizeof(uint64));
		walk_units(rel, scan, plan, snapshot, staged, n, false, collect, arg);
		*shared = sh;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_parallel_wanted(Relation rel, F2Scan *scan, const SiftPartitionEntry *entry,
					const SiftPartTailView *tail, const SiftPartDesc *desc, bool *wanted,
					SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*wanted = desc ? sift_f2_part_wanted(scan, tail, desc)
					   : sift_f2_slab_wanted(rel, scan, entry, tail);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_parallel_append(StringInfo shared, const SiftPartTailView *tail, uint32 *offset,
					SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*offset = sift_par_cdview_append(shared, tail);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_parallel_finish(StringInfo shared, char **data, uint32 *words, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_sb_pad8(shared);
		*data = shared->data;
		*words = shared->len / sizeof(uint64);
		pfree(shared);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_morsel_init(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int n,
				void *morsel, MemoryContextCallbackFunction drop_cb, bool *recheck,
				MemoryContext *part_cx, PartCx **part, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		F2Scan *s = scan->opaque;
		MemoryContext old = MemoryContextSwitchTo(s->cx);
		sift_standby_recycled_attach();
		s->sink = sink;
		s->sink_arg = arg;
		s->sink_leaves = leaves;
		s->nsink_leaves = n;
		sift_f2_scan_prepare(scan, s);
		*recheck = s->recheck_all;
		if (!*recheck)
		{
			MemoryContextCallback *cb;
			if (!s->compiled)
				compile_preds(s, sift_col_rel(scan->indexRelation)->schema);
			cb = palloc0(sizeof(*cb));
			cb->func = drop_cb;
			cb->arg = morsel;
			MemoryContextRegisterResetCallback(s->cx, cb);
			s->morsel = morsel;
			*part_cx = sift_mem_allocset_exact_create(s->cx, "sift f2 morsel part");
			*part = palloc0(sizeof(PartCx));
		}
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_morsel_get(IndexScanDesc scan, void **morsel)
{
	F2Scan *s = scan->opaque;
	*morsel = s->morsel;
}

void
f2e_morsel_detach(SiftF2PartPin *pin, SiftF2PinSlot *slot)
{
	sift_f2_pin_slot_detach(slot);
	pin->ext_holds--;
}

SiftStatus
f2e_morsel_delta(SiftParCdViewRead read, void *arg, MemoryContext cx, uint32 offset, void **data,
				 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*data = read(arg, offset, cx);
	}
	SIFT_HOST_CATCH();
	return status;
}

typedef struct MorselContext
{
	MemoryContext previous;
	SiftErrCtx error;
	SiftScanCacheStats *cache;
	Snapshot snap;
	const SiftColSchema *schema;
} MorselContext;

static void
morsel_begin(IndexScanDesc scan, MorselContext *ctx)
{
	F2Scan *s = scan->opaque;
	ctx->schema = sift_col_rel(scan->indexRelation)->schema;
	ctx->snap = scan->xs_snapshot ? scan->xs_snapshot : GetActiveSnapshot();
	ctx->previous = MemoryContextSwitchTo(s->cx);
	ctx->cache = s->grans ? sift_cache_stats_push(&s->grans->cache) : NULL;
}
#define MORSEL_TRY(scan, err)                                                                      \
	SiftStatus status;                                                                             \
	SIFT_HOST_TRY(err, status)                                                                     \
	{                                                                                              \
		F2Scan *s = scan->opaque;                                                                  \
		Relation rel = scan->indexRelation;                                                        \
		MorselContext ctx;                                                                         \
		morsel_begin(scan, &ctx);                                                                  \
		PG_TRY();                                                                                  \
		{                                                                                          \
			sift_errctx_push(&ctx.error, RelationGetRelid(rel));

#define MORSEL_END()                                                                               \
	sift_errctx_pop(&ctx.error);                                                                   \
	}                                                                                              \
	PG_FINALLY();                                                                                  \
	{                                                                                              \
		if (s->grans)                                                                              \
			sift_cache_stats_pop(ctx.cache);                                                       \
		MemoryContextSwitchTo(ctx.previous);                                                       \
	}                                                                                              \
	PG_END_TRY();                                                                                  \
	}                                                                                              \
	SIFT_HOST_CATCH();                                                                             \
	return status

SiftStatus
f2e_morsel_pending(IndexScanDesc scan, uint64 part_id, BlockNumber head,
				   const SiftPendDelIndex *staged, SiftPendDelIndex **pending, SiftErrBuf *err)
{
	MORSEL_TRY(scan, err)
	{
		*pending = sift_f2_pending_index_head(rel, part_id, head, ctx.snap, staged);
	}
	MORSEL_END();
}

SiftStatus
f2e_morsel_slab(IndexScanDesc scan, const SiftPartitionEntry *entry,
				const SiftPendDelIndex *pending, BlockNumber head, SiftErrBuf *err)
{
	MORSEL_TRY(scan, err)
	{
		scan_slab(rel, s, sift_f2_rel(rel), ctx.schema, entry, head, pending, ctx.snap);
	}
	MORSEL_END();
}

SiftStatus
f2e_morsel_open(IndexScanDesc scan, const SiftPartDesc *desc, SiftF2PinSlot *slot, MemoryContext cx,
				const SiftPartitionEntry *entry, const SiftPartTailView *tail, PartCx *part,
				uint32 part_id, uint64 version, SiftF2PartPin **held, bool *opened, SiftErrBuf *err)
{
	MORSEL_TRY(scan, err)
	{
		sift_f2_pin_slot_attach(sift_f2_scan_pin(rel, desc, part_id), slot, held);
		(*held)->ext_holds++;
		s->part = desc;
		s->tids_unneeded = false;
		s->cands = NULL;
		F2_STAT(parts_read);
		MemoryContextSwitchTo(cx);
		*opened = part_open(rel, s, ctx.schema, entry, tail, version, *held, ctx.snap,
							PG_UINT32_MAX, part);
		MemoryContextSwitchTo(s->cx);
	}
	MORSEL_END();
}

SiftStatus
f2e_morsel_span(IndexScanDesc scan, SiftF2PartPin *pin, const PartCx *part,
				const SiftPendDelIndex *pending, uint32 first, uint32 count, bool opened,
				SiftErrBuf *err)
{
	MORSEL_TRY(scan, err)
	{
		if (opened)
			scan_span(rel, s, ctx.schema, pin, &part->pp, first, first + count, pending, ctx.snap);
		else if (s->grans)
			s->grans->pruned_dict += count;
	}
	MORSEL_END();
}
