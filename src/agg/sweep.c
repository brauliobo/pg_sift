/*
 * agg/sweep.c - the scan of a source in the order of the zones of its lead column, as bands of groups that leave as they become final (agg/sweep.h).
 *
 * A place is where a value of the lead stands in the order of the sweep: the value (the complement for a descending order), NULL before every value or after it as the order puts it. A unit
 * starts at the lowest place its rows can have; the units are read from the lowest start up. Band b holds the rows whose place lies below the start of unit b + 1, and the last band the rest:
 * every unit after b starts at or past that, so band b is final once unit b is read. A unit no zone describes (rows of a write buffer) starts below every place and is read first.
 *
 * The sweep is taken when it pays: the rows held between two units stay under half the rows of the scan, as far as the zones tell (sweep_peak, rows spread evenly over a zone).
 */
#include "postgres.h"

#include "miscadmin.h"
#include "utils/memutils.h"

#include "agg/batch.h"
#include "agg/group/fast.h"
#include "agg/sweep.h"
#include "agg/tseries_fast.h"
#include "core/memtrack.h"
#include "core/store/ops.h"

#define SWEEP_ACTIVE	64		/* the units whose zones may still hold rows above the next start, at most, for the estimate of what the sweep holds */
#define SWEEP_FAR		1e30	/* a place before or after every value, in the estimate */

/* tier 0: NULL first, 1: a value, 2: NULL last, 3: past every place */
typedef struct Place
{
	uint8		tier;
	uint64		u;
} Place;

typedef struct Unit
{
	uint32		ref;			/* the ref of the plan and the granule of it */
	uint32		g;
	uint32		rows;			/* the rows with a value its zone describes (all rows, for a unit no zone describes) */
	uint32		lrows;			/* its loose rows */
	bool		exact;
	Place		lo;
	double		dlo;			/* the places its rows are taken to be at, for the estimate */
	double		dhi;
	double		llo;			/* ... and those of its loose rows */
	double		lhi;
} Unit;

/* Rows taken to be spread evenly over places, for the estimate */
typedef struct Piece
{
	double		lo;
	double		hi;
	double		rows;
} Piece;

struct SiftAggSweep
{
	const SiftAggSpec *spec;
	SiftAggSpec band_spec;
	SiftAggSweepLead lead;
	TupleDesc	desc;
	MemoryContext cx;
	const SiftStoreParOps *par;
	SiftAggScan *scan;
	SiftParPlan plan;
	Unit	   *unit;
	Place	   *front;			/* front[b]: the start of unit b + 1, the rows of band b lie below it */
	uint32		n;
	uint32		read;			/* the units read */
	uint32		emit;			/* the next band to give */
	SiftAggGroup **band;
	MemoryContext *bcx;
	int32	   *band_head;
	uint32		open_bands;
	uint32		inexact_rows;
	int64		out;			/* the band the caller holds, -1: none */
	uint64		spills;
	double		rows;
	uint64		hash_budget;
	uint64		cx_base;
	int16		next_row[SIFT_VEC_LEN];
	uint32		seen[SIFT_VEC_LEN];
	SiftBatchSel sub;
};

static int
place_cmp(Place a, Place b)
{
	if (a.tier != b.tier)
		return a.tier < b.tier ? -1 : 1;
	return a.u < b.u ? -1 : a.u > b.u;
}

static Place
value_place(const SiftAggSweep *w, int64 v)
{
	const uint64 u = (uint64) v ^ (UINT64CONST(1) << 63);

	return (Place) {.tier = 1,.u = w->lead.desc ? ~u : u};
}

static Place
null_place(const SiftAggSweep *w)
{
	return (Place) {.tier = w->lead.nulls_first ? 0 : 2};
}

static double
place_d(Place p)
{
	if (p.tier != 1)
		return p.tier == 0 ? -SWEEP_FAR : SWEEP_FAR;
	return (double) (int64) (p.u ^ (UINT64CONST(1) << 63));
}

