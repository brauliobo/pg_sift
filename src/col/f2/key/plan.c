/*
 * col/f2/key/plan.c - the key ranges of a set of predicates and the granules of a part they reach (col/f2/key/plan.h).
 */
#include "core/host.h"

#include "col/f2/key/plan.h"
#include "core/cmp.h"

/* What the predicates say of one key column */
typedef struct ColCon
{
	const SiftKeyVal **set;
	int			nset;
	const SiftKeyVal *lo;
	const SiftKeyVal *hi;
	bool		lo_incl;
	bool		hi_incl;
	bool		is_null;
	bool		not_null;
	const SiftKeyVal *pfx;
	int			npreds;
	bool		nan;
	bool		empty;
} ColCon;

/* A string of key bytes in the making: cut at key_bytes, with whether more was dropped */
typedef struct Bound
{
	uint8		b[SIFT_KEY_BYTES_MAX];
	uint32		len;
	bool		trunc;
} Bound;

static void
bound_put(const SiftKeySpec *s, Bound *x, uint8 byte)
{
	if (x->len < s->key_bytes)
		x->b[x->len++] = byte;
	else
		x->trunc = true;
}

static void
bound_enc(const SiftKeySpec *s, Bound *x, int col, const SiftKeyVal *v)
{
	if (x->len < s->key_bytes)
		x->len += sift_key_enc_val(&s->cols[col], v, x->b + x->len, s->key_bytes - x->len, &x->trunc);
	else
		x->trunc = true;
}

/* The least string above every string that has x as a prefix; false when there is none. A cut string keeps its prefix: a bound below the true one is never wrong */
static bool
bound_succ(Bound *x)
{
	if (x->trunc)
		return true;
	while (x->len > 0 && x->b[x->len - 1] == 0xFF)
		x->len--;
	if (x->len == 0)
		return false;
	x->b[x->len - 1]++;
	return true;
}

static void
bound_image(const SiftKeySpec *s, const Bound *x, uint8 *out)
{
	memset(out, 0, s->key_bytes);
	memcpy(out, x->b, x->len);
}

/* ---- what each column is confined to ---- */

static void
tighten_lo(const SiftKeyCol *c, ColCon *k, const SiftKeyVal *v, bool incl)
{
	int			r = k->lo == NULL ? 1 : sift_key_val_cmp(c, v, k->lo);

	if (r > 0 || (r == 0 && !incl && k->lo_incl))
	{
		k->lo = v;
		k->lo_incl = incl;
	}
}

static void
tighten_hi(const SiftKeyCol *c, ColCon *k, const SiftKeyVal *v, bool incl)
{
	int			r = k->hi == NULL ? -1 : sift_key_val_cmp(c, v, k->hi);

	if (r < 0 || (r == 0 && !incl && k->hi_incl))
	{
		k->hi = v;
		k->hi_incl = incl;
	}
}

static int
set_cmp(const void *a, const void *b, void *arg)
{
	return sift_key_val_cmp(arg, *(const SiftKeyVal *const *) a, *(const SiftKeyVal *const *) b);
}

static void
add_set(const SiftKeyCol *c, ColCon *k, const SiftKeyVal *vals, int n)
{
	const SiftKeyVal **vs = palloc(Max(n, 1) * sizeof(*vs));
	SiftKeyCol	col = *c;
	int			m = 0,
				kept = 0;

	for (int i = 0; i < n; i++)
		if (!vals[i].isnull)
			vs[m++] = &vals[i];
	qsort_arg(vs, m, sizeof(*vs), set_cmp, &col);
	if (k->set == NULL)
	{
		k->set = vs;
		for (int i = 0; i < m; i++)
			if (kept == 0 || sift_key_val_cmp(c, vs[kept - 1], vs[i]) != 0)
				vs[kept++] = vs[i];
	}
	else
	{
		int			j = 0;

		for (int i = 0; i < k->nset && j < m; i++)
		{
			while (j < m && sift_key_val_cmp(c, vs[j], k->set[i]) < 0)
				j++;
			if (j < m && sift_key_val_cmp(c, vs[j], k->set[i]) == 0)
				k->set[kept++] = k->set[i];
		}
		pfree(vs);
	}
	k->nset = kept;
	k->empty |= kept == 0;
}

