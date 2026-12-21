/*
 * col/f2/par.c - the parallel scan of a format-2 index: the leader lists the units of the scan once (a part of a partition that the key ranges and the zone maps leave, or the L0 slab of a partition)
 * into the references of col/f2/sink/sink.h, and every participant takes runs of the granules of the units. The units, the granule runs and the visibility of a row are those of the serial scan
 * (f2_scan.c): this file only decides which participant reads which run, and keeps the part a participant has open between its runs.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/relscan.h"
#include "miscadmin.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "col/f2/plan_stream.h"
#include "col/f2/pull_prune.h"
#include "col/f2/scan/par_int.h"
#include "col/f2/cache.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/f2/scope/route.h"
#include "core/errctx.h"
#include "core/f2/manifest/source.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "lib/stringinfo.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"

typedef struct PartStream
{
	SiftPlanStream stream;
	SiftPlanPartMatch match;
	SiftPlanVisit visit;
	void	   *state;
	MemoryContext part_cx;
} PartStream;

#define STREAM_FIXED (sizeof(PartStream) + sizeof(SiftSourceCursor) + sizeof(SiftSourcePage) + sizeof(SiftParPartRef) + sizeof(SiftF2Spans) + sizeof(SiftPartDesc))

Size
sift_f2_plan_window(void)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, f2_plan_window_visits, count));
	return (SIFT_PARTDIR_MAX_LEVEL + 4) * BLCKSZ + STREAM_FIXED;
}

static void
stream_charge(SiftPlanStream *s, Size allocated)
{
	s->peak = Max(s->peak, allocated + STREAM_FIXED);
	if (s->peak > s->bytes)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("parallel scan metadata exceeds its reserved window"),
						errhint("Increase work_mem or disable parallel aggregation.")));
}

static void
emit_page(SiftPlanStream *s, const SiftParPlan *page)
{
	MemoryContext old = MemoryContextSwitchTo(s->caller);

	stream_charge(s, MemoryContextMemAllocated(s->cx, true));
	s->emit(s->arg, page);
	MemoryContextSwitchTo(old);
}

void
sift_f2_stream_ref(SiftPlanStream *stream, const SiftParPartRef *ref)
{
	emit_page(stream, &(SiftParPlan) {.ref_bytes = sizeof(*ref),.refs = (void *) ref,.nrefs = 1});
}

static void
emit_staged(void *arg, uint64 *ids, int n)
{
	emit_page(arg, &(SiftParPlan) {.ref_bytes = sizeof(SiftParPartRef),.staged_dead = ids,.nstaged = n});
}

static void
visit_part(PartStream *p, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 version, const SiftPartDesc *d)
{
	MemoryContext old = MemoryContextSwitchTo(p->part_cx);

	p->visit(p->state, &p->stream, e, tv, version, d);
	MemoryContextSwitchTo(old);
	MemoryContextReset(p->part_cx);
}

static bool
stream_part_match(const SiftPartitionEntry *e, void *arg)
{
	PartStream *p = arg;

	return p->match(e, p->state);
}

static bool
stream_partition(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 version, void *arg)
{
	sift_phase_visit(sift_resource_id(col_scan_schedule, stream_partition_visits, count));
	PartStream *p = arg;
	SiftSourceCursor cursor;
	SiftSourcePage page;

#ifdef SIFT_TESTING
	if (p->match != NULL)
		sift_f2_note_plan_tail_hydration(tv);
#endif
	p->stream.cd_view_off = 0;
	if (tv->has_col_delta && (tv->col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0)
	{
		SiftColDeltaDiskReader dr = {.rel = rel,.part_id = (uint32) e->part_id,.snap_manifest_ver = version};
		SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&dr);
		SiftPartTailView tv_cd = *tv;
		BlockNumber *dir_blks = NULL;
		int			ndir = 0;
		const char *why;

		why = sift_cddir_chain_entries_cov(&tv->col_delta, &reader, &tv_cd.cd_entries,
										   &tv_cd.cd_cov, &tv_cd.ncd_cov, &tv_cd.cd_cov_complete,
										   &dir_blks, &ndir);
		if (dir_blks != NULL)
			pfree(dir_blks);
		if (why == NULL && tv_cd.cd_entries != NULL)
		{
			StringInfoData cd_buf;

			tv_cd.ncd_entries = tv->col_delta.npages;
			initStringInfo(&cd_buf);
			(void) sift_par_cdview_append(&cd_buf, &tv_cd);
			if (cd_buf.len > 0)
			{
				p->stream.cd_view_off = p->stream.cdview_len;
				p->stream.cdview_len += (uint32) cd_buf.len;
				emit_page(&p->stream, &(SiftParPlan) {.ref_bytes = sizeof(SiftParPartRef),.cdview = cd_buf.data,.cdview_bytes = (uint32) cd_buf.len});
			}
			pfree(cd_buf.data);
		}
		if (tv_cd.cd_entries != NULL)
			pfree(tv_cd.cd_entries);
		if (tv_cd.cd_cov != NULL)
			pfree(tv_cd.cd_cov);
	}
	sift_source_begin(&cursor, e);
	while (sift_source_next(rel, e, &cursor, &page))
	{
		stream_charge(&p->stream, cursor.peak + MemoryContextMemAllocated(p->part_cx, false));
		for (uint32 i = 0; i < page.n; i++)
			visit_part(p, e, tv, version, &page.parts[i]);
	}
	if (BlockNumberIsValid(tv->l0_head))
		visit_part(p, e, tv, version, NULL);
	return false;
}

Size
sift_f2_stream_parts_matching(Relation rel, Snapshot snap, Size bytes, SiftPlanEmit emit, void *arg,
							  SiftPlanPartMatch match, SiftPlanVisit visit, void *state)
{
	PartStream p = {.stream = {emit, arg, CurrentMemoryContext, NULL, bytes, 0, 0, sizeof(uint64)},.match = match,.visit = visit,.state = state};
	SiftStructRead read;

	if (bytes < sift_f2_plan_window())
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("parallel scan window cannot hold one manifest page and its cursor"),
						errhint("Increase work_mem or disable parallel aggregation.")));
	MemoryContext stream_cx = AllocSetContextCreate(CurrentMemoryContext, "sift plan stream", ALLOCSET_SMALL_SIZES);

	p.stream.cx = stream_cx;
	p.part_cx = AllocSetContextCreate(stream_cx, "sift plan part", ALLOCSET_SMALL_SIZES);
	MemoryContextSwitchTo(stream_cx);
	if (!RecoveryInProgress() && sift_stage_has_pending(rel))
		sift_stage_flush(rel);
	sift_stage_stream_dead(rel, snap, emit_staged, &p.stream);
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftManifestWalk walk = sift_manifest_walk_open(&read);

		sift_manifest_walk_matching_partitions(&walk, match != NULL ? stream_part_match : NULL, stream_partition, &p);
		sift_manifest_walk_close(&walk);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(p.stream.caller);
	MemoryContextDelete(stream_cx);
	return p.stream.peak;
}

Size
sift_f2_stream_parts(Relation rel, Snapshot snap, Size bytes, SiftPlanEmit emit, void *arg, SiftPlanVisit visit, void *state)
{
	return sift_f2_stream_parts_matching(rel, snap, bytes, emit, arg, NULL, visit, state);
}

typedef struct PlanBuild
{
	const SiftF2Rel *f;
	SiftPlanStream *stream;
	SiftParPlan *out;
	uint32		cap;
	FullTransactionId heard_xmin;	/* valid: the index heard every delete the snapshot sees (sift_f2_deletes_heard), and the xmin of the snapshot */
	uint64		manifest_ver;	/* of the plan the units are read from */
	StringInfoData shared;
	bool		has_shared;
	uint64		last_cd_part_id;
	uint32		last_cd_off;
} PlanBuild;

