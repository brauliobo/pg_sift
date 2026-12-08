/*
 * agg/par/rows.c - the parallel Top-N of rows of agg/par/rows.h. Nothing here calls the server: the memory of a thread is its arenas, and what does not fit is an error code.
 */
#include "postgres.h"

#include "agg/par/rows.h"
#include "core/limits.h"

#define STR_BYTES_MAX	(64 << 10)

typedef struct RowKey
{
	union
	{
		int64		word;
		SiftStrRef	str;
	};
	bool		isnull;
} RowKey;

typedef struct RowEnt
{
	uint64		tid;
	const RowKey *candidate;
	uint8	   *buf;
	size_t		cap;
	size_t		len;
	RowKey		keys[FLEXIBLE_ARRAY_MEMBER];
} RowEnt;

struct SiftParRows
{
	SiftParRowsSpec sp;
	SiftParRowsHooks hooks;
	SiftParArenas *ar;
	int			nw;
	SiftAtomicBound bound;		/* of the first sort column, when it is an integer */
	SiftArena	merge;
	SiftParTopK *tk;
};

static int
cmp_str(const SiftStrRef *a, const SiftStrRef *b)
{
	const uint32 n = Min(a->len, b->len);
	const int	c = n > 0 ? memcmp(a->p, b->p, n) : 0;

	return c != 0 ? c : a->len == b->len ? 0 : a->len < b->len ? -1 : 1;
}

/* Whether a ranks before b: the sort columns in turn, then the address */
static bool
row_better(const void *va, const void *vb, const void *ctx)
{
	const SiftParRowsSpec *sp = ctx;
	const RowEnt *a = va,
			   *b = vb;
	const RowKey *ak = a->candidate != NULL ? a->candidate : a->keys;
	const RowKey *bk = b->candidate != NULL ? b->candidate : b->keys;

	for (int j = 0; j < sp->nkeys; j++)
	{
		const RowKey *x = &ak[j],
				   *y = &bk[j];
		int			c;

		if (x->isnull != y->isnull)
			return x->isnull == sp->nulls_first[j];
		if (x->isnull)
			continue;
		c = sp->str[j] ? cmp_str(&x->str, &y->str) : x->word == y->word ? 0 : x->word < y->word ? -1 : 1;
		if (c != 0)
			return sp->desc[j] ? c > 0 : c < 0;
	}
	return a->tid < b->tid;
}

static int
row_offset_cmp(const void *a, const void *b)
{
	const RowEnt *x = *(RowEnt *const *) a,
			   *y = *(RowEnt *const *) b;

	return (x->buf > y->buf) - (x->buf < y->buf);
}

static void
rebase_text(const SiftParRowsSpec *sp, RowEnt *e, uint8 *buf)
{
	e->buf = buf;
	for (int j = 0; j < sp->nkeys; j++)
		if (sp->str[j] && !e->keys[j].isnull)
		{
			const uint32 len = e->keys[j].str.len;

			e->keys[j].str.p = len > 0 ? buf : (const uint8 *) "";
			if (len > 0)
				buf += len;
		}
}

/* Move the live text in allocation order so each destination is at or below its source. */
static uint8 *
compact_text(SiftParTopK *tk, const RowEnt *dst, size_t need)
{
	const SiftParRowsSpec *sp = tk->ctx;
	RowEnt	   *live[SIFT_PAR_ROWS_K_MAX];
	int			n = 0;
	size_t		bytes = need;

	for (uint32 i = 0; i < tk->n; i++)
	{
		RowEnt	   *e = (RowEnt *) (tk->slot + i * tk->elem_size);

		if (e != dst && e->len > 0)
		{
			live[n++] = e;
			bytes += e->len;
		}
	}
	if (bytes > tk->str.cap)
		return NULL;
	qsort(live, n, sizeof(*live), row_offset_cmp);
	sift_arena_reset(&tk->str);
	for (int i = 0; i < n; i++)
	{
		RowEnt	   *e = live[i];
		uint8	   *buf = sift_arena_alloc(&tk->str, e->len, 1);

		memmove(buf, e->buf, e->len);
		rebase_text(sp, e, buf);
		e->cap = e->len;
	}
	for (uint32 i = 0; i < tk->n; i++)
	{
		RowEnt	   *e = (RowEnt *) (tk->slot + i * tk->elem_size);

		if (e != dst && e->len == 0)
			e->buf = NULL, e->cap = 0;
	}
	return sift_arena_alloc(&tk->str, need, 1);
}

