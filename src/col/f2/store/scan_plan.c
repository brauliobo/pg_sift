#include "postgres.h"
#include "core/bounds.h"

#include "lib/stringinfo.h"

#include "col/f2/key_sig.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/plan_stream.h"
#include "col/f2/slab_view.h"
#include "col/f2/store/scan_int.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"

typedef struct UnitList
{
	SiftPlanStream *stream;
	SiftParPlan *out;
	uint32		cap;
} UnitList;

static void
add_part_units(SiftStoreScan *s, UnitList *u, const SiftPartitionEntry *e, const SiftPartDesc *d, const SiftPartTailView *tv, uint64 version, uint32 cd_view_off)
{
	sift_phase_visit(sift_resource_id(col_scan_schedule, add_part_units_visits, count));
	SiftParPartRef ref = {.desc = *d,.cd_view_off = cd_view_off};
	SiftF2Spans spans;
	int nspans;

	sift_par_part_ref_set_entry(&ref, e, tv, version);
	if (!s->o->npreds && d->ngranules)
	{
		spans.items = spans.local;
		spans.local[0][0] = 0;
		spans.local[0][1] = d->ngranules;
		nspans = 1;
	}
	else
	{
		SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(s->o->rel, s->store, d, (uint32) e->part_id));

		nspans = sift_f2_granule_spans(s->o->rel, pin->part, &s->f, &s->ks, &s->plan, &spans, CurrentMemoryContext);
		sift_f2_pin_unhold(pin);
	}
	if (u->stream == NULL && u->out->nrefs + nspans > u->cap)
		u->out->refs = repalloc(u->out->refs, (u->cap = Max(2 * u->cap, u->out->nrefs + nspans)) * sizeof(SiftParPartRef));
	for (int i = 0; i < nspans; i++)
	{
		ref.g_base = spans.items[i][0];
		ref.hdr.ngranules = spans.items[i][1] - spans.items[i][0];
		ref.hdr.est_work = sift_par_part_est_work(&ref.desc, ref.hdr.ngranules);
		if (u->stream != NULL)
			sift_f2_stream_ref(u->stream, &ref);
		else
			((SiftParPartRef *) u->out->refs)[u->out->nrefs++] = ref;
	}
	sift_f2_spans_release(&spans);
}

void
sift_f2_store_par_plan(SiftStoreScan *s, SiftParPlan *out)
{
	sift_phase_visit(sift_resource_id(col_scan_schedule, f2_store_par_plan_visits, count));
	UnitList	u = {.out = out,.cap = 16};
	StringInfoData shared;
	int			nstaged;
	uint64	   *staged;
	uint64		count;

	*out = (SiftParPlan) {.ref_bytes = sizeof(SiftParPartRef),.refs = palloc(u.cap * sizeof(SiftParPartRef))};
	if (s->view == NULL)
		s->view = s->o->plan != NULL ? s->o->plan : sift_f2_parallel_view(s->o->rel, s->store, s->cx);
	sift_plan_ensure_hydrated(s->o->rel, &s->view, s->cx);
	sift_col_delta_scan_set_view(s->delta, s->view);
	staged = sift_stage_dead(s->o->rel, s->o->snap, &nstaged);
	count = nstaged;
	initStringInfo(&shared);
	appendBinaryStringInfo(&shared, (const char *) &count, sizeof(count));
	if (nstaged > 0)
		appendBinaryStringInfo(&shared, (const char *) staged, nstaged * sizeof(*staged));
	if (staged != NULL)
		pfree(staged);
	for (int i = 0; s->possible && i < s->view->npartitions; i++)
	{
		const SiftPartitionEntry *e = &s->view->partitions[i];
		const SiftPartTailView *tv = &s->view->tails[i];
		bool		dirty[SIFT_MANIFEST_TIME_COLS] = {false};
		uint32		cd_view_off = 0;

		sift_store_partition_dirty(&s->view->tails[i], dirty);
		if (!sift_store_partition_in_window(s, &s->view->tails[i], e, dirty))
			continue;
		for (int j = 0; j < s->view->partlists[i].nparts; j++)
			if (sift_store_part_wanted(s, s->view->tails[i].has_col_delta, &s->view->partlists[i].parts[j], dirty))
			{
				if (cd_view_off == 0 && tv->ncd_entries > 0)
					cd_view_off = sift_par_cdview_append(&shared, tv);
				add_part_units(s, &u, e, &s->view->partlists[i].parts[j], tv, s->view->manifest_version, cd_view_off);
			}
	}
	out->staged_dead = (uint64 *) shared.data;
	out->nstaged = shared.len / sizeof(uint64);
}

static void
store_unit(void *arg, SiftPlanStream *stream, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 version, const SiftPartDesc *d)
{
	SiftStoreScan *s = arg;
	UnitList u = {.stream = stream};
	SiftPartDesc slab;
	bool dirty[SIFT_MANIFEST_TIME_COLS] = {false};

	sift_store_partition_dirty(tv, dirty);
	if (!sift_store_partition_in_window(s, tv, e, dirty))
		return;
	if (d == NULL)
	{
		if (!sift_f2_l0_bounds_wanted(tv, &s->ks, &s->tw, sift_f2_spec_key_sig(&s->store->spec)))
			return;
		if (!sift_f2_slab_desc_read(s->o->rel, s->store, e, tv->l0_head, &slab, CurrentMemoryContext))
			return;
		d = &slab;
	}
	if (sift_store_part_wanted(s, tv->has_col_delta, d, dirty))
		add_part_units(s, &u, e, d, tv, version, stream->cd_view_off);
}

Size
sift_f2_store_par_stream(SiftStoreScan *s, Size bytes, SiftPlanEmit emit, void *arg)
{
	if (!s->possible)
		return 0;
	return sift_f2_stream_parts(s->o->rel, s->o->snap, bytes, emit, arg, store_unit, s);
}