static void
add_pred(const SiftKeySpec *s, ColCon *k, const SiftKeyPred *p)
{
	const SiftKeyCol *c = &s->cols[p->col];

	k->nan = (k->npreds++ == 0 || k->nan) && p->nan;
	switch (p->op)
	{
		case SIFT_KOP_EQ:
			add_set(c, k, p->vals, 1);
			break;
		case SIFT_KOP_IN:
			add_set(c, k, p->vals, p->nvals);
			break;
		case SIFT_KOP_LT:
		case SIFT_KOP_LE:
			if (!p->vals[0].isnull)
				tighten_hi(c, k, &p->vals[0], p->op == SIFT_KOP_LE);
			else
				k->empty = true;
			break;
		case SIFT_KOP_GT:
		case SIFT_KOP_GE:
			if (!p->vals[0].isnull)
				tighten_lo(c, k, &p->vals[0], p->op == SIFT_KOP_GE);
			else
				k->empty = true;
			break;
		case SIFT_KOP_BETWEEN:
			if (p->vals[0].isnull || p->vals[1].isnull)
				k->empty = true;
			else
			{
				tighten_lo(c, k, &p->vals[0], true);
				tighten_hi(c, k, &p->vals[1], true);
			}
			break;
		case SIFT_KOP_ISNULL:
			k->is_null = true;
			break;
		case SIFT_KOP_NOTNULL:
			k->not_null = true;
			break;
		case SIFT_KOP_PREFIX:
			if (c->kind == SIFT_KK_TEXT && !p->vals[0].isnull)
				k->pfx = &p->vals[0];
			break;
		default:
			break;
	}
}

static bool
starts_with(const SiftKeyVal *v, const SiftKeyVal *pfx)
{
	return v->len >= pfx->len && memcmp(v->p, pfx->p, pfx->len) == 0;
}

/* The constraints of the column made consistent with each other: the set cut to the bounds and the prefix, a text prefix beside a range its lower bound; empty when nothing can satisfy them */
static void
settle(const SiftKeyCol *c, ColCon *k)
{
	if (k->is_null && (k->set != NULL || k->lo != NULL || k->hi != NULL || k->not_null || k->pfx != NULL))
		k->empty = true;
	if (k->lo != NULL && k->hi != NULL)
	{
		int			r = sift_key_val_cmp(c, k->lo, k->hi);

		if (r > 0 || (r == 0 && !(k->lo_incl && k->hi_incl)))
			k->empty = true;
	}
	if (k->set != NULL)
	{
		int			m = 0;

		for (int i = 0; i < k->nset; i++)
		{
			const SiftKeyVal *v = k->set[i];
			int			rl = k->lo ? sift_key_val_cmp(c, v, k->lo) : 1,
						rh = k->hi ? sift_key_val_cmp(c, v, k->hi) : -1;

			if ((rl > 0 || (rl == 0 && k->lo_incl)) && (rh < 0 || (rh == 0 && k->hi_incl)) && (k->pfx == NULL || starts_with(v, k->pfx)))
				k->set[m++] = v;
		}
		k->nset = m;
		if (m == 0)
			k->empty = true;
	}
	else if (k->pfx != NULL && (k->lo != NULL || k->hi != NULL))
	{
		tighten_lo(c, k, k->pfx, true);
		k->pfx = NULL;
	}
}

/* ---- the ranges ---- */

static SiftMarkRange *
plan_ranges(SiftKeyPlan *plan)
{
	return plan->extra != NULL ? plan->extra : plan->range;
}

static const SiftMarkRange *
plan_range(const SiftKeyPlan *plan, int i)
{
	return plan->extra != NULL ? &plan->extra[i] : &plan->range[i];
}

