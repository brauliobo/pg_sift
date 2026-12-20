/*
 * col/f2/prune.c - what a scan of an index of format major 2 leaves unread: the key range its predicates confine the lead key column to, the partitions and parts whose bounds
 * lie outside it, and the granules of a part whose zones do. A part is sorted by (key, _tid), so the zones of the lead key column are in order over its granules (ascending or descending, the NULLs first or last, as key_order says): the granules
 * that can hold the range are found by two binary searches, each probe a read of one 24-byte zone, whatever the number of granules.
 */
#include "postgres.h"

#include "utils/timestamp.h"

#include "core/cmp.h"
#include "core/f2/manifest/int.h"

#include "col/f2/compact/compact.h"
#include "col/f2/f2.h"
#include "col/f2/key_sig.h"
#include "col/f2/marks.h"
#include "col/f2/store/store.h"

/*
 * The integers the predicates on the lead key column allow, and whether they want the NULLs (which sort after every integer, or before when key_order says NULLS FIRST) or nothing else.
 * A numeric NaN is a NULL of the column (col/f2/store/schema.h), above every number: nan says the predicates keep it, so the integers come with the NULLs.
 */
typedef struct LeadRange
{
	int64		lo;
	int64		hi;
	bool		ints_only;
	bool		null_only;
	bool		nan;
} LeadRange;

static void
lead_empty(LeadRange *r)
{
	r->lo = PG_INT64_MAX;
	r->hi = PG_INT64_MIN;
	r->ints_only = true;
}

bool
sift_f2_nan_passes(SiftColOp op)
{
	return op == SIFT_COLOP_GT || op == SIFT_COLOP_GE || op == SIFT_COLOP_NOTNULL;
}

static void
lead_narrow(LeadRange *r, const SiftColPred *p)
{
	int64		v = p->nvals > 0 ? p->vals[0].v.i : 0;

	switch (p->op)
	{
		case SIFT_COLOP_EQ:
			r->lo = Max(r->lo, v);
			r->hi = Min(r->hi, v);
			break;
		case SIFT_COLOP_LT:
			if (v == PG_INT64_MIN)
				lead_empty(r);
			else
				r->hi = Min(r->hi, v - 1);
			break;
		case SIFT_COLOP_LE:
			r->hi = Min(r->hi, v);
			break;
		case SIFT_COLOP_GT:
			if (v == PG_INT64_MAX)
				lead_empty(r);
			else
				r->lo = Max(r->lo, v + 1);
			break;
		case SIFT_COLOP_GE:
			r->lo = Max(r->lo, v);
			break;
		case SIFT_COLOP_IN:
			{
				int64		lo = PG_INT64_MAX,
							hi = PG_INT64_MIN;

				for (int j = 0; j < p->nvals; j++)
					if (!p->vals[j].isnull)
					{
						lo = Min(lo, p->vals[j].v.i);
						hi = Max(hi, p->vals[j].v.i);
					}
				r->lo = Max(r->lo, lo);
				r->hi = Min(r->hi, hi);
				break;
			}
		case SIFT_COLOP_ISNULL:
			r->null_only = true;
			return;
		case SIFT_COLOP_NOTNULL:
			break;
		default:
			return;
	}
	r->ints_only = true;
	r->nan &= sift_f2_nan_passes(p->op);
}

/* The bound that has the lead component alone: the integer or the NULL as the lead column is ordered (flags), or the least bound above all such */
static bool
pack_prefix(int64 v, bool null, bool successor, unsigned flags, uint8 *out)
{
	SiftBound	b,
				next;

	sift_bound_clear(&b);
	if (null)
		(void) sift_bound_push_key_null(&b, flags);
	else
		(void) sift_bound_push_key_i64(&b, v, flags);
	if (successor && !sift_bound_prefix_next(&b, &next))
		return false;
	sift_bound_pack(successor ? &next : &b, out);
	return true;
}