/* The value of the lead for a value of its column: the bin of it, or itself; false when the bin of it raises */
static bool
lead_value(const SiftAggSweep *w, int64 v, int64 *out)
{
	*out = v;
	return w->lead.bin == NULL || sift_datebin_row(v, w->lead.bin->origin, w->lead.bin->stride_us, out) == SDB_OK;
}

/* The lowest and the highest place of two values of the lead */
static void
places_of(const SiftAggSweep *w, int64 a, int64 b, Place *lo, double *dlo, double *dhi)
{
	const Place pa = value_place(w, a),
				pb = value_place(w, b);

	*lo = place_cmp(pa, pb) <= 0 ? pa : pb;
	*dlo = Min(place_d(pa), place_d(pb));
	*dhi = Max(place_d(pa), place_d(pb));
}

static void
unit_of(const SiftAggSweep *w, const SiftUnitZone *z, Unit *u)
{
	const uint32 nnull = Min(z->nnull, z->rows - Min(z->loose, z->rows));
	const bool	vals = nnull + z->loose < z->rows;
	int64		a = 0,
				b = 0,
				la = 0,
				lb = 0;
	Place		llo;

	*u = (Unit) {.rows = z->rows,.dlo = -SWEEP_FAR,.dhi = SWEEP_FAR};
	u->exact = z->exact && (!vals || (lead_value(w, z->min, &a) && lead_value(w, z->max, &b))) && (z->loose == 0 || (lead_value(w, z->lmin, &la) && lead_value(w, z->lmax, &lb)));
	if (!u->exact)
		return;
	u->rows = z->rows - nnull - z->loose;
	u->lrows = z->loose;
	u->lo = null_place(w);
	u->dlo = u->dhi = place_d(u->lo);
	if (vals)
		places_of(w, a, b, &u->lo, &u->dlo, &u->dhi);
	if (z->loose > 0)
	{
		places_of(w, la, lb, &llo, &u->llo, &u->lhi);
		u->lo = vals && place_cmp(u->lo, llo) <= 0 ? u->lo : llo;
	}
	/* the groups of NULL in the first places are final only once every unit that holds one is read */
	if (nnull > 0 && w->lead.nulls_first)
		u->lo = null_place(w);
}

static int
unit_cmp(const void *a, const void *b)
{
	const Unit *x = a,
			   *y = b;
	const int	c = place_cmp(x->lo, y->lo);

	if (c != 0)
		return c;
	return x->ref != y->ref ? (x->ref < y->ref ? -1 : 1) : (x->g < y->g ? -1 : x->g > y->g);
}

/* A unit no zone describes is taken to hold its rows anywhere in the places of the others */
static void
spread(Unit *u, uint32 n)
{
	double		lo = SWEEP_FAR,
				hi = -SWEEP_FAR;

	for (uint32 i = 0; i < n; i++)
		if (u[i].exact && u[i].rows > 0)
		{
			lo = Min(lo, u[i].dlo);
			hi = Max(hi, u[i].dhi);
		}
	for (uint32 i = 0; i < n; i++)
		if (!u[i].exact && lo <= hi)
		{
			u[i].dlo = lo;
			u[i].dhi = hi;
		}
}

/*
 * The rows the sweep holds at most, at the end of a unit and before its band leaves: the rows of the unit just read and, of those before it that the start of the next leaves behind, the share
 * above that start. -1 when more than SWEEP_ACTIVE spreads of rows are in play at once
 */
static double
sweep_peak(const Unit *u, uint32 n)
{
	Piece		act[SWEEP_ACTIVE];
	uint32		na = 0;
	double		held = 0,
				peak = 0;

	for (uint32 i = 0; i < n; i++)
	{
		const double front = i + 1 < n ? place_d(u[i + 1].lo) : SWEEP_FAR;
		uint32		k = 0;

		peak = Max(peak, held + u[i].rows + u[i].lrows);
		if (na + 2 > SWEEP_ACTIVE)
			return -1;
		act[na++] = (Piece) {u[i].dlo, u[i].dhi, u[i].rows};
		if (u[i].lrows > 0)
			act[na++] = (Piece) {u[i].llo, u[i].lhi, u[i].lrows};
		held = 0;
		for (uint32 a = 0; a < na; a++)
		{
			const Piece *e = &act[a];

			if (e->hi < front)
				continue;
			held += e->rows * (front <= e->lo ? 1.0 : (e->hi - front) / (e->hi - e->lo));
			act[k++] = *e;
		}
		na = k;
	}
	return peak;
}

