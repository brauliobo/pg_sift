#include "postgres.h"
#include "core/bounds.h"

#include "agg/par/pg.h"
#include "core/spool.h"

/* The queue claims flat granule ranges. Prefixes beside the refs locate a
 * stolen range without keeping a per-part index in shared memory. */
typedef struct Units
{
	SiftParPartHdr all;
	FileSet		files;
	SiftSpoolRef refs;
	SiftSpoolRef dead;
	SiftSpoolRef cdview;
	Size		width;
	uint64		nrefs;
	uint64		total_work;
	char		arena[FLEXIBLE_ARRAY_MEMBER];
} Units;

typedef struct Writer
{
	Units	   *units;
	SiftSpool  *refs;
	SiftSpool  *dead;
	SiftSpool  *cdview;
	uint16		child;
	bool		cdview_started;
} Writer;

typedef struct Membership
{
	SiftSpool  *dead;
	uint64		start;
	uint64		end;
} Membership;

struct SiftAggParReader
{
	SiftSpool  *refs;
	SiftSpool  *dead;
	SiftSpool  *cdview;
	SiftParPartHdr *ref;
	uint64		start;
};

static void
write_page(void *arg, const SiftParPlan *page)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, write_page_visits, count));
	Writer	   *w = arg;
	Units	   *u = w->units;

	if (page->cdview_bytes > 0)
	{
		if (!w->cdview_started)
		{
			uint64		sentinel = 0;

			sift_spool_write(w->cdview, &sentinel, sizeof(sentinel));
			w->cdview_started = true;
		}
		sift_spool_write(w->cdview, page->cdview, page->cdview_bytes);
	}
	if (page->nstaged)
		sift_spool_write(w->dead, page->staged_dead, mul_size(page->nstaged, sizeof(uint64)));
	for (uint32 i = 0; i < page->nrefs; i++)
	{
		const SiftParPartHdr *ref = sift_par_ref(page->refs, page->ref_bytes, i);
		SiftParPartHdr h = *ref;
		const uint64 start = u->all.ngranules;

		if (!ref->ngranules)
			continue;
		if (ref->ngranules > UINT32_MAX - start)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("too many granules for a parallel scan"),
							errhint("Set max_parallel_workers_per_gather to zero.")));
		SIFT_INVARIANT(!u->nrefs || u->width == page->ref_bytes, "parallel sources share a descriptor width");
		h.child_idx = w->child;
		sift_spool_write(w->refs, &start, sizeof(start));
		sift_spool_write(w->refs, &h, sizeof(h));
		sift_spool_write(w->refs, ref + 1, page->ref_bytes - sizeof(h));
		u->width = page->ref_bytes;
		u->all.ngranules += h.ngranules;
		u->total_work += h.est_work > 0 ? h.est_work : (uint64) h.ngranules;
		u->nrefs++;
	}
}

static void
delete_units(void *arg)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, delete_units_visits, count));
	SiftAggParNode *pn = arg;
	Units	   *u = pn->plan.refs;

	if (u == NULL)
		return;
	FileSetDeleteAll(&u->files);
}

Size
sift_agg_par_stream_size(void)
{
	return offsetof(Units, arena) + sift_spool_arena_size(BLCKSZ);
}

uint64
sift_agg_par_stream_units(SiftAggParNode *pn, Size budget)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, stream_units_visits, count));
	const Size	bytes = sift_agg_par_stream_size();
	Units	   *u = palloc0(bytes);
	SiftSpoolArena *arena = (SiftSpoolArena *) u->arena;
	Writer		w = {.units = u};
	SiftAggScanStats stats = {0};

	pn->plan = (SiftParPlan) {.refs = u, .ref_bytes = bytes, .nrefs = 1};
	pn->staged_start = palloc0((pn->nsources + 1) * sizeof(uint64));
	const Size fixed = pn->hdr ? pg_atomic_read_u64(&pn->hdr->mem_budget.reserved_bytes) : sift_agg_par_leader_bytes(pn);

	if (!sift_mem_fits(budget, fixed, pn->plan_window))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("parallel aggregate cannot reserve %zu bytes for scan planning", pn->plan_window),
						errhint("Increase work_mem or disable parallel aggregation.")));

	FileSetInit(&u->files);
	if (!pn->cleanup.func)
	{
		pn->cleanup = (MemoryContextCallback) {.func = delete_units, .arg = pn};
		MemoryContextRegisterResetCallback(pn->mcx, &pn->cleanup);
	}
	sift_spool_arena_init(arena, BLCKSZ);
	w.refs = sift_spool_shared(arena, &u->files, "refs");
	w.dead = sift_spool_shared(arena, &u->files, "dead");
	w.cdview = sift_spool_shared(arena, &u->files, "cdview");
	for (int k = 0; k < pn->nsources; k++)
	{
		const SiftAggScanSrc *src = &pn->sources[k];
		const SiftStoreParOps *ops = sift_agg_src_par(src);
		SiftAggScan *scan = ops->begin(src->spec, src->heap, src->index, src->keys, src->nkeys, src->quals, pn->snap, &stats, pn->star, NULL, NULL, NULL);

		w.child = k;
		ops->plan_stream(scan, src->router, budget - fixed, write_page, &w);
		pn->staged_start[k + 1] = sift_spool_len(w.dead) / sizeof(uint64);
		ops->end(scan);
	}
	u->refs = sift_spool_export(w.refs);
	u->dead = sift_spool_export(w.dead);
	u->cdview = sift_spool_export(w.cdview);
	return u->all.ngranules;
}