/* The keys of a range of the lead column's integers: a descending column holds them from the greatest down, so the first key of the range is that of its greatest integer; has_lo is false where nothing sorts below it */
static void
range_of(const LeadRange *r, unsigned flags, SiftF2KeyRange *k)
{
	bool		desc = flags & SIFT_KEY_DESC,
				nulls_first = flags & SIFT_KEY_NULLS_FIRST,
				open_below = desc ? r->hi == PG_INT64_MAX : r->lo == PG_INT64_MIN;

	*k = (SiftF2KeyRange) {.ilo = r->lo,.ihi = r->hi,.null_only = r->null_only};
	if (r->null_only)
	{
		k->has_lo = pack_prefix(0, true, false, flags, k->lo);
		k->has_hi = pack_prefix(0, true, true, flags, k->hi);
	}
	else if (r->ints_only)
	{
		k->has_lo = (nulls_first ? !r->nan : !open_below) && pack_prefix(desc ? r->hi : r->lo, false, false, flags, k->lo);
		k->has_hi = (nulls_first || !r->nan) && pack_prefix(desc ? r->lo : r->hi, false, true, flags, k->hi);
	}
}

static int
i64_cmp(const void *a, const void *b)
{
	return sift_cmp_i64(a, b);
}

static int
i64_cmp_desc(const void *a, const void *b)
{
	return i64_cmp(b, a);
}

static const SiftColPred *
lead_in_pred(int col, const SiftColPred *preds, int npreds)
{
	const SiftColPred *in = NULL;

	for (int i = 0; i < npreds; i++)
		if (preds[i].col == col && preds[i].op == SIFT_COLOP_IN && (in == NULL || preds[i].nvals < in->nvals))
			in = &preds[i];
	return in;
}

static int
lead_in_values(const SiftColPred *in, const LeadRange *r, unsigned flags, int64 *vals)
{
	int			n = 0,
				m = 0;

	for (int j = 0; j < in->nvals; j++)
		if (!in->vals[j].isnull && in->vals[j].v.i >= r->lo && in->vals[j].v.i <= r->hi)
			vals[n++] = in->vals[j].v.i;
	qsort(vals, n, sizeof(int64), (flags & SIFT_KEY_DESC) ? i64_cmp_desc : i64_cmp);
	for (int i = 0; i < n; i++)
		if (m == 0 || vals[i] != vals[m - 1])
			vals[m++] = vals[i];
	return m;
}

/* The ranges of the lead key column; the hull of the partitions only when every part is in the key, as the partitions are cut by the key of the rows routed to them */
static bool
key_ranges(const SiftF2Rel *f, const SiftColPred *preds, int npreds, SiftF2KeySet *ks)
{
	LeadRange	r = {.lo = PG_INT64_MIN,.hi = PG_INT64_MAX,.nan = f->nkey > 0 && f->hints[f->key_cols[0]] == SIFT_CHINT_NUM64};
	int64		local[SIFT_F2_MAX_RANGES];
	const SiftColPred *in;
	int64	   *vals;
	int			nv;
	unsigned	flags = f->nkey > 0 ? f->spec.sort_flags[0] : 0;

	if (sift_spec_int_keys(&f->spec) == 0)
	{
		ks->n = 1;
		return true;
	}
	for (int i = 0; i < npreds; i++)
		if (preds[i].col == f->key_cols[0])
			lead_narrow(&r, &preds[i]);
	if ((r.null_only && r.ints_only) || (r.lo > r.hi && !r.nan))
		return false;
	if (r.lo > r.hi)
		r = (LeadRange) {.null_only = true};
	range_of(&r, flags, &ks->hull);
	in = lead_in_pred(f->key_cols[0], preds, npreds);
	if (in == NULL)
	{
		ks->n = 1;
		ks->range[0] = ks->hull;
		return true;
	}
	/* check-memory: allow one integer per constant of the lead IN predicate */
	vals = in->nvals > SIFT_F2_MAX_RANGES ? palloc(in->nvals * sizeof(int64)) : local;
	nv = lead_in_values(in, &r, flags, vals);
	if (vals != local && nv > 0)
	{
		ks->in_vals = vals;
		ks->n_in_vals = nv;
		ks->flags = flags;
		return true;
	}
	for (int i = 0; i < nv; i++)
		range_of(&(LeadRange) {.lo = vals[i],.hi = vals[i],.ints_only = true}, flags, &ks->range[ks->n++]);
	if (vals != local)
		pfree(vals);
	return nv > 0;
}

