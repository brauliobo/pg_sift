#include "postgres.h"
#include "catalog/pg_type_d.h"
#include "utils/lsyscache.h"

#include "core/bounds.h"
#include "core/compat.h"
#include "agg/par/pg.h"
#include "core/spool.h"

#define UNITS_ARENA_MAX_BYTES	((Size) (1024 * 1024))

typedef struct UnitRecHdr
{
	uint32		start;
	uint32		known;
	int64		best_val;
} UnitRecHdr;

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
	bool		zone_ordered;
	char		arena[FLEXIBLE_ARRAY_MEMBER] pg_attribute_aligned(MAXIMUM_ALIGNOF);
} Units;

typedef struct Writer
{
	Units	   *units;
	SiftSpool  *refs;
	SiftSpool  *dead;
	SiftSpool  *cdview;
	const SiftStoreParOps *ops;
	SiftAggScan *scan;
	SiftUnitZone *zbuf;
	uint32		zcap;
	AttrNumber	attno;
	bool		zone_order;
	bool		desc;
	bool		nulls_first;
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
	UnitRecHdr	rec;
};

static bool
zone_bound_type(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID ||
		typid == DATEOID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID;
}

static bool
spec_zone_order(const SiftAggSpec *spec, bool *desc, bool *nulls_first, AttrNumber *attno)
{
	const SiftAggCol *key0;
	Oid			opfamily,
				opcintype;
	SiftCmpStrategy cmptype;

	if (!spec->rows || spec->par_strategy != SAGG_P_ROWS || spec->rows_unbounded || spec->ntopk <= 0)
		return false;
	key0 = &spec->key[spec->topk_item[0].pos];
	if (key0->derive != 0 || key0->src != SAGG_SRC_ATTR || key0->jmember != 0 || key0->attno <= 0 || !zone_bound_type(key0->typid))
		return false;
	get_ordering_op_properties(spec->topk_item[0].sortop, &opfamily, &opcintype, &cmptype);
	*desc = (cmptype == SIFT_CMP_GT);
	*nulls_first = spec->topk_item[0].nulls_first;
	*attno = key0->attno;
	return true;
}

static void
ref_zone_bound(Writer *w, const SiftParPartHdr *ref, Size ref_bytes, uint32 *known, int64 *best_val)
{
	SiftParPlan one = {.refs = unconstify(SiftParPartHdr *, ref), .ref_bytes = ref_bytes, .nrefs = 1};
	bool		ok = true;
	bool		has_val = false;
	int64		best = w->desc ? PG_INT64_MIN : PG_INT64_MAX;

	*known = 0;
	*best_val = 0;
	if (!w->zone_order || w->ops->zones == NULL || ref->ngranules == 0)
		return;
	if (ref->ngranules > w->zcap)
	{
		uint32		new_cap = Max(ref->ngranules, w->zcap * 2);

		w->zbuf = w->zbuf ? repalloc(w->zbuf, (Size) new_cap * sizeof(SiftUnitZone))
						  : palloc((Size) new_cap * sizeof(SiftUnitZone));
		w->zcap = new_cap;
	}
	if (!w->ops->zones(w->scan, &one, w->attno, w->zbuf))
		return;
	for (uint32 g = 0; g < ref->ngranules; g++)
	{
		const SiftUnitZone *z = &w->zbuf[g];

		if (!z->exact || (w->nulls_first && z->nnull > 0))
		{
			ok = false;
			break;
		}
		if (z->vals)
		{
			best = has_val ? (w->desc ? Max(best, z->max) : Min(best, z->min))
						   : (w->desc ? z->max : z->min);
			has_val = true;
		}
		if (z->loose > 0)
		{
			best = has_val ? (w->desc ? Max(best, z->lmax) : Min(best, z->lmin))
						   : (w->desc ? z->lmax : z->lmin);
			has_val = true;
		}
	}
	if (ok && has_val)
	{
		*known = 1;
		*best_val = best;
	}
}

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
		UnitRecHdr	rec = {.start = u->all.ngranules};

		if (!ref->ngranules)
			continue;
		if (ref->ngranules > UINT32_MAX - rec.start)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("too many granules for a parallel scan"),
							errhint("Set max_parallel_workers_per_gather to zero.")));
		SIFT_INVARIANT(!u->nrefs || u->width == page->ref_bytes, "parallel sources share a descriptor width");
		ref_zone_bound(w, ref, page->ref_bytes, &rec.known, &rec.best_val);
		h.child_idx = w->child;
		sift_spool_write(w->refs, &rec, sizeof(rec));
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