static void
emit(const SiftKeySpec *s, SiftKeyPlan *plan, const Bound *lo, const Bound *hi)
{
	SiftMarkRange *r;

	if (plan->n >= SIFT_KEY_PLAN_MAX_RANGES && plan->n == (plan->extra == NULL ? SIFT_KEY_PLAN_MAX_RANGES : plan->cap))
	{
		plan->cap = plan->n * 2;
		if (plan->extra == NULL)
		{
			plan->extra = palloc((Size) plan->cap * sizeof(*r));
			memcpy(plan->extra, plan->range, sizeof(plan->range));
		}
		else
			plan->extra = repalloc(plan->extra, (Size) plan->cap * sizeof(*r));
	}
	r = &plan_ranges(plan)[plan->n];

	memset(r, 0, sizeof(*r));
	if (lo != NULL)
	{
		r->has_lo = true;
		bound_image(s, lo, r->lo);
	}
	if (hi != NULL)
	{
		r->has_hi = true;
		r->hi_exact = !hi->trunc;
		bound_image(s, hi, r->hi);
	}
	if (r->has_lo && r->has_hi && r->hi_exact && memcmp(r->lo, r->hi, s->key_bytes) >= 0)
		return;
	plan->n++;
}

/* The keys that have the prefix p: [p, successor of p) */
static void
emit_prefix(const SiftKeySpec *s, SiftKeyPlan *plan, const Bound *p)
{
	Bound		hi = *p;

	if (p->trunc)
		emit(s, plan, p, p);
	else
		emit(s, plan, p, bound_succ(&hi) ? &hi : NULL);
}

/* The keys of the points followed by a NULL of column col */
static void
emit_null(const SiftKeySpec *s, SiftKeyPlan *plan, const Bound *prefix, int col)
{
	Bound		p = *prefix;

	bound_enc(s, &p, col, &(SiftKeyVal) {.isnull = true});
	emit_prefix(s, plan, &p);
}

/* The keys of the points followed by a value of column col in [lo, hi] (as the column orders its values: a descending column holds them the other way round in bytes) */
static void
emit_range(const SiftKeySpec *s, SiftKeyPlan *plan, const Bound *prefix, int col, const ColCon *k)
{
	const SiftKeyCol *c = &s->cols[col];
	bool		desc = (c->flags & SIFT_KEYCOL_DESC) != 0;
	Bound		lo = *prefix,
				hi = *prefix;
	bool		have_hi = true;
	const SiftKeyVal *vlow = desc ? k->hi : k->lo,
			   *vhigh = desc ? k->lo : k->hi;
	bool		low_incl = desc ? k->hi_incl : k->lo_incl,
				high_incl = desc ? k->lo_incl : k->hi_incl;

	if (prefix->trunc)
	{
		emit(s, plan, prefix, prefix);
		return;
	}
	if (k->pfx != NULL)
	{
		uint8	   *tmp = palloc((Size) k->pfx->len * 2 + 8);
		uint32		n = sift_key_enc_val(c, k->pfx, tmp, k->pfx->len * 2 + 8, NULL);

		for (uint32 i = 0; i + 2 < n; i++)
			bound_put(s, &lo, tmp[i]);
		pfree(tmp);
		emit_prefix(s, plan, &lo);
		return;
	}
	if (k->nan)
		emit_null(s, plan, prefix, col);
	if (vlow != NULL)
	{
		bound_enc(s, &lo, col, vlow);
		if (!low_incl && !bound_succ(&lo))
			return;
	}
	else
		bound_put(s, &lo, SIFT_KEY_VALUE_TAG);
	if (vhigh != NULL)
	{
		bound_enc(s, &hi, col, vhigh);
		if (high_incl)
			have_hi = bound_succ(&hi);
	}
	else
		bound_put(s, &hi, 0x02);
	emit(s, plan, &lo, have_hi ? &hi : NULL);
}

static int
mark_range_cmp(const void *a, const void *b)
{
	const SiftMarkRange *x = a,
			   *y = b;
	int			r = (int) x->has_lo - (int) y->has_lo;

	if (r == 0 && x->has_lo)
		r = memcmp(x->lo, y->lo, SIFT_KEY_BYTES_MAX);
	return r;
}