bool
sift_f2_key_set(Relation rel, const SiftF2Rel *f, const SiftColPred *preds, int npreds, SiftF2KeySet *ks)
{
	*ks = (SiftF2KeySet) {.trusted_gen = sift_f2_key_trusted_gen(rel, sift_f2_spec_key_sig(&f->spec))};
	if (!key_ranges(f, preds, npreds, ks))
		return false;
	if (ks->trusted_gen != 0)
		ks->hull = (SiftF2KeyRange) {.ilo = PG_INT64_MIN,.ihi = PG_INT64_MAX};
	return true;
}

void
sift_f2_key_set_union(const SiftF2Rel *f, const SiftScanSpans *ranges, SiftF2KeySet *keys, MemoryContext cx)
{
	const unsigned flags = f->spec.sort_flags[0];
	const bool	desc = flags & SIFT_KEY_DESC;
	SiftF2KeyRange *encoded = keys->range;

	/* check-memory: allow one encoded range per fused span */
	if (ranges->n > SIFT_F2_MAX_RANGES)
		keys->overflow = encoded = MemoryContextAlloc(cx, ranges->n * sizeof(*encoded));
	keys->n = ranges->n;
	keys->n_in_vals = 0;
	for (int i = 0; i < ranges->n; i++)
	{
		const SiftScanSpan *r = &ranges->span[desc ? ranges->n - i - 1 : i];

		range_of(&(LeadRange) {.lo = r->lo,.hi = r->hi - 1,.ints_only = true}, flags, &encoded[i]);
	}
	if (keys->trusted_gen == 0)
		range_of(&(LeadRange) {.lo = ranges->span[0].lo,.hi = ranges->span[ranges->n - 1].hi - 1,.ints_only = true}, flags, &keys->hull);
}

static const SiftF2KeyRange *
key_range_at(const SiftF2KeySet *ks, int i)
{
	return &(ks->n > SIFT_F2_MAX_RANGES ? ks->overflow : ks->range)[i];
}

/* A remapped row may have any address suffix within its original sort key. */
bool
sift_f2_row_key_range(const SiftPartSpec *spec, const SiftCell *cells, SiftF2KeyRange *range)
{
	SiftBound	prefix, next;

	sift_row_key_prefix(spec, cells, range->lo);
	if (range->lo[0] == 0)
		return false;
	SIFT_INVARIANT(sift_bound_unpack(range->lo, &prefix), "sift: invalid row key prefix");
	range->has_lo = true;
	range->has_hi = sift_bound_prefix_next(&prefix, &next);
	if (range->has_hi)
		sift_bound_pack(&next, range->hi);
	return true;
}

int
sift_f2_key_partitions(const SiftPartitionEntry *entries, int n, const SiftF2KeyRange *range, int *end)
{
	*end = n;
	if (!range || n == 0)
		return 0;
	if (range->has_hi)
	{
		int last = sift_mf_leaf_search(entries, n, range->hi);

		*end = last + (memcmp(entries[last].key_lo, range->hi, SIFT_BOUND_BYTES) < 0);
	}
	return sift_mf_leaf_search(entries, n, range->lo);
}

bool
sift_f2_key_range_meets(const SiftPartDesc *d, const SiftF2KeyRange *k)
{
	return !(k->has_lo && memcmp(d->key_hi, k->lo, SIFT_BOUND_BYTES) < 0) && !(k->has_hi && memcmp(d->key_lo, k->hi, SIFT_BOUND_BYTES) >= 0);
}