/* Do the units take the sweep: two that a zone describes at least, and few rows held at once */
static bool
sweep_pays(Unit *u, uint32 n)
{
	uint32		zoned = 0;
	double		total = 0,
				peak;

	for (uint32 i = 0; i < n; i++)
	{
		zoned += u[i].exact && u[i].rows + u[i].lrows > 0;
		total += u[i].rows + u[i].lrows;
	}
	if (zoned < 2)
		return false;
	spread(u, n);
	peak = sweep_peak(u, n);
	return peak >= 0 && peak * 2.0 <= total;
}

static bool
wide_sweep_key(const SiftAggSpec *spec)
{
	uint32		bytes = 0;

	if (spec->nkeys > SIFT_PACK_MAX_KEYS)
		return true;
	for (int i = 0; i < spec->nkeys; i++)
	{
		const Oid	t = spec->key[i].typid;
		const uint32 width = t == BOOLOID ? 1 : t == INT2OID ? 2 : (t == INT4OID || t == DATEOID) ? 4 :
			(t == INT8OID || t == TIMESTAMPOID || t == TIMESTAMPTZOID) ? 8 : 0;

		if (width == 0)
			return true;
		bytes += width;
	}
	return bytes > SIFT_PACK_MAX_BYTES;
}

/* The units in the order of their starts, when the sweep pays: no value of the lead holds more rows than a unit, and sweep_pays */
static bool
units_take(SiftAggSweep *w, const SiftUnitZone *zones, uint32 n)
{
	uint32		i = 0,
				most = 0,
				inexact_units = 0;
	uint64		inexact_rows = 0;
	uint64		min_band;

	w->unit = palloc0(n * sizeof(Unit));
	for (uint32 r = 0; r < w->plan.nrefs; r++)
		for (uint32 g = 0; g < sift_par_ref(w->plan.refs, w->plan.ref_bytes, r)->ngranules; g++, i++)
		{
			unit_of(w, &zones[i], &w->unit[i]);
			w->unit[i].ref = r;
			w->unit[i].g = g;
		}
	for (i = 0; i < n; i++)
	{
		w->rows += zones[i].rows;
		most = Max(most, zones[i].rows);
		if (!w->unit[i].exact)
		{
			inexact_units++;
			inexact_rows += (uint64) w->unit[i].rows + w->unit[i].lrows;
		}
	}
	if (w->lead.value_rows > most)
		return false;
	w->hash_budget = (uint64) get_hash_memory_limit();
	w->inexact_rows = (uint32) Min(inexact_rows, UINT32_MAX);
	min_band = wide_sweep_key(w->spec) ? 16384 : 4096;
	if (inexact_units > 0 && (uint64) Min(n, w->inexact_rows) * min_band > w->hash_budget)
		return false;
	qsort(w->unit, n, sizeof(Unit), unit_cmp);
	if (!sweep_pays(w->unit, n))
		return false;
	w->n = n;
	w->band_spec = *w->spec;
	w->band_spec.groups_est = 0;
	w->front = palloc(n * sizeof(Place));
	for (i = 0; i + 1 < n; i++)
		w->front[i] = w->unit[i + 1].lo;
	w->front[n - 1] = (Place) {.tier = 3};
	w->band = palloc0(n * sizeof(SiftAggGroup *));
	w->bcx = palloc0(n * sizeof(MemoryContext));
	w->band_head = palloc(n * sizeof(int32));
	memset(w->band_head, 0xFF, n * sizeof(int32));
	return true;
}