static void
order_ranges(SiftKeyPlan *plan)
{
	SiftMarkRange *ranges = plan_ranges(plan);
	int			n = 0;

	qsort(ranges, plan->n, sizeof(*ranges), mark_range_cmp);
	for (int i = 0; i < plan->n; i++)
	{
		const SiftMarkRange *cur = &ranges[i];
		SiftMarkRange *prev = n > 0 ? &ranges[n - 1] : NULL;
		int			end_cmp;

		if (prev == NULL || (prev->has_hi && cur->has_lo && memcmp(prev->hi, cur->lo, SIFT_KEY_BYTES_MAX) < 0))
		{
			ranges[n++] = *cur;
			continue;
		}
		if (!prev->has_hi)
			continue;
		end_cmp = memcmp(prev->hi, cur->hi, SIFT_KEY_BYTES_MAX);
		if (!cur->has_hi || end_cmp < 0)
		{
			memcpy(prev->hi, cur->hi, sizeof(prev->hi));
			prev->has_hi = cur->has_hi;
			prev->hi_exact = cur->hi_exact;
		}
		else if (end_cmp == 0)
			prev->hi_exact &= cur->hi_exact;
	}
	plan->n = n;
}

static bool
has_range(const ColCon *k)
{
	return k->lo != NULL || k->hi != NULL || k->not_null || k->pfx != NULL;
}

typedef struct SiftKeyLeadPlan
{
	const int64 *vals;
	uint32		nvals;
	SiftKeyCol	col;
	SiftMarkRange row;
} SiftKeyLeadPlan;

static void
collect_constraints(const SiftKeySpec *spec, const SiftKeyPred *preds, int npreds, ColCon *con)
{
	for (int i = 0; i < npreds; i++)
		if (preds[i].col < spec->ncols)
			add_pred(spec, &con[preds[i].col], &preds[i]);
	for (int i = 0; i < spec->ncols; i++)
		settle(&spec->cols[i], &con[i]);
}

static int
range_depth(const SiftKeySpec *spec, const ColCon *con, int first)
{
	Size		budget = Min(MaxAllocSize, (Size) work_mem * 1024) / (2 * sizeof(SiftMarkRange));
	Size		count = 1;
	int			col = first;

	for (; col < spec->ncols; col++)
	{
		if (con[col].is_null)
			continue;
		if (con[col].nset == 0 || (count > 1 && con[col].nset > budget / count))
			break;
		count *= con[col].nset;
	}
	return col;
}

static void
emit_ranges(const SiftKeySpec *spec, SiftKeyPlan *plan, const ColCon *con, Bound prefix, int col, int depth)
{
	const ColCon *k = &con[col];

	if (col == spec->ncols || prefix.trunc)
		emit_prefix(spec, plan, &prefix);
	else if (col == depth)
	{
		if (k->nset > 0)
		{
			ColCon		hull = {.lo = k->set[0],.hi = k->set[k->nset - 1],.lo_incl = true,.hi_incl = true};

			emit_range(spec, plan, &prefix, col, &hull);
		}
		else if (has_range(k))
			emit_range(spec, plan, &prefix, col, k);
		else
			emit_prefix(spec, plan, &prefix);
	}
	else if (k->is_null)
	{
		bound_enc(spec, &prefix, col, &(SiftKeyVal) {.isnull = true});
		emit_ranges(spec, plan, con, prefix, col + 1, depth);
	}
	else
		for (int i = 0; i < k->nset; i++)
		{
			Bound		point = prefix;

			bound_enc(spec, &point, col, k->set[i]);
			emit_ranges(spec, plan, con, point, col + 1, depth);
		}
}