static void
plan_add(PlanBuild *b, const SiftParPartRef *ref)
{
	if (b->stream != NULL)
	{
		sift_f2_stream_ref(b->stream, ref);
		return;
	}
	if (b->out->nrefs == b->cap)
		b->out->refs = repalloc(b->out->refs, (b->cap *= 2) * sizeof(SiftParPartRef));
	((SiftParPartRef *) b->out->refs)[b->out->nrefs++] = *ref;
}

static void
plan_span(PlanBuild *b, SiftParPartRef *ref, const SiftScopeRouter *router, uint32 first, uint32 end)
{
	if (router == NULL)
	{
		ref->g_base = first;
		ref->hdr.ngranules = end - first;
		ref->hdr.est_work = sift_par_part_est_work(&ref->desc, ref->hdr.ngranules);
		plan_add(b, ref);
		return;
	}
	while (first < end)
	{
		uint32 next;

		if (!sift_scope_router_wants(router, ref->desc.part_gen, first))
		{
			first++;
			continue;
		}
		for (next = first + 1; next < end && sift_scope_router_wants(router, ref->desc.part_gen, next); next++)
			;
		ref->g_base = first;
		ref->hdr.ngranules = next - first;
		ref->hdr.est_work = sift_par_part_est_work(&ref->desc, ref->hdr.ngranules);
		plan_add(b, ref);
		first = next;
	}
}