/* The band of a place: the first not yet final whose front lies above it (a row of the unit being read lies at or past its start) */
static uint32
band_of(const SiftAggSweep *w, Place p)
{
	uint32		lo = w->read,
				hi = w->n - 1;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (place_cmp(p, w->front[mid]) < 0)
			hi = mid;
		else
			lo = mid + 1;
	}
	return lo;
}

static SiftAggGroup *
band_group(SiftAggSweep *w, uint32 b)
{
	if (w->band[b] == NULL)
	{
		const Size	cur = MemoryContextMemAllocated(w->cx, true);
		const uint64 used = cur > w->cx_base ? cur - w->cx_base : 0;
		const uint64 avail = w->hash_budget > used ? w->hash_budget - used : 0;
		const uint32 rem = w->n - w->emit;
		const uint32 est_open = b == w->read ? 1 : (w->inexact_rows > 0 && w->read < w->n && !w->unit[w->read].exact ? Min(rem, w->inexact_rows) : 1);
		const uint64 floor = Min(w->hash_budget, (uint64) 64 * 1024);
		const uint64 budget = Max(floor, avail / Max(est_open, 1U));

		w->band_spec.groups_est = (b == w->read && w->unit[b].exact) ?
			Min(w->spec->groups_est / Max(w->n, 1U), w->unit[b].rows + w->unit[b].lrows) : 0;
		/* MEM[MEM-AGG-25]: agg transient contexts: the group table of a band of a sweep, deleted when the band has left */
		w->bcx[b] = sift_mem_allocset_create(w->cx, "sift agg sweep band");
		w->band[b] = sift_agg_group_new_within(&w->band_spec, w->bcx[b], w->desc, budget);
		w->open_bands++;
	}
	return w->band[b];
}

static int64
vec_int(const SiftVec *v, uint32 r)
{
	return v->type == SVEC_I32 ? ((const int32 *) v->data)[r] : ((const int64 *) v->data)[r];
}

/* The rows of a batch, each to the band of the place of its lead */
static void
route(void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	SiftAggSweep *w = arg;
	const SiftVec *v = w->lead.key >= 0 ? keyvec[w->lead.key] : argvec[w->lead.agg];
	uint32		n_seen = 0;
	SiftBatchIter it;
	uint32		r;

	SIFT_INVARIANT(v->type == SVEC_I32 || v->type == SVEC_I64, "the lead of a sweep is a vector of integers");
	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
	{
		const uint32 b = band_of(w, sift_vec_valid_at(v, r) ? value_place(w, vec_int(v, r)) : null_place(w));

		if (w->band_head[b] < 0)
			w->seen[n_seen++] = b;
		w->next_row[r] = (int16) w->band_head[b];
		w->band_head[b] = (int32) r;
	}
	for (uint32 i = 0; i < n_seen; i++)
	{
		const uint32 b = w->seen[i];
		int32		cur = w->band_head[b];

		w->band_head[b] = -1;
		memset(w->sub.mask, 0, sizeof(w->sub.mask));
		w->sub.n_raw = bs->n_raw;
		w->sub.n_active = 0;
		while (cur >= 0)
		{
			w->sub.mask[cur >> 6] |= UINT64CONST(1) << (cur & 63);
			w->sub.n_active++;
			cur = w->next_row[cur];
		}
		sift_agg_group_update(band_group(w, b), &w->sub, keyvec, argvec);
	}
}

static void
read_unit(SiftAggSweep *w)
{
	const Unit *u = &w->unit[w->read];
	MemoryContext old = MemoryContextSwitchTo(w->cx);

	w->par->morsel(w->scan, NULL, sift_par_ref(w->plan.refs, w->plan.ref_bytes, u->ref), u->g, 1);
	MemoryContextSwitchTo(old);
	w->read++;
}