static void
build_ranges(const SiftKeySpec *spec, const SiftKeyPred *preds, int npreds, int first, SiftKeyPlan *plan)
{
	ColCon		con[SIFT_KEY_COLS_MAX + 1] = {0};
	int			depth;

	*plan = (SiftKeyPlan) {.state = SIFT_KEY_PLAN_EMPTY};
	collect_constraints(spec, preds, npreds, con);
	for (int col = 0; col < spec->ncols; col++)
		if (con[col].empty)
			goto done;
	depth = range_depth(spec, con, first);
	plan->prefix_cols = depth;
	plan->range_col = depth < spec->ncols && (con[depth].nset > 0 || has_range(&con[depth]));
	if (depth == 0 && !plan->range_col)
		plan->state = SIFT_KEY_PLAN_FULL;
	else
	{
		emit_ranges(spec, plan, con, (Bound) {0}, first, depth);
		if (plan->n > 0)
			plan->state = SIFT_KEY_PLAN_RANGES;
		order_ranges(plan);
	}
done:
	for (int col = 0; col < spec->ncols; col++)
		if (con[col].set != NULL)
			pfree(con[col].set);
}

void
sift_key_plan_build_in(const SiftKeySpec *spec, const SiftKeyPred *preds, int npreds, const int64 *vals, uint32 nvals, SiftKeyPlan *plan)
{
	SiftKeySpec tail = *spec;
	uint8		prefix[SIFT_KEY_BYTES_MAX];

	tail.key_bytes -= sift_key_enc_val(&spec->cols[0], &(SiftKeyVal) {0}, prefix, tail.key_bytes, NULL);
	build_ranges(&tail, preds, npreds, 1, plan);
	if (plan->state == SIFT_KEY_PLAN_RANGES)
	{
		plan->lead = palloc0(sizeof(SiftKeyLeadPlan));
		*plan->lead = (SiftKeyLeadPlan) {.vals = vals,.nvals = nvals,.col = spec->cols[0]};
	}
}

void
sift_key_plan_build(const SiftKeySpec *spec, const SiftKeyPred *preds, int npreds, SiftKeyPlan *plan)
{
	build_ranges(spec, preds, npreds, 0, plan);
}

bool
sift_mark_range_has(const SiftMarkRange *r, const uint8 *key, uint8 key_bytes)
{
	int			c;

	if (r->has_lo && memcmp(key, r->lo, key_bytes) < 0)
		return false;
	if (!r->has_hi)
		return true;
	c = memcmp(key, r->hi, key_bytes);
	return c < 0 || (c == 0 && !r->hi_exact);
}

/* The mark compared is the last key of the granule, or where there are first keys only the next granule's first: no row of the granule is above it */
static bool
below_range(const SiftKeyMarks *km, uint32 g, const SiftMarkRange *r)
{
	const uint8 *top = sift_key_marks_hi(km, g);

	if (!r->has_lo)
		return false;
	if (top == NULL)
	{
		if (g + 1 >= km->ngranules)
			return false;
		top = sift_key_marks_lo(km, g + 1);
	}
	return memcmp(top, r->lo, km->key_bytes) < 0;
}

/* Every row of the granule is at or above the end of the range; a granule that starts at an end that was not cut is outside it, one that starts at a cut end may hold a row inside */
static bool
above_range(const SiftKeyMarks *km, uint32 g, const SiftMarkRange *r)
{
	int			c;

	if (!r->has_hi)
		return false;
	c = memcmp(sift_key_marks_lo(km, g), r->hi, km->key_bytes);
	return c > 0 || (c == 0 && r->hi_exact && km->exact);
}

static uint32
first_not_below(const SiftKeyMarks *km, const SiftMarkRange *r)
{
	uint32		lo = 0,
				hi = km->ngranules;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (below_range(km, mid, r))
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

static uint32
first_above(const SiftKeyMarks *km, const SiftMarkRange *r)
{
	uint32		lo = 0,
				hi = km->ngranules;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (above_range(km, mid, r))
			hi = mid;
		else
			lo = mid + 1;
	}
	return lo;
}