typedef struct SlabPlan
{
	PlanBuild  *build;
	SiftParPartRef *ref;
} SlabPlan;

static void
plan_slab(void *arg, BlockNumber head)
{
	SlabPlan   *s = arg;

	s->ref->l0_head = head;
	plan_add(s->build, s->ref);
}

static void
plan_unit(F2Scan *s, Relation rel, const F2Unit *u, void *arg)
{
	PlanBuild  *b = arg;
	SiftParPartRef ref = {0};
	SiftF2Spans spans;
	int			nspans;
	SiftPart   *part;

	sift_par_part_ref_set_entry(&ref, u->e, u->tv, b->manifest_ver);
	if (b->stream != NULL && b->stream->cd_view_off != 0)
		ref.cd_view_off = b->stream->cd_view_off;
	else if (b->has_shared && u->tv != NULL && u->tv->ncd_entries > 0)
	{
		if (b->last_cd_off == 0 || b->last_cd_part_id != u->e->part_id)
		{
			b->last_cd_part_id = u->e->part_id;
			b->last_cd_off = sift_par_cdview_append(&b->shared, u->tv);
		}
		ref.cd_view_off = b->last_cd_off;
	}
	if (u->d == NULL)
	{
		ref.hdr.ngranules = 1;
		ref.hdr.flags = SIFT_PAR_PART_L0_SLAB;
		sift_l0_slab_units(rel, u->e->part_id, ref.l0_head, plan_slab, &(SlabPlan) {b, &ref});
		return;
	}
	ref.desc = *u->d;
	if (sift_vis_part_inserts_settled(u->d, b->heard_xmin) && u->d->dv_blk == InvalidBlockNumber && u->tv->pd_head == InvalidBlockNumber && !u->tv->has_col_delta)
		ref.hdr.flags |= SIFT_PAR_PART_ALL_VISIBLE;
	if (u->tv->pd_head != InvalidBlockNumber)
		ref.hdr.flags |= SIFT_PAR_PART_HAS_PEND_DEL;
	if (u->d->ngranules && !s->npreds && !s->union_keys)
	{
		plan_span(b, &ref, s->router, 0, u->d->ngranules);
		return;
	}
	part = sift_part_open_desc(rel, u->d, (uint32) u->e->part_id);
	nspans = sift_f2_granule_spans(rel, part, b->f, &s->keys, &s->keyplan, &spans, CurrentMemoryContext);
	for (int i = 0; i < nspans; i++)
		plan_span(b, &ref, s->router, spans.items[i][0], spans.items[i][1]);
	sift_f2_spans_release(&spans);
}