static bool
prefix_before(int64 v, unsigned flags, const uint8 *key)
{
	uint8		hi[SIFT_BOUND_BYTES];

	return pack_prefix(v, false, true, flags, hi) && memcmp(hi, key, SIFT_BOUND_BYTES) <= 0;
}

static bool
part_meets_list(const SiftPartDesc *d, const SiftF2KeySet *ks)
{
	uint32		lo = 0,
				hi = ks->n_in_vals;
	uint8		key[SIFT_BOUND_BYTES];

	SIFT_BISECT(uint32, m, lo, hi, prefix_before(ks->in_vals[m], ks->flags, d->key_lo));
	if (lo == ks->n_in_vals)
		return false;
	pack_prefix(ks->in_vals[lo], false, false, ks->flags, key);
	return memcmp(key, d->key_hi, SIFT_BOUND_BYTES) <= 0;
}

static void
key_bound_image(const uint8 *image, const uint8 *bound_flags, int nbound_keys, bool upper, uint8 *out)
{
	SiftBound	bound;
	uint32		len = 0;

	if (sift_bound_unpack(image, &bound))
		for (int k = 0; k < Min(bound.ncomp, nbound_keys); k++)
		{
			SiftKeyVal	v = {0};
			SiftKeyCol	c = {.kind = SIFT_KK_INT8,.flags = bound_flags[k]};

			v.isnull = sift_bound_comp(&bound, k, &v.i) == SIFT_COMP_NULL;
			if (c.flags & SIFT_KEYCOL_DESC)
				v.i = ~v.i;
			len += sift_key_enc_val(&c, &v, out + len, SIFT_KEY_BYTES_MAX - len, NULL);
		}
	memset(out + len, upper ? 0xff : 0, SIFT_KEY_BYTES_MAX - len);
}

static bool
key_bounds_overlap(const uint8 *lo, const uint8 *hi, const SiftF2KeySet *ks)
{
	uint8		first[SIFT_KEY_BYTES_MAX],
				last[SIFT_KEY_BYTES_MAX];

	if (ks->bound_plan == NULL)
		return true;
	key_bound_image(lo, ks->bound_flags, ks->nbound_keys, false, first);
	key_bound_image(hi, ks->bound_flags, ks->nbound_keys, true, last);
	return sift_key_plan_overlaps(ks->bound_plan, first, last, SIFT_KEY_BYTES_MAX);
}

bool
sift_f2_key_range_plan(const SiftF2Rel *f, const SiftF2KeyRange *range, SiftKeyPlan *plan)
{
	int			nbound = Min(sift_spec_int_keys(&f->spec), SIFT_BOUND_COMPS);
	SiftMarkRange *r;

	if (range == NULL || nbound == 0 || (!range->has_lo && !range->has_hi))
		return false;
	*plan = (SiftKeyPlan) {.state = SIFT_KEY_PLAN_RANGES,.n = 1};
	r = &plan->range[0];
	if (range->has_lo)
	{
		key_bound_image(range->lo, f->spec.sort_flags, nbound, false, r->lo);
		r->has_lo = true;
	}
	if (range->has_hi)
	{
		key_bound_image(range->hi, f->spec.sort_flags, nbound, true, r->hi);
		r->has_hi = true;
		r->hi_exact = false;
	}
	return true;
}

bool
sift_f2_entry_overlaps(const SiftPartitionEntry *e, const SiftF2KeySet *ks)
{
	return sift_manifest_overlaps(e->key_lo, e->key_hi, ks->hull.has_lo ? ks->hull.lo : NULL, ks->hull.has_hi ? ks->hull.hi : NULL) &&
		(ks->trusted_gen != 0 || key_bounds_overlap(e->key_lo, e->key_hi, ks));
}

bool
sift_f2_part_overlaps(const SiftPartDesc *d, const SiftF2KeySet *ks)
{
	if (d->part_gen < ks->trusted_gen)
		return true;
	if (ks->n_in_vals > 0)
		return part_meets_list(d, ks) && key_bounds_overlap(d->key_lo, d->key_hi, ks);
	for (int i = 0; i < ks->n; i++)
		if (sift_f2_key_range_meets(d, key_range_at(ks, i)))
			return key_bounds_overlap(d->key_lo, d->key_hi, ks);
	return false;
}