int
sift_key_marks_spans(const SiftKeyMarks *km, const SiftKeyPlan *plan, uint32 spans[][2])
{
	int			n = 0;

	if (plan->state == SIFT_KEY_PLAN_EMPTY || km->ngranules == 0)
		return 0;
	if (plan->state == SIFT_KEY_PLAN_FULL)
	{
		spans[0][0] = 0;
		spans[0][1] = km->ngranules;
		return 1;
	}
	for (int i = 0; i < plan->n; i++)
	{
		uint32		g0 = first_not_below(km, plan_range(plan, i)),
					g1 = first_above(km, plan_range(plan, i));

		if (g0 >= g1)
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

/* A lead value followed by the suffix range built once for the scan. */
static SiftMarkRange
lead_range(const SiftKeyPlan *plan, uint64 at, uint8 key_bytes)
{
	const SiftKeyLeadPlan *lead = plan->lead;
	const SiftMarkRange *tail = plan_range(plan, at % plan->n);
	SiftKeyVal	v = {.i = lead->vals[at / plan->n]};
	Bound		p = {0};
	SiftMarkRange r = {.has_lo = true};
	SiftKeySpec spec = {.key_bytes = key_bytes};

	p.len = sift_key_enc_val(&lead->col, &v, p.b, key_bytes, &p.trunc);
	memcpy(r.lo, p.b, p.len);
	memcpy(r.lo + p.len, tail->lo, key_bytes - p.len);
	if (!p.trunc && tail->has_hi)
	{
		memcpy(r.hi, p.b, p.len);
		memcpy(r.hi + p.len, tail->hi, key_bytes - p.len);
		r.has_hi = true;
		r.hi_exact = tail->hi_exact;
	}
	else if (bound_succ(&p))
	{
		bound_image(&spec, &p, r.hi);
		r.has_hi = true;
		r.hi_exact = !p.trunc;
	}
	return r;
}

static bool
above_lead_range(const SiftKeyMarks *km, uint32 g, const SiftKeyPlan *plan, uint64 at)
{
	SiftMarkRange r = lead_range(plan, at, km->key_bytes);

	return above_range(km, g, &r);
}

int
sift_key_marks_list_spans(const SiftKeyMarks *km, const SiftKeyPlan *plan, uint32 spans[][2])
{
	const SiftKeyLeadPlan *lead = plan->lead;
	const uint32 end_g = first_above(km, &lead->row);
	const uint64 total = (uint64) lead->nvals * plan->n;
	uint64		at = 0;
	int			n = 0;

	for (uint32 g = first_not_below(km, &lead->row); g < end_g; g++)
	{
		uint64		end = total;
		SiftMarkRange r;

		SIFT_BISECT(uint64, m, at, end, above_lead_range(km, g, plan, m));
		if (at == total)
			break;
		r = lead_range(plan, at, km->key_bytes);
		if (below_range(km, g, &r))
			continue;
		if (n == 0 || spans[n - 1][1] != g)
			spans[n++][0] = g;
		spans[n - 1][1] = g + 1;
	}
	return n;
}

uint32
sift_key_span_capacity(const SiftKeyPlan *plan, uint32 ngranules)
{
	uint32		cap = ngranules / 2 + ngranules % 2;

	return plan->lead != NULL ? cap : Min(cap, (uint32) Max(plan->n, 1));
}

static bool
range_ends_before(const SiftMarkRange *r, const uint8 *lo, uint8 key_bytes)
{
	int			c = r->has_hi ? memcmp(r->hi, lo, key_bytes) : 1;

	return c < 0 || (c == 0 && r->hi_exact);
}

static bool
lead_ends_before(const SiftKeyPlan *plan, uint64 at, const uint8 *lo, uint8 key_bytes)
{
	SiftMarkRange r = lead_range(plan, at, key_bytes);

	return range_ends_before(&r, lo, key_bytes);
}

bool
sift_key_plan_overlaps(const SiftKeyPlan *plan, const uint8 *lo, const uint8 *hi, uint8 key_bytes)
{
	const SiftMarkRange *r;
	SiftMarkRange from_lead;
	uint64		at = 0,
				end = plan->lead != NULL ? (uint64) plan->lead->nvals * plan->n : plan->n;
	const uint64 count = end;

	if (plan->state != SIFT_KEY_PLAN_RANGES)
		return plan->state == SIFT_KEY_PLAN_FULL;
	if (plan->lead != NULL)
	{
		SIFT_BISECT(uint64, m, at, end, lead_ends_before(plan, m, lo, key_bytes));
		if (at == count)
			return false;
		from_lead = lead_range(plan, at, key_bytes);
		r = &from_lead;
	}
	else
	{
		SIFT_BISECT(uint64, m, at, end, range_ends_before(plan_range(plan, m), lo, key_bytes));
		if (at == count)
			return false;
		r = plan_range(plan, at);
	}
	return !r->has_lo || memcmp(r->lo, hi, key_bytes) <= 0;
}

/* ---- a row comparison ---- */

/* The least image of a bound above the keys of the plan's range r that it is cut to (lo), or the greatest (hi) */
static void
range_tighten(const SiftKeySpec *s, SiftMarkRange *r, const Bound *lo, const Bound *hi)
{
	uint8		img[SIFT_KEY_BYTES_MAX];

	if (lo != NULL)
	{
		bound_image(s, lo, img);
		if (!r->has_lo || memcmp(img, r->lo, SIFT_KEY_BYTES_MAX) > 0)
		{
			memcpy(r->lo, img, SIFT_KEY_BYTES_MAX);
			r->has_lo = true;
		}
	}
	if (hi != NULL)
	{
		bound_image(s, hi, img);
		if (!r->has_hi || memcmp(img, r->hi, SIFT_KEY_BYTES_MAX) < 0)
		{
			memcpy(r->hi, img, SIFT_KEY_BYTES_MAX);
			r->has_hi = true;
			r->hi_exact = !hi->trunc;
		}
		else if (memcmp(img, r->hi, SIFT_KEY_BYTES_MAX) == 0)
			r->hi_exact &= !hi->trunc;
	}
}

void
sift_key_plan_row_bound(const SiftKeySpec *spec, SiftKeyPlan *plan, int op, const SiftKeyVal *vals, int n)
{
	const bool	desc = (spec->cols[0].flags & SIFT_KEYCOL_DESC) != 0,
				incl = op == SIFT_KOP_LE || op == SIFT_KOP_GE,
				upper = (op == SIFT_KOP_LT || op == SIFT_KOP_LE) != desc;
	Bound		p = {0};
	SiftMarkRange base = {0},
			   *r;
	int			kept = 0;

	if (plan->state == SIFT_KEY_PLAN_EMPTY || n < 1 || n > spec->ncols)
		return;
	for (int k = 0; k < n; k++)
		if (vals[k].isnull || ((spec->cols[k].flags & SIFT_KEYCOL_DESC) != 0) != desc)
			return;
	for (int k = 0; k < n; k++)
		bound_enc(spec, &p, k, &vals[k]);
	if (upper == incl && !bound_succ(&p))
	{
		if (!upper)
			plan->state = SIFT_KEY_PLAN_EMPTY;
		return;
	}
	if (plan->lead != NULL)
	{
		r = &plan->lead->row;
		range_tighten(spec, r, upper ? NULL : &p, upper ? &p : NULL);
		if (r->has_lo && r->has_hi && r->hi_exact && memcmp(r->lo, r->hi, SIFT_KEY_BYTES_MAX) >= 0)
			plan->state = SIFT_KEY_PLAN_EMPTY;
		return;
	}
	if (plan->state == SIFT_KEY_PLAN_FULL)
	{
		plan->state = SIFT_KEY_PLAN_RANGES;
		plan->n = 1;
		plan->range[0] = base;
	}
	for (int i = 0; i < plan->n; i++)
	{
		r = &plan_ranges(plan)[i];
		range_tighten(spec, r, upper ? NULL : &p, upper ? &p : NULL);
		if (!(r->has_lo && r->has_hi && r->hi_exact && memcmp(r->lo, r->hi, SIFT_KEY_BYTES_MAX) >= 0))
			plan_ranges(plan)[kept++] = *r;
	}
	plan->n = kept;
	plan->state = kept == 0 ? SIFT_KEY_PLAN_EMPTY : SIFT_KEY_PLAN_RANGES;
}