typedef struct ZoneSortItem
{
	uint32		idx;
	uint32		known;
	int64		best_val;
} ZoneSortItem;

static int
zone_sort_cmp(const void *a, const void *b, void *arg)
{
	const ZoneSortItem *x = a,
			   *y = b;
	const bool	desc = *(const bool *) arg;

	if (x->known != y->known)
		return x->known ? 1 : -1;
	if (x->known && x->best_val != y->best_val)
	{
		if (desc)
			return x->best_val > y->best_val ? -1 : 1;
		return x->best_val < y->best_val ? -1 : 1;
	}
	return (x->idx > y->idx) - (x->idx < y->idx);
}

/* Reorder in-memory refs best-first (unknowns first, then tightest leading sort-key bound). */
static void
sort_units_by_zone(Units *u, SiftSpoolArena *arena, bool desc)
{
	const Size	stride = sizeof(UnitRecHdr) + u->width;
	const Size	total = (Size) u->refs.len;
	char	   *raw;
	ZoneSortItem *items;
	SiftSpool  *in;
	SiftSpool  *out;
	uint32		start = 0;

	if (u->nrefs <= 1 || u->refs.mem < u->refs.len)
		return;
	raw = palloc(total);
	in = sift_spool_open(arena, &u->files, "refs", u->refs);
	sift_spool_read(in, raw, total);
	sift_spool_close(in);
	items = palloc((Size) u->nrefs * sizeof(ZoneSortItem));
	for (uint64 i = 0; i < u->nrefs; i++)
	{
		UnitRecHdr	rec;

		memcpy(&rec, raw + i * stride, sizeof(rec));
		items[i] = (ZoneSortItem) {.idx = (uint32) i, .known = rec.known, .best_val = rec.best_val};
	}
	qsort_arg(items, (size_t) u->nrefs, sizeof(ZoneSortItem), zone_sort_cmp, &desc);
	sift_spool_delete(arena, &u->files, "refs", u->refs);
	out = sift_spool_shared(arena, &u->files, "refs");
	for (uint64 i = 0; i < u->nrefs; i++)
	{
		char	   *src = raw + (Size) items[i].idx * stride;
		UnitRecHdr	rec;
		SiftParPartHdr hdr;

		memcpy(&rec, src, sizeof(rec));
		memcpy(&hdr, src + sizeof(rec), sizeof(hdr));
		rec.start = start;
		start += hdr.ngranules;
		sift_spool_write(out, &rec, sizeof(rec));
		sift_spool_write(out, src + sizeof(rec), u->width);
	}
	u->refs = sift_spool_export(out);
	u->zone_ordered = true;
	pfree(items);
	pfree(raw);
}

uint64
sift_agg_par_stream_units(SiftAggParNode *pn, Size budget)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, stream_units_visits, count));
	const Size	hdr_overhead = offsetof(Units, arena) + offsetof(SiftSpoolArena, data);
	Size		arena_cap = BLCKSZ;
	Size		bytes;
	Units	   *u;
	SiftSpoolArena *arena;
	Writer		w = {0};
	SiftAggScanStats stats = {0};
	bool		zone_desc = false,
				zone_nf = false;
	AttrNumber	top_attno = InvalidAttrNumber;
	const bool	zone_order = spec_zone_order(pn->spec, &zone_desc, &zone_nf, &top_attno);

	if (zone_order)
	{
		if (pn->hdr != NULL)
		{
			const Size	room = pn->hdr->part_ref_bytes > hdr_overhead ? pn->hdr->part_ref_bytes - hdr_overhead : BLCKSZ;

			arena_cap = Max((Size) BLCKSZ, (room / BLCKSZ) * BLCKSZ);
		}
		else
		{
			const Size	fixed_base = sift_agg_par_leader_bytes(pn) + (pn->nsources + 1) * sizeof(uint64);
			const Size	min_need = add_size(fixed_base, add_size(pn->plan_window, hdr_overhead));
			const Size	spare = budget > min_need ? budget - min_need : 0;
			const Size	want = Min(spare / 4, UNITS_ARENA_MAX_BYTES);

			arena_cap = Max((Size) BLCKSZ, (want / BLCKSZ) * BLCKSZ);
		}
	}
	bytes = offsetof(Units, arena) + sift_spool_arena_size(arena_cap);
	u = palloc0(bytes);
	arena = (SiftSpoolArena *) u->arena;
	w.units = u;
	w.zone_order = zone_order;
	w.desc = zone_desc;
	w.nulls_first = zone_nf;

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
	sift_spool_arena_init(arena, arena_cap);
	w.refs = sift_spool_shared(arena, &u->files, "refs");
	w.dead = sift_spool_shared(arena, &u->files, "dead");
	w.cdview = sift_spool_shared(arena, &u->files, "cdview");
	for (int k = 0; k < pn->nsources; k++)
	{
		const SiftAggScanSrc *src = &pn->sources[k];
		const SiftStoreParOps *ops = sift_agg_src_par(src);
		SiftAggScan *scan = ops->begin(src->spec, src->heap, src->index, src->keys, src->nkeys, src->quals, pn->snap, &stats, pn->star, NULL, NULL, NULL);
		bool		sdesc = false,
					snf = false;
		AttrNumber	sattno = InvalidAttrNumber;

		w.child = k;
		w.ops = ops;
		w.scan = scan;
		w.zone_order = zone_order && spec_zone_order(src->spec, &sdesc, &snf, &sattno);
		w.attno = sattno;
		ops->plan_stream(scan, src->router, budget - fixed, write_page, &w);
		pn->staged_start[k + 1] = sift_spool_len(w.dead) / sizeof(uint64);
		ops->end(scan);
	}
	u->refs = sift_spool_export(w.refs);
	u->dead = sift_spool_export(w.dead);
	u->cdview = sift_spool_export(w.cdview);
	if (zone_order)
		sort_units_by_zone(u, arena, zone_desc);
	{
		const Size	used_blocks = Max(arena->next, (Size) 1);
		const Size	actual_bytes = offsetof(Units, arena) + sift_spool_arena_size(used_blocks * BLCKSZ);

		arena->nblocks = used_blocks;
		if (actual_bytes < bytes)
		{
			u = repalloc(u, actual_bytes);
			pn->plan.refs = u;
			pn->plan.ref_bytes = actual_bytes;
		}
	}
	if (w.zbuf != NULL)
		pfree(w.zbuf);
	return u->all.ngranules;
}