static bool
row_store(void *dst, const void *cand, SiftParTopK *tk)
{
	const SiftParRowsSpec *sp = tk->ctx;
	const RowEnt *r = cand;
	RowEnt	   *e = dst;
	size_t		len = 0;
	uint8	   *buf;

	for (int j = 0; j < sp->nkeys; j++)
		if (sp->str[j] && !r->candidate[j].isnull)
			len += r->candidate[j].str.len;
	if (len > e->cap)
	{
		buf = sift_arena_alloc(&tk->str, len, 1);
		if (buf == NULL && (buf = compact_text(tk, e, len)) == NULL)
			return false;
		e->buf = buf;
		e->cap = len;
	}
	e->tid = r->tid;
	e->candidate = NULL;
	memcpy(e->keys, r->candidate, sp->nkeys * sizeof(RowKey));
	e->len = len;
	rebase_text(sp, e, e->buf);
	for (int j = 0; j < sp->nkeys; j++)
		if (sp->str[j] && !r->candidate[j].isnull && r->candidate[j].str.len > 0)
			memcpy((void *) e->keys[j].str.p, r->candidate[j].str.p, r->candidate[j].str.len);
	return true;
}

static bool
fail(SiftErr *err, SiftErrCode code, const char *msg)
{
	sift_err_fill(err, code, 0, 0, msg);
	return false;
}

/* a row whose first sort column is worse than the K-th best of some thread cannot be among the K best of all */
static inline bool
beaten(const SiftParRowsSpec *sp, uint64 bound, const SiftParRowsBatch *b, uint32 i)
{
	if (sp->str[0] || bound == 0)
		return false;
	if (b->isnull[0] != NULL && b->isnull[0][i])
		return !sp->nulls_first[0];
	return sift_bound_key_i64(b->key[0][i], sp->desc[0]) < bound;
}

static void
row_at(const SiftParRowsSpec *sp, const SiftParRowsBatch *b, uint32 i, RowKey *key)
{
	for (int j = 0; j < sp->nkeys; j++)
		if (sp->str[j])
			key[j] = (RowKey) {.str = b->str[j][i],.isnull = b->str[j][i].len == SIFT_STR_NULL};
		else
			key[j] = (RowKey) {.word = b->key[j][i],.isnull = b->isnull[j] != NULL && b->isnull[j][i]};
}

static bool
rows_phase1(void *vr, int t, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err)
{
	SiftParRows *r = vr;
	SiftParTopK *tk = &r->tk[t];
	const SiftParRowsSpec *sp = &r->sp;
	SiftParRowsBatch b = {0};
	uint64		bound;
	const RowEnt *worst;

	*done = 0;
	if (!r->hooks.fill(r->hooks.arg, t, lo, hi, scratch, &b, err))
		return false;
	bound = sift_bound_load(&r->bound);
	for (uint32 i = 0; i < b.n; i++)
	{
		RowKey		key[SIFT_PAR_ROWS_MAX_KEYS];
		RowEnt		cand = {.tid = b.tid[i],.candidate = key};

		if (beaten(sp, bound, &b, i))
			continue;
		row_at(sp, &b, i, key);
		if (!sift_par_topk_offer(tk, &cand))
			return fail(err, SIFT_ERR_WORK_MEM, "parallel Top-N: the arena of the K best has no room for the text keys");
	}
	worst = sift_par_topk_worst(tk);

	if (!sp->str[0] && worst != NULL && !worst->keys[0].isnull)
		sift_bound_raise(&r->bound, sift_bound_key_i64(worst->keys[0].word, sp->desc[0]));
	return true;
}