void
sift_f2_par_plan_build(IndexScanDesc scan, SiftParPlan *out)
{
	F2Scan	   *s = scan->opaque;
	Relation	rel = scan->indexRelation;
	Snapshot	snap = scan->xs_snapshot != NULL ? scan->xs_snapshot : GetActiveSnapshot();
	PlanBuild	b = {.f = sift_f2_rel(rel),.out = out,.cap = 16,
	.heard_xmin = sift_f2_deletes_heard(rel, scan->heapRelation, snap) ? sift_vis_snap_xmin(snap) : InvalidFullTransactionId};
	const SiftPlanSnapshot *plan;
	int			nstaged;
	uint64	   *staged;

	*out = (SiftParPlan) {.ref_bytes = sizeof(SiftParPartRef),.refs = palloc(b.cap * sizeof(SiftParPartRef))};
	if (!s->prepared)
		sift_f2_scan_prepare(scan, s);
	if (!s->possible)
		return;
	if (!RecoveryInProgress() && sift_stage_has_pending(rel))
		sift_stage_flush(rel);
	staged = sift_stage_dead(rel, snap, &nstaged);
	if (!s->compiled)
		compile_preds(s, sift_col_rel(rel)->schema);
	plan = sift_f2_scan_plan_get(rel, s);
	sift_plan_ensure_hydrated(rel, &plan, s->cx);
	b.manifest_ver = plan->manifest_version;
	{
		uint64		hdr[2] = {SIFT_PAR_VIEW_MAGIC, (uint64) nstaged};

		initStringInfo(&b.shared);
		appendBinaryStringInfo(&b.shared, (const char *) hdr, sizeof(hdr));
		if (nstaged > 0)
			appendBinaryStringInfo(&b.shared, (const char *) staged, (Size) nstaged * sizeof(*staged));
		b.has_shared = true;
	}
	walk_units(rel, s, plan, snap, staged, nstaged, false, plan_unit, &b);
	if (staged != NULL)
		pfree(staged);
	if ((b.shared.len % sizeof(uint64)) != 0)
		appendBinaryStringInfo(&b.shared, "\0\0\0\0\0\0\0", (int) (sizeof(uint64) - (b.shared.len % sizeof(uint64))));
	out->staged_dead = (uint64 *) b.shared.data;
	out->nstaged = (uint32) (b.shared.len / sizeof(uint64));
}

typedef struct IndexStream
{
	PlanBuild build;
	IndexScanDesc scan;
} IndexStream;

static void
stream_unit(void *arg, SiftPlanStream *stream, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 version, const SiftPartDesc *d)
{
	IndexStream *p = arg;
	F2Scan *s = p->scan->opaque;
	Relation rel = p->scan->indexRelation;
	SiftF2TimeWin win = sift_f2_time_window_clean_flags(tv->has_col_delta ? tv->col_delta.flags : 0, &s->time);

	if (!sift_f2_entry_meets_keys(e, &s->keys))
		return;
	if (d != NULL)
	{
		if (!sift_f2_part_wanted(s, tv, d) || !sift_f2_entry_meets_time(e, &win) || !sift_f2_part_meets_time(d, &win))
			return;
	}
	else if (s->survey || !sift_f2_slab_wanted(rel, s, e, tv))
		return;
	p->build.stream = stream;
	p->build.manifest_ver = version;
	plan_unit(s, rel, &(F2Unit) {e, d, NULL, tv, version}, &p->build);
}

static bool
par_stream_match(const SiftPartitionEntry *e, void *arg)
{
	const IndexStream *p = arg;
	const F2Scan *s = p->scan->opaque;

	return sift_f2_entry_meets_keys(e, &s->keys);
}