SiftAggSweep *
sift_agg_sweep_begin(const SiftAggSpec *spec, const SiftAggScanSrc *src, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc, const SiftAggSweepLead *lead)
{
	const SiftStoreParOps *par = src->ops->par;
	MemoryContext cx,
				old;
	SiftAggSweep *w;
	SiftUnitZone *zones;
	uint32		n = 0;

	if (par == NULL || par->zones == NULL)
		return NULL;
	/* MEM[MEM-AGG-25]: agg transient contexts: the sweep of a scan, its plan, its units and the scan of its source */
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg sweep");
	old = MemoryContextSwitchTo(cx);
	w = sift_palloc0_aligned(SiftAggSweep, 1);
	*w = (SiftAggSweep) {.spec = spec,.lead = *lead,.desc = desc,.cx = cx,.par = par,.out = -1};
	w->scan = par->begin(spec, src->heap, src->index, src->keys, src->nkeys, src->quals, snap, stats, NULL, NULL, route, w);
	par->plan(w->scan, NULL, &w->plan);
	for (uint32 r = 0; r < w->plan.nrefs; r++)
		n += sift_par_ref(w->plan.refs, w->plan.ref_bytes, r)->ngranules;
	zones = palloc0(Max(n, 1) * sizeof(SiftUnitZone));
	if (n < 2 || !par->zones(w->scan, &w->plan, lead->attno, zones) || !units_take(w, zones, n))
	{
		par->end(w->scan);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
		return NULL;
	}
	pfree(zones);
	par->morsel_begin(w->scan, w->plan.staged_dead, w->plan.nstaged);
	w->cx_base = MemoryContextMemAllocated(cx, true);
	MemoryContextSwitchTo(old);
	return w;
}

SiftAggGroup *
sift_agg_sweep_next(SiftAggSweep *w)
{
	SIFT_INVARIANT(w->out < 0, "the band of a sweep is handed back before the next");
	for (;;)
	{
		while (w->emit < w->read)
		{
			const uint32 b = w->emit++;

			if (w->band[b] == NULL)
				continue;
			w->out = b;
			sift_agg_group_finish(w->band[b]);
			return w->band[b];
		}
		if (w->read == w->n)
			return NULL;
		read_unit(w);
	}
}

static void
band_free(SiftAggSweep *w, uint32 b)
{
	uint64		puts,
				bytes;

	sift_agg_group_spill_stats(w->band[b], &puts, &bytes);
	w->spills += puts;
	sift_agg_group_free(w->band[b]);
	MemoryContextDelete(w->bcx[b]);
	w->band[b] = NULL;
	w->open_bands--;
}

void
sift_agg_sweep_done(SiftAggSweep *w, SiftAggGroup *g)
{
	SIFT_INVARIANT(w->out >= 0 && w->band[w->out] == g, "the band handed back is the one the sweep gave");
	band_free(w, (uint32) w->out);
	w->out = -1;
}

double
sift_agg_sweep_rows(const SiftAggSweep *w)
{
	return w->rows;
}

uint32
sift_agg_sweep_units(const SiftAggSweep *w)
{
	return w->read;
}

uint64
sift_agg_sweep_spills(const SiftAggSweep *w)
{
	return w->spills;
}

void
sift_agg_sweep_end(SiftAggSweep *w)
{
	for (uint32 b = 0; b < w->n; b++)
		if (w->band[b] != NULL)
			band_free(w, b);
	w->par->end(w->scan);
	MemoryContextDelete(w->cx);
}

bool
sift_agg_sweep_lead_col(const SiftAggSpec *spec, const SiftAggCol *c, int key, SiftAggSweepLead *lead)
{
	const SiftAggClass cls = sift_agg_class(c->typid);

	if (c->src != SAGG_SRC_ATTR || c->attno <= 0 || c->jleaf != 0 || c->jmember != 0 || c->derive != 0 || c->scale != 0 || (cls != SAGG_C_I32 && cls != SAGG_C_I64))
		return false;
	*lead = (SiftAggSweepLead) {.key = key,.agg = -1,.attno = (AttrNumber) c->attno};
	for (int i = 0; key >= 0 && i < spec->nbins; i++)
		if (spec->bin[i].key == key)
		{
			if (spec->bin[i].status != SDB_OK)
				return false;
			lead->bin = &spec->bin[i];
		}
	return true;
}
