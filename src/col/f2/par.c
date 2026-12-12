/*
 * col/f2/par.c - the parallel scan of a format-2 index: the leader lists the units of the scan once (a part of a partition that the key ranges and the zone maps leave, or the L0 slab of a partition)
 * into the references of col/f2/sink/sink.h, and every participant takes runs of the granules of the units. The units, the granule runs and the visibility of a row are those of the serial scan
 * (f2_scan.c): this file only decides which participant reads which run, and keeps the part a participant has open between its runs.
 */
#include "postgres.h"

#include "access/relscan.h"
#include "miscadmin.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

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
#include "core/f2/meta.h"
#include "core/memtrack.h"

typedef struct PlanBuild
{
	const SiftF2Rel *f;
	SiftParPlan *out;
	uint32		cap;
	FullTransactionId heard_xmin;	/* valid: the index heard every delete the snapshot sees (sift_f2_deletes_heard), and the xmin of the snapshot */
	uint64		manifest_ver;	/* of the plan the units are read from */
} PlanBuild;

static void
plan_add(PlanBuild *b, const SiftParPartRef *ref)
{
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
	if (u->d == NULL)
	{
		ref.hdr.ngranules = 1;
		ref.hdr.flags = SIFT_PAR_PART_L0_SLAB;
		sift_l0_slab_units(rel, u->e->part_id, ref.l0_head, plan_slab, &(SlabPlan) {b, &ref});
		return;
	}
	part = sift_part_open_desc(rel, u->d, (uint32) u->e->part_id);
	nspans = sift_f2_granule_spans(rel, part, b->f, &s->keys, &s->keyplan, &spans, CurrentMemoryContext);
	ref.desc = *u->d;
	if (sift_vis_part_inserts_settled(u->d, b->heard_xmin) && u->d->dv_blk == InvalidBlockNumber && u->tv->pd_head == InvalidBlockNumber && !u->tv->has_col_delta)
		ref.hdr.flags |= SIFT_PAR_PART_ALL_VISIBLE;
	if (u->tv->pd_head != InvalidBlockNumber)
		ref.hdr.flags |= SIFT_PAR_PART_HAS_PEND_DEL;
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
	b.manifest_ver = plan->manifest_version;
	walk_units(rel, s, plan, snap, staged, nstaged, false, plan_unit, &b);
	out->staged_dead = staged;
	out->nstaged = (uint32) nstaged;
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
sift_f2_scan_morsel_begin(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves, const uint64 *staged_dead, uint32 nstaged)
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
	m->staged_px = sift_f2_staged_index(staged_dead, (int) nstaged);
	m->part_cx = sift_mem_allocset_create(s->cx, "sift f2 morsel part");
	m->release = (MemoryContextCallback) {.func = release_at_reset,.arg = m};
	MemoryContextRegisterResetCallback(s->cx, &m->release);
	s->morsel = m;
	MemoryContextSwitchTo(old);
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
	}
	sift_errctx_pop(&ctx);
	MemoryContextSwitchTo(old);
}