Size
sift_f2_par_plan_stream(IndexScanDesc scan, Size bytes, SiftPlanEmit emit, void *arg)
{
	F2Scan *s = scan->opaque;
	Relation rel = scan->indexRelation;
	Snapshot snap = scan->xs_snapshot != NULL ? scan->xs_snapshot : GetActiveSnapshot();
	IndexStream p = {.scan = scan,.build = {.f = sift_f2_rel(rel),
		.heard_xmin = sift_f2_deletes_heard(rel, scan->heapRelation, snap) ? sift_vis_snap_xmin(snap) : InvalidFullTransactionId}};

	if (!s->prepared)
		sift_f2_scan_prepare(scan, s);
	if (!s->possible)
		return 0;
	if (!s->compiled)
		compile_preds(s, sift_col_rel(rel)->schema);
	return sift_f2_stream_parts_matching(rel, snap, bytes, emit, arg, par_stream_match, stream_unit, &p);
}

/* What a participant keeps between the runs of granules it takes: the pending deletes of the partition and the part it has open */
typedef struct MorselCx
{
	const SiftPendDelIndex *staged_px;	/* the rows the transaction deleted (the leader's list), as one set for every partition */
	uint64		px_part_id;
	SiftPendDelIndex *px;
	bool		have_px;
	MemoryContext part_cx;		/* what is built for the open part: reset when another is opened */
	SiftF2PartPin *pin;
	uint64		part_gen;
	uint64		part_id;
	bool		open;			/* false: the predicates ruled out every row of the part */
	SiftPartDesc desc;
	PartCx		cx;
	MemoryContextCallback release;
	SiftF2PinSlot pin_slot;
	const uint64 *view;
	SiftParCdViewRead cdview_read;
	void	   *cdview_arg;
} MorselCx;

static void
morsel_release(MorselCx *m)
{
	SiftF2PartPin *pin = m->pin;

	if (pin != NULL)
	{
		sift_f2_pin_slot_detach(&m->pin_slot);
		pin->ext_holds--;
		sift_f2_pin_release(pin);
	}
}

static void
morsel_release_px(MorselCx *m)
{
	sift_pdel_idx_release(m->px, m->staged_px);
	m->px = NULL;
}

static void
release_at_reset(void *arg)
{
	MorselCx   *m = arg;

	morsel_release_px(m);
	morsel_release(m);
}

void
sift_f2_scan_morsel_begin(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves, const struct SiftPendDelIndex *staged)
{
	F2Scan	   *s = scan->opaque;
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	MorselCx   *m = palloc0(sizeof(MorselCx));

	sift_standby_recycled_attach();
	s->sink = sink;
	s->sink_arg = arg;
	s->sink_leaves = leaves;
	s->nsink_leaves = nleaves;
	sift_f2_scan_prepare(scan, s);
	if (s->recheck_all)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a qual of the aggregate cannot be decided on the stored values"),
						errhint("Run the statement with sift.enable_agg = off: the heap decides such a qual.")));
	if (!s->compiled)
		compile_preds(s, sift_col_rel(scan->indexRelation)->schema);
	m->staged_px = staged;
	m->part_cx = sift_mem_allocset_exact_create(s->cx, "sift f2 morsel part");
	m->release = (MemoryContextCallback) {.func = release_at_reset,.arg = m};
	MemoryContextRegisterResetCallback(s->cx, &m->release);
	s->morsel = m;
	MemoryContextSwitchTo(old);
}

void
sift_f2_scan_morsel_set_view(IndexScanDesc scan, const uint64 *view)
{
	F2Scan	   *s = scan->opaque;

	if (s->morsel != NULL)
		s->morsel->view = view;
}

void
sift_f2_scan_morsel_set_cdview(IndexScanDesc scan, SiftParCdViewRead read_fn, void *arg)
{
	F2Scan	   *s = scan->opaque;

	if (s->morsel != NULL)
	{
		s->morsel->cdview_read = read_fn;
		s->morsel->cdview_arg = arg;
	}
}