void
sift_agg_par_stream_rebalance(SiftAggParDsmHdr *h, SiftMorselQueue *q)
{
	Units	   *u = (Units *) ((char *) h + h->parts_off);
	SiftSpoolArena *arena = (SiftSpoolArena *) u->arena;
	SiftSpool  *refs;
	SiftMorselLanePlan plan;
	const uint64 stride = sizeof(uint64) + u->width;

	if (!h->streamed || u->nrefs <= 1 || u->total_work == 0 || q->n_lanes <= 1)
		return;
	refs = sift_spool_open(arena, &u->files, "refs", u->refs);
	sift_morsel_lane_plan_init(&plan, q->n_lanes, q->total, u->total_work);
	for (uint64 i = 0; i < u->nrefs; i++)
	{
		SiftParPartHdr hdr;

		sift_spool_seek(refs, i * stride + sizeof(uint64));
		sift_spool_read(refs, &hdr, sizeof(hdr));
		sift_morsel_lane_plan_add(&plan, hdr.ngranules, hdr.est_work);
	}
	sift_spool_close(refs);
	sift_morsel_lane_plan_finish(&plan, q);
}

SiftAggParReader *
sift_agg_par_reader(SiftAggParDsmHdr *h)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, reader_visits, count));
	Units	   *u = (Units *) ((char *) h + h->parts_off);
	SiftSpoolArena *arena = (SiftSpoolArena *) u->arena;
	SiftAggParReader *r;

	if (!h->streamed)
		return NULL;
	r = palloc0(sizeof(*r));
	r->refs = sift_spool_open(arena, &u->files, "refs", u->refs);
	r->dead = sift_spool_open(arena, &u->files, "dead", u->dead);
	r->cdview = sift_spool_open(arena, &u->files, "cdview", u->cdview);
	r->ref = palloc0(u->width);
	return r;
}

void
sift_agg_par_reader_close(SiftAggParReader *r)
{
	if (r == NULL)
		return;
	sift_spool_close(r->refs);
	sift_spool_close(r->dead);
	sift_spool_close(r->cdview);
	pfree(r->ref);
	pfree(r);
}

static void *
read_cdview(void *arg, uint32 off, MemoryContext mcxt)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, par_read_cdview_visits, count));
	SiftAggParReader *r = arg;
	uint32		hdr[4];
	Size		body;
	char	   *buf;

	if (r == NULL || r->cdview == NULL || off == 0)
		return NULL;
	sift_spool_seek(r->cdview, off);
	sift_spool_read(r->cdview, hdr, sizeof(hdr));
	/* SiftParCdViewHdr: magic, nentries (32B each), ncov (24B each), flags */
	body = (Size) hdr[1] * 32 + (Size) hdr[2] * 24;
	buf = MemoryContextAlloc(mcxt, sizeof(hdr) + body);
	memcpy(buf, hdr, sizeof(hdr));
	if (body > 0)
		sift_spool_read(r->cdview, buf + sizeof(hdr), body);
	return buf;
}

static bool
contains_dead(void *arg, uint64 id)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, contains_dead_visits, count));
	Membership *m = arg;
	uint64		lo = m->start, hi = m->end;

	while (lo < hi)
	{
		uint64		mid = lo + (hi - lo) / 2, value;

		sift_spool_seek(m->dead, mid * sizeof(value));
		sift_spool_read(m->dead, &value, sizeof(value));
		if (id == value)
			return true;
		if (id < value)
			hi = mid;
		else
			lo = mid + 1;
	}
	return false;
}

void
sift_agg_par_begin_unit(SiftAggParDsmHdr *h, SiftAggParReader *r, const SiftStoreParOps *ops, SiftAggScan *scan, uint32 child)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, begin_unit_visits, count));
	if (r == NULL)
	{
		uint32		n;
		const uint64 *dead = sift_agg_par_staged_dead(h, child, &n);

		ops->morsel_begin(scan, dead, n);
		return;
	}
	const uint64 *starts = sift_agg_par_staged_starts(h);
	Membership *m = palloc(sizeof(*m));

	*m = (Membership) {r->dead, starts[child], starts[child + 1]};
	ops->morsel_begin_stream(scan, m->start == m->end ? NULL : contains_dead, m);
	if (ops->morsel_set_cdview != NULL)
		ops->morsel_set_cdview(scan, read_cdview, r);
}

static void
locate(SiftAggParReader *r, const Units *u, uint32 first)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, locate_visits, count));
	const uint64 stride = sizeof(uint64) + u->width;
	uint64		lo = 0, hi = u->nrefs;

	if (first >= r->start && first < r->start + r->ref->ngranules)
		return;
	if (first != r->start + r->ref->ngranules)
	{
		while (lo < hi)
		{
			const uint64 mid = lo + (hi - lo) / 2;
			uint64		start;

			sift_spool_seek(r->refs, mid * stride);
			sift_spool_read(r->refs, &start, sizeof(start));
			if (start <= first)
				lo = mid + 1;
			else
				hi = mid;
		}
		sift_spool_seek(r->refs, (lo - 1) * stride);
	}
	sift_spool_read(r->refs, &r->start, sizeof(r->start));
	sift_spool_read(r->refs, r->ref, u->width);
}

const SiftParPartHdr *
sift_agg_par_read_unit(SiftAggParDsmHdr *h, SiftAggParReader *r, SiftMorsel *range, SiftMorsel *unit)
{
	const char *base = (const char *) h + h->parts_off;

	*unit = *range;
	if (r == NULL)
	{
		range->n = 0;
		return sift_par_ref(base, h->part_ref_bytes, range->part);
	}
	locate(r, (const Units *) base, range->first);
	unit->first -= r->start;
	unit->n = Min(unit->n, r->ref->ngranules - unit->first);
	range->first += unit->n;
	range->n -= unit->n;
	return r->ref;
}