/*
 * The granules of a part are in the order of the lead key column: ascending or descending, the NULLs before or after the integers. A probe is false up to the first granule that
 * is, and true from there on. The zone of a granule of NULLs alone has no integers (SIFT_ZONE_NONE): it is before the range of integers when the NULLs come first, after it otherwise.
 */
typedef bool (*ZoneProbe) (const SiftZone *z, const SiftF2KeyRange *k, unsigned flags);

static bool
holds_nulls(const SiftZone *z, const SiftF2KeyRange *k, unsigned flags)
{
	return z->nnull > 0;
}

static bool
holds_no_nulls(const SiftZone *z, const SiftF2KeyRange *k, unsigned flags)
{
	return z->nnull == 0;
}

/* May the granule hold an integer of the range, or one that comes after it in the order of the column */
static bool
reaches_range(const SiftZone *z, const SiftF2KeyRange *k, unsigned flags)
{
	if (z->flags & SIFT_ZONE_NONE)
		return !(flags & SIFT_KEY_NULLS_FIRST);
	return (flags & SIFT_KEY_DESC) ? z->min <= k->ihi : z->max >= k->ilo;
}

/* Is every integer of the granule after the range in the order of the column */
static bool
passes_range(const SiftZone *z, const SiftF2KeyRange *k, unsigned flags)
{
	if (z->flags & SIFT_ZONE_NONE)
		return !(flags & SIFT_KEY_NULLS_FIRST);
	return (flags & SIFT_KEY_DESC) ? z->max < k->ilo : z->min > k->ihi;
}

/* The first granule whose zone of the column satisfies probe, given that every later granule does too (ng when none does) */
static uint32
first_true(Relation rel, const SiftPart *part, const SiftSecDirEntry *zs, int col, const SiftF2KeyRange *k, unsigned flags, ZoneProbe probe)
{
	uint32		lo = 0,
				hi = part->hdr.ngranules;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		SiftZone	z;

		sift_part_read_section_bytes(rel, part, zs, ((uint64) col * part->hdr.ngranules + mid) * sizeof(z), sizeof(z), &z);
		if (probe(&z, k, flags))
			hi = mid;
		else
			lo = mid + 1;
	}
	return lo;
}

static bool
range_span(Relation rel, const SiftPart *part, const SiftSecDirEntry *zs, int col, const SiftF2KeyRange *k, unsigned flags, uint32 *g0, uint32 *g1)
{
	uint32		ng = part->hdr.ngranules;

	*g0 = 0;
	*g1 = ng;
	if (k->null_only && (flags & SIFT_KEY_NULLS_FIRST))
		*g1 = first_true(rel, part, zs, col, k, flags, holds_no_nulls);
	else if (k->null_only)
		*g0 = first_true(rel, part, zs, col, k, flags, holds_nulls);
	else if (k->has_lo || k->has_hi)
	{
		*g0 = k->has_lo ? first_true(rel, part, zs, col, k, flags, reaches_range) : 0;
		*g1 = k->has_hi ? first_true(rel, part, zs, col, k, flags, passes_range) : ng;
	}
	return *g0 < *g1;
}

