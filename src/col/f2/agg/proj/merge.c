/*
 * col/f2/agg/proj/merge.c - the k-way merge of sorted sources and the bounded heap of unsorted ones (col/f2/agg/proj/merge.h).
 */
#include "core/host.h"

#include <math.h>

#include "col/f2/agg/proj/merge.h"
#include "core/cmp.h"
#include "core/bounds.h"
#include "core/memtrack.h"

static int
f8_cmp(double a, double b)
{
	if (isnan(a) || isnan(b))
		return isnan(a) == isnan(b) ? 0 : (isnan(a) ? 1 : -1);
	return a < b ? -1 : a > b;
}

static int
value_cmp(SiftCellKind kind, const SiftCell *a, const SiftCell *b)
{
	uint32		n = Min(a->slen, b->slen);
	int			r;

	if (kind == SIFT_CELL_F8)
		return f8_cmp(a->f, b->f);
	if (kind == SIFT_CELL_STR)
	{
		r = n > 0 ? memcmp(a->s, b->s, n) : 0;
		return r != 0 ? r : (a->slen < b->slen ? -1 : a->slen > b->slen);
	}
	return a->i < b->i ? -1 : a->i > b->i;
}

static int
sift_proj_order_cmp(const SiftProjSpec *spec, const SiftProjColumns *cols, const SiftCell *a, const SiftCell *b)
{
	for (int k = 0; k < spec->nkeys; k++)
	{
		const SiftProjKey *key = &spec->key[k];
		const SiftCell *x = &a[key->leaf],
				   *y = &b[key->leaf];
		int			r;

		if (x->isnull || y->isnull)
		{
			if (x->isnull == y->isnull)
				continue;
			return x->isnull == key->nulls_first ? -1 : 1;
		}
		r = value_cmp(cols->col[key->leaf].kind, x, y);
		if (r != 0)
			return key->desc ? -r : r;
	}
	return 0;
}

/* ---- the merge ---- */

typedef struct Head
{
	SiftProjStream src;
	uint64		tid;
	const SiftCell *row;
} Head;

struct SiftProjMerge
{
	const SiftProjSpec *spec;
	const SiftProjColumns *cols;
	int64		limit;
	int64		given;
	Head	   *head;
	int			n;
	int			cap;
	bool		advance;
};

SiftProjMerge *
sift_proj_merge_new(const SiftProjSpec *spec, const SiftProjColumns *cols, int64 limit, int capacity)
{
	SiftProjMerge *m = palloc0(sizeof(SiftProjMerge));

	sift_phase_visit(sift_resource_id(agg_projection_merge, proj_merge_new_visits, count));
	*m = (SiftProjMerge) {.spec = spec,.cols = cols,.limit = limit,
		.head = palloc_array(Head, capacity),.cap = capacity};
	return m;
}

static bool
head_before(const SiftProjMerge *m, const Head *a, const Head *b)
{
	int			c = sift_proj_order_cmp(m->spec, m->cols, a->row, b->row);

	return c < 0 || (c == 0 && a->tid < b->tid);
}

void
sift_proj_merge_add(SiftProjMerge *m, SiftProjStream s)
{
	Head		h = {.src = s};
	int			i;

	sift_phase_visit(sift_resource_id(agg_projection_merge, proj_merge_add_visits, count));
	Assert(!m->advance);
	if (!s.next(s.arg, &h.tid, &h.row))
		return;
	Assert(m->n < m->cap);
	for (i = m->n++; i > 0 && head_before(m, &h, &m->head[(i - 1) / 2]); i = (i - 1) / 2)
		m->head[i] = m->head[(i - 1) / 2];
	m->head[i] = h;
}

static void
advance_head(SiftProjMerge *m)
{
	Head		h = m->head[0];
	int			i = 0;

	if (!h.src.next(h.src.arg, &h.tid, &h.row))
		h = m->head[--m->n];
	while (i < m->n / 2)
	{
		int			child = i * 2 + 1;

		if (child + 1 < m->n && head_before(m, &m->head[child + 1], &m->head[child]))
			child++;
		if (!head_before(m, &m->head[child], &h))
			break;
		m->head[i] = m->head[child];
		i = child;
	}
	m->head[i] = h;
}

bool
sift_proj_merge_next(SiftProjMerge *m, uint64 *tid, const SiftCell **row)
{
	if (m->n == 0 || (m->limit >= 0 && m->given >= m->limit))
		return false;
	if (m->advance)
		advance_head(m);
	m->advance = true;
	if (m->n == 0)
		return false;
	*tid = m->head[0].tid;
	*row = m->head[0].row;
	m->given++;
	return true;
}

void *
sift_proj_merge_source(const SiftProjMerge *m)
{
	Assert(m->n > 0);
	return m->head[0].src.arg;
}

void
sift_proj_merge_free(SiftProjMerge *m)
{
	pfree(m->head);
	pfree(m);
}

/* ---- the bounded heap of unsorted rows ---- */

typedef struct Kept
{
	uint64		tid;
	SiftCell   *cell;
	bool		stale;
} Kept;

struct SiftProjTopK
{
	SiftMemTracker mem;			/* the rows kept and their strings, held to work_mem */
	bool		over;			/* the rows kept went past it */
	const SiftProjSpec *spec;
	const SiftProjColumns *cols;
	int			ncols;
	int64		limit;
	Kept	   *kept;			/* a heap with the last row of the order at the top, until it is sorted */
	int			n;
	int			cap;
	bool		sorted;
	int			next;
};