void
sift_agg_par_stream_rebalance(SiftAggParDsmHdr *h, SiftMorselQueue *q)
{
	Units	   *u = (Units *) ((char *) h + h->parts_off);
	SiftSpoolArena *arena = (SiftSpoolArena *) u->arena;
	SiftSpool  *refs;
	SiftMorselLanePlan plan;
	const uint64 stride = sizeof(UnitRecHdr) + u->width;

	if (!h->streamed || u->nrefs <= 1 || u->total_work == 0 || q->n_lanes <= 1)
		return;
	if (u->zone_ordered)
	{
		q->n_lanes = 1;
		sift_morsel_set_lanes(q, &q->total);
		return;
	}
	refs = sift_spool_open(arena, &u->files, "refs", u->refs);
	sift_morsel_lane_plan_init(&plan, q->n_lanes, q->total, u->total_work);
	for (uint64 i = 0; i < u->nrefs; i++)
	{
		SiftParPartHdr hdr;

		sift_spool_seek(refs, i * stride + sizeof(UnitRecHdr));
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
	const uint64 stride = sizeof(UnitRecHdr) + u->width;
	uint64		lo = 0, hi = u->nrefs;

	if (first >= r->rec.start && first < r->rec.start + r->ref->ngranules)
		return;
	if (first != r->rec.start + r->ref->ngranules)
	{
		while (lo < hi)
		{
			const uint64 mid = lo + (hi - lo) / 2;
			uint32		start;

			sift_spool_seek(r->refs, mid * stride);
			sift_spool_read(r->refs, &start, sizeof(start));
			if (start <= first)
				lo = mid + 1;
			else
				hi = mid;
		}
		sift_spool_seek(r->refs, (lo - 1) * stride);
	}
	sift_spool_read(r->refs, &r->rec, sizeof(r->rec));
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
	unit->first -= r->rec.start;
	unit->n = Min(unit->n, r->ref->ngranules - unit->first);
	range->first += unit->n;
	range->n -= unit->n;
	return r->ref;
}

bool
sift_agg_par_unit_excluded(const SiftAggParDsmHdr *h, const SiftAggParReader *r, const SiftF2Bound *b, bool *stop)
{
	const Units *u;

	*stop = false;
	if (r == NULL || !h->streamed || b == NULL || !b->active || !r->rec.known)
		return false;
	u = (const Units *) ((const char *) h + h->parts_off);
	if (b->worst_null)
	{
		if (!b->nulls_first)
			return false;
	}
	else if (b->ties ? (b->desc ? r->rec.best_val >= b->value : r->rec.best_val <= b->value)
					 : (b->desc ? r->rec.best_val > b->value : r->rec.best_val < b->value))
		return false;
	*stop = u->zone_ordered;
	return true;
}