static SiftPartitionEntry
entry_of(const SiftParPartRef *ref)
{
	return sift_par_part_entry(ref);
}

/* The pending deletes of the partition and the staged ones as an index: built once for the runs of the same partition that follow each other */
static const SiftPendDelIndex *
morsel_px(Relation rel, MorselCx *m, const SiftParPartRef *ref, Snapshot snap)
{
	if (m->have_px && m->px_part_id == ref->part_id)
		return m->px;
	morsel_release_px(m);
	m->px = sift_f2_pending_index_head(rel, ref->part_id, ref->pd_head, snap, m->staged_px);
	m->px_part_id = ref->part_id;
	m->have_px = true;
	return m->px;
}

static void
morsel_open(Relation rel, F2Scan *s, MorselCx *m, const SiftColSchema *schema, const SiftParPartRef *ref, const SiftPartitionEntry *e, Snapshot snap)
{
	SiftPartTailView tv = sift_par_part_tail_view(ref);

	morsel_release(m);
	MemoryContextReset(m->part_cx);
	if (ref->cd_view_off != 0)
	{
		if (m->view != NULL)
			sift_par_cdview_attach(m->view, ref->cd_view_off, &tv);
		else if (m->cdview_read != NULL)
		{
			void	   *cbuf = m->cdview_read(m->cdview_arg, ref->cd_view_off, m->part_cx);

			sift_par_cdview_attach(cbuf, 0, &tv);
		}
	}
	m->desc = ref->desc;
	m->part_gen = ref->desc.part_gen;
	m->part_id = ref->part_id;
	sift_f2_pin_slot_attach(sift_f2_scan_pin(rel, &m->desc, (uint32) ref->part_id), &m->pin_slot, &m->pin);
	m->pin->ext_holds++;
	s->part = &m->desc;
	s->tids_unneeded = false;
	s->cands = NULL;
	F2_STAT(parts_read);
	MemoryContextSwitchTo(m->part_cx);
	m->open = part_open(rel, s, schema, e, &tv, ref->manifest_ver, m->pin, snap, PG_UINT32_MAX, &m->cx);
}

void
sift_f2_scan_morsel(IndexScanDesc scan, const SiftParPartRef *ref, uint32 first, uint32 n)
{
	F2Scan	   *s = scan->opaque;
	Relation	rel = scan->indexRelation;
	const SiftColSchema *schema = sift_col_rel(rel)->schema;
	MorselCx   *m = s->morsel;
	Snapshot	snap = scan->xs_snapshot != NULL ? scan->xs_snapshot : GetActiveSnapshot();
	const SiftPartitionEntry e = entry_of(ref);
	const SiftPendDelIndex *px;
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	SiftErrCtx	ctx;
	SiftScanCacheStats *prev_cache = s->grans != NULL ? sift_cache_stats_push(&s->grans->cache) : NULL;

	PG_TRY();
	{
		sift_errctx_push(&ctx, RelationGetRelid(rel));
		px = morsel_px(rel, m, ref, snap);
		if (ref->hdr.flags & SIFT_PAR_PART_L0_SLAB)
			scan_slab(rel, s, sift_f2_rel(rel), schema, &e, ref->l0_head, px, snap);
		else
		{
			if (m->pin == NULL || m->part_gen != ref->desc.part_gen || m->part_id != ref->part_id)
			{
				morsel_open(rel, s, m, schema, ref, &e, snap);
				MemoryContextSwitchTo(s->cx);
			}
			if (m->open)
				scan_span(rel, s, schema, m->pin, &m->cx.pp, ref->g_base + first, ref->g_base + first + n, px, snap);
			else if (s->grans != NULL)
				s->grans->pruned_dict += n;
		}
		sift_errctx_pop(&ctx);
	}
	PG_FINALLY();
	{
		if (s->grans != NULL)
			sift_cache_stats_pop(prev_cache);
		MemoryContextSwitchTo(old);
	}
	PG_END_TRY();
}