SiftProjTopK *
sift_proj_topk_new(const SiftProjSpec *spec, const SiftProjColumns *cols, int ncols, int64 limit)
{
	SiftProjTopK *t = palloc0(sizeof(SiftProjTopK));

	*t = (SiftProjTopK) {.spec = spec,.cols = cols,.ncols = ncols,.limit = limit};
	sift_mem_init(&t->mem, "proj_sort_rest", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 2);
	return t;
}

static int
kept_cmp(const SiftProjTopK *t, const Kept *a, const Kept *b)
{
	int			c = sift_proj_order_cmp(t->spec, t->cols, a->cell, b->cell);

	return c != 0 ? c : (a->tid < b->tid ? -1 : a->tid > b->tid);
}

static Kept
kept_copy(SiftProjTopK *t, uint64 tid, const SiftCell *row, Size bytes, bool stale)
{
	Kept		k = {.tid = tid,.cell = sift_mem_alloc(&t->mem, t->mem.root_cx, bytes),.stale = stale};
	char	   *next = (char *) (k.cell + t->ncols);

	sift_phase_visit(sift_resource_id(agg_projection_merge, kept_copy_visits, count));
	memcpy(k.cell, row, t->ncols * sizeof(SiftCell));
	for (int c = 0; c < t->ncols; c++)
	{
		k.cell[c].xp = NULL;
		k.cell[c].xplen = 0;
		if (!row[c].isnull && row[c].s != NULL)
		{
			memcpy(next, row[c].s, row[c].slen);
			k.cell[c].s = next;
			next += row[c].slen;
		}
	}
	return k;
}

static inline bool
kept_worse(const SiftProjTopK *t, const Kept *a, const Kept *b)
{
	return kept_cmp(t, a, b) > 0;
}

SIFT_DEFINE_HEAP(kept_heap, Kept, const SiftProjTopK *, kept_worse)

static Size
allocation_growth(Size bytes)
{
	return Max(SIFT_MEM_EXACT_BLOCK, MAXALIGN(bytes) + 128);
}

bool
sift_proj_topk_add(SiftProjTopK *t, uint64 tid, const SiftCell *row, bool stale)
{
	const bool	replace = t->n == t->limit;
	const bool	grow = !replace && t->n == t->cap;
	const Size	cap = grow ? Max((Size) t->cap * 2, 16) : t->cap;
	Size		bytes = t->ncols * sizeof(SiftCell);
	Kept		probe = {.tid = tid,.cell = (SiftCell *) row};

	sift_phase_visit(sift_resource_id(agg_projection_merge, proj_topk_add_visits, count));
	Assert(!t->sorted);
	if (t->over || t->limit == 0)
		return !t->over;
	if (replace && kept_cmp(t, &probe, &t->kept[0]) >= 0)
		return true;
	for (int c = 0; c < t->ncols; c++)
		if (!row[c].isnull && row[c].s != NULL)
			bytes = add_size(bytes, row[c].slen);
	if (bytes > MaxAllocSize || cap > MaxAllocSize / sizeof(Kept) ||
		sift_mem_would_exceed(&t->mem, allocation_growth(bytes) + (grow ? allocation_growth(cap * sizeof(Kept)) : 0)))
	{
		t->over = true;
		return false;
	}
	if (grow)
	{
		Kept	   *next = sift_mem_alloc(&t->mem, t->mem.root_cx, cap * sizeof(Kept));

		if (t->kept != NULL)
		{
			memcpy(next, t->kept, t->n * sizeof(Kept));
			pfree(t->kept);
		}
		t->kept = next;
		t->cap = cap;
	}
	if (replace)
	{
		pfree(t->kept[0].cell);
		t->kept[0] = kept_copy(t, tid, row, bytes, stale);
		kept_heap_sift_down(t->kept, 0, (size_t) t->n, t);
	}
	else
		kept_heap_push(t->kept, (size_t) t->n++, kept_copy(t, tid, row, bytes, stale), t);
	t->over = sift_mem_pressure(&t->mem, true) == SIFT_MEM_HARD;
	return !t->over;
}

bool
sift_proj_topk_accepts(const SiftProjTopK *t, uint64 tid, const SiftCell *row)
{
	Kept		probe = {.tid = tid,.cell = (SiftCell *) row};

	Assert(!t->sorted);
	if (t->limit == 0)
		return false;
	return t->limit < 0 || t->n < t->limit || kept_cmp(t, &probe, &t->kept[0]) < 0;
}

const SiftCell *
sift_proj_topk_worst(const SiftProjTopK *t)
{
	Assert(!t->sorted);
	return t->limit > 0 && t->n == t->limit ? t->kept[0].cell : NULL;
}

bool
sift_proj_topk_stale(const SiftProjTopK *t)
{
	return t->next > 0 && t->kept[t->next - 1].stale;
}

static bool
topk_next(void *arg, uint64 *tid, const SiftCell **row)
{
	SiftProjTopK *t = arg;

	if (t->next >= t->n)
		return false;
	*tid = t->kept[t->next].tid;
	*row = t->kept[t->next++].cell;
	return true;
}

static int
sort_cmp(const void *a, const void *b, void *arg)
{
	return kept_cmp(arg, a, b);
}

SiftProjStream
sift_proj_topk_stream(SiftProjTopK *t)
{
	if (!t->sorted)
	{
		qsort_arg(t->kept, t->n, sizeof(Kept), sort_cmp, t);
		t->sorted = true;
	}
	return (SiftProjStream) {topk_next, t};
}

void
sift_proj_topk_free(SiftProjTopK *t)
{
	sift_mem_end(&t->mem);
	pfree(t);
}