static int
zone_list_spans(Relation rel, const SiftPart *part, const SiftSecDirEntry *zs, int col, const SiftF2KeySet *ks, uint32 spans[][2])
{
	const int64 *vals = ks->in_vals;
	const uint32 nv = ks->n_in_vals;
	const uint32 ng = part->hdr.ngranules;
	const bool	desc = ks->flags & SIFT_KEY_DESC;
	SiftZone   *zones = palloc(ng * sizeof(*zones));
	int			n = 0;
	uint32		at = 0;

	sift_part_read_section_bytes(rel, part, zs, (uint64) col * ng * sizeof(*zones), ng * sizeof(*zones), zones);
	for (uint32 g = 0; g < ng; g++)
	{
		const SiftZone *z = &zones[g];
		uint32		end = nv;

		if (z->flags & SIFT_ZONE_NONE)
			continue;
		SIFT_BISECT(uint32, m, at, end, desc ? vals[m] > z->max : vals[m] < z->min);
		if (at == nv)
			break;
		if (desc ? vals[at] < z->min : vals[at] > z->max)
			continue;
		if (n == 0 || spans[n - 1][1] != g)
			spans[n++][0] = g;
		spans[n - 1][1] = g + 1;
	}
	pfree(zones);
	return n;
}

int
sift_f2_granule_spans(Relation rel, const SiftPart *part, const SiftF2Rel *f, const SiftF2KeySet *ks, const SiftKeyPlan *plan, SiftF2Spans *out, MemoryContext cx)
{
	const SiftSecDirEntry *zs = sift_part_section(part, SEC_ZONES);
	const bool	in_key = part->hdr.part_gen >= ks->trusted_gen;
	const SiftKeyMarks *km = in_key && plan->state == SIFT_KEY_PLAN_RANGES ? sift_part_key_marks(rel, part, f) : NULL;
	uint32		ng = part->hdr.ngranules;
	uint32		(*spans)[2] = out->local;
	const uint32 max_spans = ng / 2 + ng % 2;
	const uint32 cap = km != NULL ? sift_key_span_capacity(plan, ng) : ks->n_in_vals > 0 ? max_spans : Min(max_spans, (uint32) ks->n);
	int			n = 0;

	/* check-memory: allow at most one disjoint span per two granules */
	if (in_key && cap > SIFT_F2_MAX_RANGES)
		spans = MemoryContextAlloc(cx, cap * sizeof(*spans));
	out->items = spans;
	if (plan->state == SIFT_KEY_PLAN_EMPTY || ng == 0)
		return 0;
	if (km != NULL)
		return plan->lead != NULL ? sift_key_marks_list_spans(km, plan, spans) : sift_key_marks_spans(km, plan, spans);
	if (sift_spec_int_keys(&f->spec) == 0 || !in_key || zs == NULL || zs->len != (uint64) part->hdr.ncols * ng * sizeof(SiftZone))
	{
		spans[0][0] = 0;
		spans[0][1] = ng;
		return 1;
	}
	if (ks->n_in_vals > 0)
		return zone_list_spans(rel, part, zs, f->key_cols[0], ks, spans);
	for (int i = 0; i < ks->n; i++)
	{
		uint32		g0,
					g1;

		if (!range_span(rel, part, zs, f->key_cols[0], key_range_at(ks, i), f->spec.sort_flags[0], &g0, &g1))
			continue;
		if (n > 0 && g0 <= spans[n - 1][1])
			spans[n - 1][1] = Max(spans[n - 1][1], g1);
		else
		{
			spans[n][0] = g0;
			spans[n][1] = g1;
			n++;
		}
	}
	return n;
}

bool
sift_f2_time_window_leaf(int col, const SiftColPred *preds, int npreds, bool *use, int64 *lo, int64 *hi)
{
	LeadRange r = {.lo = PG_INT64_MIN,.hi = PG_INT64_MAX};

	for (int i = 0; i < npreds; i++)
		if (preds[i].col == col)
			lead_narrow(&r, &preds[i]);
	*use = r.ints_only && !r.null_only;
	*lo = r.lo;
	*hi = r.hi;
	return !(r.null_only && r.ints_only) && r.lo <= r.hi;
}

bool
sift_f2_time_window(const SiftF2Rel *f, const SiftColPred *preds, int npreds, SiftF2TimeWin *w)
{
	*w = (SiftF2TimeWin) {0};
	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
		if (f->spec.time_cols[s] > 0 &&
			!sift_f2_time_window_leaf(f->spec.time_cols[s] - 1, preds, npreds, &w->use[s], &w->lo[s], &w->hi[s]))
			return false;
	return true;
}