static void
rows_finish(void *vr)
{
	SiftParRows *r = vr;
	SiftParTopK *heap[SIFT_PAR_MAX_THREADS] = {0};
	const void **sorted;
	uint32		n;
	bool		merged;

	for (int t = 0; t < r->nw; t++)
		heap[t] = &r->tk[t];
	merged = sift_par_topk_merge(heap, r->nw, &r->merge, &sorted, &n);
	SIFT_INVARIANT(merged, "parallel Top-N: the arena of the merge was made too small");
	for (uint32 i = 0; i < n; i++)
	{
		const RowEnt *e = sorted[i];
		SiftParRowsRow row = {.tid = e->tid};

		for (int j = 0; j < r->sp.nkeys; j++)
		{
			row.isnull[j] = e->keys[j].isnull;
			if (r->sp.str[j])
				row.str[j] = e->keys[j].str;
			else
				row.key[j] = e->keys[j].word;
		}
		r->hooks.emit(r->hooks.arg, &row);
	}
}

const SiftParOps sift_par_rows_ops = {.phase1 = rows_phase1,.finish = rows_finish};

bool
sift_par_rows_excludes(const SiftParRows *r, int64 min, int64 max, bool has_null)
{
	const SiftParRowsSpec *sp = &r->sp;
	const uint64 bound = sift_bound_load(&r->bound);

	if (sp->str[0] || bound == 0 || (has_null && sp->nulls_first[0]))
		return false;
	return sift_bound_key_i64(sp->desc[0] ? max : min, sp->desc[0]) < bound;
}

SiftParRows *
sift_par_rows_create(SiftParArenas *ar, const SiftParRowsSpec *spec, const SiftParRowsHooks *hooks, SiftErr *err)
{
	SiftArena  *boot = &ar->w[0].state;
	SiftParRows *r;
	size_t		merge_bytes;
	uint8	   *merge;
	const size_t ent_bytes = offsetof(RowEnt, keys) + spec->nkeys * sizeof(RowKey);

	if (spec->nkeys < 1 || spec->nkeys > sift_limit(par_rows_keys, SIFT_PAR_ROWS_MAX_KEYS) ||
		spec->k < 1 || spec->k > (uint32) sift_limit(par_rows_k, SIFT_PAR_ROWS_K_MAX))
		return fail(err, SIFT_ERR_INVALID_PARAM, "parallel Top-N: the sort columns or K"), NULL;
	merge_bytes = 2 * (size_t) ar->n * spec->k * sizeof(void *);
	r = sift_arena_alloc0(boot, sizeof(SiftParRows), SIFT_ARENA_ALIGN);
	if (r != NULL)
		r->tk = sift_arena_alloc0(boot, sizeof(SiftParTopK) * ar->n, SIFT_ARENA_ALIGN);
	merge = r != NULL && r->tk != NULL ? sift_arena_alloc(boot, merge_bytes, SIFT_ARENA_ALIGN) : NULL;
	if (merge == NULL)
		return fail(err, SIFT_ERR_WORK_MEM, "parallel Top-N: no room for the state"), NULL;
	r->sp = *spec;
	r->hooks = *hooks;
	r->ar = ar;
	r->nw = ar->n;
	sift_arena_init(&r->merge, merge, merge_bytes);
	sift_bound_init(&r->bound, 0);
	for (int t = 0; t < r->nw; t++)
	{
		SiftArena  *work = &ar->w[t].work;
		bool		text = false;

		for (int j = 0; j < spec->nkeys; j++)
			text |= spec->str[j];
		if (!sift_par_topk_init(&r->tk[t], work, spec->k, ent_bytes, text ? Min(STR_BYTES_MAX * (size_t) spec->k, work->cap / 2) : 0, row_better, row_store, &r->sp))
			return fail(err, SIFT_ERR_WORK_MEM, "parallel Top-N: an arena is too small for its K best"), NULL;
	}
	return r;
}