bool
sift_f2_entry_meets_time(const SiftPartitionEntry *e, const SiftF2TimeWin *w)
{
	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
		if (w->use[s] && (e->flags & (s == 0 ? SIFT_PARTENTRY_HAS_TIME0 : SIFT_PARTENTRY_HAS_TIME1)) && !sift_time_meets(e->time_min[s], e->time_max[s], w->lo[s], w->hi[s]))
			return false;
	return true;
}

bool
sift_f2_part_meets_time(const SiftPartDesc *d, const SiftF2TimeWin *w)
{
	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
		if (w->use[s] && (d->flags & (s == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1)) && !sift_time_meets(d->time_min[s], d->time_max[s], w->lo[s], w->hi[s]))
			return false;
	return true;
}

static inline bool
l0_bounds_time_ok(const SiftL0Bounds *b, const SiftF2TimeWin *win, int s, uint32 bit)
{
	return !win->use[s] || (b->flags & bit) == 0 ||
		sift_time_meets(b->time_min[s], b->time_max[s], win->lo[s], win->hi[s]);
}

bool
sift_f2_l0_bounds_wanted(const SiftPartTailView *tv, const SiftF2KeySet *keys, const SiftF2TimeWin *win, uint32 key_sig)
{
	const SiftL0Bounds *b;

	if (tv == NULL || tv->l0_head == InvalidBlockNumber)
		return false;
	b = &tv->l0_bounds;
	if (b->flags == 0)
		return true;
	if ((b->flags & SIFT_L0B_NONEMPTY) == 0)
		return false;
	if (win != NULL && (!l0_bounds_time_ok(b, win, 0, SIFT_L0B_HAS_TIME0) ||
						!l0_bounds_time_ok(b, win, 1, SIFT_L0B_HAS_TIME1)))
		return false;
	if (keys != NULL && (b->flags & SIFT_L0B_HAS_KEYS) != 0 && b->key_sig == key_sig &&
		(keys->n_in_vals > 0 || keys->n > 1 || keys->hull.has_lo || keys->hull.has_hi))
	{
		SiftPartDesc bd = {.part_gen = UINT64_MAX};

		memcpy(bd.key_lo, b->key_lo, SIFT_BOUND_BYTES);
		memcpy(bd.key_hi, b->key_hi, SIFT_BOUND_BYTES);
		if (!sift_f2_part_overlaps(&bd, keys))
			return false;
	}
	return true;
}

static int64
time_hot_cut(int64 time_unit)
{
	TimestampTz now = GetCurrentTimestamp();

	if (time_unit == 0)
		return PG_INT64_MIN;
	return (now / USECS_PER_DAY - SIFT_HOT_WINDOW_DAYS) * USECS_PER_DAY / time_unit;
}

int64
sift_f2_hot_cut(const SiftF2Rel *f)
{
	return time_hot_cut(f->time_unit[0]);
}

SiftCompactCut
sift_f2_rel_cut(const SiftF2Rel *f)
{
	return (SiftCompactCut) {
		.slot = 0,
		.at = sift_f2_hot_cut(f),
		.tier = true,
		.epoch_kind = f->time_unit[0] != 0 ? f->epoch_kind : SIFT_EPOCH_NONE,
		.epoch_mult = Max(f->epoch_mult, 1),
		.time_unit = f->time_unit[0]
	};
}

SiftCompactCut
sift_f2_store_cut(const SiftF2Store *s)
{
	const bool	hot = s->host != NULL && s->host->hot_tier;

	return (SiftCompactCut) {
		.slot = 0,
		.at = hot ? time_hot_cut(s->time_unit[0]) : PG_INT64_MIN,
		.tier = hot,
		.epoch_kind = s->time_unit[0] != 0 ? s->epoch_kind : SIFT_EPOCH_NONE,
		.epoch_mult = Max(s->epoch_mult, 1),
		.time_unit = s->time_unit[0]
	};
}
